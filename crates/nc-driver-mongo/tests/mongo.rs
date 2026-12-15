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

mod read {
    use super::*;
    use std::ops::ControlFlow;
    use std::time::Instant;

    use bson::{Document, doc};
    use nc_core::document::{
        AggregateRequest, CollectionKind, DocTarget, DocumentConnection, ExplainTarget,
        ExplainVerbosity, FindRequest, doc_column,
    };
    use nc_core::{ExecEvent, ExecOptions, ExecSink, Value};
    use serde_json::{Value as Json, json};

    /// Records every event; answers `Break` once `break_at` rows arrived.
    #[derive(Default)]
    pub(super) struct Collect {
        events: Vec<ExecEvent>,
        rows: usize,
        break_at: Option<usize>,
    }

    impl ExecSink for Collect {
        fn on_event(&mut self, ev: ExecEvent) -> ControlFlow<()> {
            if let ExecEvent::Rows(rows) = &ev {
                self.rows += rows.len();
            }
            self.events.push(ev);
            match self.break_at {
                Some(n) if self.rows >= n => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            }
        }
    }

    impl Collect {
        pub(super) fn docs(&self) -> Vec<Json> {
            self.events
                .iter()
                .filter_map(|ev| match ev {
                    ExecEvent::Rows(rows) => Some(rows),
                    _ => None,
                })
                .flatten()
                .map(|row| match row.as_slice() {
                    [Value::Json(doc)] => doc.clone(),
                    other => panic!("one JSON cell per row: {other:?}"),
                })
                .collect()
        }

        fn batch_sizes(&self) -> Vec<usize> {
            self.events
                .iter()
                .filter_map(|ev| match ev {
                    ExecEvent::Rows(rows) => Some(rows.len()),
                    _ => None,
                })
                .collect()
        }
    }

    /// A plain client of the test server, to seed data and look behind the
    /// driver's back.
    pub(super) async fn seed_client(m: &TestMongo) -> mongodb::Client {
        mongodb::Client::with_uri_str(format!(
            "mongodb://{}:{}/?directConnection=true",
            m.host, m.port
        ))
        .await
        .expect("seed client")
    }

    pub(super) async fn insert(client: &mongodb::Client, t: &DocTarget, docs: Vec<Document>) {
        client
            .database(&t.database)
            .collection::<Document>(&t.collection)
            .insert_many(docs)
            .await
            .expect("insert");
    }

    pub(super) async fn run(client: &mongodb::Client, db: &str, cmd: Document) -> Document {
        client.database(db).run_command(cmd).await.expect("command")
    }

    pub(super) fn target(db: &str, coll: &str) -> DocTarget {
        DocTarget {
            database: db.into(),
            collection: coll.into(),
        }
    }

    pub(super) fn find_req(t: &DocTarget, filter: &str) -> FindRequest {
        FindRequest {
            target: t.clone(),
            filter: filter.into(),
            projection: String::new(),
            sort: String::new(),
            skip: 0,
            limit: None,
        }
    }

    pub(super) fn docs_api(c: &MongoConnection) -> &dyn DocumentConnection {
        c.as_document().expect("a document connection")
    }

    /// Whether some object in `v` has `key` holding an object with `inner`.
    fn has_nested(v: &Json, key: &str, inner: &str) -> bool {
        match v {
            Json::Object(map) => map.iter().any(|(k, child)| {
                (k == key && child.get(inner).is_some()) || has_nested(child, key, inner)
            }),
            Json::Array(items) => items.iter().any(|i| has_nested(i, key, inner)),
            _ => false,
        }
    }

    #[tokio::test]
    async fn mongo_explorer_lists_dbs_collections_views_indexes() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let orders = target("shop", "orders");
        insert(&seed, &orders, vec![doc! { "a": 1, "b": 2, "sku": "x" }]).await;
        run(
            &seed,
            "shop",
            doc! { "create": "big_orders", "viewOn": "orders", "pipeline": [{ "$match": { "a": { "$gt": 0 } } }] },
        )
        .await;
        run(
            &seed,
            "shop",
            doc! { "create": "weather", "timeseries": { "timeField": "ts", "metaField": "meta" } },
        )
        .await;
        run(
            &seed,
            "shop",
            doc! { "createIndexes": "orders", "indexes": [
                { "key": { "a": 1, "b": -1 }, "name": "a_1_b_-1" },
                { "key": { "sku": 1 }, "name": "sku_1", "unique": true, "sparse": true },
                { "key": { "at": 1 }, "name": "at_1", "expireAfterSeconds": 3600 },
            ] },
        )
        .await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let dbs = api.list_databases().await.expect("databases");
        assert!(dbs.iter().any(|d| d == "shop"), "{dbs:?}");
        assert!(dbs.iter().any(|d| d == "admin"), "{dbs:?}");

        let colls = api.list_collections("shop").await.expect("collections");
        let names: Vec<&str> = colls.iter().map(|c| c.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted, "sorted by name");
        let kind = |name: &str| {
            colls
                .iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("{name} in {names:?}"))
                .kind
        };
        assert_eq!(kind("orders"), CollectionKind::Collection);
        assert_eq!(kind("big_orders"), CollectionKind::View);
        assert_eq!(kind("weather"), CollectionKind::TimeSeries);
        // `system.*` collections are listed too.
        assert_eq!(kind("system.views"), CollectionKind::Collection);

        let indexes = api.list_indexes(&orders).await.expect("indexes");
        let names: Vec<&str> = indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["_id_", "a_1_b_-1", "sku_1", "at_1"]);
        assert_eq!(indexes[0].keys, r#"{"_id":{"$numberInt":"1"}}"#);
        assert_eq!(
            indexes[1].keys,
            r#"{"a":{"$numberInt":"1"},"b":{"$numberInt":"-1"}}"#
        );
        assert!(!indexes[1].unique && !indexes[1].sparse);
        assert_eq!(indexes[1].ttl_secs, None);
        assert!(indexes[2].unique && indexes[2].sparse);
        assert_eq!(indexes[3].ttl_secs, Some(3600));
        assert!(!indexes[3].unique);

        // A view has no index of its own; a missing collection has none.
        let view = api
            .list_indexes(&target("shop", "big_orders"))
            .await
            .expect("view indexes");
        assert!(view.is_empty(), "{view:?}");
        let missing = api
            .list_indexes(&target("shop", "nope"))
            .await
            .expect("missing collection");
        assert!(missing.is_empty(), "{missing:?}");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_find_filter_projection_sort_skip_limit() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "items");
        let docs = (0..20)
            .map(|i| doc! { "_id": i, "n": i, "g": i % 2, "s": "x" })
            .collect();
        insert(&seed, &t, docs).await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let req = FindRequest {
            target: t.clone(),
            filter: "{g: 0}".into(),
            projection: "{n: 1}".into(),
            sort: "{n: -1}".into(),
            skip: 1,
            limit: Some(3),
        };
        let mut sink = Collect::default();
        api.find(
            &req,
            &ExecOptions { fetch_batch: 2 },
            &mut sink,
            "nc-find-1",
        )
        .await
        .expect("find");
        assert_eq!(
            sink.events.first(),
            Some(&ExecEvent::ResultStart {
                columns: vec![doc_column()]
            })
        );
        assert_eq!(
            sink.events.last(),
            Some(&ExecEvent::ResultEnd {
                affected: None,
                last_insert_id: None
            })
        );
        assert_eq!(sink.batch_sizes(), [2, 1], "fetch_batch rows per event");
        let n = |i: i32| json!({ "_id": { "$numberInt": i.to_string() }, "n": { "$numberInt": i.to_string() } });
        assert_eq!(sink.docs(), [n(16), n(14), n(12)], "canonical EJSON");

        // Empty texts mean `{}`: every document, natural order.
        let mut sink = Collect::default();
        api.find(
            &find_req(&t, ""),
            &ExecOptions::default(),
            &mut sink,
            "nc-find-2",
        )
        .await
        .expect("find all");
        assert_eq!(sink.docs().len(), 20);

        // Shell syntax is accepted; a bad filter is refused before sending.
        let mut sink = Collect::default();
        api.find(
            &find_req(&t, "{_id: {$in: [NumberInt(3), 4]}}"),
            &ExecOptions::default(),
            &mut sink,
            "nc-find-3",
        )
        .await
        .expect("shell filter");
        assert_eq!(sink.docs().len(), 2);
        let err = api
            .find(
                &find_req(&t, "{g: }"),
                &ExecOptions::default(),
                &mut Collect::default(),
                "nc-find-4",
            )
            .await
            .expect_err("bad filter");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        assert_eq!(err.params["what"], "filter");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_find_respects_sink_break() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "many");
        let docs = (0..10_000).map(|i| doc! { "_id": i, "v": "x" }).collect();
        insert(&seed, &t, docs).await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let mut sink = Collect {
            break_at: Some(100),
            ..Collect::default()
        };
        api.find(
            &find_req(&t, ""),
            &ExecOptions { fetch_batch: 100 },
            &mut sink,
            "nc-brk-1",
        )
        .await
        .expect("Break → Ok");
        assert_eq!(sink.rows, 100);
        assert!(
            !sink
                .events
                .iter()
                .any(|e| matches!(e, ExecEvent::ResultEnd { .. })),
            "no event after Break"
        );

        // The dropped cursor is killed on the server.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let open = open_cursors(&seed).await;
            if open == Some(0) {
                break;
            }
            assert!(Instant::now() < deadline, "cursor still open: {open:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // The connection is still usable.
        let mut sink = Collect::default();
        api.find(
            &find_req(&t, "{_id: 5}"),
            &ExecOptions::default(),
            &mut sink,
            "nc-brk-2",
        )
        .await
        .expect("next find");
        assert_eq!(sink.docs().len(), 1);
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_run_aggregate() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        let docs = vec![
            doc! { "cust": "a", "amount": 10 },
            doc! { "cust": "b", "amount": 5 },
            doc! { "cust": "a", "amount": 7 },
            doc! { "cust": "c", "amount": 1 },
        ];
        insert(&seed, &t, docs).await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let req = AggregateRequest {
            target: t.clone(),
            pipeline: r#"[
                {$match: {amount: {$gte: 5}}},
                {$group: {_id: "$cust", total: {$sum: "$amount"}, n: {$sum: 1}}},
                {$sort: {_id: 1}},
            ]"#
            .into(),
        };
        let mut sink = Collect::default();
        api.aggregate(&req, &ExecOptions::default(), &mut sink, "nc-agg-1")
            .await
            .expect("aggregate");
        assert_eq!(
            sink.docs(),
            [
                json!({"_id": "a", "total": {"$numberInt": "17"}, "n": {"$numberInt": "2"}}),
                json!({"_id": "b", "total": {"$numberInt": "5"}, "n": {"$numberInt": "1"}}),
            ]
        );
        assert!(matches!(
            sink.events.last(),
            Some(ExecEvent::ResultEnd { .. })
        ));

        // Not read-only: a write stage runs.
        let req = AggregateRequest {
            target: t.clone(),
            pipeline: r#"[{$out: "copy"}]"#.into(),
        };
        api.aggregate(
            &req,
            &ExecOptions::default(),
            &mut Collect::default(),
            "nc-agg-2",
        )
        .await
        .expect("$out on a writable connection");
        let copied = seed
            .database("shop")
            .collection::<Document>("copy")
            .count_documents(doc! {})
            .await
            .unwrap();
        assert_eq!(copied, 4);

        // A pipeline that is not an array of stages.
        let req = AggregateRequest {
            target: t.clone(),
            pipeline: "{$match: {}}".into(),
        };
        let err = api
            .aggregate(
                &req,
                &ExecOptions::default(),
                &mut Collect::default(),
                "nc-agg-3",
            )
            .await
            .expect_err("not a pipeline");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_explain_find_and_aggregate() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        let docs = (0..50).map(|i| doc! { "n": i, "g": i % 5 }).collect();
        insert(&seed, &t, docs).await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let find = ExplainTarget::Find(FindRequest {
            target: t.clone(),
            filter: "{g: 1}".into(),
            projection: "{n: 1}".into(),
            sort: "{n: -1}".into(),
            skip: 2,
            limit: Some(3),
        });
        let plan = api
            .explain(&find, ExplainVerbosity::QueryPlanner)
            .await
            .expect("explain find");
        assert!(has_nested(&plan, "queryPlanner", "winningPlan"), "{plan}");
        assert!(plan.get("executionStats").is_none(), "{plan}");
        // Relaxed Extended JSON for display: plain numbers.
        assert!(!plan.to_string().contains("$numberInt"), "{plan}");

        let plan = api
            .explain(&find, ExplainVerbosity::ExecutionStats)
            .await
            .expect("explain find with stats");
        assert!(has_nested(&plan, "queryPlanner", "winningPlan"), "{plan}");
        assert_eq!(plan["executionStats"]["nReturned"], json!(3), "{plan}");

        let agg = ExplainTarget::Aggregate(AggregateRequest {
            target: t.clone(),
            pipeline: r#"[{$match: {g: 2}}, {$group: {_id: "$g", c: {$sum: 1}}}]"#.into(),
        });
        for v in [
            ExplainVerbosity::QueryPlanner,
            ExplainVerbosity::ExecutionStats,
        ] {
            let plan = api.explain(&agg, v).await.expect("explain aggregate");
            assert!(
                has_nested(&plan, "queryPlanner", "winningPlan"),
                "{v:?}: {plan}"
            );
        }
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_count_with_filter() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        let docs = (0..30).map(|i| doc! { "n": i, "g": i % 3 }).collect();
        insert(&seed, &t, docs).await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        assert_eq!(api.count(&t, "").await.expect("all"), 30);
        assert_eq!(api.count(&t, "{g: 1}").await.expect("g=1"), 10);
        assert_eq!(api.count(&t, "{n: {$lt: 5}, g: 0}").await.expect("and"), 2);
        assert_eq!(
            api.count(&target("shop", "nope"), "{}")
                .await
                .expect("missing"),
            0
        );
        let err = api.count(&t, "[1]").await.expect_err("not a filter");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_cancel_long_find() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "slow");
        let docs = (0..1_000).map(|i| doc! { "_id": i }).collect();
        insert(&seed, &t, docs).await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        // Nothing runs under this tag yet: a no-op.
        api.canceller("nc-cancel-1")
            .cancel()
            .await
            .expect("idle cancel");

        let req = find_req(&t, r#"{$where: "sleep(100) || true"}"#);
        let mut sink = Collect::default();
        let opts = ExecOptions::default();
        let start = Instant::now();
        let (res, cancelled) =
            tokio::join!(api.find(&req, &opts, &mut sink, "nc-cancel-1"), async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                api.canceller("nc-cancel-1").cancel().await
            });
        cancelled.expect("cancel");
        let err = res.expect_err("cancelled find");
        assert_eq!(err.code, codes::QUERY_CANCELED, "{err:?}");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );

        // The connection stays usable; a later cancel of the tag is a no-op.
        api.canceller("nc-cancel-1")
            .cancel()
            .await
            .expect("late cancel");
        assert_eq!(api.count(&t, "").await.expect("count"), 1_000);
        conn.close().await;
    }

    /// Holds the first `Rows` event until another thread has run the
    /// cancel: meanwhile the server-side cursor sits idle.
    struct BlockingSink {
        first: Option<std::sync::mpsc::Sender<()>>,
        cancelled: std::sync::mpsc::Receiver<()>,
        rows: usize,
    }

    impl ExecSink for BlockingSink {
        fn on_event(&mut self, ev: ExecEvent) -> ControlFlow<()> {
            if let ExecEvent::Rows(rows) = &ev {
                self.rows += rows.len();
                if let Some(first) = self.first.take() {
                    first.send(()).expect("signal the first batch");
                    self.cancelled
                        .recv_timeout(Duration::from_secs(10))
                        .expect("the cancel ran");
                }
            }
            ControlFlow::Continue(())
        }
    }

    async fn open_cursors(seed: &mongodb::Client) -> Option<i64> {
        let status = run(seed, "admin", doc! { "serverStatus": 1 }).await;
        let total = status
            .get_document("metrics")
            .and_then(|m| m.get_document("cursor"))
            .and_then(|c| c.get_document("open"))
            .map(|o| o.get("total").cloned())
            .expect("metrics.cursor.open")?;
        total.as_i64().or(total.as_i32().map(i64::from))
    }

    /// Runs `op` with a sink that blocks after the first batch while the
    /// canceller of `tag` runs on another thread; returns the operation's
    /// result and the rows it delivered.
    async fn cancel_while_idle<F>(
        api: &dyn DocumentConnection,
        tag: &str,
        op: F,
    ) -> (NcResult<()>, usize)
    where
        F: AsyncFnOnce(&mut BlockingSink) -> NcResult<()>,
    {
        let (first_tx, first_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let canceller = api.canceller(tag);
        let cancel = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || first_rx.recv())
                .await
                .unwrap()
                .expect("the first batch arrived");
            let res = canceller.cancel().await;
            done_tx.send(()).unwrap();
            res
        });
        let mut sink = BlockingSink {
            first: Some(first_tx),
            cancelled: done_rx,
            rows: 0,
        };
        let res = op(&mut sink).await;
        cancel.await.unwrap().expect("cancel");
        (res, sink.rows)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mongo_cancel_between_batches() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "batches");
        let docs = (0..1_000).map(|i| doc! { "_id": i }).collect();
        insert(&seed, &t, docs).await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let opts = ExecOptions { fetch_batch: 100 };

        let req = find_req(&t, "");
        let (res, rows) =
            cancel_while_idle(api, "nc-idle-find", async |sink: &mut BlockingSink| {
                api.find(&req, &opts, sink, "nc-idle-find").await
            })
            .await;
        let err = res.expect_err("cancelled between batches");
        assert_eq!(err.code, codes::QUERY_CANCELED, "{err:?}");
        assert_eq!(rows, 100, "nothing after the cancel");

        let agg = AggregateRequest {
            target: t.clone(),
            pipeline: "[{$match: {}}]".into(),
        };
        let (res, rows) = cancel_while_idle(api, "nc-idle-agg", async |sink: &mut BlockingSink| {
            api.aggregate(&agg, &opts, sink, "nc-idle-agg").await
        })
        .await;
        let err = res.expect_err("cancelled between batches");
        assert_eq!(err.code, codes::QUERY_CANCELED, "{err:?}");
        assert_eq!(rows, 100, "nothing after the cancel");

        // Both server-side cursors were killed.
        let deadline = Instant::now() + Duration::from_secs(5);
        while open_cursors(&seed).await != Some(0) {
            assert!(Instant::now() < deadline, "cursors still open");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // The tags are done: cancelling them again is a no-op, and the
        // connection works.
        api.canceller("nc-idle-find")
            .cancel()
            .await
            .expect("late cancel");
        assert_eq!(api.count(&t, "").await.expect("count"), 1_000);
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_read_only_blocks_merge_in_explain() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        insert(&seed, &t, vec![doc! { "n": 1 }, doc! { "n": 2 }]).await;
        // Every command on `shop` lands in system.profile.
        run(&seed, "shop", doc! { "profile": 2 }).await;

        let mut p = params(&m);
        p.config.read_only = true;
        let conn = connect(p).await.expect("connect read-only");
        let api = docs_api(&conn);

        let blocked = [
            (r#"[{$match: {}}, {$merge: {into: "merged"}}]"#, "$merge"),
            (r#"[{$out: "outed"}]"#, "$out"),
            (
                r#"[{$facet: {a: [{$match: {}}], b: [{"$merge": "merged"}]}}]"#,
                "$merge",
            ),
        ];
        for (pipeline, stage) in blocked {
            let agg = AggregateRequest {
                target: t.clone(),
                pipeline: pipeline.into(),
            };
            for v in [
                ExplainVerbosity::QueryPlanner,
                ExplainVerbosity::ExecutionStats,
            ] {
                let err = api
                    .explain(&ExplainTarget::Aggregate(agg.clone()), v)
                    .await
                    .expect_err("explain of a write stage");
                assert_eq!(
                    err.code,
                    codes::SAFETY_READ_ONLY_BLOCKED,
                    "{pipeline}: {err:?}"
                );
                assert_eq!(err.params["stage"], stage, "{pipeline}");
            }
            let err = api
                .aggregate(
                    &agg,
                    &ExecOptions::default(),
                    &mut Collect::default(),
                    "nc-ro-1",
                )
                .await
                .expect_err("aggregate with a write stage");
            assert_eq!(
                err.code,
                codes::SAFETY_READ_ONLY_BLOCKED,
                "{pipeline}: {err:?}"
            );
            assert_eq!(err.params["stage"], stage, "{pipeline}");
        }
        // A stage the guard cannot read counts as a write.
        let agg = AggregateRequest {
            target: t.clone(),
            pipeline: r#"[{$match: {}, $out: "outed"}]"#.into(),
        };
        let err = api
            .aggregate(
                &agg,
                &ExecOptions::default(),
                &mut Collect::default(),
                "nc-ro-2",
            )
            .await
            .expect_err("unclassifiable stage");
        assert_eq!(err.code, codes::SAFETY_READ_ONLY_BLOCKED, "{err:?}");

        // Nothing reached the server: no target collection, no profiled
        // explain or aggregate.
        let names = seed.database("shop").list_collection_names().await.unwrap();
        assert!(
            !names.iter().any(|n| n == "merged" || n == "outed"),
            "{names:?}"
        );
        let profile = seed
            .database("shop")
            .collection::<Document>("system.profile");
        let sent = doc! { "$or": [
            { "command.explain": { "$exists": true } },
            { "command.aggregate": "orders" },
        ] };
        assert_eq!(profile.count_documents(sent.clone()).await.unwrap(), 0);

        // Control: reads still run on the read-only connection, and the
        // profiler sees them.
        let read = AggregateRequest {
            target: t.clone(),
            pipeline: "[{$match: {n: 1}}]".into(),
        };
        let mut sink = Collect::default();
        api.aggregate(&read, &ExecOptions::default(), &mut sink, "nc-ro-3")
            .await
            .expect("read pipeline");
        assert_eq!(sink.docs().len(), 1);
        api.explain(
            &ExplainTarget::Aggregate(read),
            ExplainVerbosity::QueryPlanner,
        )
        .await
        .expect("explain a read pipeline");
        assert_eq!(profile.count_documents(sent).await.unwrap(), 2);
        conn.close().await;
    }

    /// Explain on a writable connection is not gated (spec §10 gates writes,
    /// and explain only plans): explaining a `$merge` or `$out` pipeline must
    /// therefore write nothing on the server, at the deepest verbosity the
    /// app sends (`executionStats`) and at `allPlansExecution` (not offered
    /// by the app; sent through a plain client so a future verbosity stays
    /// safe).
    #[tokio::test]
    async fn mongo_explain_of_write_stages_writes_nothing() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        insert(&seed, &t, vec![doc! { "n": 1 }, doc! { "n": 2 }]).await;

        // `params` is a writable Dev connection.
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let cases = [
            (
                r#"[{$match: {}}, {$merge: {into: "merged"}}]"#,
                vec![
                    doc! { "$match": {} },
                    doc! { "$merge": { "into": "merged" } },
                ],
                "merged",
            ),
            (
                r#"[{$out: "outed"}]"#,
                vec![doc! { "$out": "outed" }],
                "outed",
            ),
        ];
        for (pipeline, stages, written) in cases {
            let agg = AggregateRequest {
                target: t.clone(),
                pipeline: pipeline.into(),
            };
            let plan = api
                .explain(
                    &ExplainTarget::Aggregate(agg),
                    ExplainVerbosity::ExecutionStats,
                )
                .await
                .expect("explain with execution statistics");
            assert!(plan.is_object(), "{pipeline}: {plan}");

            run(
                &seed,
                "shop",
                doc! {
                    "explain": { "aggregate": "orders", "pipeline": stages, "cursor": {} },
                    "verbosity": "allPlansExecution",
                },
            )
            .await;

            let names = seed.database("shop").list_collection_names().await.unwrap();
            assert!(!names.iter().any(|n| n == written), "{pipeline}: {names:?}");
        }
        // The source collection is untouched too.
        let orders = seed.database("shop").collection::<Document>("orders");
        assert_eq!(orders.count_documents(doc! {}).await.unwrap(), 2);
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_unauthorized_command_maps_code() {
        let m = containers::mongo(MongoOpts {
            root: Some(("root", "root-pass")),
            ..MongoOpts::default()
        })
        .await;
        // No credential: the connection opens, the first real command is
        // refused (Unauthorized, code 13).
        let conn = connect(params(&m)).await.expect("anonymous connect");
        let api = docs_api(&conn);
        let err = api.list_databases().await.expect_err("listDatabases");
        assert_eq!(err.code, "mongo.unauthorized", "{err:?}");
        assert!(err.detail.is_some(), "the server's message: {err:?}");
        let err = api
            .find(
                &find_req(&target("shop", "orders"), ""),
                &ExecOptions::default(),
                &mut Collect::default(),
                "nc-unauth-1",
            )
            .await
            .expect_err("find");
        assert_eq!(err.code, "mongo.unauthorized", "{err:?}");
        conn.close().await;
    }
}

mod write {
    use super::read::{Collect, docs_api, find_req, insert, run, seed_client, target};
    use super::*;

    use bson::oid::ObjectId;
    use bson::{Bson, Document, RawDocumentBuf, doc};
    use nc_core::ExecOptions;
    use nc_core::document::{
        AggregateRequest, DocTarget, DocWrite, DocWriteResult, DocumentConnection, IndexInfo,
        IndexOptions,
    };
    use nc_driver_mongo::shell_json;
    use serde_json::{Value as Json, json};

    const FIXTURE: &str = include_str!("fixtures/shell_syntax.json");

    fn coll(client: &mongodb::Client, t: &DocTarget) -> mongodb::Collection<Document> {
        client.database(&t.database).collection(&t.collection)
    }

    /// The stored bytes of the document with `_id` `id`, read behind the
    /// driver's back.
    async fn stored_raw(client: &mongodb::Client, t: &DocTarget, id: Bson) -> RawDocumentBuf {
        client
            .database(&t.database)
            .collection::<RawDocumentBuf>(&t.collection)
            .find_one(doc! { "_id": id })
            .await
            .expect("find_one")
            .expect("the document exists")
    }

    /// The stored document with `_id` `id`, converted from its bytes element
    /// by element (serde would read a `{"$oid": …}` sub-document as an
    /// ObjectId).
    async fn stored(client: &mongodb::Client, t: &DocTarget, id: impl Into<Bson>) -> Document {
        Document::try_from(stored_raw(client, t, id.into()).await).expect("a document")
    }

    async fn stored_bytes(client: &mongodb::Client, t: &DocTarget, id: Bson) -> Vec<u8> {
        stored_raw(client, t, id).await.into_bytes()
    }

    /// `v` as the canonical Extended JSON text a `DocWrite` id is.
    fn id_text(v: impl Into<Bson>) -> String {
        shell_json::to_canonical(&v.into()).to_string()
    }

    fn keys(d: &Document) -> Vec<&str> {
        d.keys().map(String::as_str).collect()
    }

    async fn write_err(api: &dyn DocumentConnection, t: &DocTarget, op: &DocWrite) -> NcError {
        api.write(t, op).await.expect_err("the write is refused")
    }

    async fn index(api: &dyn DocumentConnection, t: &DocTarget, name: &str) -> Option<IndexInfo> {
        let indexes = api.list_indexes(t).await.expect("list_indexes");
        indexes.into_iter().find(|i| i.name == name)
    }

    #[tokio::test]
    async fn mongo_edit_document_then_verify_by_query() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        let oid = ObjectId::new();
        insert(
            &seed,
            &t,
            vec![doc! { "_id": oid, "name": "Ana", "qty": 5 }],
        )
        .await;

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let done = api
            .write(
                &t,
                &DocWrite::ReplaceById {
                    id: id_text(oid),
                    document: format!(
                        r#"{{_id: ObjectId("{oid}"), name: "Ana", qty: 6, note: "new"}}"#
                    ),
                    expected: None,
                },
            )
            .await
            .expect("replace");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 1
            }
        );

        let mut sink = Collect::default();
        api.find(
            &find_req(&t, &format!(r#"{{_id: ObjectId("{oid}")}}"#)),
            &ExecOptions::default(),
            &mut sink,
            "nc-edit-1",
        )
        .await
        .expect("find");
        assert_eq!(
            sink.docs(),
            [json!({
                "_id": {"$oid": oid.to_hex()},
                "name": "Ana",
                "qty": {"$numberInt": "6"},
                "note": "new",
            })]
        );
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_edit_unchanged_document_is_bson_identical() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "every_type");
        // One field per value of Task 11's fixture: every BSON type, with
        // the edge values (Int32 1 vs Double 1.0, Int64 beyond 2^53,
        // Decimal128 "0.1", dates before 1970 and with milliseconds, Binary
        // subtypes, keys with `.` and `$`, nested arrays, ...).
        let entries: Vec<Json> = serde_json::from_str(FIXTURE).expect("fixture");
        let oid = ObjectId::new();
        let mut original = doc! { "_id": oid };
        for (i, entry) in entries.iter().enumerate() {
            let value = shell_json::from_canonical(&entry["canonical"]).expect("fixture value");
            original.insert(format!("f{i}"), value);
        }
        original.insert("missing_vs_null", Bson::Null);
        assert!(
            shell_json::round_trips(&Bson::Document(original.clone())),
            "the fixture document is one the editor may save"
        );
        coll(&seed, &t)
            .insert_one(original.clone())
            .await
            .expect("insert the fixture document");
        let before = stored_bytes(&seed, &t, oid.into()).await;
        assert_eq!(
            before,
            bson::to_vec(&original).unwrap(),
            "the server stores the document as sent"
        );

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        // What the editor does: read the document, render it, save it.
        let mut sink = Collect::default();
        api.find(
            &find_req(&t, &format!(r#"{{_id: ObjectId("{oid}")}}"#)),
            &ExecOptions::default(),
            &mut sink,
            "nc-edit-2",
        )
        .await
        .expect("find");
        let canonical = sink.docs().pop().expect("the document");
        let text = api.render_document(&canonical).expect("render");
        let done = api
            .write(
                &t,
                &DocWrite::ReplaceById {
                    id: canonical["_id"].to_string(),
                    document: text,
                    expected: None,
                },
            )
            .await
            .expect("replace unchanged");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 0
            }
        );
        assert_eq!(stored_bytes(&seed, &t, oid.into()).await, before);
        conn.close().await;
    }

    const WRAPPED_HEX: &str = "65a1b2c3d4e5f60718293a4b";

    /// Stores, with the plain client and byte for byte, two documents with a
    /// sub-document shaped like an Extended JSON wrapper: exactly one
    /// (`v: {"$oid": …}`) and with the wrapper key among others
    /// (`w: {a: 1, "$oid": …, b: 2}`). Returns them with their bytes.
    async fn store_wrapper_shaped(
        seed: &mongodb::Client,
        t: &DocTarget,
    ) -> Vec<(ObjectId, RawDocumentBuf)> {
        let docs = [
            doc! { "_id": ObjectId::new(), "v": { "$oid": WRAPPED_HEX }, "n": 1 },
            doc! { "_id": ObjectId::new(), "w": { "a": 1, "$oid": WRAPPED_HEX, "b": 2 }, "n": 1 },
        ];
        let raws: Vec<RawDocumentBuf> = docs
            .iter()
            .map(|d| RawDocumentBuf::from_document(d).unwrap())
            .collect();
        seed.database(&t.database)
            .collection::<RawDocumentBuf>(&t.collection)
            .insert_many(raws.clone())
            .await
            .expect("insert");
        let mut out = Vec::new();
        for (d, raw) in docs.iter().zip(raws) {
            let oid = d.get_object_id("_id").unwrap();
            assert_eq!(
                stored_bytes(seed, t, oid.into()).await,
                raw.as_bytes(),
                "stored as sent"
            );
            out.push((oid, raw));
        }
        out
    }

    /// The canonical Extended JSON the driver streams for `_id` `oid`, by
    /// `find` and by `aggregate`.
    async fn driver_reads(api: &dyn DocumentConnection, t: &DocTarget, oid: ObjectId) -> [Json; 2] {
        let mut found = Collect::default();
        api.find(
            &find_req(t, &format!(r#"{{_id: ObjectId("{oid}")}}"#)),
            &ExecOptions::default(),
            &mut found,
            "nc-wrap-find",
        )
        .await
        .expect("find");
        let mut aggregated = Collect::default();
        let agg = AggregateRequest {
            target: t.clone(),
            pipeline: format!(r#"[{{$match: {{_id: ObjectId("{oid}")}}}}]"#),
        };
        api.aggregate(
            &agg,
            &ExecOptions::default(),
            &mut aggregated,
            "nc-wrap-agg",
        )
        .await
        .expect("aggregate");
        let one = |sink: Collect| {
            let mut docs = sink.docs();
            assert_eq!(docs.len(), 1, "{docs:?}");
            docs.pop().unwrap()
        };
        [one(found), one(aggregated)]
    }

    /// A sub-document holding an Extended JSON wrapper key is read with
    /// every key, by `find` and `aggregate` alike: what the driver streams
    /// is the canonical Extended JSON of the stored bytes (converted
    /// element by element). That text alone cannot tell `{"$oid": …}` from
    /// an ObjectId: the inherent Extended JSON ambiguity.
    #[tokio::test]
    async fn mongo_wrapper_shaped_subdocuments_read_with_every_key() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "wrappers");
        let stored_docs = store_wrapper_shaped(&seed, &t).await;
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        for (oid, raw) in &stored_docs {
            let doc = Document::try_from(raw.clone()).unwrap();
            let expected = shell_json::to_canonical(&Bson::Document(doc));
            let [found, aggregated] = driver_reads(api, &t, *oid).await;
            assert_eq!(found, expected);
            assert_eq!(aggregated, expected);
        }
        let [found, _] = driver_reads(api, &t, stored_docs[1].0).await;
        assert_eq!(
            found["w"],
            json!({"a": {"$numberInt": "1"}, "$oid": WRAPPED_HEX, "b": {"$numberInt": "2"}}),
            "every key of the mixed sub-document is kept"
        );
        let [found, _] = driver_reads(api, &t, stored_docs[0].0).await;
        assert_eq!(found["v"], json!({"$oid": WRAPPED_HEX}));
        conn.close().await;
    }

    /// Replacing such a document from its text would change it (the
    /// sub-document would come back as an ObjectId, or lose keys), so the
    /// driver refuses it and writes nothing; `SetFields` still edits its
    /// other fields and leaves the sub-document byte-identical.
    #[tokio::test]
    async fn mongo_wrapper_shaped_document_is_not_replaced_but_fields_are_set() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "wrappers");
        let stored_docs = store_wrapper_shaped(&seed, &t).await;
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        for ((oid, raw), key) in stored_docs.iter().zip(["v", "w"]) {
            let [found, _] = driver_reads(api, &t, *oid).await;
            // The text of the document. `v` renders (and reads back as an
            // ObjectId); `w` streams as Extended JSON that does not read
            // back at all (a wrapper key beside other keys), so its text is
            // the stored document formatted directly (it does not parse).
            let text = if key == "v" {
                api.render_document(&found).expect("render")
            } else {
                let err = api.render_document(&found).expect_err("not Extended JSON");
                assert_eq!(err.code, codes::MONGO_JSON_INVALID);
                let doc = Document::try_from(raw.clone()).unwrap();
                shell_json::format(&Bson::Document(doc), true)
            };
            let err = write_err(
                api,
                &t,
                &DocWrite::ReplaceById {
                    id: found["_id"].to_string(),
                    document: text,
                    expected: None,
                },
            )
            .await;
            assert_eq!(
                err.code,
                codes::MONGO_DOCUMENT_NOT_EDITABLE,
                "{key}: {err:?}"
            );
            assert_eq!(
                stored_bytes(&seed, &t, (*oid).into()).await,
                raw.as_bytes(),
                "{key}: nothing written"
            );

            let done = api
                .write(
                    &t,
                    &DocWrite::SetFields {
                        id: found["_id"].to_string(),
                        set: vec![("n".into(), "2".into())],
                        unset: vec![],
                    },
                )
                .await
                .expect("set another field");
            assert_eq!(
                done,
                DocWriteResult::Updated {
                    matched: 1,
                    modified: 1
                }
            );
            let after = stored_raw(&seed, &t, (*oid).into()).await;
            assert_eq!(after.get_i32("n"), Ok(2), "{key}");
            assert_eq!(
                after.get_document(key).unwrap().as_bytes(),
                raw.get_document(key).unwrap().as_bytes(),
                "{key}: the sub-document is untouched"
            );
        }
        conn.close().await;
    }

    /// Stored documents whose text form cannot write them back byte for
    /// byte: duplicate keys (collapsed to the last value when decoded),
    /// a NaN with a payload (the text reads back as the canonical NaN), and
    /// an array with non-sequential keys (renumbered when encoded).
    #[tokio::test]
    async fn mongo_documents_not_round_trippable_are_refused_for_what_they_are() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "odd");
        let raw_coll = seed
            .database(&t.database)
            .collection::<RawDocumentBuf>(&t.collection);

        let dup = ObjectId::new();
        let mut nested = RawDocumentBuf::new();
        nested.append("x", 1);
        nested.append("x", 2);
        let mut dup_nested = RawDocumentBuf::new();
        let dup_nested_id = ObjectId::new();
        dup_nested.append("_id", dup_nested_id);
        dup_nested.append("sub", nested);
        dup_nested.append("n", 1);
        let mut dup_doc = RawDocumentBuf::new();
        dup_doc.append("_id", dup);
        dup_doc.append("a", 1);
        dup_doc.append("b", 2);
        dup_doc.append("a", 3);
        let nan = ObjectId::new();
        let mut nan_doc = RawDocumentBuf::new();
        nan_doc.append("_id", nan);
        nan_doc.append("x", f64::from_bits(0x7ff8_0000_0000_0001));
        nan_doc.append("n", 1);
        let arr = ObjectId::new();
        // `list` written as a sub-document `{"1": 1, "0": 2}`, then its
        // element type turned into an array: keys "1", "0" instead of "0", "1".
        let mut list = RawDocumentBuf::new();
        list.append("1", 1);
        list.append("0", 2);
        let mut arr_doc = RawDocumentBuf::new();
        arr_doc.append("_id", arr);
        arr_doc.append("list", list);
        arr_doc.append("n", 1);
        let mut bytes = arr_doc.into_bytes();
        let at = bytes
            .windows(6)
            .position(|w| w == b"\x03list\x00")
            .expect("the list element");
        bytes[at] = 0x04;
        let arr_doc = RawDocumentBuf::from_bytes(bytes).unwrap();
        assert_eq!(arr_doc.get_array("list").unwrap().into_iter().count(), 2);
        for d in [&dup_doc, &dup_nested, &nan_doc, &arr_doc] {
            raw_coll.insert_one(d.clone()).await.expect("insert raw");
            let id = d
                .get("_id")
                .unwrap()
                .unwrap()
                .to_raw_bson()
                .try_into()
                .unwrap();
            assert_eq!(
                stored_bytes(&seed, &t, id).await,
                d.as_bytes(),
                "stored as sent"
            );
        }

        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        for (oid, raw, reason) in [
            (dup, &dup_doc, "duplicate_keys"),
            (dup_nested_id, &dup_nested, "duplicate_keys"),
            (nan, &nan_doc, "not_round_trippable"),
            (arr, &arr_doc, "not_round_trippable"),
        ] {
            // The text the editor gets: the decoded document, formatted.
            let decoded = Document::try_from(raw.clone()).unwrap();
            let text = shell_json::format(&Bson::Document(decoded), true);
            // Saved unchanged, with the editor's snapshot or without one:
            // refused as not editable as text, not as "changed meanwhile".
            for expected in [Some(text.clone()), None] {
                let err = write_err(
                    api,
                    &t,
                    &DocWrite::ReplaceById {
                        id: id_text(oid),
                        document: text.clone(),
                        expected,
                    },
                )
                .await;
                assert_eq!(
                    err.code,
                    codes::MONGO_DOCUMENT_NOT_EDITABLE,
                    "{reason}: {err:?}"
                );
                assert_eq!(err.params["reason"], reason, "{err:?}");
            }
            assert_eq!(
                stored_bytes(&seed, &t, oid.into()).await,
                raw.as_bytes(),
                "{reason}: nothing written"
            );

            let set_n = DocWrite::SetFields {
                id: id_text(oid),
                set: vec![("n".into(), "2".into())],
                unset: vec![],
            };
            if reason == "duplicate_keys" {
                // What `$set` does to a document with repeated names is
                // undefined: refused too.
                let err = write_err(api, &t, &set_n).await;
                assert_eq!(err.code, codes::MONGO_DOCUMENT_NOT_EDITABLE, "{err:?}");
                assert_eq!(err.params["reason"], "duplicate_keys", "{err:?}");
                assert_eq!(stored_bytes(&seed, &t, oid.into()).await, raw.as_bytes());
            } else {
                // The other fields can still be set one by one; the odd
                // value is left exactly as stored.
                api.write(&t, &set_n).await.expect("set another field");
                let after = stored_raw(&seed, &t, oid.into()).await;
                assert_eq!(after.get_i32("n"), Ok(2), "{reason}");
                if oid == nan {
                    assert_eq!(after.get_f64("x").unwrap().to_bits(), 0x7ff8_0000_0000_0001);
                } else {
                    assert_eq!(
                        after.get_array("list").unwrap().as_bytes(),
                        raw.get_array("list").unwrap().as_bytes(),
                        "untouched"
                    );
                }
            }
        }
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_set_fields_and_unset() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        let original = doc! {
            "_id": 1,
            "a": { "b": 1, "c": 2 },
            "keep": "x",
            "drop": true,
        };
        insert(&seed, &t, vec![original.clone()]).await;
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);

        let set = |set: &[(&str, &str)], unset: &[&str]| DocWrite::SetFields {
            id: id_text(1),
            set: set
                .iter()
                .map(|(p, v)| ((*p).to_owned(), (*v).to_owned()))
                .collect(),
            unset: unset.iter().map(|p| (*p).to_owned()).collect(),
        };
        let done = api
            .write(
                &t,
                &set(
                    &[("a.b", "NumberLong(5)"), ("new", "{x: [1, 'y']}")],
                    &["drop", "a.c"],
                ),
            )
            .await
            .expect("set and unset");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 1
            }
        );
        let doc = stored(&seed, &t, 1).await;
        assert_eq!(
            doc,
            doc! { "_id": 1, "a": { "b": 5_i64 }, "keep": "x", "new": { "x": [1, "y"] } }
        );
        assert_eq!(keys(&doc), ["_id", "a", "keep", "new"]);

        // Setting the value a field already holds matches but modifies nothing.
        let done = api
            .write(&t, &set(&[("keep", "'x'")], &[]))
            .await
            .expect("same value");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 0
            }
        );

        // Nothing to change, or a path that addresses no field: refused
        // before anything is sent.
        let err = write_err(api, &t, &set(&[], &[])).await;
        assert_eq!(err.code, codes::EDIT_NO_CHANGES, "{err:?}");
        for path in ["", "a..b", ".a", "a.", "$x", "a.$b", "a.$[]"] {
            let err = write_err(api, &t, &set(&[(path, "1")], &[])).await;
            assert_eq!(err.code, codes::MONGO_JSON_INVALID, "set {path:?}: {err:?}");
            let err = write_err(api, &t, &set(&[], &[path])).await;
            assert_eq!(
                err.code,
                codes::MONGO_JSON_INVALID,
                "unset {path:?}: {err:?}"
            );
        }
        let err = write_err(api, &t, &set(&[("a", "{x: }")], &[])).await;
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        assert_eq!(err.params["what"], "value");
        assert_eq!(
            stored(&seed, &t, 1).await,
            doc! { "_id": 1, "a": { "b": 5_i64 }, "keep": "x", "new": { "x": [1, "y"] } }
        );

        // An id no document has: nothing matched.
        let missing = DocWrite::SetFields {
            id: id_text(2),
            set: vec![("a".into(), "1".into())],
            unset: vec![],
        };
        let err = write_err(api, &t, &missing).await;
        assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH, "{err:?}");
        assert_eq!(err.params["expected"], "1");
        assert_eq!(err.params["actual"], "0");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_replace_keeps_dotted_and_dollar_keys() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "odd_keys");
        let oid = ObjectId::new();
        coll(&seed, &t)
            .insert_one(doc! { "_id": oid, "a.b": 1, "$x": 2 })
            .await
            .expect("insert");
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let done = api
            .write(
                &t,
                &DocWrite::ReplaceById {
                    id: id_text(oid),
                    document: format!(r#"{{_id: ObjectId("{oid}"), "a.b": 3, $x: 2}}"#),
                    expected: None,
                },
            )
            .await
            .expect("replace");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 1
            }
        );
        let doc = stored(&seed, &t, oid).await;
        assert_eq!(doc.get("a.b"), Some(&Bson::Int32(3)));
        assert!(doc.get("a").is_none(), "no nested a.b: {doc:?}");
        assert_eq!(doc.get("$x"), Some(&Bson::Int32(2)));
        assert_eq!(keys(&doc), ["_id", "a.b", "$x"]);

        // Without `_id` in the text the document keeps its own, even when
        // its first key starts with `$`.
        api.write(
            &t,
            &DocWrite::ReplaceById {
                id: id_text(oid),
                document: r#"{$x: 4, "a.b": 5}"#.into(),
                expected: None,
            },
        )
        .await
        .expect("replace without _id");
        let doc = stored(&seed, &t, oid).await;
        assert_eq!(doc, doc! { "_id": oid, "$x": 4, "a.b": 5 });
        assert_eq!(keys(&doc), ["_id", "$x", "a.b"]);
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_replace_with_expected_never_reverts_a_concurrent_change() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "guarded");
        let oid = ObjectId::new();
        coll(&seed, &t)
            .insert_one(
                doc! { "_id": oid, "a.b": 1, "b": "old", "n": 1_i32, "nested": { "x": [1, 2] } },
            )
            .await
            .expect("insert");
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let snapshot = |d: Document| shell_json::to_canonical(&Bson::Document(d)).to_string();
        let replace = |document: String, expected: Option<String>| DocWrite::ReplaceById {
            id: id_text(oid),
            document,
            expected,
        };
        let edited = |d: &Document, key: &str, v: Bson| {
            let mut d = d.clone();
            d.insert(key, v);
            shell_json::format(&Bson::Document(d), true)
        };

        // The edit starts from this document; another client then changes `b`.
        let loaded = stored(&seed, &t, oid).await;
        coll(&seed, &t)
            .update_one(doc! { "_id": oid }, doc! { "$set": { "b": "other" } })
            .await
            .expect("concurrent update");
        let err = write_err(
            api,
            &t,
            &replace(
                edited(&loaded, "a.b", Bson::Int32(2)),
                Some(snapshot(loaded.clone())),
            ),
        )
        .await;
        assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH, "{err:?}");
        assert_eq!(err.params["actual"], "0");
        let now = stored(&seed, &t, oid).await;
        assert_eq!(
            now.get_str("b"),
            Ok("other"),
            "the other client's change stays"
        );
        assert_eq!(now.get("a.b"), Some(&Bson::Int32(1)));

        // A change of type only (Int32 1 → Double 1.0, numerically equal) is a change too.
        let loaded = stored(&seed, &t, oid).await;
        coll(&seed, &t)
            .update_one(doc! { "_id": oid }, doc! { "$set": { "n": 1.0_f64 } })
            .await
            .expect("concurrent type change");
        let err = write_err(
            api,
            &t,
            &replace(
                edited(&loaded, "a.b", Bson::Int32(2)),
                Some(snapshot(loaded)),
            ),
        )
        .await;
        assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH, "{err:?}");
        assert_eq!(
            stored(&seed, &t, oid).await.get("n"),
            Some(&Bson::Double(1.0))
        );

        // So is the same fields in another order.
        let loaded = stored(&seed, &t, oid).await;
        let mut reordered = doc! { "_id": oid };
        let fields: Vec<(&String, &Bson)> = loaded.iter().filter(|(k, _)| *k != "_id").collect();
        for (k, v) in fields.into_iter().rev() {
            reordered.insert(k.clone(), v.clone());
        }
        coll(&seed, &t)
            .replace_one(doc! { "_id": oid }, reordered.clone())
            .await
            .expect("concurrent reorder");
        let err = write_err(
            api,
            &t,
            &replace(
                edited(&loaded, "a.b", Bson::Int32(2)),
                Some(snapshot(loaded)),
            ),
        )
        .await;
        assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH, "{err:?}");
        assert_eq!(keys(&stored(&seed, &t, oid).await), keys(&reordered));

        // Unchanged since it was loaded: saved as before (an unchanged text modifies nothing).
        let loaded = stored(&seed, &t, oid).await;
        let unchanged = shell_json::format(&Bson::Document(loaded.clone()), true);
        let done = api
            .write(&t, &replace(unchanged, Some(snapshot(loaded.clone()))))
            .await
            .expect("unchanged");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 0
            }
        );
        let done = api
            .write(
                &t,
                &replace(
                    edited(&loaded, "a.b", Bson::Int32(3)),
                    Some(snapshot(loaded)),
                ),
            )
            .await
            .expect("guarded replace");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 1
            }
        );
        assert_eq!(
            stored(&seed, &t, oid).await.get("a.b"),
            Some(&Bson::Int32(3))
        );

        // The snapshot may also be the editor's shell-JSON text of the document.
        let loaded = stored(&seed, &t, oid).await;
        let as_text = shell_json::format(&Bson::Document(loaded.clone()), true);
        let done = api
            .write(
                &t,
                &replace(
                    edited(&loaded, "a.b", Bson::Int32(5)),
                    Some(as_text.clone()),
                ),
            )
            .await
            .expect("replace guarded by text");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 1
            }
        );
        // That text is stale now (a.b is 5).
        let err = write_err(
            api,
            &t,
            &replace(edited(&loaded, "a.b", Bson::Int32(6)), Some(as_text)),
        )
        .await;
        assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH, "{err:?}");
        assert_eq!(
            stored(&seed, &t, oid).await.get("a.b"),
            Some(&Bson::Int32(5))
        );

        // A snapshot that is not a document is refused before anything is written.
        let err = write_err(api, &t, &replace("{}".into(), Some("[1]".into()))).await;
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");

        // Without `expected`, the old behaviour: the replacement is written whatever changed meanwhile.
        let loaded = stored(&seed, &t, oid).await;
        coll(&seed, &t)
            .update_one(doc! { "_id": oid }, doc! { "$set": { "b": "third" } })
            .await
            .expect("concurrent update");
        let done = api
            .write(&t, &replace(edited(&loaded, "a.b", Bson::Int32(4)), None))
            .await
            .expect("unguarded");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 1
            }
        );
        assert_eq!(stored(&seed, &t, oid).await.get_str("b"), Ok("other"));
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_replace_guard_is_exact_whatever_the_collation_or_type() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "people_ci");
        // The collection's default collation ignores case (strength 2).
        seed.database(&t.database)
            .create_collection(&t.collection)
            .collation(
                mongodb::options::Collation::builder()
                    .locale("en")
                    .strength(mongodb::options::CollationStrength::Secondary)
                    .build(),
            )
            .await
            .expect("create collection");
        let dec = |s: &str| Bson::Decimal128(s.parse::<bson::Decimal128>().expect("decimal"));
        let oid = ObjectId::new();
        coll(&seed, &t)
            .insert_one(doc! { "_id": oid, "name": "bob", "n": 1_i32, "d": dec("1.0"), "z": -0.0_f64, "w": 2_i64 })
            .await
            .expect("insert");
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);
        let snapshot =
            |d: &Document| shell_json::to_canonical(&Bson::Document(d.clone())).to_string();
        let edit = |loaded: &Document| {
            let mut d = loaded.clone();
            d.insert("note", "edited");
            DocWrite::ReplaceById {
                id: id_text(oid),
                document: shell_json::format(&Bson::Document(d), true),
                expected: Some(snapshot(loaded)),
            }
        };

        // Each change another client makes, invisible to `$eq` (collation,
        // numeric equality, decimal scale, signed zero): the stale snapshot is refused.
        let mut reverted = Vec::new();
        for (field, now) in [
            ("name", Bson::String("Bob".into())),
            ("n", Bson::Int64(1)),
            ("d", dec("1.00")),
            ("z", Bson::Double(0.0)),
            ("w", Bson::Double(2.0)),
        ] {
            let loaded = stored(&seed, &t, oid).await;
            coll(&seed, &t)
                .update_one(doc! { "_id": oid }, doc! { "$set": { field: now.clone() } })
                .await
                .expect("concurrent change");
            let changed = stored(&seed, &t, oid).await;
            match api.write(&t, &edit(&loaded)).await {
                Err(err) => {
                    assert_eq!(
                        err.code,
                        codes::EDIT_AFFECTED_ROWS_MISMATCH,
                        "{field}: {err:?}"
                    );
                    assert_eq!(err.params["actual"], "0", "{field}");
                    let after = stored_bytes(&seed, &t, Bson::ObjectId(oid)).await;
                    assert_eq!(
                        after,
                        bson::to_vec(&changed).expect("bytes"),
                        "{field}: the other client's change stays"
                    );
                }
                Ok(done) => {
                    reverted.push(format!("{field}: {done:?}"));
                    // Put the other client's value back for the next case.
                    coll(&seed, &t)
                        .replace_one(doc! { "_id": oid }, changed)
                        .await
                        .expect("restore");
                }
            }
        }
        assert!(
            reverted.is_empty(),
            "stale snapshots that were written: {reverted:?}"
        );

        // Unchanged since it was loaded: saved as before.
        let loaded = stored(&seed, &t, oid).await;
        let unchanged = DocWrite::ReplaceById {
            id: id_text(oid),
            document: shell_json::format(&Bson::Document(loaded.clone()), true),
            expected: Some(snapshot(&loaded)),
        };
        let done = api.write(&t, &unchanged).await.expect("unchanged");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 0
            }
        );
        let done = api.write(&t, &edit(&loaded)).await.expect("guarded edit");
        assert_eq!(
            done,
            DocWriteResult::Updated {
                matched: 1,
                modified: 1
            }
        );
        assert_eq!(stored(&seed, &t, oid).await.get_str("note"), Ok("edited"));
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_replace_missing_id_reports_mismatch() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        insert(&seed, &t, vec![doc! { "_id": 1, "v": "one" }]).await;
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);

        let absent = ObjectId::new();
        let err = write_err(
            api,
            &t,
            &DocWrite::ReplaceById {
                id: id_text(absent),
                document: "{v: 'x'}".into(),
                expected: None,
            },
        )
        .await;
        assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH, "{err:?}");
        assert_eq!(err.params["expected"], "1");
        assert_eq!(err.params["actual"], "0");

        // Ids are exact BSON values: NumberLong(1) and 1.0 are not the
        // document whose `_id` is the Int32 1 (the server alone would match
        // it numerically).
        for id in [Bson::Int64(1), Bson::Double(1.0)] {
            let err = write_err(
                api,
                &t,
                &DocWrite::ReplaceById {
                    id: id_text(id.clone()),
                    document: "{v: 'x'}".into(),
                    expected: None,
                },
            )
            .await;
            assert_eq!(
                err.code,
                codes::EDIT_AFFECTED_ROWS_MISMATCH,
                "{id}: {err:?}"
            );
            assert_eq!(err.params["actual"], "0");
        }
        let doc = stored(&seed, &t, 1).await;
        assert_eq!(doc, doc! { "_id": 1, "v": "one" });
        assert_eq!(doc.get("_id"), Some(&Bson::Int32(1)));
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_replace_changing_id_refused() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        let oid = ObjectId::new();
        insert(
            &seed,
            &t,
            vec![
                doc! { "_id": oid, "v": "oid" },
                doc! { "_id": 1, "v": "int" },
                doc! { "_id": { "a": 1, "b": 2 }, "v": "doc" },
            ],
        )
        .await;
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);

        let other = ObjectId::new();
        let cases = [
            (
                id_text(oid),
                format!(r#"{{_id: ObjectId("{other}"), v: "x"}}"#),
            ),
            // Same number, another type.
            (id_text(1), r#"{_id: NumberLong(1), v: "x"}"#.to_owned()),
            (id_text(1), r#"{_id: 1.0, v: "x"}"#.to_owned()),
            // Same fields, another order.
            (
                id_text(doc! { "a": 1, "b": 2 }),
                r#"{_id: {b: 2, a: 1}, v: "x"}"#.to_owned(),
            ),
        ];
        for (id, document) in cases {
            let err = write_err(
                api,
                &t,
                &DocWrite::ReplaceById {
                    id,
                    document,
                    expected: None,
                },
            )
            .await;
            assert_eq!(err.code, codes::MONGO_ID_CHANGED, "{err:?}");
        }
        assert_eq!(stored(&seed, &t, oid).await.get_str("v"), Ok("oid"));
        assert_eq!(stored(&seed, &t, 1).await.get_str("v"), Ok("int"));
        assert_eq!(
            stored(&seed, &t, doc! { "a": 1, "b": 2 })
                .await
                .get_str("v"),
            Ok("doc")
        );

        // Bad texts are refused before anything is written.
        let err = write_err(
            api,
            &t,
            &DocWrite::ReplaceById {
                id: "{\"$oid\": ".into(),
                document: "{}".into(),
                expected: None,
            },
        )
        .await;
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        assert_eq!(err.params["what"], "value");
        let err = write_err(
            api,
            &t,
            &DocWrite::ReplaceById {
                id: id_text(1),
                document: "[1]".into(),
                expected: None,
            },
        )
        .await;
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        assert_eq!(err.params["what"], "document");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_insert_and_delete_by_ids() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);

        let insert = |documents: &str| DocWrite::Insert {
            documents: documents.into(),
        };
        let done = api
            .write(&t, &insert("{_id: 1, a: NumberLong(1)}"))
            .await
            .expect("insert one");
        assert_eq!(done, DocWriteResult::Inserted { count: 1 });
        let done = api
            .write(&t, &insert("[{_id: 2}, {_id: 3}, {a: 'no id'}]"))
            .await
            .expect("insert many");
        assert_eq!(done, DocWriteResult::Inserted { count: 3 });
        assert_eq!(api.count(&t, "").await.unwrap(), 4);
        assert_eq!(stored(&seed, &t, 1).await, doc! { "_id": 1, "a": 1_i64 });
        let generated = coll(&seed, &t)
            .find_one(doc! { "a": "no id" })
            .await
            .unwrap()
            .expect("inserted");
        assert!(generated.get_object_id("_id").is_ok(), "{generated:?}");

        // A duplicate `_id` is the server's error; bad text is refused
        // before anything is sent.
        let err = write_err(api, &t, &insert("{_id: 1}")).await;
        assert_eq!(err.code, codes::DB_SERVER_ERROR, "{err:?}");
        assert_eq!(err.params["code"], "11000", "{err:?}");
        let err = write_err(api, &t, &insert("[{a: 1}, 2]")).await;
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        assert_eq!(err.params["what"], "documents");
        assert_eq!(api.count(&t, "").await.unwrap(), 4);

        // Deleting reports how many went; an id already gone is not an
        // error (the engine warns), and ids are exact values.
        let done = api
            .write(
                &t,
                &DocWrite::DeleteByIds {
                    ids: vec![id_text(1), id_text(2), id_text(99)],
                },
            )
            .await
            .expect("delete");
        assert_eq!(done, DocWriteResult::Deleted { count: 2 });
        assert_eq!(api.count(&t, "").await.unwrap(), 2);
        let done = api
            .write(
                &t,
                &DocWrite::DeleteByIds {
                    ids: vec![id_text(generated.get_object_id("_id").unwrap())],
                },
            )
            .await
            .expect("delete by ObjectId");
        assert_eq!(done, DocWriteResult::Deleted { count: 1 });
        assert_eq!(api.count(&t, "").await.unwrap(), 1);
        assert_eq!(stored(&seed, &t, 3).await, doc! { "_id": 3 });
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_create_and_drop_index() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "users");
        insert(&seed, &t, vec![doc! { "email": "a@x", "createdAt": 1 }]).await;
        let conn = connect(params(&m)).await.expect("connect");
        let api = docs_api(&conn);

        let create = |keys: &str, options: IndexOptions| DocWrite::CreateIndex {
            keys: keys.into(),
            options,
        };
        let done = api
            .write(
                &t,
                &create(
                    "{email: 1}",
                    IndexOptions {
                        unique: true,
                        ..IndexOptions::default()
                    },
                ),
            )
            .await
            .expect("unique index");
        assert_eq!(
            done,
            DocWriteResult::IndexCreated {
                name: "email_1".into()
            }
        );
        let done = api
            .write(
                &t,
                &create(
                    "{createdAt: 1}",
                    IndexOptions {
                        name: Some("ttl_created".into()),
                        ttl_secs: Some(3600),
                        ..IndexOptions::default()
                    },
                ),
            )
            .await
            .expect("TTL index");
        assert_eq!(
            done,
            DocWriteResult::IndexCreated {
                name: "ttl_created".into()
            }
        );
        let done = api
            .write(
                &t,
                &create(
                    "{nick: 1, age: -1}",
                    IndexOptions {
                        sparse: true,
                        ..IndexOptions::default()
                    },
                ),
            )
            .await
            .expect("sparse index");
        assert_eq!(
            done,
            DocWriteResult::IndexCreated {
                name: "nick_1_age_-1".into()
            }
        );

        let email = index(api, &t, "email_1").await.expect("email_1 listed");
        assert!(email.unique && !email.sparse && email.ttl_secs.is_none());
        let ttl = index(api, &t, "ttl_created").await.expect("TTL listed");
        assert_eq!(ttl.ttl_secs, Some(3600));
        assert!(!ttl.unique);
        let nick = index(api, &t, "nick_1_age_-1")
            .await
            .expect("sparse listed");
        assert!(nick.sparse && !nick.unique);
        // The unique index is enforced.
        let err = write_err(
            api,
            &t,
            &DocWrite::Insert {
                documents: "{email: 'a@x'}".into(),
            },
        )
        .await;
        assert_eq!(err.params["code"], "11000", "{err:?}");

        let drop = |name: &str| DocWrite::DropIndex { name: name.into() };
        let err = write_err(api, &t, &drop("_id_")).await;
        assert_eq!(err.code, codes::MONGO_CANNOT_DROP_ID_INDEX, "{err:?}");
        assert!(index(api, &t, "_id_").await.is_some());
        let done = api.write(&t, &drop("email_1")).await.expect("drop");
        assert_eq!(done, DocWriteResult::IndexDropped);
        assert!(index(api, &t, "email_1").await.is_none());
        let err = write_err(api, &t, &drop("email_1")).await;
        assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{err:?}");
        assert_eq!(err.params["name"], "email_1");

        let err = write_err(api, &t, &create("{a: }", IndexOptions::default())).await;
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{err:?}");
        assert_eq!(err.params["what"], "index_keys");
        conn.close().await;
    }

    #[tokio::test]
    async fn mongo_read_only_driver_refuses_writes_and_merge() {
        let m = containers::mongo(MongoOpts::default()).await;
        let seed = seed_client(&m).await;
        let t = target("shop", "orders");
        insert(&seed, &t, vec![doc! { "_id": 1, "v": 1 }]).await;
        run(
            &seed,
            "shop",
            doc! { "createIndexes": "orders", "indexes": [{ "key": { "v": 1 }, "name": "v_1" }] },
        )
        .await;
        // Every command on `shop` lands in system.profile.
        run(&seed, "shop", doc! { "profile": 2 }).await;

        let mut p = params(&m);
        p.config.read_only = true;
        let conn = connect(p).await.expect("connect read-only");
        let api = docs_api(&conn);

        let writes = [
            DocWrite::Insert {
                documents: "{_id: 2}".into(),
            },
            DocWrite::ReplaceById {
                id: id_text(1),
                document: "{v: 2}".into(),
                expected: None,
            },
            DocWrite::SetFields {
                id: id_text(1),
                set: vec![("v".into(), "2".into())],
                unset: vec![],
            },
            DocWrite::DeleteByIds {
                ids: vec![id_text(1)],
            },
            DocWrite::CreateIndex {
                keys: "{w: 1}".into(),
                options: IndexOptions::default(),
            },
            DocWrite::DropIndex { name: "v_1".into() },
            // Refused before the text is even read.
            DocWrite::Insert {
                documents: "not json".into(),
            },
        ];
        for op in &writes {
            let err = write_err(api, &t, op).await;
            assert_eq!(err.code, codes::SAFETY_READ_ONLY_BLOCKED, "{op:?}: {err:?}");
        }
        let merge = AggregateRequest {
            target: t.clone(),
            pipeline: r#"[{$merge: {into: "x"}}]"#.into(),
        };
        let err = api
            .aggregate(
                &merge,
                &ExecOptions::default(),
                &mut Collect::default(),
                "nc-ro-w-1",
            )
            .await
            .expect_err("$merge on a read-only connection");
        assert_eq!(err.code, codes::SAFETY_READ_ONLY_BLOCKED, "{err:?}");

        // Nothing reached the server: no profiled write, index command or
        // aggregate (checked first, before this test's own reads), no
        // collection `x`, the data and the indexes untouched.
        let profile = seed
            .database("shop")
            .collection::<Document>("system.profile");
        let sent = doc! { "$or": [
            { "op": { "$in": ["insert", "update", "remove"] } },
            { "command.createIndexes": { "$exists": true } },
            { "command.dropIndexes": { "$exists": true } },
            { "command.aggregate": "orders" },
        ] };
        assert_eq!(profile.count_documents(sent).await.unwrap(), 0);
        let names = seed.database("shop").list_collection_names().await.unwrap();
        assert!(!names.iter().any(|n| n == "x"), "{names:?}");
        assert_eq!(stored(&seed, &t, 1).await, doc! { "_id": 1, "v": 1 });
        let ids = coll(&seed, &t).distinct("_id", doc! {}).await.unwrap();
        assert_eq!(ids, [Bson::Int32(1)]);
        let index_names: Vec<String> = api
            .list_indexes(&t)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(index_names, ["_id_", "v_1"]);
        conn.close().await;

        // Control: the same write on a writable connection reaches the
        // profiler.
        let rw = connect(params(&m)).await.expect("connect");
        docs_api(&rw)
            .write(&t, &writes[0])
            .await
            .expect("insert on a writable connection");
        let inserts = doc! { "op": "insert", "ns": "shop.orders" };
        assert_eq!(profile.count_documents(inserts).await.unwrap(), 1);
        rw.close().await;
    }
}
