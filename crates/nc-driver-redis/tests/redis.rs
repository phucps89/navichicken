//! Integration tests against real Redis servers (7.2, a 6.2 smoke test and,
//! on Linux, a three-primary Redis Cluster).
//! Run with `cargo test -p nc-driver-redis --features integration --test redis
//! -- --test-threads=1` (needs Docker; the tunnel test needs
//! `scripts/build-test-images.sh`, and so does the Linux-only cluster test).
#![cfg(feature = "integration")]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nc_core::kv::KeyValueConnection;
use nc_core::{
    AuthConfig, AuthMethod, ConnectParams, Connection, ConnectionConfig, ConnectionId,
    DataSourceKind, Endpoint, Environment, NcError, NcResult, ResolvedSecrets, SshAuth, SshConfig,
    Timeouts, TlsConfig, TlsMaterial, TlsMode, codes,
};
use nc_driver_redis::{RedisConnection, RedisMode};
use nc_testkit::containers::{self, RedisOpts, TestRedis, TlsFixture};
use nc_tunnel::{HostKeyInfo, HostKeyVerifier, Tunnel, TunnelSpec};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use secrecy::SecretString;

// ---------------------------------------------------------------- helpers

/// Name in the TLS test certificate that no resolver knows: reachable only
/// when the driver dials `tcp_override` and checks the certificate against
/// the configured host.
const REDIS_TLS_SAN_HOST: &str = "redis-tls.nc.test";

fn config(host: &str, port: u16) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "it".into(),
        kind: DataSourceKind::Redis,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint: Endpoint::Tcp {
            host: host.to_owned(),
            port,
        },
        auth: AuthConfig {
            username: None,
            method: AuthMethod::None,
        },
        default_database: None,
        tls: TlsConfig {
            mode: TlsMode::Disable,
            ..TlsConfig::default()
        },
        ssh: None,
        timeouts: Timeouts::default(),
        options: BTreeMap::new(),
    }
}

fn params(r: &TestRedis) -> ConnectParams {
    ConnectParams {
        config: config(&r.host, r.port),
        tcp_override: None,
        secrets: ResolvedSecrets::default(),
        tls: None,
    }
}

fn with_auth(mut p: ConnectParams, user: Option<&str>, password: &str) -> ConnectParams {
    p.config.auth = AuthConfig {
        username: user.map(str::to_owned),
        method: AuthMethod::Password,
    };
    p.secrets.db_password = Some(SecretString::from(password.to_owned()));
    p
}

fn with_option(mut p: ConnectParams, key: &str, value: &str) -> ConnectParams {
    p.config.options.insert(key.to_owned(), value.to_owned());
    p
}

async fn try_connect(p: ConnectParams) -> NcResult<RedisConnection> {
    RedisConnection::connect(p).await
}

async fn connect_err(p: ConnectParams) -> NcError {
    match try_connect(p).await {
        Ok(_) => panic!("connect should fail"),
        Err(e) => e,
    }
}

/// A plain redis-rs client for setting servers up and looking at them.
async fn raw(host: &str, port: u16) -> redis::aio::MultiplexedConnection {
    redis::Client::open(format!("redis://{host}:{port}/"))
        .expect("raw client")
        .get_multiplexed_async_connection()
        .await
        .expect("raw connection")
}

async fn raw_cmd(c: &mut redis::aio::MultiplexedConnection, args: &[&str]) -> redis::Value {
    let mut cmd = redis::cmd(args[0]);
    for a in &args[1..] {
        cmd.arg(*a);
    }
    cmd.query_async(c)
        .await
        .unwrap_or_else(|e| panic!("{args:?}: {e}"))
}

/// The `db=` of every client connection but the raw client's own.
async fn other_clients_dbs(c: &mut redis::aio::MultiplexedConnection) -> Vec<String> {
    let own: i64 = redis::cmd("CLIENT")
        .arg("ID")
        .query_async(c)
        .await
        .expect("client id");
    let list: String = redis::cmd("CLIENT")
        .arg("LIST")
        .query_async(c)
        .await
        .expect("client list");
    list.lines()
        .filter(|l| !l.split(' ').any(|f| f == format!("id={own}")))
        .filter_map(|l| l.split(' ').find_map(|f| f.strip_prefix("db=")))
        .map(str::to_owned)
        .collect()
}

/// An IPv4 address of a host-mapped port (Docker publishes on 127.0.0.1).
async fn host_addr(host: &str, port: u16) -> SocketAddr {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .expect("resolve test host")
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(addrs.first())
        .copied()
        .expect("an address")
}

struct TrustAll;

#[async_trait]
impl HostKeyVerifier for TrustAll {
    async fn verify(&self, _host: &str, _port: u16, _key: &HostKeyInfo) -> Result<(), NcError> {
        Ok(())
    }
}

struct TestPki {
    ca_pem: String,
    other_ca_pem: String,
    cert_pem: String,
    key_pem: String,
}

impl TestPki {
    fn fixture(&self) -> TlsFixture<'_> {
        TlsFixture {
            cert_pem: &self.cert_pem,
            key_pem: &self.key_pem,
            ca_pem: &self.ca_pem,
        }
    }
}

fn new_ca(name: &str) -> CertifiedIssuer<'static, KeyPair> {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

/// CA + server certificate for `localhost` and [`REDIS_TLS_SAN_HOST`] (not
/// `127.0.0.1`, so the IP is a "wrong host" for `VerifyFull`).
fn test_pki() -> TestPki {
    let ca = new_ca("nc test CA");
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_owned(), REDIS_TLS_SAN_HOST.to_owned()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    TestPki {
        ca_pem: ca.pem(),
        other_ca_pem: new_ca("someone else's CA").pem(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

/// Configured host `host` (port 6380), dialled at `addr`, TLS `mode`
/// trusting `ca_pem`.
fn tls_params(host: &str, addr: SocketAddr, mode: TlsMode, ca_pem: &str) -> ConnectParams {
    let mut config = config(host, 6380);
    config.tls.mode = mode;
    ConnectParams {
        config,
        tcp_override: Some(addr),
        secrets: ResolvedSecrets::default(),
        tls: Some(TlsMaterial {
            mode,
            roots_pem: vec![ca_pem.as_bytes().to_vec()],
            client_cert_pem: None,
            client_key_pem: None,
        }),
    }
}

fn warning_codes(c: &dyn Connection) -> Vec<String> {
    c.warnings().into_iter().map(|w| w.code).collect()
}

fn kv(c: &RedisConnection) -> &dyn KeyValueConnection {
    c.as_key_value()
        .expect("redis connections have the key-value API")
}

/// Runs a command with binary arguments.
async fn raw_bin(c: &mut redis::aio::MultiplexedConnection, args: &[&[u8]]) -> redis::Value {
    let mut cmd = redis::cmd(std::str::from_utf8(args[0]).expect("command name"));
    for a in &args[1..] {
        cmd.arg(*a);
    }
    cmd.query_async(c)
        .await
        .unwrap_or_else(|e| panic!("{:?}: {e}", String::from_utf8_lossy(args[0])))
}

/// `calls` of each command in `INFO commandstats` (`get`, `scan`, ...).
async fn command_calls(c: &mut redis::aio::MultiplexedConnection) -> BTreeMap<String, u64> {
    let text: String = redis::cmd("INFO")
        .arg("commandstats")
        .query_async(c)
        .await
        .expect("info commandstats");
    text.lines()
        .filter_map(|l| {
            let (name, rest) = l.trim_end().strip_prefix("cmdstat_")?.split_once(':')?;
            let calls = rest.split(',').find_map(|f| f.strip_prefix("calls="))?;
            Some((name.to_owned(), calls.parse().ok()?))
        })
        .collect()
}

// ---------------------------------------------------------------- connect

mod connect {
    use super::*;

    #[tokio::test]
    async fn redis_connect_ping_server_info() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut p = params(&r);
        p.config.read_only = true;
        let conn = try_connect(p).await.expect("connect");
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        assert!(conn.read_only(), "read-only flag captured");
        assert_eq!(conn.mode(), RedisMode::Standalone);
        conn.ping().await.expect("ping");
        let info = conn.server_info().await.expect("server info");
        assert_eq!(info.product, "Redis");
        assert!(info.version.starts_with("7."), "{info:?}");

        conn.close().await;
        let err = conn.ping().await.expect_err("closed");
        assert_eq!(err.code, codes::DB_CONNECT_FAILED, "{err:?}");
    }

    #[tokio::test]
    async fn redis_acl_user_and_wrong_password() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut admin = raw(&r.host, r.port).await;
        raw_cmd(
            &mut admin,
            &[
                "ACL",
                "SETUSER",
                "alice",
                "on",
                ">alice-pass",
                "~*",
                "&*",
                "+@all",
            ],
        )
        .await;

        let conn = try_connect(with_auth(params(&r), Some("alice"), "alice-pass"))
            .await
            .expect("alice connects");
        conn.ping().await.expect("ping as alice");
        conn.close().await;

        let err = connect_err(with_auth(params(&r), Some("alice"), "wrong-pass")).await;
        assert_eq!(err.code, codes::DB_AUTH_FAILED, "{err:?}");
        let detail = format!("{err:?}");
        assert!(!detail.contains("wrong-pass"), "{detail}");

        // A server that needs a password, reached without one (NOAUTH).
        raw_cmd(
            &mut admin,
            &["CONFIG", "SET", "requirepass", "default-pass"],
        )
        .await;
        let err = connect_err(params(&r)).await;
        assert_eq!(err.code, codes::DB_AUTH_FAILED, "{err:?}");
        let conn = try_connect(with_auth(params(&r), None, "default-pass"))
            .await
            .expect("default user with requirepass");
        conn.ping().await.expect("ping as default");
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_db_index_selected() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut admin = raw(&r.host, r.port).await;
        assert!(
            other_clients_dbs(&mut admin).await.is_empty(),
            "only the raw client yet"
        );
        let conn = try_connect(with_option(params(&r), "db", "5"))
            .await
            .expect("db 5");
        conn.ping().await.expect("ping");
        assert_eq!(conn.db(), 5);
        // The driver's own server connection runs in database 5.
        assert_eq!(other_clients_dbs(&mut admin).await, vec!["5".to_owned()]);
        conn.close().await;

        let err = connect_err(with_option(params(&r), "db", "99")).await;
        assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");
    }

    #[tokio::test]
    async fn redis_tls_modes() {
        let pki = test_pki();
        let r = containers::redis(RedisOpts {
            tls: Some(pki.fixture()),
            ..RedisOpts::default()
        })
        .await;
        let tls_addr = host_addr(&r.host, r.tls_port.expect("tls port")).await;
        let plain_addr = host_addr(&r.host, r.port).await;
        let ok = |p: ConnectParams| async move {
            let conn = try_connect(p).await.expect("connect");
            conn.ping().await.expect("ping");
            let warnings = warning_codes(&conn);
            conn.close().await;
            warnings
        };
        let fails = |p: ConnectParams| async move { connect_err(p).await.code };
        let san = REDIS_TLS_SAN_HOST;

        // VerifyFull: chain and host name.
        let w = ok(tls_params(san, tls_addr, TlsMode::VerifyFull, &pki.ca_pem)).await;
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            fails(tls_params(
                san,
                tls_addr,
                TlsMode::VerifyFull,
                &pki.other_ca_pem
            ))
            .await,
            codes::TLS_HANDSHAKE_FAILED
        );
        assert_eq!(
            fails(tls_params(
                "wrong.nc.test",
                tls_addr,
                TlsMode::VerifyFull,
                &pki.ca_pem
            ))
            .await,
            codes::TLS_HANDSHAKE_FAILED
        );
        // VerifyCa: chain only.
        ok(tls_params(
            "wrong.nc.test",
            tls_addr,
            TlsMode::VerifyCa,
            &pki.ca_pem,
        ))
        .await;
        assert_eq!(
            fails(tls_params(
                san,
                tls_addr,
                TlsMode::VerifyCa,
                &pki.other_ca_pem
            ))
            .await,
            codes::TLS_HANDSHAKE_FAILED
        );
        // Require: encrypted, nothing checked.
        ok(tls_params(
            "wrong.nc.test",
            tls_addr,
            TlsMode::Require,
            &pki.other_ca_pem,
        ))
        .await;
        // Prefer on a TLS port: TLS, no warning.
        let w = ok(tls_params(
            san,
            tls_addr,
            TlsMode::Prefer,
            &pki.other_ca_pem,
        ))
        .await;
        assert!(w.is_empty(), "{w:?}");
        // Require on a plaintext port never falls back. (A plaintext Redis
        // never answers the TLS hello: the handshake times out.)
        let mut p = tls_params(san, plain_addr, TlsMode::Require, &pki.ca_pem);
        p.config.timeouts.connect_secs = 2;
        let err = connect_err(p).await;
        assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");
        assert_eq!(err.params["reason"], "timeout");
        // Disable: plaintext, so the TLS port refuses the conversation.
        let mut p = tls_params(san, tls_addr, TlsMode::Disable, &pki.ca_pem);
        p.tls = None;
        assert_eq!(fails(p).await, codes::DB_CONNECT_FAILED);
        let mut p = tls_params(san, plain_addr, TlsMode::Disable, &pki.ca_pem);
        p.tls = None;
        ok(p).await;
    }

    #[tokio::test]
    async fn redis_prefer_plaintext_fallback_warns() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut p = params(&r);
        p.config.tls.mode = TlsMode::Prefer;
        p.tls = Some(TlsMaterial {
            mode: TlsMode::Prefer,
            roots_pem: Vec::new(),
            client_cert_pem: None,
            client_key_pem: None,
        });
        let conn = try_connect(p).await.expect("Prefer falls back");
        assert_eq!(
            warning_codes(&conn),
            vec![codes::TLS_PREFER_PLAINTEXT_FALLBACK.to_owned()]
        );
        conn.ping().await.expect("ping in plaintext");
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_tunnel_via_sshd_keeps_verify_full() {
        let pki = test_pki();
        let r = containers::redis(RedisOpts {
            tls: Some(pki.fixture()),
            ..RedisOpts::default()
        })
        .await;
        let sshd = containers::sshd().await;
        let spec = TunnelSpec {
            ssh: SshConfig {
                host: sshd.host.clone(),
                port: sshd.port,
                username: sshd.user.clone(),
                auth: SshAuth::Password,
                keepalive_secs: 30,
            },
            target_host: r.network_alias.clone(),
            target_port: 6380,
            password: Some(SecretString::from(sshd.password.clone())),
            key_passphrase: None,
            private_key_pem: None,
        };
        let tunnel = Tunnel::start(spec, Arc::new(TrustAll), Duration::from_secs(10))
            .await
            .expect("tunnel up");
        // The configured host is the certificate's name (not resolvable from
        // here): the driver must dial the tunnel and check the certificate
        // against that name, not against 127.0.0.1.
        let conn = try_connect(tls_params(
            REDIS_TLS_SAN_HOST,
            tunnel.local_addr(),
            TlsMode::VerifyFull,
            &pki.ca_pem,
        ))
        .await
        .expect("VerifyFull via tunnel");
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        conn.ping().await.expect("ping via tunnel");
        conn.close().await;

        // A name the certificate does not cover is rejected through the tunnel too.
        let err = connect_err(tls_params(
            "wrong.nc.test",
            tunnel.local_addr(),
            TlsMode::VerifyFull,
            &pki.ca_pem,
        ))
        .await;
        assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");
        tunnel.close().await;
    }

    #[tokio::test]
    async fn redis_browser_redials_after_connection_loss() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        conn.ping().await.expect("ping");
        let mut admin = raw(&r.host, r.port).await;
        // Kill every connection but the admin's own: the driver's goes too.
        raw_cmd(
            &mut admin,
            &["CLIENT", "KILL", "TYPE", "normal", "SKIPME", "yes"],
        )
        .await;
        conn.ping().await.expect("ping after a re-dial");
        assert_eq!(other_clients_dbs(&mut admin).await.len(), 1);
        conn.close().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn redis_cluster_direct_connect() {
        let cluster = containers::redis_cluster().await;
        let (host, port) = cluster.seeds[0].clone();
        let p = ConnectParams {
            config: config(&host, port),
            tcp_override: None,
            secrets: ResolvedSecrets::default(),
            tls: None,
        };
        let conn = try_connect(with_option(p, "mode", "cluster"))
            .await
            .expect("cluster connect");
        assert_eq!(conn.mode(), RedisMode::Cluster);
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        conn.ping().await.expect("ping every node");
        let info = conn.server_info().await.expect("server info");
        assert_eq!(info.product, "Redis");
        assert!(info.version.starts_with("7."), "{info:?}");
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_smoke_on_6_2() {
        let r = containers::redis(RedisOpts {
            version: "6.2",
            ..RedisOpts::default()
        })
        .await;
        let conn = try_connect(params(&r)).await.expect("connect to 6.2");
        conn.ping().await.expect("ping");
        let info = conn.server_info().await.expect("server info");
        assert_eq!(info.product, "Redis");
        assert!(info.version.starts_with("6.2"), "{info:?}");
        conn.close().await;
    }
}

// ---------------------------------------------------------------- browse

mod browse {
    use super::*;
    use std::collections::HashSet;

    use nc_core::kv::{
        KV_FULL_VALUE_MAX, KeyType, KvBytes, KvDatabase, KvMode, MAX_SCAN_CALLS, ScanPage,
        ScanRequest, ValuePage, ValueRequest,
    };

    fn req(
        db: u32,
        cursor: Option<String>,
        pattern: Option<&[u8]>,
        key_type: Option<KeyType>,
        limit: u32,
    ) -> ScanRequest {
        ScanRequest {
            db,
            cursor,
            pattern: pattern.map(|p| KvBytes(p.to_vec())),
            key_type,
            limit,
        }
    }

    /// A raw client on database `db` that waits up to two minutes for a
    /// reply (seeding huge values and 1M keys takes longer than redis-rs's
    /// default 500 ms).
    async fn raw_db(r: &TestRedis, db: u32) -> redis::aio::MultiplexedConnection {
        let config = redis::AsyncConnectionConfig::new()
            .set_response_timeout(Some(Duration::from_secs(120)));
        redis::Client::open(format!("redis://{}:{}/{db}", r.host, r.port))
            .expect("raw client")
            .get_multiplexed_async_connection_with_config(&config)
            .await
            .expect("raw connection")
    }

    /// The arguments of every `SLOWLOG GET n` entry, newest first.
    async fn slowlog_args(c: &mut redis::aio::MultiplexedConnection, n: u32) -> Vec<Vec<Vec<u8>>> {
        let entries: Vec<redis::Value> = redis::cmd("SLOWLOG")
            .arg("GET")
            .arg(n)
            .query_async(c)
            .await
            .expect("slowlog get");
        entries
            .into_iter()
            .map(|e| match e {
                redis::Value::Array(fields) => match &fields[3] {
                    redis::Value::Array(args) => args
                        .iter()
                        .map(|a| match a {
                            redis::Value::BulkString(b) => b.clone(),
                            redis::Value::SimpleString(s) => s.clone().into_bytes(),
                            other => panic!("slowlog arg {other:?}"),
                        })
                        .collect(),
                    other => panic!("slowlog args {other:?}"),
                },
                other => panic!("slowlog entry {other:?}"),
            })
            .collect()
    }

    fn is_cmd(args: &[Vec<u8>], name: &str) -> bool {
        args.first()
            .is_some_and(|a| a.eq_ignore_ascii_case(name.as_bytes()))
    }

    async fn populate_1m(r: &TestRedis) -> redis::aio::MultiplexedConnection {
        let mut admin = raw_db(r, 0).await;
        raw_cmd(&mut admin, &["DEBUG", "POPULATE", "1000000", "key"]).await;
        admin
    }

    async fn value(kv: &dyn KeyValueConnection, db: u32, key: &[u8], r: ValueRequest) -> ValuePage {
        kv.read_value(db, key, &r)
            .await
            .unwrap_or_else(|e| panic!("{:?} {r:?}: {e:?}", String::from_utf8_lossy(key)))
    }

    async fn value_err(kv: &dyn KeyValueConnection, key: &[u8], r: ValueRequest) -> NcError {
        kv.read_value(0, key, &r)
            .await
            .expect_err("read_value should fail")
    }

    /// Every key of database `db` matching `pattern` / `key_type`, paging
    /// with `limit` until the scan is finished.
    async fn scan_all(
        kv: &dyn KeyValueConnection,
        db: u32,
        pattern: Option<&[u8]>,
        key_type: Option<KeyType>,
        limit: u32,
    ) -> (BTreeMap<Vec<u8>, KeyType>, Vec<ScanPage>) {
        let mut keys = BTreeMap::new();
        let mut pages = Vec::new();
        let mut cursor = None;
        loop {
            let page = kv
                .scan(&req(db, cursor, pattern, key_type.clone(), limit))
                .await
                .expect("scan");
            for k in &page.keys {
                keys.insert(k.key.0.clone(), k.key_type.clone());
            }
            cursor = page.cursor.clone();
            pages.push(page);
            if cursor.is_none() {
                return (keys, pages);
            }
            assert!(pages.len() < 10_000, "scan does not end");
        }
    }

    #[tokio::test]
    async fn redis_scan_1m_keys_never_blocks_server() {
        let r = containers::redis(RedisOpts {
            debug_command: true,
            ..RedisOpts::default()
        })
        .await;
        let mut admin = populate_1m(&r).await;
        raw_cmd(
            &mut admin,
            &["CONFIG", "SET", "slowlog-log-slower-than", "5000"],
        )
        .await;
        raw_cmd(&mut admin, &["SLOWLOG", "RESET"]).await;
        raw_cmd(&mut admin, &["CONFIG", "RESETSTAT"]).await;

        let conn = try_connect(params(&r)).await.expect("connect");
        let kv = kv(&conn);
        let mut all = HashSet::new();
        let mut cursor = None;
        for _ in 0..20 {
            let page = kv
                .scan(&req(0, cursor, None, None, 1000))
                .await
                .expect("scan");
            assert!(page.keys.len() >= 1000, "{} keys", page.keys.len());
            assert!(page.keys.iter().all(|k| k.key_type == KeyType::String));
            let before = all.len();
            all.extend(page.keys.iter().map(|k| k.key.0.clone()));
            assert_eq!(all.len() - before, page.keys.len(), "no key twice");
            cursor = page.cursor;
            assert!(cursor.is_some(), "1M keys are not done after 20 pages");
        }
        assert!(all.len() >= 20_000, "{}", all.len());

        let stats = command_calls(&mut admin).await;
        assert!(!stats.contains_key("keys"), "{stats:?}");
        assert!(stats.get("scan").copied().unwrap_or(0) >= 20, "{stats:?}");
        for args in slowlog_args(&mut admin, 128).await {
            assert!(
                !is_cmd(&args, "SCAN") && !is_cmd(&args, "TYPE") && !is_cmd(&args, "KEYS"),
                "slow command: {:?}",
                String::from_utf8_lossy(&args[0])
            );
        }
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_scan_sparse_pattern_is_bounded() {
        let r = containers::redis(RedisOpts {
            debug_command: true,
            ..RedisOpts::default()
        })
        .await;
        let mut admin = populate_1m(&r).await;
        raw_cmd(&mut admin, &["CONFIG", "RESETSTAT"]).await;

        let conn = try_connect(params(&r)).await.expect("connect");
        let kv = kv(&conn);
        let page = kv
            .scan(&req(0, None, Some(b"nomatch:*"), None, 1000))
            .await
            .expect("scan");
        assert!(page.keys.is_empty(), "{:?}", page.keys.len());
        let cursor = page.cursor.expect("1M keys are not walked in one request");
        let scans = command_calls(&mut admin).await["scan"];
        assert!(
            scans <= u64::from(MAX_SCAN_CALLS),
            "{scans} SCAN calls for one page"
        );
        assert!(
            !command_calls(&mut admin).await.contains_key("type"),
            "no TYPE without keys"
        );

        // The page's cursor continues the walk, bounded the same way.
        let next = kv
            .scan(&req(
                0,
                Some(cursor.clone()),
                Some(b"nomatch:*"),
                None,
                1000,
            ))
            .await
            .expect("next page");
        assert!(next.keys.is_empty());
        assert!(next.cursor.is_some_and(|c| c != cursor));
        assert!(command_calls(&mut admin).await["scan"] <= 2 * u64::from(MAX_SCAN_CALLS));
        conn.close().await;
    }

    async fn seed_each_type(c: &mut redis::aio::MultiplexedConnection) {
        raw_cmd(c, &["SET", "s1", "a"]).await;
        raw_cmd(c, &["SET", "s2", "b"]).await;
        raw_bin(c, &[b"SET", b"\xff\xfe:\x00k", b"\x00\xc3\x28"]).await;
        raw_cmd(c, &["HSET", "h1", "f", "v"]).await;
        raw_cmd(c, &["RPUSH", "l1", "a", "b"]).await;
        raw_cmd(c, &["SADD", "set1", "m"]).await;
        raw_cmd(c, &["ZADD", "z1", "1", "m"]).await;
        raw_cmd(c, &["XADD", "x1", "*", "f", "v"]).await;
    }

    #[tokio::test]
    async fn redis_scan_type_filter() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut admin = raw(&r.host, r.port).await;
        seed_each_type(&mut admin).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let kv = kv(&conn);

        let (all, _) = scan_all(kv, 0, None, None, 100).await;
        let expected: BTreeMap<Vec<u8>, KeyType> = [
            (&b"s1"[..], KeyType::String),
            (b"s2", KeyType::String),
            (b"\xff\xfe:\x00k", KeyType::String),
            (b"h1", KeyType::Hash),
            (b"l1", KeyType::List),
            (b"set1", KeyType::Set),
            (b"z1", KeyType::ZSet),
            (b"x1", KeyType::Stream),
        ]
        .into_iter()
        .map(|(k, t)| (k.to_vec(), t))
        .collect();
        assert_eq!(all, expected);

        for (t, keys) in [
            (KeyType::Hash, vec![&b"h1"[..]]),
            (KeyType::List, vec![b"l1"]),
            (KeyType::Set, vec![b"set1"]),
            (KeyType::ZSet, vec![b"z1"]),
            (KeyType::Stream, vec![b"x1"]),
            (KeyType::String, vec![b"s1", b"s2", b"\xff\xfe:\x00k"]),
        ] {
            let (found, _) = scan_all(kv, 0, None, Some(t.clone()), 100).await;
            let want: BTreeMap<Vec<u8>, KeyType> =
                keys.iter().map(|k| (k.to_vec(), t.clone())).collect();
            assert_eq!(found, want, "{t:?}");
        }
        // Pattern and type together: `s*` also matches the set `set1`.
        let (found, _) = scan_all(kv, 0, Some(b"s*"), Some(KeyType::String), 100).await;
        assert_eq!(
            found.keys().cloned().collect::<Vec<_>>(),
            vec![b"s1".to_vec(), b"s2".to_vec()]
        );
        // A limit of 0 counts as 1; one SCAN call already finishes this db.
        let page = kv
            .scan(&req(0, None, None, None, 0))
            .await
            .expect("limit 0");
        assert!(!page.keys.is_empty());
        let err = kv
            .scan(&req(0, Some("not-a-cursor".into()), None, None, 10))
            .await
            .expect_err("bad cursor");
        assert_eq!(err.code, codes::DB_SERVER_ERROR, "{err:?}");
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_read_each_type_pages() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut c = raw(&r.host, r.port).await;
        raw_cmd(&mut c, &["SET", "str", "hello"]).await;
        raw_cmd(&mut c, &["PEXPIRE", "str", "100000"]).await;
        raw_bin(&mut c, &[b"SET", b"bin", b"\x00\xc3\x28"]).await;
        raw_cmd(&mut c, &["SET", "empty", ""]).await;
        // More fields / members than fit a listpack (512 / 128 by default):
        // real hash tables, read by cursor.
        for i in 0..600 {
            raw_cmd(
                &mut c,
                &["HSET", "hash", &format!("f{i:03}"), &format!("v{i}")],
            )
            .await;
        }
        for i in 0..300 {
            raw_cmd(&mut c, &["RPUSH", "list", &format!("e{i}")]).await;
        }
        for i in 0..200 {
            raw_cmd(&mut c, &["SADD", "set", &format!("m{i:03}")]).await;
        }
        raw_cmd(
            &mut c,
            &[
                "ZADD", "zset", "1", "one", "2.5", "two", "inf", "top", "-inf", "bottom", "3",
                "three",
            ],
        )
        .await;
        for i in 1..=5 {
            raw_cmd(
                &mut c,
                &["XADD", "stream", &format!("{i}-1"), "f", &format!("v{i}")],
            )
            .await;
        }
        raw_cmd(&mut c, &["XGROUP", "CREATE", "stream", "g1", "0"]).await;

        let conn = try_connect(params(&r)).await.expect("connect");
        let kv = kv(&conn);

        // Strings.
        for full in [false, true] {
            match value(kv, 0, b"str", ValueRequest::String { full }).await {
                ValuePage::String { value } => {
                    assert_eq!(value.bytes.0, b"hello");
                    assert_eq!(value.len, 5);
                }
                other => panic!("{other:?}"),
            }
        }
        match value(kv, 0, b"bin", ValueRequest::String { full: false }).await {
            ValuePage::String { value } => {
                assert_eq!(value.bytes.0, b"\x00\xc3\x28");
                assert_eq!(value.len, 3);
            }
            other => panic!("{other:?}"),
        }
        match value(kv, 0, b"empty", ValueRequest::String { full: false }).await {
            ValuePage::String { value } => assert_eq!((value.bytes.0.len(), value.len), (0, 0)),
            other => panic!("{other:?}"),
        }

        // Hash: windows by cursor until done, then a pattern, then one field.
        let mut fields = BTreeMap::new();
        let mut cursor = None;
        let mut pages = 0;
        loop {
            let page = value(
                kv,
                0,
                b"hash",
                ValueRequest::Hash {
                    cursor: cursor.clone(),
                    count: 100,
                    pattern: None,
                },
            )
            .await;
            let ValuePage::Hash {
                entries,
                cursor: next,
            } = page
            else {
                panic!("hash page")
            };
            assert!(entries.len() <= 150, "{} entries", entries.len());
            for (f, v) in entries {
                assert_eq!(f.len, f.bytes.0.len() as u64);
                fields.insert(f.bytes.0, v.bytes.0);
            }
            pages += 1;
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(pages >= 2, "600 fields take more than one window of 100");
        assert_eq!(fields.len(), 600);
        assert_eq!(fields[&b"f007".to_vec()], b"v7");
        let mut matched = BTreeMap::new();
        let mut cursor = None;
        loop {
            let ValuePage::Hash {
                entries,
                cursor: next,
            } = value(
                kv,
                0,
                b"hash",
                ValueRequest::Hash {
                    cursor: cursor.clone(),
                    count: 0,
                    pattern: Some(KvBytes(b"f00*".to_vec())),
                },
            )
            .await
            else {
                panic!("hash page")
            };
            matched.extend(entries.into_iter().map(|(f, v)| (f.bytes.0, v.bytes.0)));
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(matched.len(), 10, "f000..f009");
        match value(
            kv,
            0,
            b"hash",
            ValueRequest::HashField {
                field: KvBytes(b"f001".to_vec()),
                full: false,
            },
        )
        .await
        {
            ValuePage::Field { value } => assert_eq!(value.bytes.0, b"v1"),
            other => panic!("{other:?}"),
        }
        let err = value_err(
            kv,
            b"hash",
            ValueRequest::HashField {
                field: KvBytes(b"nope".to_vec()),
                full: true,
            },
        )
        .await;
        assert_eq!(err.code, codes::REDIS_KEY_NOT_FOUND, "{err:?}");

        // List: from the start, from the end, past the end.
        match value(
            kv,
            0,
            b"list",
            ValueRequest::List {
                start: 0,
                count: 10,
            },
        )
        .await
        {
            ValuePage::List {
                start,
                items,
                total,
            } => {
                assert_eq!((start, total), (0, 300));
                let items: Vec<Vec<u8>> = items.into_iter().map(|i| i.bytes.0).collect();
                assert_eq!(
                    items,
                    (0..10)
                        .map(|i| format!("e{i}").into_bytes())
                        .collect::<Vec<_>>()
                );
            }
            other => panic!("{other:?}"),
        }
        match value(
            kv,
            0,
            b"list",
            ValueRequest::List {
                start: -5,
                count: 10,
            },
        )
        .await
        {
            ValuePage::List {
                start,
                items,
                total,
            } => {
                assert_eq!((start, total), (295, 300));
                assert_eq!(items.len(), 5);
                assert_eq!(items[0].bytes.0, b"e295");
            }
            other => panic!("{other:?}"),
        }
        match value(
            kv,
            0,
            b"list",
            ValueRequest::List {
                start: 1000,
                count: 10,
            },
        )
        .await
        {
            ValuePage::List { items, total, .. } => assert_eq!((items.len(), total), (0, 300)),
            other => panic!("{other:?}"),
        }
        // A window of 0 is empty (never `LRANGE 0 -1`).
        match value(kv, 0, b"list", ValueRequest::List { start: 0, count: 0 }).await {
            ValuePage::List { items, total, .. } => assert_eq!((items.len(), total), (0, 300)),
            other => panic!("{other:?}"),
        }

        // Set: windows by cursor until done.
        let mut members = HashSet::new();
        let mut cursor = None;
        loop {
            let ValuePage::Set {
                members: m,
                cursor: next,
            } = value(
                kv,
                0,
                b"set",
                ValueRequest::Set {
                    cursor: cursor.clone(),
                    count: 50,
                    pattern: None,
                },
            )
            .await
            else {
                panic!("set page")
            };
            members.extend(m.into_iter().map(|i| i.bytes.0));
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(members.len(), 200);

        // Sorted set: scores are the server's own text.
        let zpage = |start, count, rev| ValueRequest::ZSet { start, count, rev };
        match value(kv, 0, b"zset", zpage(0, 2, false)).await {
            ValuePage::ZSet {
                start,
                items,
                total,
            } => {
                assert_eq!((start, total), (0, 5));
                let got: Vec<(Vec<u8>, String)> = items
                    .into_iter()
                    .map(|z| (z.member.bytes.0, z.score))
                    .collect();
                assert_eq!(
                    got,
                    vec![
                        (b"bottom".to_vec(), "-inf".into()),
                        (b"one".to_vec(), "1".into())
                    ]
                );
            }
            other => panic!("{other:?}"),
        }
        match value(kv, 0, b"zset", zpage(1, 2, true)).await {
            ValuePage::ZSet { items, .. } => {
                let got: Vec<(Vec<u8>, String)> = items
                    .into_iter()
                    .map(|z| (z.member.bytes.0, z.score))
                    .collect();
                assert_eq!(
                    got,
                    vec![
                        (b"three".to_vec(), "3".into()),
                        (b"two".to_vec(), "2.5".into())
                    ]
                );
            }
            other => panic!("{other:?}"),
        }
        match value(kv, 0, b"zset", zpage(0, 0, false)).await {
            ValuePage::ZSet { items, total, .. } => assert_eq!((items.len(), total), (0, 5)),
            other => panic!("{other:?}"),
        }

        // Stream: windows from an id, both directions, `next`, groups.
        let spage = |from: Option<&str>, count, rev| ValueRequest::Stream {
            from: from.map(str::to_owned),
            count,
            rev,
        };
        let ids = |page: ValuePage| match page {
            ValuePage::Stream {
                entries,
                next,
                total,
                groups,
            } => {
                assert_eq!(total, 5);
                assert_eq!(groups.len(), 1);
                assert_eq!(groups[0].name, "g1");
                assert_eq!(groups[0].consumers, 0);
                assert_eq!(groups[0].pending, 0);
                assert_eq!(groups[0].last_delivered_id, "0-0");
                for e in &entries {
                    assert_eq!(e.fields.len(), 1);
                    assert_eq!(e.fields[0].0.bytes.0, b"f");
                }
                (entries.into_iter().map(|e| e.id).collect::<Vec<_>>(), next)
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(
            ids(value(kv, 0, b"stream", spage(None, 2, false)).await),
            (vec!["1-1".into(), "2-1".into()], Some("3-1".into()))
        );
        assert_eq!(
            ids(value(kv, 0, b"stream", spage(Some("3-1"), 2, false)).await),
            (vec!["3-1".into(), "4-1".into()], Some("5-1".into()))
        );
        assert_eq!(
            ids(value(kv, 0, b"stream", spage(Some("5-1"), 2, false)).await),
            (vec!["5-1".into()], None)
        );
        assert_eq!(
            ids(value(kv, 0, b"stream", spage(None, 2, true)).await),
            (vec!["5-1".into(), "4-1".into()], Some("3-1".into()))
        );

        // Another type than asked for, and a missing key.
        for (key, r) in [
            (&b"hash"[..], ValueRequest::String { full: false }),
            (
                b"str",
                ValueRequest::Hash {
                    cursor: None,
                    count: 10,
                    pattern: None,
                },
            ),
            (
                b"zset",
                ValueRequest::List {
                    start: 0,
                    count: 10,
                },
            ),
            (
                b"list",
                ValueRequest::Set {
                    cursor: None,
                    count: 10,
                    pattern: None,
                },
            ),
            (
                b"set",
                ValueRequest::ZSet {
                    start: 0,
                    count: 10,
                    rev: false,
                },
            ),
            (
                b"list",
                ValueRequest::Stream {
                    from: None,
                    count: 10,
                    rev: false,
                },
            ),
            (
                b"str",
                ValueRequest::HashField {
                    field: KvBytes(b"f".to_vec()),
                    full: false,
                },
            ),
        ] {
            let err = value_err(kv, key, r.clone()).await;
            assert_eq!(err.code, codes::REDIS_WRONG_TYPE, "{r:?}: {err:?}");
        }
        for r in [
            ValueRequest::String { full: false },
            ValueRequest::String { full: true },
            ValueRequest::HashField {
                field: KvBytes(b"f".to_vec()),
                full: false,
            },
            ValueRequest::HashField {
                field: KvBytes(b"f".to_vec()),
                full: true,
            },
            ValueRequest::Hash {
                cursor: None,
                count: 10,
                pattern: None,
            },
            ValueRequest::List {
                start: 0,
                count: 10,
            },
            ValueRequest::Set {
                cursor: None,
                count: 10,
                pattern: None,
            },
            ValueRequest::ZSet {
                start: 0,
                count: 10,
                rev: false,
            },
            ValueRequest::Stream {
                from: None,
                count: 10,
                rev: false,
            },
        ] {
            let err = value_err(kv, b"missing", r.clone()).await;
            assert_eq!(err.code, codes::REDIS_KEY_NOT_FOUND, "{r:?}: {err:?}");
        }

        // Key info.
        let info = kv.key_info(0, b"str").await.expect("info").expect("exists");
        assert_eq!(info.key.0, b"str");
        assert_eq!(info.key_type, KeyType::String);
        assert!(
            info.ttl_ms.is_some_and(|t| t > 0 && t <= 100_000),
            "{info:?}"
        );
        assert_eq!(info.length, 5);
        assert_eq!(info.encoding.as_deref(), Some("embstr"));
        assert!(info.memory_bytes.is_some_and(|m| m > 0), "{info:?}");
        for (key, t, len) in [
            (&b"hash"[..], KeyType::Hash, 600),
            (b"list", KeyType::List, 300),
            (b"set", KeyType::Set, 200),
            (b"zset", KeyType::ZSet, 5),
            (b"stream", KeyType::Stream, 5),
        ] {
            let info = kv.key_info(0, key).await.expect("info").expect("exists");
            assert_eq!((info.key_type, info.length, info.ttl_ms), (t, len, None));
            assert!(info.encoding.is_some());
        }
        assert_eq!(kv.key_info(0, b"missing").await.expect("info"), None);

        // Another database than the configured one.
        let mut d3 = raw_db(&r, 3).await;
        raw_cmd(&mut d3, &["SET", "only-in-3", "x"]).await;
        match value(kv, 3, b"only-in-3", ValueRequest::String { full: false }).await {
            ValuePage::String { value } => assert_eq!(value.bytes.0, b"x"),
            other => panic!("{other:?}"),
        }
        let (keys, _) = scan_all(kv, 3, None, None, 100).await;
        assert_eq!(
            keys.keys().cloned().collect::<Vec<_>>(),
            vec![b"only-in-3".to_vec()]
        );
        assert!(kv.key_info(3, b"only-in-3").await.expect("info").is_some());
        assert_eq!(kv.key_info(0, b"only-in-3").await.expect("info"), None);
        let err = kv.key_info(99, b"k").await.expect_err("db 99");
        assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");

        conn.close().await;
        let err = kv.key_info(3, b"only-in-3").await.expect_err("closed");
        assert_eq!(err.code, codes::DB_CONNECT_FAILED, "{err:?}");
    }

    #[tokio::test]
    async fn redis_huge_values_are_paged_and_previewed() {
        const MB: usize = 1024 * 1024;
        let r = containers::redis(RedisOpts::default()).await;
        let mut c = raw_db(&r, 0).await;
        raw_bin(&mut c, &[b"SET", b"big", &vec![b'a'; 100 * MB]]).await;
        raw_bin(&mut c, &[b"SET", b"bin2k", &[0xff; 2048]]).await;
        raw_bin(&mut c, &[b"HSET", b"bigval", b"f", &vec![b'b'; 10 * MB]]).await;
        // One byte over the full-read cap.
        raw_bin(
            &mut c,
            &[b"HSET", b"hugeval", b"f", &vec![b'c'; 64 * MB + 1]],
        )
        .await;
        // 1M fields, in pipelined batches of HSET with 1000 fields each.
        for batch in 0..20 {
            let mut pipe = redis::pipe();
            for cmd in 0..50 {
                let mut hset = redis::cmd("HSET");
                hset.arg("wide");
                for f in 0..1000 {
                    let n = (batch * 50 + cmd) * 1000 + f;
                    hset.arg(format!("field:{n}")).arg(n);
                }
                pipe.add_command(hset).ignore();
            }
            let () = pipe.query_async(&mut c).await.expect("hset batch");
        }
        for batch in 0..20 {
            let mut rpush = redis::cmd("RPUSH");
            rpush.arg("long");
            for i in 0..10_000 {
                rpush.arg(batch * 10_000 + i);
            }
            let _: i64 = rpush.query_async(&mut c).await.expect("rpush batch");
        }
        assert_eq!(
            redis::cmd("HLEN")
                .arg("wide")
                .query_async::<u64>(&mut c)
                .await
                .unwrap(),
            1_000_000
        );
        // From here on, every command the server runs is logged with its
        // arguments.
        raw_cmd(&mut c, &["CONFIG", "SET", "slowlog-max-len", "10000"]).await;
        raw_cmd(&mut c, &["CONFIG", "SET", "slowlog-log-slower-than", "0"]).await;
        raw_cmd(&mut c, &["SLOWLOG", "RESET"]).await;
        raw_cmd(&mut c, &["CONFIG", "RESETSTAT"]).await;

        let conn = try_connect(params(&r)).await.expect("connect");
        let kv = kv(&conn);

        match value(kv, 0, b"big", ValueRequest::String { full: false }).await {
            ValuePage::String { value } => {
                assert_eq!(value.bytes.0.len(), 65_536);
                assert_eq!(value.len, 104_857_600);
            }
            other => panic!("{other:?}"),
        }
        let err = value_err(kv, b"big", ValueRequest::String { full: true }).await;
        assert_eq!(err.code, codes::RUN_CELL_TOO_LARGE, "{err:?}");
        assert_eq!(err.params["len"], "104857600");
        const { assert!(100 * MB > KV_FULL_VALUE_MAX) };

        match value(kv, 0, b"bin2k", ValueRequest::String { full: false }).await {
            ValuePage::String { value } => {
                assert_eq!(value.bytes.0.len(), 1_024);
                assert_eq!(value.len, 2_048);
            }
            other => panic!("{other:?}"),
        }

        match value(
            kv,
            0,
            b"wide",
            ValueRequest::Hash {
                cursor: None,
                count: 100,
                pattern: None,
            },
        )
        .await
        {
            ValuePage::Hash { entries, cursor } => {
                assert!(
                    !entries.is_empty() && entries.len() <= 150,
                    "{} entries",
                    entries.len()
                );
                assert!(cursor.is_some());
            }
            other => panic!("{other:?}"),
        }
        match value(
            kv,
            0,
            b"bigval",
            ValueRequest::Hash {
                cursor: None,
                count: 100,
                pattern: None,
            },
        )
        .await
        {
            ValuePage::Hash { entries, .. } => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].1.bytes.0.len(), 65_536);
                assert_eq!(entries[0].1.len, 10_485_760);
            }
            other => panic!("{other:?}"),
        }
        match value(
            kv,
            0,
            b"bigval",
            ValueRequest::HashField {
                field: KvBytes(b"f".to_vec()),
                full: false,
            },
        )
        .await
        {
            ValuePage::Field { value } => {
                assert_eq!(value.bytes.0.len(), 65_536);
                assert_eq!(value.len, 10_485_760);
            }
            other => panic!("{other:?}"),
        }
        // In full: every byte, up to the 64 MiB cap.
        match value(
            kv,
            0,
            b"bigval",
            ValueRequest::HashField {
                field: KvBytes(b"f".to_vec()),
                full: true,
            },
        )
        .await
        {
            ValuePage::Field { value } => {
                assert_eq!(value.len, 10_485_760);
                assert_eq!(value.bytes.0.len(), 10_485_760);
                assert!(value.bytes.0.iter().all(|&b| b == b'b'));
            }
            other => panic!("{other:?}"),
        }
        let err = value_err(
            kv,
            b"hugeval",
            ValueRequest::HashField {
                field: KvBytes(b"f".to_vec()),
                full: true,
            },
        )
        .await;
        assert_eq!(err.code, codes::RUN_CELL_TOO_LARGE, "{err:?}");
        assert_eq!(err.params["len"], (64 * MB + 1).to_string());
        match value(
            kv,
            0,
            b"long",
            ValueRequest::List {
                start: 100_000,
                count: 100,
            },
        )
        .await
        {
            ValuePage::List {
                start,
                items,
                total,
            } => {
                assert_eq!((start, total, items.len()), (100_000, 200_000, 100));
                assert_eq!(items[0].bytes.0, b"100000");
            }
            other => panic!("{other:?}"),
        }
        let info = kv
            .key_info(0, b"wide")
            .await
            .expect("info")
            .expect("exists");
        assert_eq!(info.length, 1_000_000);

        let stats = command_calls(&mut c).await;
        for whole in ["hgetall", "hkeys", "hvals", "smembers", "keys"] {
            assert!(!stats.contains_key(whole), "{whole}: {stats:?}");
        }
        let log = slowlog_args(&mut c, 10_000).await;
        assert!(
            log.iter().any(|a| is_cmd(a, "GETRANGE")),
            "the preview is a GETRANGE"
        );
        for args in &log {
            let text: Vec<String> = args
                .iter()
                .map(|a| String::from_utf8_lossy(a).into())
                .collect();
            assert!(
                !(is_cmd(args, "GET") && args.get(1).is_some_and(|k| k == b"big")),
                "whole 100 MB string read: {text:?}"
            );
            assert!(
                !(is_cmd(args, "LRANGE") && args.get(3).is_some_and(|s| s == b"-1")),
                "whole list read: {text:?}"
            );
            if is_cmd(args, "HSCAN") || is_cmd(args, "LRANGE") {
                assert!(
                    text.iter().any(|t| t == "100" || t == "100099"),
                    "window without a count: {text:?}"
                );
            }
        }
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_overview_on_6_2() {
        let r = containers::redis(RedisOpts {
            version: "6.2",
            ..RedisOpts::default()
        })
        .await;
        let mut d0 = raw_db(&r, 0).await;
        for k in ["a", "b", "c"] {
            raw_cmd(&mut d0, &["SET", k, "1"]).await;
        }
        let mut d5 = raw_db(&r, 5).await;
        raw_cmd(&mut d5, &["SET", "x", "1"]).await;
        raw_cmd(&mut d5, &["HSET", "y", "f", "v"]).await;

        let conn = try_connect(with_option(params(&r), "key_separator", "::"))
            .await
            .expect("connect to 6.2");
        let kv = kv(&conn);
        let o = kv.overview().await.expect("overview");
        assert_eq!(o.mode, KvMode::Standalone);
        assert_eq!(o.separator, "::");
        assert_eq!(o.nodes.len(), 1);
        assert!(o.nodes[0].primary);
        assert_eq!(o.nodes[0].addr, format!("{}:{}", r.host, r.port));
        let expected: Vec<KvDatabase> = (0..16)
            .map(|index| KvDatabase {
                index,
                keys: match index {
                    0 => 3,
                    5 => 2,
                    _ => 0,
                },
            })
            .collect();
        assert_eq!(o.databases, expected);

        // SCAN ... TYPE exists since 6.0.
        let (found, _) = scan_all(kv, 5, None, Some(KeyType::Hash), 10).await;
        assert_eq!(
            found.keys().cloned().collect::<Vec<_>>(),
            vec![b"y".to_vec()]
        );
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_overview_and_key_info_when_config_and_memory_denied() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut admin = raw(&r.host, r.port).await;
        raw_cmd(
            &mut admin,
            &[
                "ACL",
                "SETUSER",
                "bob",
                "on",
                ">bob-pass",
                "~*",
                "&*",
                "+@all",
                "-config",
                "-memory",
            ],
        )
        .await;
        raw_cmd(&mut admin, &["SET", "k", "v"]).await;
        let conn = try_connect(with_auth(params(&r), Some("bob"), "bob-pass"))
            .await
            .expect("bob connects");
        let kv = kv(&conn);
        let o = kv.overview().await.expect("overview without CONFIG");
        assert_eq!(o.databases.len(), 16);
        assert_eq!(o.databases[0].keys, 1);
        let info = kv.key_info(0, b"k").await.expect("info").expect("exists");
        assert_eq!(info.memory_bytes, None);
        assert_eq!(info.length, 1);
        conn.close().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn redis_cluster_scan_covers_all_masters() {
        let cluster = containers::redis_cluster().await;
        let (host, port) = cluster.seeds[0].clone();
        cluster_scan_covers_all_masters(&host, port).await;
    }

    /// The cluster check, also run by hand against a cluster that announces
    /// addresses the host can reach.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    async fn cluster_scan_covers_all_masters(host: &str, port: u16) {
        let seed = format!("redis://{host}:{port}/");
        let client = redis::cluster::ClusterClient::new(vec![seed]).expect("cluster client");
        let mut raw = client
            .get_async_connection()
            .await
            .expect("raw cluster connection");
        for i in 0..300 {
            let () = redis::cmd("SET")
                .arg(format!("k:{i}"))
                .arg(i)
                .query_async(&mut raw)
                .await
                .expect("set");
        }

        let p = ConnectParams {
            config: config(host, port),
            tcp_override: None,
            secrets: ResolvedSecrets::default(),
            tls: None,
        };
        let conn = try_connect(with_option(p, "mode", "cluster"))
            .await
            .expect("cluster connect");
        let kv = kv(&conn);
        let o = kv.overview().await.expect("overview");
        assert_eq!(o.mode, KvMode::Cluster);
        assert_eq!(o.nodes.iter().filter(|n| n.primary).count(), 3, "{o:?}");
        assert_eq!(
            o.databases,
            vec![KvDatabase {
                index: 0,
                keys: 300
            }]
        );

        let (keys, pages) = scan_all(kv, 0, None, None, 50).await;
        assert_eq!(keys.len(), 300);
        assert!(keys.values().all(|t| *t == KeyType::String));
        for page in &pages[..pages.len() - 1] {
            let cursor = page.cursor.as_deref().expect("cursor");
            let (node, c) = cursor.rsplit_once(':').expect("<primary ip:port>:<cursor>");
            assert!(
                o.nodes.iter().any(|n| n.primary && n.addr == node),
                "{cursor} names a primary of {:?}",
                o.nodes
            );
            assert!(c.parse::<u64>().is_ok(), "{cursor}");
        }
        // A cursor naming a node that is not a slot-owning primary fails
        // instead of moving on to another node.
        let err = kv
            .scan(&req(0, Some("127.0.0.1:1:0".into()), None, None, 10))
            .await
            .expect_err("unknown primary");
        assert_eq!(err.params["reason"], "node_not_primary", "{err:?}");
        let (strings, _) = scan_all(kv, 0, Some(b"k:1*"), Some(KeyType::String), 7).await;
        assert_eq!(strings.len(), 111, "k:1, k:10-19, k:100-199");
        match kv
            .read_value(0, b"k:42", &ValueRequest::String { full: false })
            .await
            .expect("read routed by key")
        {
            ValuePage::String { value } => assert_eq!(value.bytes.0, b"42"),
            other => panic!("{other:?}"),
        }
        let info = kv
            .key_info(0, b"k:42")
            .await
            .expect("info")
            .expect("exists");
        assert_eq!(info.key_type, KeyType::String);
        let err = kv
            .key_info(1, b"k:42")
            .await
            .expect_err("db 1 in a cluster");
        assert_eq!(err.code, codes::CONFIG_REDIS_CLUSTER_SINGLE_DB);
        let err = kv
            .scan(&req(1, None, None, None, 10))
            .await
            .expect_err("scan of db 1 in a cluster");
        assert_eq!(err.code, codes::CONFIG_REDIS_CLUSTER_SINGLE_DB);
        conn.close().await;
    }
}

// ---------------------------------------------------------------- write

mod write {
    use super::*;

    use nc_core::kv::{KvBytes, KvItem, KvOp, KvReply, NewKeyValue};
    use nc_testkit::FakeKv;

    type Raw = redis::aio::MultiplexedConnection;

    fn b(s: &[u8]) -> KvBytes {
        KvBytes(s.to_vec())
    }

    fn ok() -> KvReply {
        KvReply::Simple("OK".into())
    }

    async fn apply(c: &RedisConnection, op: KvOp) -> KvReply {
        kv(c)
            .apply(0, &op)
            .await
            .unwrap_or_else(|e| panic!("{op:?}: {e:?}"))
    }

    async fn apply_err(c: &RedisConnection, op: KvOp) -> NcError {
        match kv(c).apply(0, &op).await {
            Ok(reply) => panic!("{op:?} should fail, got {reply:?}"),
            Err(e) => e,
        }
    }

    async fn get(c: &mut Raw, key: &[u8]) -> Option<Vec<u8>> {
        redis::cmd("GET")
            .arg(key)
            .query_async(c)
            .await
            .expect("GET")
    }

    async fn exists(c: &mut Raw, key: &[u8]) -> bool {
        let n: i64 = redis::cmd("EXISTS")
            .arg(key)
            .query_async(c)
            .await
            .expect("EXISTS");
        n == 1
    }

    async fn pttl(c: &mut Raw, key: &[u8]) -> i64 {
        redis::cmd("PTTL")
            .arg(key)
            .query_async(c)
            .await
            .expect("PTTL")
    }

    async fn hash(c: &mut Raw, key: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        redis::cmd("HGETALL")
            .arg(key)
            .query_async(c)
            .await
            .expect("HGETALL")
    }

    async fn list(c: &mut Raw, key: &[u8]) -> Vec<Vec<u8>> {
        redis::cmd("LRANGE")
            .arg(key)
            .arg(0)
            .arg(-1)
            .query_async(c)
            .await
            .expect("LRANGE")
    }

    async fn zset(c: &mut Raw, key: &[u8]) -> Vec<(Vec<u8>, String)> {
        redis::cmd("ZRANGE")
            .arg(key)
            .arg(0)
            .arg(-1)
            .arg("WITHSCORES")
            .query_async(c)
            .await
            .expect("ZRANGE")
    }

    /// `DUMP`: the whole value, to compare before and after.
    async fn dump(c: &mut Raw, key: &[u8]) -> Option<Vec<u8>> {
        redis::cmd("DUMP")
            .arg(key)
            .query_async(c)
            .await
            .expect("DUMP")
    }

    async fn key_type(c: &mut Raw, key: &[u8]) -> String {
        redis::cmd("TYPE")
            .arg(key)
            .query_async(c)
            .await
            .expect("TYPE")
    }

    /// One op of every kind, on keys `seed` creates.
    fn every_op() -> Vec<KvOp> {
        let ops = vec![
            KvOp::SetString {
                key: b(b"s"),
                value: b(b"new"),
                keep_ttl: false,
            },
            KvOp::HashSet {
                key: b(b"h"),
                field: b(b"f"),
                value: b(b"new"),
            },
            KvOp::HashDel {
                key: b(b"h"),
                fields: vec![b(b"f")],
            },
            KvOp::ListSet {
                key: b(b"l"),
                index: 0,
                expected: b(b"a"),
                value: b(b"new"),
            },
            KvOp::ListPush {
                key: b(b"l"),
                values: vec![b(b"new")],
                head: true,
            },
            KvOp::ListRemoveAt {
                key: b(b"l"),
                index: 0,
                expected: b(b"a"),
            },
            KvOp::SetAdd {
                key: b(b"st"),
                members: vec![b(b"new")],
            },
            KvOp::SetRem {
                key: b(b"st"),
                members: vec![b(b"a")],
            },
            KvOp::SetReplace {
                key: b(b"st"),
                old: b(b"a"),
                new: b(b"new"),
            },
            KvOp::ZAdd {
                key: b(b"z"),
                member: b(b"new"),
                score: "1".into(),
            },
            KvOp::ZRem {
                key: b(b"z"),
                members: vec![b(b"a")],
            },
            KvOp::ZReplace {
                key: b(b"z"),
                old: b(b"a"),
                new: b(b"new"),
                score: "2".into(),
            },
            KvOp::StreamAdd {
                key: b(b"x"),
                id: None,
                fields: vec![(b(b"f"), b(b"v"))],
            },
            KvOp::StreamDel {
                key: b(b"x"),
                ids: vec!["1-1".into()],
            },
            KvOp::Expire {
                key: b(b"s"),
                ttl_ms: 60_000,
            },
            KvOp::Persist { key: b(b"s") },
            KvOp::Rename {
                key: b(b"s"),
                new_key: b(b"s2"),
            },
            KvOp::Delete {
                keys: vec![b(b"s"), b(b"h")],
            },
            KvOp::Create {
                key: b(b"new"),
                value: NewKeyValue::String(b(b"v")),
                ttl_ms: None,
            },
            KvOp::Create {
                key: b(b"new-h"),
                value: NewKeyValue::Hash(vec![(b(b"f"), b(b"v"))]),
                ttl_ms: Some(60_000),
            },
        ];
        // A new op kind fails to compile here until it is added above.
        for op in &ops {
            match op {
                KvOp::SetString { .. }
                | KvOp::HashSet { .. }
                | KvOp::HashDel { .. }
                | KvOp::ListSet { .. }
                | KvOp::ListPush { .. }
                | KvOp::ListRemoveAt { .. }
                | KvOp::SetAdd { .. }
                | KvOp::SetRem { .. }
                | KvOp::SetReplace { .. }
                | KvOp::ZAdd { .. }
                | KvOp::ZRem { .. }
                | KvOp::ZReplace { .. }
                | KvOp::StreamAdd { .. }
                | KvOp::StreamDel { .. }
                | KvOp::Expire { .. }
                | KvOp::Persist { .. }
                | KvOp::Rename { .. }
                | KvOp::Delete { .. }
                | KvOp::Create { .. } => {}
            }
        }
        ops
    }

    async fn seed(c: &mut Raw) {
        raw_cmd(c, &["SET", "s", "a"]).await;
        raw_cmd(c, &["HSET", "h", "f", "a"]).await;
        raw_cmd(c, &["RPUSH", "l", "a", "b"]).await;
        raw_cmd(c, &["SADD", "st", "a", "b"]).await;
        raw_cmd(c, &["ZADD", "z", "1", "a"]).await;
        raw_cmd(c, &["XADD", "x", "1-1", "f", "v"]).await;
    }

    #[tokio::test]
    async fn redis_edit_hash_and_zset() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;

        let create = KvOp::Create {
            key: b(b"h"),
            value: NewKeyValue::Hash(vec![(b(b"name"), b(b"a"))]),
            ttl_ms: None,
        };
        assert_eq!(apply(&conn, create).await, ok());
        let set = KvOp::HashSet {
            key: b(b"h"),
            field: b(b"name"),
            value: b(b"b"),
        };
        assert_eq!(apply(&conn, set).await, KvReply::Int(0));
        assert_eq!(
            hash(&mut admin, b"h").await,
            vec![(b"name".to_vec(), b"b".to_vec())]
        );
        let del = KvOp::HashDel {
            key: b(b"h"),
            fields: vec![b(b"name"), b(b"missing")],
        };
        assert_eq!(apply(&conn, del).await, KvReply::Int(1));
        assert!(hash(&mut admin, b"h").await.is_empty());

        let create = KvOp::Create {
            key: b(b"z"),
            value: NewKeyValue::ZSet(vec![(b(b"m1"), "1".into())]),
            ttl_ms: None,
        };
        assert_eq!(apply(&conn, create).await, ok());
        let add = KvOp::ZAdd {
            key: b(b"z"),
            member: b(b"m1"),
            score: "2.5".into(),
        };
        assert_eq!(apply(&conn, add).await, KvReply::Int(0));
        assert_eq!(
            zset(&mut admin, b"z").await,
            vec![(b"m1".to_vec(), "2.5".to_owned())]
        );
        let replace = KvOp::ZReplace {
            key: b(b"z"),
            old: b(b"m1"),
            new: b(b"m2"),
            score: "3".into(),
        };
        assert_eq!(
            apply(&conn, replace).await,
            KvReply::Array(vec![KvReply::Int(1), KvReply::Int(1)])
        );
        assert_eq!(
            zset(&mut admin, b"z").await,
            vec![(b"m2".to_vec(), "3".to_owned())]
        );
        // A score Redis would refuse is refused before anything is removed.
        let bad = KvOp::ZReplace {
            key: b(b"z"),
            old: b(b"m2"),
            new: b(b"m3"),
            score: "not a number".into(),
        };
        let err = apply_err(&conn, bad).await;
        assert_eq!(err.code, codes::DB_SERVER_ERROR, "{err:?}");
        assert_eq!(
            zset(&mut admin, b"z").await,
            vec![(b"m2".to_vec(), "3".to_owned())]
        );
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_binary_key_edit_rename_delete_roundtrip() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let k = KvBytes(b"\xff\xfe:\x00k".to_vec());
        let v = KvBytes(b"\x00\xc3\x28".to_vec());
        let new_key = KvBytes(b"\xffnew".to_vec());

        let create = KvOp::Create {
            key: k.clone(),
            value: NewKeyValue::String(v.clone()),
            ttl_ms: None,
        };
        assert_eq!(apply(&conn, create).await, ok());
        assert_eq!(get(&mut admin, &k.0).await, Some(v.0.clone()));
        let expire = KvOp::Expire {
            key: k.clone(),
            ttl_ms: 60_000,
        };
        assert_eq!(apply(&conn, expire).await, KvReply::Int(1));
        let ttl = pttl(&mut admin, &k.0).await;
        assert!(ttl > 0 && ttl <= 60_000, "{ttl}");
        let rename = KvOp::Rename {
            key: k.clone(),
            new_key: new_key.clone(),
        };
        assert_eq!(apply(&conn, rename).await, KvReply::Int(1));
        assert!(!exists(&mut admin, &k.0).await);
        assert_eq!(get(&mut admin, &new_key.0).await, Some(v.0.clone()));
        let delete = KvOp::Delete {
            keys: vec![new_key.clone()],
        };
        assert_eq!(apply(&conn, delete).await, KvReply::Int(1));
        assert!(!exists(&mut admin, &new_key.0).await);

        // Binary fields, members and list elements (through the scripts'
        // ARGV) hit the exact bytes too.
        let hk = KvBytes(b"\x00h\xff".to_vec());
        let create = KvOp::Create {
            key: hk.clone(),
            value: NewKeyValue::Hash(vec![(b(b"\xfe\x00"), v.clone())]),
            ttl_ms: None,
        };
        assert_eq!(apply(&conn, create).await, ok());
        let set = KvOp::HashSet {
            key: hk.clone(),
            field: b(b"\xfe\x00"),
            value: b(b"\xc3\x28\x00"),
        };
        assert_eq!(apply(&conn, set).await, KvReply::Int(0));
        assert_eq!(
            hash(&mut admin, &hk.0).await,
            vec![(b"\xfe\x00".to_vec(), b"\xc3\x28\x00".to_vec())]
        );
        let lk = KvBytes(b"\x00l\xff".to_vec());
        let create = KvOp::Create {
            key: lk.clone(),
            value: NewKeyValue::List(vec![v.clone(), b(b"\xff")]),
            ttl_ms: None,
        };
        assert_eq!(apply(&conn, create).await, ok());
        let set = KvOp::ListSet {
            key: lk.clone(),
            index: 0,
            expected: v.clone(),
            value: b(b"\x00\x01\xfe"),
        };
        assert_eq!(apply(&conn, set).await, ok());
        let remove = KvOp::ListRemoveAt {
            key: lk.clone(),
            index: 1,
            expected: b(b"\xff"),
        };
        assert_eq!(apply(&conn, remove).await, KvReply::Int(1));
        assert_eq!(
            list(&mut admin, &lk.0).await,
            vec![b"\x00\x01\xfe".to_vec()]
        );
        let zk = KvBytes(b"\x00z\xff".to_vec());
        let create = KvOp::Create {
            key: zk.clone(),
            value: NewKeyValue::ZSet(vec![(b(b"\xff\x00"), "1.5".into())]),
            ttl_ms: None,
        };
        assert_eq!(apply(&conn, create).await, ok());
        assert_eq!(
            zset(&mut admin, &zk.0).await,
            vec![(b"\xff\x00".to_vec(), "1.5".to_owned())]
        );
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_list_edit_detects_shifted_index() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let create = KvOp::Create {
            key: b(b"l"),
            value: NewKeyValue::List(vec![b(b"a"), b(b"b"), b(b"c")]),
            ttl_ms: None,
        };
        assert_eq!(apply(&conn, create).await, ok());

        // The viewer showed "b" at index 1; another client pushes meanwhile.
        raw_cmd(&mut admin, &["LPUSH", "l", "z"]).await;
        let set = |index, expected: &[u8], value: &[u8]| KvOp::ListSet {
            key: b(b"l"),
            index,
            expected: b(expected),
            value: b(value),
        };
        let remove = |index, expected: &[u8]| KvOp::ListRemoveAt {
            key: b(b"l"),
            index,
            expected: b(expected),
        };
        let shifted = vec![b"z".to_vec(), b"a".to_vec(), b"b".to_vec(), b"c".to_vec()];
        let err = apply_err(&conn, set(1, b"b", b"B")).await;
        assert_eq!(err.code, codes::REDIS_LIST_CHANGED, "{err:?}");
        let err = apply_err(&conn, remove(1, b"b")).await;
        assert_eq!(err.code, codes::REDIS_LIST_CHANGED, "{err:?}");
        let err = apply_err(&conn, set(10, b"b", b"B")).await;
        assert_eq!(err.code, codes::REDIS_LIST_CHANGED, "{err:?}");
        assert_eq!(list(&mut admin, b"l").await, shifted);

        // At the element's current index the edits land.
        assert_eq!(apply(&conn, set(2, b"b", b"B")).await, ok());
        assert_eq!(apply(&conn, set(-1, b"c", b"C")).await, ok());
        assert_eq!(apply(&conn, remove(0, b"z")).await, KvReply::Int(1));
        assert_eq!(
            list(&mut admin, b"l").await,
            vec![b"a".to_vec(), b"B".to_vec(), b"C".to_vec()]
        );
        // The element removed is the one at the index, not an equal one
        // elsewhere in the list.
        raw_cmd(&mut admin, &["RPUSH", "l", "a"]).await;
        assert_eq!(apply(&conn, remove(3, b"a")).await, KvReply::Int(1));
        assert_eq!(
            list(&mut admin, b"l").await,
            vec![b"a".to_vec(), b"B".to_vec(), b"C".to_vec()]
        );

        // A missing key and a key of another type.
        raw_cmd(&mut admin, &["SET", "s", "x"]).await;
        let gone = KvOp::ListSet {
            key: b(b"missing"),
            index: 0,
            expected: b(b"a"),
            value: b(b"b"),
        };
        assert_eq!(
            apply_err(&conn, gone).await.code,
            codes::REDIS_KEY_NOT_FOUND
        );
        let other = KvOp::ListRemoveAt {
            key: b(b"s"),
            index: 0,
            expected: b(b"x"),
        };
        assert_eq!(apply_err(&conn, other).await.code, codes::REDIS_WRONG_TYPE);
        assert_eq!(get(&mut admin, b"s").await, Some(b"x".to_vec()));

        // Check and edit are one script call.
        let before = command_calls(&mut admin).await;
        assert_eq!(apply(&conn, set(0, b"a", b"A")).await, ok());
        let after = command_calls(&mut admin).await;
        assert_eq!(after["eval"], before["eval"] + 1);
        assert_eq!(list(&mut admin, b"l").await[0], b"A".to_vec());
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_rename_refuses_existing_target() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        raw_cmd(&mut admin, &["SET", "a", "1"]).await;
        raw_cmd(&mut admin, &["SET", "b", "2"]).await;
        let rename = KvOp::Rename {
            key: b(b"a"),
            new_key: b(b"b"),
        };
        let err = apply_err(&conn, rename).await;
        assert_eq!(err.code, codes::REDIS_KEY_EXISTS, "{err:?}");
        assert_eq!(get(&mut admin, b"a").await, Some(b"1".to_vec()));
        assert_eq!(get(&mut admin, b"b").await, Some(b"2".to_vec()));

        let missing = KvOp::Rename {
            key: b(b"missing"),
            new_key: b(b"c"),
        };
        let err = apply_err(&conn, missing).await;
        assert_eq!(err.code, codes::REDIS_KEY_NOT_FOUND, "{err:?}");
        assert!(!exists(&mut admin, b"c").await);
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_create_refuses_existing_key() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let values = [
            ("string", NewKeyValue::String(b(b"v"))),
            ("hash", NewKeyValue::Hash(vec![(b(b"f"), b(b"v"))])),
            ("list", NewKeyValue::List(vec![b(b"a"), b(b"b")])),
            ("set", NewKeyValue::Set(vec![b(b"a"), b(b"b")])),
            ("zset", NewKeyValue::ZSet(vec![(b(b"a"), "1".into())])),
            ("stream", NewKeyValue::Stream(vec![(b(b"f"), b(b"v"))])),
        ];
        for (name, value) in &values {
            let key = format!("k:{name}");
            let create = KvOp::Create {
                key: b(key.as_bytes()),
                value: value.clone(),
                ttl_ms: None,
            };
            assert_eq!(apply(&conn, create).await, ok(), "{name}");
            assert_eq!(key_type(&mut admin, key.as_bytes()).await, *name);
            assert_eq!(pttl(&mut admin, key.as_bytes()).await, -1, "{name}");
        }
        // Creating any type over any existing key fails and changes nothing.
        for (existing, _) in &values {
            let key = format!("k:{existing}");
            let before = dump(&mut admin, key.as_bytes()).await;
            for (name, value) in &values {
                let create = KvOp::Create {
                    key: b(key.as_bytes()),
                    value: value.clone(),
                    ttl_ms: Some(60_000),
                };
                let err = apply_err(&conn, create).await;
                assert_eq!(err.code, codes::REDIS_KEY_EXISTS, "{name} over {existing}");
            }
            assert_eq!(dump(&mut admin, key.as_bytes()).await, before, "{existing}");
            assert_eq!(pttl(&mut admin, key.as_bytes()).await, -1, "{existing}");
        }

        // With a TTL, for the plain string and for the scripted types.
        for (name, value) in &values {
            let key = format!("ttl:{name}");
            let create = KvOp::Create {
                key: b(key.as_bytes()),
                value: value.clone(),
                ttl_ms: Some(60_000),
            };
            assert_eq!(apply(&conn, create).await, ok(), "{name}");
            let ttl = pttl(&mut admin, key.as_bytes()).await;
            assert!(ttl > 0 && ttl <= 60_000, "{name}: {ttl}");
        }

        // A bad score creates nothing.
        let bad = KvOp::Create {
            key: b(b"bad"),
            value: NewKeyValue::ZSet(vec![(b(b"a"), "1".into()), (b(b"b"), "x".into())]),
            ttl_ms: None,
        };
        assert_eq!(apply_err(&conn, bad).await.code, codes::DB_SERVER_ERROR);
        assert!(!exists(&mut admin, b"bad").await);
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_ttl_set_and_persist() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        raw_cmd(&mut admin, &["SET", "k", "v"]).await;
        let expire = || KvOp::Expire {
            key: b(b"k"),
            ttl_ms: 60_000,
        };
        let persist = || KvOp::Persist { key: b(b"k") };
        let set = |keep_ttl| KvOp::SetString {
            key: b(b"k"),
            value: b(b"v2"),
            keep_ttl,
        };

        assert_eq!(apply(&conn, expire()).await, KvReply::Int(1));
        let ttl = pttl(&mut admin, b"k").await;
        assert!(ttl > 0 && ttl <= 60_000, "{ttl}");
        // KEEPTTL keeps it...
        assert_eq!(apply(&conn, set(true)).await, ok());
        assert!(pttl(&mut admin, b"k").await > 0);
        assert_eq!(get(&mut admin, b"k").await, Some(b"v2".to_vec()));
        assert_eq!(apply(&conn, persist()).await, KvReply::Int(1));
        assert_eq!(pttl(&mut admin, b"k").await, -1);
        assert_eq!(apply(&conn, persist()).await, KvReply::Int(0));
        // ...a plain SET drops it.
        assert_eq!(apply(&conn, expire()).await, KvReply::Int(1));
        assert_eq!(apply(&conn, set(false)).await, ok());
        assert_eq!(pttl(&mut admin, b"k").await, -1);

        let missing = KvOp::Expire {
            key: b(b"missing"),
            ttl_ms: 1_000,
        };
        assert_eq!(apply(&conn, missing).await, KvReply::Int(0));
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_delete_uses_unlink() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        raw_cmd(&mut admin, &["SET", "a", "1"]).await;
        raw_cmd(&mut admin, &["RPUSH", "b", "1", "2"]).await;
        let before = command_calls(&mut admin).await;
        let delete = KvOp::Delete {
            keys: vec![b(b"a"), b(b"b"), b(b"missing")],
        };
        assert_eq!(apply(&conn, delete).await, KvReply::Int(3 - 1));
        let after = command_calls(&mut admin).await;
        assert_eq!(
            after["unlink"],
            before.get("unlink").copied().unwrap_or(0) + 1
        );
        assert!(!after.contains_key("del"), "{after:?}");
        assert!(!exists(&mut admin, b"a").await);
        assert!(!exists(&mut admin, b"b").await);
        // Nothing to delete: nothing sent.
        let none = KvOp::Delete { keys: vec![] };
        assert_eq!(apply(&conn, none).await, KvReply::Int(0));
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_read_only_connection_refuses_every_op() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut admin = raw(&r.host, r.port).await;
        seed(&mut admin).await;
        let mut p = params(&r);
        p.config.read_only = true;
        let conn = try_connect(p).await.expect("connect read-only");
        assert!(conn.read_only());

        let before = command_calls(&mut admin).await;
        for op in every_op() {
            for db in [0, 3] {
                let err = kv(&conn)
                    .apply(db, &op)
                    .await
                    .expect_err("read-only refuses every op");
                assert_eq!(err.code, codes::SAFETY_READ_ONLY_BLOCKED, "{op:?}");
            }
        }
        let after = command_calls(&mut admin).await;
        // Only the admin's own INFO ran in between: not one command (write
        // or otherwise) of the read-only connection reached the server.
        let mut expected = before.clone();
        *expected.entry("info".to_owned()).or_default() += 1;
        assert_eq!(after, expected);
        assert_eq!(get(&mut admin, b"s").await, Some(b"a".to_vec()));
        assert_eq!(
            list(&mut admin, b"l").await,
            vec![b"a".to_vec(), b"b".to_vec()]
        );
        assert!(!exists(&mut admin, b"new").await);
        // Reads still work.
        assert!(kv(&conn).key_info(0, b"s").await.expect("read").is_some());
        conn.close().await;
    }

    /// Runs the same ops on the server and on the fake driver: same replies,
    /// same error codes.
    async fn replies_match_the_fake(conn: &RedisConnection) {
        let fake = FakeKv::new();
        let pairs = |p: &[(&[u8], &[u8])]| p.iter().map(|(f, v)| (b(f), b(v))).collect::<Vec<_>>();
        let ops = vec![
            KvOp::Create {
                key: b(b"s"),
                value: NewKeyValue::String(b(b"v")),
                ttl_ms: None,
            },
            KvOp::SetString {
                key: b(b"s"),
                value: b(b"v2"),
                keep_ttl: true,
            },
            KvOp::Create {
                key: b(b"s"),
                value: NewKeyValue::List(vec![b(b"a")]),
                ttl_ms: None,
            },
            KvOp::Create {
                key: b(b"h"),
                value: NewKeyValue::Hash(pairs(&[(b"f", b"1"), (b"g", b"2")])),
                ttl_ms: Some(60_000),
            },
            KvOp::HashSet {
                key: b(b"h"),
                field: b(b"new"),
                value: b(b"3"),
            },
            KvOp::HashSet {
                key: b(b"h"),
                field: b(b"f"),
                value: b(b"9"),
            },
            KvOp::HashSet {
                key: b(b"s"),
                field: b(b"f"),
                value: b(b"9"),
            },
            KvOp::HashDel {
                key: b(b"h"),
                fields: vec![b(b"g"), b(b"missing")],
            },
            KvOp::ListPush {
                key: b(b"l"),
                values: vec![b(b"a"), b(b"b")],
                head: false,
            },
            KvOp::ListPush {
                key: b(b"l"),
                values: vec![b(b"y"), b(b"z")],
                head: true,
            },
            KvOp::ListSet {
                key: b(b"l"),
                index: 0,
                expected: b(b"z"),
                value: b(b"Z"),
            },
            KvOp::ListSet {
                key: b(b"l"),
                index: 0,
                expected: b(b"z"),
                value: b(b"Z"),
            },
            KvOp::ListSet {
                key: b(b"h"),
                index: 0,
                expected: b(b"z"),
                value: b(b"Z"),
            },
            KvOp::ListRemoveAt {
                key: b(b"l"),
                index: -1,
                expected: b(b"b"),
            },
            KvOp::ListRemoveAt {
                key: b(b"nope"),
                index: 0,
                expected: b(b"b"),
            },
            KvOp::SetAdd {
                key: b(b"st"),
                members: vec![b(b"a"), b(b"b"), b(b"a")],
            },
            KvOp::SetRem {
                key: b(b"st"),
                members: vec![b(b"a"), b(b"x")],
            },
            KvOp::SetReplace {
                key: b(b"st"),
                old: b(b"b"),
                new: b(b"c"),
            },
            KvOp::SetReplace {
                key: b(b"st"),
                old: b(b"missing"),
                new: b(b"c"),
            },
            KvOp::ZAdd {
                key: b(b"z"),
                member: b(b"m"),
                score: "1".into(),
            },
            KvOp::ZAdd {
                key: b(b"z"),
                member: b(b"n"),
                score: "-inf".into(),
            },
            KvOp::ZAdd {
                key: b(b"z"),
                member: b(b"m"),
                score: "nan".into(),
            },
            KvOp::ZRem {
                key: b(b"z"),
                members: vec![b(b"n"), b(b"x")],
            },
            KvOp::ZReplace {
                key: b(b"z"),
                old: b(b"m"),
                new: b(b"o"),
                score: "+inf".into(),
            },
            // A transaction on a key of another type: EXEC answers errors.
            KvOp::SetReplace {
                key: b(b"s"),
                old: b(b"a"),
                new: b(b"b"),
            },
            KvOp::ZReplace {
                key: b(b"s"),
                old: b(b"a"),
                new: b(b"b"),
                score: "1".into(),
            },
            KvOp::StreamAdd {
                key: b(b"x"),
                id: Some("5-1".into()),
                fields: pairs(&[(b"f", b"v")]),
            },
            KvOp::StreamAdd {
                key: b(b"x"),
                id: Some("5-1".into()),
                fields: pairs(&[(b"f", b"v")]),
            },
            KvOp::StreamDel {
                key: b(b"x"),
                ids: vec!["5-1".into(), "9-9".into()],
            },
            KvOp::Expire {
                key: b(b"s"),
                ttl_ms: 60_000,
            },
            KvOp::Persist { key: b(b"s") },
            KvOp::Persist { key: b(b"s") },
            KvOp::Expire {
                key: b(b"missing"),
                ttl_ms: 60_000,
            },
            KvOp::Rename {
                key: b(b"s"),
                new_key: b(b"s2"),
            },
            KvOp::Rename {
                key: b(b"s2"),
                new_key: b(b"h"),
            },
            KvOp::Rename {
                key: b(b"s"),
                new_key: b(b"s3"),
            },
            KvOp::Delete {
                keys: vec![b(b"s2"), b(b"missing"), b(b"l")],
            },
        ];
        for op in &ops {
            let real = kv(conn).apply(0, op).await;
            let fake = fake.apply(0, op).await;
            match (real, fake) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "{op:?}"),
                (Err(a), Err(b)) => assert_eq!(a.code, b.code, "{op:?}: {a:?}"),
                (a, b) => panic!("{op:?}: server {a:?}, fake {b:?}"),
            }
        }
        // A stream id picked by the server is its bulk reply.
        let add = KvOp::StreamAdd {
            key: b(b"x"),
            id: None,
            fields: pairs(&[(b"f", b"v")]),
        };
        match kv(conn).apply(0, &add).await.expect("XADD *") {
            KvReply::Bulk(KvItem { bytes, .. }) => {
                let id = String::from_utf8(bytes.0).expect("id");
                assert!(id.contains('-'), "{id}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn redis_apply_replies_match_the_fake_driver() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        replies_match_the_fake(&conn).await;
        // Another database: its own connection, the same edits.
        let err = kv(&conn)
            .apply(
                1,
                &KvOp::SetString {
                    key: b(b"db1"),
                    value: b(b"v"),
                    keep_ttl: false,
                },
            )
            .await;
        assert_eq!(err.expect("db 1"), ok());
        let mut db1 = redis::Client::open(format!("redis://{}:{}/1", r.host, r.port))
            .expect("raw client")
            .get_multiplexed_async_connection()
            .await
            .expect("raw db 1");
        assert_eq!(get(&mut db1, b"db1").await, Some(b"v".to_vec()));
        let mut admin = raw(&r.host, r.port).await;
        assert!(!exists(&mut admin, b"db1").await);
        conn.close().await;
    }

    #[tokio::test]
    async fn redis_edits_on_6_2() {
        let r = containers::redis(RedisOpts {
            version: "6.2",
            ..RedisOpts::default()
        })
        .await;
        let conn = try_connect(params(&r)).await.expect("connect to 6.2");
        replies_match_the_fake(&conn).await;
        conn.close().await;
    }
}

// ---------------------------------------------------------------- console

mod console {
    use super::*;
    use std::time::Instant;

    use nc_core::kv::{CONSOLE_MAX_ELEMENTS, KvConsole, KvItem, KvReply, parse_command_line};
    use nc_core::{DangerReason, StatementKind};

    type Raw = redis::aio::MultiplexedConnection;

    fn argv(line: &str) -> Vec<Vec<u8>> {
        parse_command_line(line).expect("command line")
    }

    fn ok() -> KvReply {
        KvReply::Simple("OK".into())
    }

    fn queued() -> KvReply {
        KvReply::Simple("QUEUED".into())
    }

    fn bulk(s: &[u8]) -> KvReply {
        KvReply::Bulk(KvItem::from_prefix(s.to_vec(), s.len() as u64))
    }

    async fn run(console: &mut Box<dyn KvConsole>, line: &str) -> KvReply {
        console
            .run(&argv(line))
            .await
            .unwrap_or_else(|e| panic!("{line}: {e:?}"))
    }

    async fn run_err(console: &mut Box<dyn KvConsole>, line: &str) -> NcError {
        match console.run(&argv(line)).await {
            Ok(reply) => panic!("{line} should fail, got {reply:?}"),
            Err(e) => e,
        }
    }

    async fn open(conn: &RedisConnection, db: u32) -> Box<dyn KvConsole> {
        kv(conn).open_console(db).await.expect("open console")
    }

    async fn raw_in(r: &TestRedis, db: u32) -> Raw {
        redis::Client::open(format!("redis://{}:{}/{db}", r.host, r.port))
            .expect("raw client")
            .get_multiplexed_async_connection()
            .await
            .expect("raw connection")
    }

    async fn get(c: &mut Raw, key: &str) -> Option<String> {
        redis::cmd("GET")
            .arg(key)
            .query_async(c)
            .await
            .expect("GET")
    }

    #[tokio::test]
    async fn console_classify_uses_given_db() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let kv = kv(&conn);
        assert_eq!(
            kv.classify(3, &argv("FLUSHDB")).await.unwrap(),
            StatementKind::Dangerous(DangerReason::FlushDb { db: 3 })
        );
        // FLUSHALL names the connection.
        assert_eq!(
            kv.classify(0, &argv("flushall")).await.unwrap(),
            StatementKind::Dangerous(DangerReason::FlushAll { name: "it".into() })
        );
        assert_eq!(
            kv.classify(0, &argv("get k")).await.unwrap(),
            StatementKind::Read
        );
        assert_eq!(
            kv.classify(0, &argv("SET k v")).await.unwrap(),
            StatementKind::Write
        );
        let err = kv.classify(0, &argv("monitor")).await.unwrap_err();
        assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED);
        assert_eq!(err.params["command"], "MONITOR");
        conn.close().await;
    }

    #[tokio::test]
    async fn console_classify_asks_command_info_once() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let asked = |calls: &BTreeMap<String, u64>| calls.get("command|info").copied();
        let before = asked(&command_calls(&mut admin).await).unwrap_or(0);
        // Outside the table: the server does not know it, so it is a write.
        for _ in 0..3 {
            assert_eq!(
                kv(&conn).classify(0, &argv("nosuchcmd x")).await.unwrap(),
                StatementKind::Write
            );
        }
        let mut console = open(&conn, 0).await;
        let KvReply::Error(text) = run(&mut console, "NOSUCHCMD x").await else {
            panic!("an unknown command is an error reply");
        };
        assert!(text.starts_with("ERR unknown command"), "{text}");
        assert_eq!(
            asked(&command_calls(&mut admin).await),
            Some(before + 1),
            "COMMAND INFO is asked once per connection"
        );
        // A read-only console blocks it as a write.
        let mut p = params(&r);
        p.config.read_only = true;
        let ro = try_connect(p).await.expect("connect read-only");
        let mut console = open(&ro, 0).await;
        assert_eq!(
            run_err(&mut console, "nosuchcmd x").await.code,
            codes::SAFETY_READ_ONLY_BLOCKED
        );
        ro.close().await;
        conn.close().await;
    }

    #[tokio::test]
    async fn console_select_switches_db() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut console = open(&conn, 0).await;
        assert_eq!(console.db(), 0);
        assert_eq!(run(&mut console, "SELECT 2").await, ok());
        assert_eq!(run(&mut console, "SET a 1").await, ok());
        assert_eq!(console.db(), 2);
        assert_eq!(
            get(&mut raw_in(&r, 2).await, "a").await.as_deref(),
            Some("1")
        );
        assert_eq!(get(&mut raw_in(&r, 0).await, "a").await, None);
        // A SELECT the server refuses leaves the database as it was.
        let KvReply::Error(text) = run(&mut console, "SELECT 99").await else {
            panic!("SELECT 99 is an error reply");
        };
        assert!(text.contains("out of range"), "{text}");
        assert_eq!(console.db(), 2);
        assert_eq!(run(&mut console, "GET a").await, bulk(b"1"));
        // A console opened on a database starts there.
        let mut console = open(&conn, 2).await;
        assert_eq!(console.db(), 2);
        assert_eq!(run(&mut console, "GET a").await, bulk(b"1"));
        conn.close().await;
    }

    #[tokio::test]
    async fn console_multi_exec_and_state() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut console = open(&conn, 0).await;
        assert!(!console.in_multi());
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert!(console.in_multi());
        assert_eq!(run(&mut console, "SET k v").await, queued());
        assert!(console.is_alive().await, "no PING is queued while in MULTI");
        assert_eq!(run(&mut console, "EXEC").await, KvReply::Array(vec![ok()]));
        assert!(!console.in_multi());
        assert_eq!(
            get(&mut raw_in(&r, 0).await, "k").await.as_deref(),
            Some("v")
        );
        // DISCARD ends a transaction too; nothing queued runs.
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert_eq!(run(&mut console, "SET k other").await, queued());
        assert_eq!(run(&mut console, "DISCARD").await, ok());
        assert!(!console.in_multi());
        assert_eq!(run(&mut console, "GET k").await, bulk(b"v"));
        // A transaction the server aborts (a queued command with the wrong
        // arity) also ends it.
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert!(matches!(
            run(&mut console, "SET k").await,
            KvReply::Error(_)
        ));
        let KvReply::Error(text) = run(&mut console, "EXEC").await else {
            panic!("EXECABORT is an error reply");
        };
        assert!(text.starts_with("EXECABORT"), "{text}");
        assert!(!console.in_multi());
        assert!(console.is_alive().await);
        conn.close().await;
    }

    /// Carry from Task 6: a queued `SELECT` moves the commands queued after
    /// it, so `db()` (what the console's commands are classified against)
    /// follows it; `DISCARD` reverts it, `EXEC` keeps the last one that
    /// worked.
    #[tokio::test]
    async fn console_queued_select_moves_the_db() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut console = open(&conn, 0).await;
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert_eq!(run(&mut console, "SELECT 9").await, queued());
        assert_eq!(console.db(), 9);
        assert_eq!(
            kv(&conn)
                .classify(console.db(), &argv("FLUSHDB"))
                .await
                .unwrap(),
            StatementKind::Dangerous(DangerReason::FlushDb { db: 9 })
        );
        assert_eq!(run(&mut console, "DISCARD").await, ok());
        assert_eq!(console.db(), 0);

        // A queued SELECT the server would reject at EXEC is refused before
        // it is sent; the db stays, so FLUSHDB names the db it would empty.
        assert_eq!(run(&mut console, "MULTI").await, ok());
        let err = run_err(&mut console, "SELECT 16").await;
        assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");
        for bad in ["SELECT 01", "SELECT +1", "SELECT -1", "select x"] {
            let err = run_err(&mut console, bad).await;
            assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED, "{bad}");
            assert_eq!(err.params["command"], "SELECT", "{bad}");
        }
        assert_eq!(console.db(), 0);
        assert_eq!(
            kv(&conn)
                .classify(console.db(), &argv("FLUSHDB"))
                .await
                .unwrap(),
            StatementKind::Dangerous(DangerReason::FlushDb { db: 0 })
        );
        assert_eq!(run(&mut console, "SET k0 v").await, queued());
        let KvReply::Array(replies) = run(&mut console, "EXEC").await else {
            panic!("EXEC answers an array");
        };
        assert_eq!(replies, [ok()], "only SET was queued");
        assert_eq!(console.db(), 0);

        // After EXEC the session is in the last queued SELECT.
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert_eq!(run(&mut console, "SELECT 4").await, queued());
        assert_eq!(run(&mut console, "SET k v").await, queued());
        assert_eq!(run(&mut console, "SELECT 15").await, queued());
        assert_eq!(console.db(), 15);
        assert_eq!(
            run(&mut console, "EXEC").await,
            KvReply::Array(vec![ok(), ok(), ok()])
        );
        assert_eq!(console.db(), 15);
        assert_eq!(
            get(&mut raw_in(&r, 4).await, "k").await.as_deref(),
            Some("v")
        );
        assert_eq!(run(&mut console, "SELECT 4").await, ok());
        assert_eq!(run(&mut console, "GET k").await, bulk(b"v"));
        conn.close().await;
    }

    /// When `CONFIG GET databases` is denied, a well-formed queued SELECT
    /// still moves the db, but a dangerous command queued after it is not
    /// sent: whether that SELECT will work is unknown.
    #[tokio::test]
    async fn console_queued_select_unverified_without_config() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut admin = raw(&r.host, r.port).await;
        raw_cmd(
            &mut admin,
            &[
                "ACL",
                "SETUSER",
                "nc_noconfig",
                "on",
                ">pw-noconfig",
                "~*",
                "&*",
                "+@all",
                "-config",
            ],
        )
        .await;
        let conn = try_connect(with_auth(params(&r), Some("nc_noconfig"), "pw-noconfig"))
            .await
            .expect("connect without CONFIG");
        let mut console = open(&conn, 0).await;
        assert_eq!(run(&mut console, "MULTI").await, ok());
        // A malformed index is still refused.
        assert_eq!(
            run_err(&mut console, "SELECT 01").await.code,
            codes::REDIS_COMMAND_REFUSED
        );
        assert_eq!(run(&mut console, "SELECT 3").await, queued());
        assert_eq!(console.db(), 3);
        for line in ["FLUSHDB", "flushall"] {
            let err = run_err(&mut console, line).await;
            assert_eq!(err.code, codes::REDIS_SELECT_UNVERIFIED, "{line}");
            assert_eq!(err.params["command"], line.to_ascii_uppercase(), "{line}");
        }
        assert_eq!(run(&mut console, "SET k v").await, queued());
        assert_eq!(run(&mut console, "SELECT 99").await, queued());
        let KvReply::Array(replies) = run(&mut console, "EXEC").await else {
            panic!("EXEC answers an array");
        };
        assert_eq!(replies[..2], [ok(), ok()]);
        assert!(matches!(&replies[2], KvReply::Error(t) if t.contains("out of range")));
        assert_eq!(console.db(), 3, "the last SELECT that worked");
        assert_eq!(
            get(&mut raw_in(&r, 3).await, "k").await.as_deref(),
            Some("v")
        );
        // A new MULTI starts verified again: nothing uncertain is queued.
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert_eq!(run(&mut console, "FLUSHDB").await, queued());
        assert_eq!(run(&mut console, "DISCARD").await, ok());
        conn.close().await;
    }

    #[tokio::test]
    async fn console_refuses_subscribe_monitor_auth() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let mut console = open(&conn, 0).await;
        for (line, command) in [
            ("SUBSCRIBE ch", "SUBSCRIBE"),
            ("psubscribe c*", "PSUBSCRIBE"),
            ("MONITOR", "MONITOR"),
            ("auth s3cret", "AUTH"),
            ("HELLO 3 AUTH default s3cret", "HELLO"),
            ("KEYS *", "KEYS"),
            ("CLIENT REPLY OFF", "CLIENT REPLY"),
        ] {
            let err = run_err(&mut console, line).await;
            assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED, "{line}");
            assert_eq!(err.params["command"], command, "{line}");
        }
        // None of them reached the server, and the console still works.
        let calls = command_calls(&mut admin).await;
        for name in [
            "subscribe",
            "psubscribe",
            "monitor",
            "auth",
            "hello",
            "keys",
        ] {
            assert!(!calls.contains_key(name), "{name} was sent: {calls:?}");
        }
        assert_eq!(
            run(&mut console, "PING").await,
            KvReply::Simple("PONG".into())
        );
        conn.close().await;
    }

    #[tokio::test]
    async fn console_read_only_blocks_queued_write_in_multi() {
        let r = containers::redis(RedisOpts::default()).await;
        let mut p = params(&r);
        p.config.read_only = true;
        let conn = try_connect(p).await.expect("connect");
        let mut console = open(&conn, 0).await;
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert_eq!(
            run_err(&mut console, "SET k v").await.code,
            codes::SAFETY_READ_ONLY_BLOCKED
        );
        assert_eq!(
            run_err(&mut console, "eval \"return redis.call('set','k','v')\" 0")
                .await
                .code,
            codes::SAFETY_READ_ONLY_BLOCKED
        );
        assert_eq!(run(&mut console, "EXEC").await, KvReply::Array(vec![]));
        let mut admin = raw(&r.host, r.port).await;
        assert_eq!(get(&mut admin, "k").await, None);
        // Outside MULTI too; reads still pass.
        for line in [
            "SET k v",
            "FLUSHDB",
            "config set maxmemory 1",
            "sort k store d",
        ] {
            assert_eq!(
                run_err(&mut console, line).await.code,
                codes::SAFETY_READ_ONLY_BLOCKED,
                "{line}"
            );
        }
        assert_eq!(run(&mut console, "GET k").await, KvReply::Nil);
        let calls = command_calls(&mut admin).await;
        for name in ["set", "eval", "flushdb", "config|set", "sort"] {
            assert!(!calls.contains_key(name), "{name} was sent: {calls:?}");
        }
        conn.close().await;
    }

    #[tokio::test]
    async fn console_error_reply_is_ok_error() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut console = open(&conn, 0).await;
        assert_eq!(run(&mut console, "SET s abc").await, ok());
        let KvReply::Error(text) = run(&mut console, "INCR s").await else {
            panic!("INCR on a string is an error reply");
        };
        assert!(text.starts_with("ERR value is not an integer"), "{text}");
        let KvReply::Error(text) = run(&mut console, "LPUSH s x").await else {
            panic!("LPUSH on a string is an error reply");
        };
        assert!(text.starts_with("WRONGTYPE"), "{text}");
        // The console is still usable after error replies.
        assert_eq!(run(&mut console, "INCR n").await, KvReply::Int(1));
        assert!(console.is_alive().await);
        conn.close().await;
    }

    /// Carry from Task 7: Redis quotes arguments in some error replies; an
    /// argument the nc-core redaction masks never comes back in one.
    #[tokio::test]
    async fn console_error_text_masks_secrets() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut console = open(&conn, 0).await;
        // Redis 7 quotes the failing rule:
        // "ERR Error in ACL SETUSER modifier '<s3cret-pass': ..."
        let KvReply::Error(text) = run(&mut console, "ACL SETUSER nc_u <s3cret-pass").await else {
            panic!("removing a missing password is an error reply");
        };
        assert!(
            text.starts_with("ERR Error in ACL SETUSER modifier"),
            "{text}"
        );
        assert!(!text.contains("s3cret"), "{text}");
        // The same command queued in MULTI: its EXEC element is masked too.
        assert_eq!(run(&mut console, "MULTI").await, ok());
        assert_eq!(
            run(&mut console, "ACL SETUSER nc_u \"<s3cret pass\"").await,
            queued()
        );
        let KvReply::Array(replies) = run(&mut console, "EXEC").await else {
            panic!("EXEC answers an array");
        };
        let [KvReply::Error(text)] = &replies[..] else {
            panic!("{replies:?}");
        };
        assert!(text.contains("ACL SETUSER modifier"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
        // What the redaction does not mask is left as Redis wrote it.
        let KvReply::Error(text) = run(&mut console, "ACL SETUSER nc_u bogusmodifier").await else {
            panic!("a bad rule is an error reply");
        };
        assert!(text.contains("'bogusmodifier'"), "{text}");
        conn.close().await;
    }

    #[tokio::test]
    async fn console_large_replies_are_capped() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let n = CONSOLE_MAX_ELEMENTS + 5;
        let mut push = redis::cmd("RPUSH");
        push.arg("l");
        for i in 0..n {
            push.arg(i);
        }
        let _: i64 = push.query_async(&mut admin).await.expect("RPUSH");
        let big = "x".repeat(100 * 1024);
        let binary = vec![0xffu8; 2048];
        let _: () = redis::cmd("MSET")
            .arg("big")
            .arg(&big)
            .arg("bin")
            .arg(&binary)
            .query_async(&mut admin)
            .await
            .expect("MSET");

        let mut console = open(&conn, 0).await;
        let KvReply::Array(items) = run(&mut console, "LRANGE l 0 -1").await else {
            panic!("LRANGE answers an array");
        };
        assert_eq!(items.len(), CONSOLE_MAX_ELEMENTS + 1);
        assert_eq!(items[0], bulk(b"0"));
        assert_eq!(items[CONSOLE_MAX_ELEMENTS], KvReply::Omitted { count: 5 });
        let KvReply::Bulk(item) = run(&mut console, "GET big").await else {
            panic!("GET answers a bulk string");
        };
        assert_eq!(item.len, 100 * 1024);
        assert_eq!(item.bytes.0.len(), 64 * 1024);
        let KvReply::Bulk(item) = run(&mut console, "GET bin").await else {
            panic!("GET answers a bulk string");
        };
        assert_eq!(item.len, 2048);
        assert_eq!(item.bytes.0, vec![0xffu8; 1024]);
        conn.close().await;
    }

    #[tokio::test]
    async fn console_lost_connection_never_resends() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let mut console = open(&conn, 0).await;
        let KvReply::Int(id) = run(&mut console, "CLIENT ID").await else {
            panic!("CLIENT ID answers an integer");
        };
        let clients = other_clients_dbs(&mut admin).await.len();
        raw_cmd(&mut admin, &["CLIENT", "KILL", "ID", &id.to_string()]).await;
        for _ in 0..2 {
            let err = run_err(&mut console, "INCR n").await;
            assert_eq!(err.code, codes::SESSION_CONNECTION_LOST, "{err:?}");
        }
        assert!(!console.is_alive().await);
        // Never sent again on a new connection, and none was dialled.
        assert_eq!(get(&mut admin, "n").await, None);
        assert_eq!(other_clients_dbs(&mut admin).await.len(), clients - 1);
        // The browser connection is not affected.
        conn.ping().await.expect("browser ping");
        conn.close().await;
    }

    #[tokio::test]
    async fn console_stopper_ends_blocking_blpop() {
        let r = containers::redis(RedisOpts::default()).await;
        let conn = try_connect(params(&r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        let mut console = open(&conn, 0).await;
        let stopper = console.stopper();
        let task = tokio::spawn(async move {
            let res = console.run(&argv("BLPOP k 0")).await;
            (res, console)
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!task.is_finished(), "BLPOP k 0 blocks");
        let started = Instant::now();
        stopper.cancel().await.expect("cancel");
        let (res, mut console) = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("the run ends within 1 s")
            .expect("task");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(res.unwrap_err().code, codes::SESSION_CONNECTION_LOST);
        assert_eq!(
            run_err(&mut console, "PING").await.code,
            codes::SESSION_CONNECTION_LOST
        );
        assert!(!console.is_alive().await);
        conn.ping().await.expect("browser ping");
        // The server let go of the blocked client: a pushed element stays.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let info: String = redis::cmd("INFO")
                .arg("clients")
                .query_async(&mut admin)
                .await
                .expect("INFO clients");
            if info.lines().any(|l| l.trim_end() == "blocked_clients:0") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the BLPOP client is still blocked"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        raw_cmd(&mut admin, &["LPUSH", "k", "v"]).await;
        assert_eq!(
            raw_cmd(&mut admin, &["LLEN", "k"]).await,
            redis::Value::Int(1)
        );
        conn.close().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn console_cluster_refuses_multi_and_select() {
        let cluster = containers::redis_cluster().await;
        let (host, port) = cluster.seeds[0].clone();
        cluster_console(&host, port).await;
    }

    /// The cluster check, also run by hand against a cluster that announces
    /// addresses the host can reach.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    async fn cluster_console(host: &str, port: u16) {
        let p = ConnectParams {
            config: config(host, port),
            tcp_override: None,
            secrets: ResolvedSecrets::default(),
            tls: None,
        };
        let conn = try_connect(with_option(p, "mode", "cluster"))
            .await
            .expect("cluster connect");
        let mut console = open(&conn, 0).await;
        for (line, command) in [
            ("MULTI", "MULTI"),
            ("select 1", "SELECT"),
            ("EXEC", "EXEC"),
            ("DISCARD", "DISCARD"),
            ("WATCH k", "WATCH"),
            ("unwatch", "UNWATCH"),
        ] {
            let err = run_err(&mut console, line).await;
            assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED, "{line}");
            assert_eq!(err.params["command"], command, "{line}");
        }
        assert!(!console.in_multi());
        // Keys in every slot range are routed.
        for key in ["a", "b", "c", "d", "e", "f"] {
            assert_eq!(run(&mut console, &format!("SET {key} v-{key}")).await, ok());
            assert_eq!(
                run(&mut console, &format!("GET {key}")).await,
                bulk(format!("v-{key}").as_bytes())
            );
        }
        let KvReply::Error(text) = run(&mut console, "INCR a").await else {
            panic!("INCR on a string is an error reply");
        };
        assert!(text.starts_with("ERR value is not an integer"), "{text}");
        assert_eq!(
            kv(&conn).open_console(1).await.err().map(|e| e.code),
            Some(codes::CONFIG_REDIS_CLUSTER_SINGLE_DB.to_owned())
        );
        // Server views per node.
        let overview = kv(&conn).overview().await.expect("overview");
        for node in &overview.nodes {
            let info = kv(&conn).info(Some(&node.id)).await.expect("info");
            assert!(info.iter().any(|s| s.name == "Server"), "{info:?}");
            let port_field = info
                .iter()
                .flat_map(|s| &s.entries)
                .find(|(k, _)| k == "tcp_port")
                .map(|(_, v)| v.clone());
            assert_eq!(
                port_field.as_deref(),
                node.addr.rsplit_once(':').map(|(_, p)| p),
                "{node:?}"
            );
            kv(&conn)
                .client_list(Some(&node.id))
                .await
                .expect("client list");
            kv(&conn).slowlog(Some(&node.id), 5).await.expect("slowlog");
        }
        assert!(kv(&conn).info(None).await.expect("info").len() > 3);
        // The stopper ends a blocking command in a cluster too.
        let stopper = console.stopper();
        let task = tokio::spawn(async move { console.run(&argv("BLPOP k 0")).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        stopper.cancel().await.expect("cancel");
        let res = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("the run ends within 1 s")
            .expect("task");
        assert_eq!(res.unwrap_err().code, codes::SESSION_CONNECTION_LOST);
        conn.ping().await.expect("browser ping");
        conn.close().await;
    }
}

// ---------------------------------------------------------------- server

mod server {
    use super::*;

    async fn server_views(r: &TestRedis, version: &str) {
        let conn = try_connect(params(r)).await.expect("connect");
        let mut admin = raw(&r.host, r.port).await;
        raw_cmd(
            &mut admin,
            &["CONFIG", "SET", "slowlog-log-slower-than", "0"],
        )
        .await;
        raw_cmd(&mut admin, &["CLIENT", "SETNAME", "nc-admin"]).await;
        raw_cmd(&mut admin, &["SET", "greeting", "hello world"]).await;
        let kv = kv(&conn);

        let info = kv.info(None).await.expect("info");
        let names: Vec<&str> = info.iter().map(|s| s.name.as_str()).collect();
        for name in ["Server", "Clients", "Memory", "Stats", "Keyspace"] {
            assert!(names.contains(&name), "{names:?}");
        }
        let server = info.iter().find(|s| s.name == "Server").unwrap();
        let version_field = server
            .entries
            .iter()
            .find(|(k, _)| k == "redis_version")
            .map(|(_, v)| v.as_str());
        assert!(
            version_field.is_some_and(|v| v.starts_with(version)),
            "{version_field:?}"
        );

        let clients = kv.client_list(None).await.expect("client list");
        assert!(clients.len() >= 2, "{clients:?}");
        for c in &clients {
            let keys: Vec<&str> = c.fields.iter().map(|(k, _)| k.as_str()).collect();
            assert_eq!(keys[..2], ["id", "addr"], "{keys:?}");
        }
        assert!(
            clients
                .iter()
                .any(|c| c.fields.iter().any(|(k, v)| k == "name" && v == "nc-admin"))
        );

        let slow = kv.slowlog(None, 128).await.expect("slowlog");
        let set = slow
            .iter()
            .find(|e| e.args.first().map(String::as_str) == Some("SET"))
            .expect("SET is in the slowlog");
        assert_eq!(set.args, ["SET", "greeting", "hello world"]);
        assert_eq!(set.client_name.as_deref(), Some("nc-admin"));
        assert!(
            set.client.as_ref().is_some_and(|c| c.contains(':')),
            "{set:?}"
        );
        assert!(set.timestamp > 1_600_000_000, "{set:?}");
        assert!(slow.windows(2).all(|w| w[0].id > w[1].id), "newest first");
        assert_eq!(kv.slowlog(None, 1).await.expect("slowlog 1").len(), 1);

        // The standalone node's id from the overview; another id is refused.
        let id = kv.overview().await.expect("overview").nodes[0].id.clone();
        assert!(!kv.info(Some(&id)).await.expect("info by id").is_empty());
        let err = kv.client_list(Some("nope:1")).await.unwrap_err();
        assert_eq!(err.code, codes::DB_SERVER_ERROR);
        assert_eq!(err.params["reason"], "unknown_node");
        conn.close().await;
    }

    #[tokio::test]
    async fn info_client_list_slowlog_from_server() {
        let r = containers::redis(RedisOpts::default()).await;
        server_views(&r, "7.2").await;
        let r = containers::redis(RedisOpts {
            version: "6.2",
            ..RedisOpts::default()
        })
        .await;
        server_views(&r, "6.2").await;
    }
}
