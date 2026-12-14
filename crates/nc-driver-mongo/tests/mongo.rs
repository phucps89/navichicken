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
    struct Collect {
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
        fn docs(&self) -> Vec<Json> {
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
    async fn seed_client(m: &TestMongo) -> mongodb::Client {
        mongodb::Client::with_uri_str(format!(
            "mongodb://{}:{}/?directConnection=true",
            m.host, m.port
        ))
        .await
        .expect("seed client")
    }

    async fn insert(client: &mongodb::Client, t: &DocTarget, docs: Vec<Document>) {
        client
            .database(&t.database)
            .collection::<Document>(&t.collection)
            .insert_many(docs)
            .await
            .expect("insert");
    }

    async fn run(client: &mongodb::Client, db: &str, cmd: Document) -> Document {
        client.database(db).run_command(cmd).await.expect("command")
    }

    fn target(db: &str, coll: &str) -> DocTarget {
        DocTarget {
            database: db.into(),
            collection: coll.into(),
        }
    }

    fn find_req(t: &DocTarget, filter: &str) -> FindRequest {
        FindRequest {
            target: t.clone(),
            filter: filter.into(),
            projection: String::new(),
            sort: String::new(),
            skip: 0,
            limit: None,
        }
    }

    fn docs_api(c: &MongoConnection) -> &dyn DocumentConnection {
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
