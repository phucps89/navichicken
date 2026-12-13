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
