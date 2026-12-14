//! Integration tests against real MongoDB servers (7.0 and a 5.0 smoke test).
//! Run with `cargo test -p nc-driver-mongo --features integration --test mongo
//! -- --test-threads=1` (needs Docker; the tunnel test needs
//! `scripts/build-test-images.sh`). The SRV test needs a working DNS resolver.
//!
//! A replica-set member in a container advertises its container host name,
//! which the test process cannot resolve: replica-set tests therefore connect
//! with `directConnection=true` (the driver then talks to that one member).
#![cfg(feature = "integration")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nc_core::{
    AuthConfig, AuthMethod, ConnectParams, Connection, ConnectionConfig, ConnectionId,
    DataSourceKind, Endpoint, Environment, NcError, NcResult, ResolvedSecrets, SshAuth, SshConfig,
    Timeouts, TlsConfig, TlsMaterial, TlsMode, codes,
};
use nc_driver_mongo::MongoConnection;
use nc_testkit::containers::{self, MongoOpts, TestMongo, TlsFixture};
use nc_tunnel::{HostKeyInfo, HostKeyVerifier, Tunnel, TunnelSpec};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use secrecy::SecretString;

// ---------------------------------------------------------------- helpers

fn config(endpoint: Endpoint) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "it".into(),
        kind: DataSourceKind::Mongo,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint,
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

fn tcp(host: &str, port: u16) -> Endpoint {
    Endpoint::Tcp {
        host: host.to_owned(),
        port,
    }
}

fn test_params() -> ConnectParams {
    ConnectParams {
        config: config(tcp("localhost", 27017)),
        tcp_override: None,
        secrets: ResolvedSecrets::default(),
        tls: None,
    }
}

fn params(m: &TestMongo) -> ConnectParams {
    ConnectParams {
        config: config(tcp(&m.host, m.port)),
        ..test_params()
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

fn with_tls(mut p: ConnectParams, mode: TlsMode, ca_pem: Option<&str>) -> ConnectParams {
    p.config.tls.mode = mode;
    p.tls = Some(TlsMaterial {
        mode,
        roots_pem: ca_pem
            .map(|ca| ca.as_bytes().to_vec())
            .into_iter()
            .collect(),
        client_cert_pem: None,
        client_key_pem: None,
    });
    p
}

async fn connect_err(p: ConnectParams) -> NcError {
    match MongoConnection::connect(p).await {
        Ok(_) => panic!("connect should fail"),
        Err(e) => e,
    }
}

async fn connect(p: ConnectParams) -> NcResult<MongoConnection> {
    MongoConnection::connect(p).await
}

fn warning_codes(c: &dyn Connection) -> Vec<String> {
    c.warnings().into_iter().map(|w| w.code).collect()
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

/// CA + server certificate for `localhost` only (so `127.0.0.1` is a wrong
/// host for `VerifyFull`).
fn test_pki() -> TestPki {
    let ca = new_ca("nc test CA");
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_owned()])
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

// ---------------------------------------------------------------- tests

mod connect {
    use super::*;

    #[tokio::test]
    async fn mongo_srv_lookup_failure_maps_code() {
        let mut params = test_params();
        params.config.endpoint = Endpoint::Uri {
            uri: "mongodb+srv://u@nc-test.invalid/".into(),
        };
        params.config.auth = AuthConfig {
            username: Some("u".into()),
            method: AuthMethod::Password,
        };
        params.secrets.db_password = Some(SecretString::from("secretpw"));
        let e = MongoConnection::connect(params).await.unwrap_err();
        assert_eq!(e.code, "mongo.srv_lookup_failed", "{e:?}");
        assert!(e.detail.is_some(), "the resolver message: {e:?}");
        // The supplied password is never echoed.
        assert!(!format!("{e:?}").contains("secretpw"));
    }

    #[tokio::test]
    async fn mongo_connect_ping_server_info() {
        let m = containers::mongo(MongoOpts::default()).await;
        let mut p = params(&m);
        p.config.read_only = true;
        let conn = connect(p).await.expect("connect");
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        assert!(conn.read_only(), "read-only flag captured");
        conn.ping().await.expect("ping");
        let info = conn.server_info().await.expect("server info");
        assert_eq!(info.product, "MongoDB");
        assert!(info.version.starts_with("7."), "{info:?}");
        assert!(!info.version.contains("rs:"), "standalone: {info:?}");

        conn.close().await;
        let err = conn.ping().await.expect_err("closed");
        assert_eq!(err.code, codes::DB_CONNECT_FAILED, "{err:?}");

        // A URI endpoint reaches the same server.
        let mut p = params(&m);
        p.config.endpoint = Endpoint::Uri {
            uri: format!("mongodb://{}:{}/", m.host, m.port),
        };
        let conn = connect(p).await.expect("connect by URI");
        conn.ping().await.expect("ping");
        conn.close().await;

        // Nothing listens: a failed connect within the connect timeout.
        let mut p = with_option(params(&m), "directConnection", "true");
        p.config.endpoint = tcp("127.0.0.1", 1);
        p.config.timeouts.connect_secs = 2;
        let err = connect_err(p).await;
        assert_eq!(err.code, codes::DB_CONNECT_FAILED, "{err:?}");
        assert!(err.detail.is_some(), "the topology description: {err:?}");
    }

    #[tokio::test]
    async fn mongo_auth_source_and_wrong_password() {
        let m = containers::mongo(MongoOpts {
            root: Some(("root", "root-pass")),
            ..MongoOpts::default()
        })
        .await;
        let ok = with_option(
            with_auth(params(&m), Some("root"), "root-pass"),
            "authSource",
            "admin",
        );
        let conn = connect(ok).await.expect("root in admin");
        conn.ping().await.expect("ping as root");
        conn.close().await;

        let err = connect_err(with_option(
            with_auth(params(&m), Some("root"), "wrong-pass"),
            "authSource",
            "admin",
        ))
        .await;
        assert_eq!(err.code, codes::DB_AUTH_FAILED, "{err:?}");
        assert!(!format!("{err:?}").contains("wrong-pass"));

        // The user is not defined in `test`: authSource decides.
        let err = connect_err(with_option(
            with_auth(params(&m), Some("root"), "root-pass"),
            "authSource",
            "test",
        ))
        .await;
        assert_eq!(err.code, codes::DB_AUTH_FAILED, "{err:?}");

        // A URI with a (percent-encoded) user name and authSource but no
        // password: the stored password is used.
        let mut p = with_auth(params(&m), None, "root-pass");
        p.config.endpoint = Endpoint::Uri {
            uri: format!("mongodb://r%6Fot@{}:{}/?authSource=admin", m.host, m.port),
        };
        let conn = connect(p).await.expect("URI user + stored password");
        conn.ping().await.expect("ping");
        conn.close().await;

        // The form's authSource wins over the URI's.
        let mut p = with_option(
            with_auth(params(&m), None, "root-pass"),
            "authSource",
            "test",
        );
        p.config.endpoint = Endpoint::Uri {
            uri: format!("mongodb://root@{}:{}/?authSource=admin", m.host, m.port),
        };
        let err = connect_err(p).await;
        assert_eq!(err.code, codes::DB_AUTH_FAILED, "{err:?}");

        // No credential at all: `ping`, `buildInfo` and `hello` need no
        // authentication, so the connection opens (and later commands are
        // refused by the server).
        let conn = connect(params(&m)).await.expect("anonymous connect");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_tls_verify_full_and_require() {
        let pki = test_pki();
        let m = containers::mongo(MongoOpts {
            tls: Some(pki.fixture()),
            ..MongoOpts::default()
        })
        .await;
        // `localhost` is the certificate's name.
        let at = |host: &str| ConnectParams {
            config: config(tcp(host, m.port)),
            ..test_params()
        };

        let conn = connect(with_tls(
            at("localhost"),
            TlsMode::VerifyFull,
            Some(&pki.ca_pem),
        ))
        .await
        .expect("VerifyFull with the CA");
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        conn.ping().await.expect("ping over TLS");
        conn.close().await;

        let mut short = with_tls(
            at("localhost"),
            TlsMode::VerifyFull,
            Some(&pki.other_ca_pem),
        );
        short.config.timeouts.connect_secs = 3;
        let err = connect_err(short).await;
        assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "wrong CA: {err:?}");

        let mut short = with_tls(at("127.0.0.1"), TlsMode::VerifyFull, Some(&pki.ca_pem));
        short.config.timeouts.connect_secs = 3;
        let err = connect_err(short).await;
        assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "wrong host: {err:?}");

        // Require encrypts without checking the chain or the name.
        let conn = connect(with_tls(
            at("127.0.0.1"),
            TlsMode::Require,
            Some(&pki.other_ca_pem),
        ))
        .await
        .expect("Require");
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        conn.ping().await.expect("ping");
        conn.close().await;

        // Prefer on a TLS server stays on TLS.
        let conn = connect(with_tls(at("127.0.0.1"), TlsMode::Prefer, None))
            .await
            .expect("Prefer");
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_prefer_falls_back_to_plaintext_with_warning() {
        let m = containers::mongo(MongoOpts::default()).await;
        let conn = connect(with_tls(params(&m), TlsMode::Prefer, None))
            .await
            .expect("Prefer on a plaintext server");
        assert_eq!(
            warning_codes(&conn),
            vec![codes::TLS_PREFER_PLAINTEXT_FALLBACK.to_owned()]
        );
        conn.ping().await.expect("ping in plaintext");
        conn.close().await;

        // Require never falls back: the server closes the connection on the
        // TLS hello.
        let mut p = with_tls(params(&m), TlsMode::Require, None);
        p.config.timeouts.connect_secs = 3;
        let err = connect_err(p).await;
        assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");
    }

    #[tokio::test]
    async fn mongo_replica_set_direct_connection_reports_set_name() {
        let m = containers::mongo(MongoOpts {
            repl_set: true,
            ..MongoOpts::default()
        })
        .await;
        let conn = connect(with_option(params(&m), "directConnection", "true"))
            .await
            .expect("direct connection to the member");
        conn.ping().await.expect("ping");
        let info = conn.server_info().await.expect("server info");
        assert!(info.version.starts_with("7."), "{info:?}");
        assert!(info.version.ends_with(" (rs: rs)"), "{info:?}");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_tunnel_via_sshd_single_node() {
        let m = containers::mongo(MongoOpts {
            repl_set: true,
            ..MongoOpts::default()
        })
        .await;
        let sshd = containers::sshd().await;
        let ssh = SshConfig {
            host: sshd.host.clone(),
            port: sshd.port,
            username: sshd.user.clone(),
            auth: SshAuth::Password,
            keepalive_secs: 30,
        };
        let spec = TunnelSpec {
            ssh: ssh.clone(),
            target_host: m.network_alias.clone(),
            target_port: 27017,
            password: Some(SecretString::from(sshd.password.clone())),
            key_passphrase: None,
            private_key_pem: None,
        };
        let tunnel = Tunnel::start(spec, Arc::new(TrustAll), Duration::from_secs(10))
            .await
            .expect("tunnel up");
        // The configured host is the member's alias on the Docker network
        // (not resolvable from here): the driver must dial the tunnel only.
        let mut p = with_option(
            ConnectParams {
                config: config(tcp(&m.network_alias, 27017)),
                ..test_params()
            },
            "directConnection",
            "true",
        );
        p.config.ssh = Some(ssh);
        p.tcp_override = Some(tunnel.local_addr());
        let conn = connect(p.clone()).await.expect("connect via tunnel");
        conn.ping().await.expect("ping via tunnel");
        let info = conn.server_info().await.expect("server info");
        assert!(info.version.ends_with(" (rs: rs)"), "{info:?}");
        conn.close().await;

        // Without directConnection the configuration is refused up front.
        p.config.options.clear();
        let err = connect_err(p).await;
        assert_eq!(
            err.code,
            codes::CONFIG_MONGO_SSH_NEEDS_DIRECT_CONNECTION,
            "{err:?}"
        );
        tunnel.close().await;
    }

    #[tokio::test]
    async fn mongo_smoke_on_5_0() {
        let m = containers::mongo(MongoOpts {
            version: "5.0",
            ..MongoOpts::default()
        })
        .await;
        let conn = connect(params(&m)).await.expect("connect to 5.0");
        conn.ping().await.expect("ping");
        let info = conn.server_info().await.expect("server info");
        assert_eq!(info.product, "MongoDB");
        assert!(info.version.starts_with("5.0"), "{info:?}");
        conn.close().await;
    }
}
