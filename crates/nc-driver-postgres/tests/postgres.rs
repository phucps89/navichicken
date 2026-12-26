//! Integration tests against real PostgreSQL servers (16 and 12).
//! Run with `cargo test -p nc-driver-postgres --features integration` (needs
//! Docker; the tunnel test also needs `scripts/build-test-images.sh`).
#![cfg(feature = "integration")]

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::NaiveDateTime;
use nc_core::ddl::{
    DdlFailure, DdlOptions, DdlStatement, Impact, LockMode, ServerVersion, SqlProduct,
};
use nc_core::model::{
    Check, Column, ColumnDefault, ElementId, FkAction, ForeignKey, GeneratedColumn, IdentityKind,
    InboundForeignKey, Index, IndexPart, ModelScope, PrimaryKey, SchemaModel, Table, TableOptions,
    table_fingerprint,
};
use nc_core::{
    AuthConfig, AuthMethod, ColumnFilter, ColumnMeta, CompletionTable, ConnectParams, Connection,
    ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment, ExecEvent, ExecOptions,
    ExecSink, FilterOp, LexerMode, NcError, NcResult, ObjectKind, ObjectRef, ObjectScope,
    PageRequest, ResolvedSecrets, RowEdit, SchemaIntrospector, SessionOptions, SortSpec,
    SqlDialect, SqlFlavor, SqlSession, SshAuth, SshConfig, TableKeys, TableRef, Timeouts,
    TlsConfig, TlsMaterial, TlsMode, Value, build_paged_select, codes, plan_edits,
};
use nc_driver_postgres::PgDialect;
use nc_testkit::containers::{self, TestDb};
use nc_tunnel::{HostKeyInfo, HostKeyVerifier, Tunnel, TunnelSpec};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

// ---------------------------------------------------------------- helpers

/// Collects events; returns `Break` once `stop_after_rows` rows were seen.
#[derive(Default)]
struct Collect {
    events: Vec<ExecEvent>,
    stop_after_rows: Option<usize>,
    rows_seen: usize,
}

impl ExecSink for Collect {
    fn on_event(&mut self, ev: ExecEvent) -> ControlFlow<()> {
        if let ExecEvent::Rows(rows) = &ev {
            self.rows_seen += rows.len();
        }
        self.events.push(ev);
        match self.stop_after_rows {
            Some(n) if self.rows_seen >= n => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        }
    }
}

impl Collect {
    fn result_starts(&self) -> Vec<&Vec<ColumnMeta>> {
        self.events
            .iter()
            .filter_map(|e| match e {
                ExecEvent::ResultStart { columns } => Some(columns),
                _ => None,
            })
            .collect()
    }

    fn rows(&self) -> Vec<Vec<Value>> {
        self.events
            .iter()
            .filter_map(|e| match e {
                ExecEvent::Rows(r) => Some(r.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn affected(&self) -> Vec<Option<u64>> {
        self.events
            .iter()
            .filter_map(|e| match e {
                ExecEvent::ResultEnd { affected, .. } => Some(*affected),
                _ => None,
            })
            .collect()
    }
}

fn config(db: &TestDb, host: &str, port: u16, tls: TlsMode) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "it".into(),
        kind: DataSourceKind::Postgres,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint: Endpoint::Tcp {
            host: host.to_owned(),
            port,
        },
        auth: AuthConfig {
            username: Some(db.user.clone()),
            method: AuthMethod::Password,
        },
        default_database: Some(db.database.clone()),
        tls: TlsConfig {
            mode: tls,
            ..TlsConfig::default()
        },
        ssh: None,
        timeouts: Timeouts::default(),
        options: BTreeMap::new(),
    }
}

fn params(db: &TestDb, tls: TlsMode) -> ConnectParams {
    ConnectParams {
        config: config(db, &db.host, db.port, tls),
        tcp_override: None,
        secrets: ResolvedSecrets {
            db_password: Some(SecretString::from(db.password.clone())),
            ..ResolvedSecrets::default()
        },
        tls: None,
    }
}

async fn connect(db: &TestDb) -> Box<dyn Connection> {
    nc_driver_postgres::driver()
        .connect(params(db, TlsMode::Disable))
        .await
        .expect("connect")
}

async fn try_connect(p: ConnectParams) -> NcResult<Box<dyn Connection>> {
    nc_driver_postgres::driver().connect(p).await
}

async fn session(conn: &dyn Connection, opts: SessionOptions) -> Box<dyn SqlSession> {
    conn.as_sql()
        .expect("sql connection")
        .open_session(opts)
        .await
        .expect("open session")
}

async fn default_session(conn: &dyn Connection) -> Box<dyn SqlSession> {
    session(conn, SessionOptions::default()).await
}

async fn try_run(s: &mut dyn SqlSession, sql: &str) -> NcResult<Collect> {
    let mut sink = Collect::default();
    s.execute(sql, &ExecOptions::default(), &mut sink).await?;
    Ok(sink)
}

async fn run(s: &mut dyn SqlSession, sql: &str) -> Collect {
    try_run(s, sql)
        .await
        .unwrap_or_else(|e| panic!("`{sql}` failed: {e:?}"))
}

/// The single value of a one-row, one-column query.
async fn scalar(s: &mut dyn SqlSession, sql: &str) -> Value {
    let rows = run(s, sql).await.rows();
    assert_eq!(rows.len(), 1, "`{sql}`: {rows:?}");
    rows[0][0].clone()
}

async fn select_one(s: &mut dyn SqlSession) {
    assert_eq!(scalar(s, "SELECT 1").await, Value::Int(1));
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

fn other(type_name: &str, text: &str) -> Value {
    Value::Other {
        type_name: type_name.into(),
        text: text.into(),
    }
}

struct TrustAll;

#[async_trait]
impl HostKeyVerifier for TrustAll {
    async fn verify(&self, _host: &str, _port: u16, _key: &HostKeyInfo) -> Result<(), NcError> {
        Ok(())
    }
}

/// Name in the TLS test certificate that no resolver knows: reachable only
/// when the driver dials `hostaddr` and checks the certificate against `host`.
const PG_TLS_SAN_HOST: &str = "pg-tls.nc.test";

struct TestPki {
    ca_pem: String,
    other_ca_pem: String,
    cert_pem: String,
    key_pem: String,
}

fn new_ca(name: &str) -> CertifiedIssuer<'static, KeyPair> {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

/// CA + server certificate for `localhost` and [`PG_TLS_SAN_HOST`] (not
/// `127.0.0.1`, so the IP is a "wrong host" for `VerifyFull`).
fn test_pki() -> TestPki {
    let ca = new_ca("nc test CA");
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_owned(), PG_TLS_SAN_HOST.to_owned()])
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

fn tls_params(db: &TestDb, host: &str, mode: TlsMode, ca_pem: &str) -> ConnectParams {
    let mut p = params(db, mode);
    p.config.endpoint = Endpoint::Tcp {
        host: host.to_owned(),
        port: db.port,
    };
    p.tls = Some(TlsMaterial {
        mode,
        roots_pem: vec![ca_pem.as_bytes().to_vec()],
        client_cert_pem: None,
        client_key_pem: None,
    });
    p
}

/// Whether the session's own server connection is encrypted.
async fn ssl_in_use(s: &mut dyn SqlSession) -> Value {
    scalar(
        s,
        "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
    )
    .await
}

async fn assert_cancel_works(s: &mut dyn SqlSession) {
    let canceller = s.canceller();
    let cancel_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        canceller.cancel().await
    });
    let started = Instant::now();
    let err = try_run(s, "SELECT pg_sleep(30)")
        .await
        .err()
        .expect("cancelled statement fails");
    cancel_task.await.unwrap().expect("cancel ok");
    assert_eq!(err.code, codes::QUERY_CANCELED, "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    select_one(s).await;
}

// ---------------------------------------------------------------- cases

async fn pg_connect_ping(version: &str) {
    let db = containers::postgres(version).await;
    // Prefer against a server without TLS: plaintext, and that is no warning.
    let conn = try_connect(params(&db, TlsMode::Prefer))
        .await
        .expect("connect");
    let rtt = conn.ping().await.expect("ping");
    assert!(rtt < Duration::from_secs(5));
    let info = conn.server_info().await.expect("server info");
    assert_eq!(info.product, "PostgreSQL");
    assert!(info.version.starts_with(version), "{info:?}");
    assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
    let mut s = default_session(conn.as_ref()).await;
    assert_eq!(ssl_in_use(s.as_mut()).await, Value::Bool(false));
    assert_eq!(
        scalar(s.as_mut(), "SELECT current_setting('application_name')").await,
        text("navichicken")
    );
    // `name` columns are text.
    assert_eq!(
        scalar(s.as_mut(), "SELECT current_database()").await,
        text("postgres")
    );
    conn.close().await;
}

async fn pg_tls_required_never_falls_back(version: &str) {
    let db = containers::postgres(version).await;
    for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
        let err = try_connect(params(&db, mode))
            .await
            .err()
            .unwrap_or_else(|| panic!("{mode:?} connected without TLS"));
        assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{mode:?}: {err:?}");
    }
}

async fn pg_wrong_password_auth_failed(version: &str) {
    let db = containers::postgres(version).await;
    let mut p = params(&db, TlsMode::Disable);
    p.secrets.db_password = Some(SecretString::from("wrong-pass-7731"));
    let err = try_connect(p).await.err().expect("must fail");
    assert_eq!(err.code, codes::DB_AUTH_FAILED, "{err:?}");
    assert_eq!(
        err.params.get("sqlstate").map(String::as_str),
        Some("28P01")
    );
    assert!(
        err.detail
            .clone()
            .unwrap_or_default()
            .contains("password authentication failed"),
        "{err:?}"
    );
    assert!(!format!("{err:?}").contains("wrong-pass-7731"));

    let mut p = params(&db, TlsMode::Disable);
    p.config.default_database = Some("nc_no_such_db_4711".into());
    let err = try_connect(p).await.err().expect("must fail");
    assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");
    assert!(
        err.detail
            .unwrap_or_default()
            .contains("nc_no_such_db_4711")
    );
}

async fn pg_multi_statement_results(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;

    // The app runs a script one statement at a time; each gets its own events.
    let c = run(s.as_mut(), "CREATE TABLE ms (id int PRIMARY KEY, v text)").await;
    assert!(c.result_starts().is_empty());
    assert_eq!(c.affected(), vec![Some(0)]);
    let c = run(
        s.as_mut(),
        "INSERT INTO ms VALUES (1, 'a'), (2, 'b'), (3, NULL)",
    )
    .await;
    assert_eq!(c.affected(), vec![Some(3)]);
    let c = run(s.as_mut(), "SELECT id, v FROM ms ORDER BY id").await;
    let starts = c.result_starts();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0][0].name, "id");
    assert_eq!(starts[0][0].db_type, "int4");
    assert_eq!(starts[0][1].db_type, "text");
    assert_eq!(
        c.rows(),
        vec![
            vec![Value::Int(1), text("a")],
            vec![Value::Int(2), text("b")],
            vec![Value::Int(3), Value::Null],
        ]
    );
    assert_eq!(c.affected(), vec![None]);
    let c = run(s.as_mut(), "UPDATE ms SET v = 'z' WHERE id <= 2").await;
    assert_eq!(c.affected(), vec![Some(2)]);
    let c = run(s.as_mut(), "DELETE FROM ms WHERE id = 3 RETURNING id").await;
    assert_eq!(c.rows(), vec![vec![Value::Int(3)]]);
    // Comments only: the server runs nothing.
    run(s.as_mut(), "-- nothing to do").await;

    // Utility statements and statements prepare rejects still run (all text).
    run(s.as_mut(), "VACUUM ms").await;
    let c = run(s.as_mut(), "SHOW server_version_num").await;
    assert!(matches!(&c.rows()[0][0], Value::Text(v) if v.starts_with(&version[..2])));

    // Parameters cannot be bound here: a server error, nothing else.
    let err = try_run(s.as_mut(), "SELECT $1::int").await.err().unwrap();
    assert_eq!(err.code, codes::DB_SERVER_ERROR, "{err:?}");
    select_one(s.as_mut()).await;

    // Several statements in one call are refused, and nothing runs.
    let err = try_run(s.as_mut(), "INSERT INTO ms VALUES (9, 'x'); SELECT 1")
        .await
        .err()
        .expect("multi-statement text refused");
    assert_eq!(err.code, codes::RUN_MULTIPLE_STATEMENTS, "{err:?}");
    assert_eq!(
        scalar(s.as_mut(), "SELECT count(*) FROM ms WHERE id = 9").await,
        Value::Int(0)
    );

    // Texts that hide a second statement from a Unicode-minded lexer (the
    // server ends `--` at `\r`; `€` and NBSP are identifier characters, so
    // `€$a$` is no dollar quote). Refused, and nothing runs.
    for sql in [
        "SELECT 1 -- x\r; DROP TABLE ms",
        "SELECT 1 AS €$a$; DROP TABLE ms; SELECT 1 AS €$a$",
        "SELECT 1 AS \u{A0}$a$; DROP TABLE ms; SELECT 1 AS \u{A0}$a$",
    ] {
        let err = try_run(s.as_mut(), sql)
            .await
            .err()
            .unwrap_or_else(|| panic!("ran {sql:?}"));
        assert_eq!(err.code, codes::RUN_MULTIPLE_STATEMENTS, "{sql:?}: {err:?}");
        assert_eq!(
            scalar(s.as_mut(), "SELECT count(*) FROM ms WHERE id = 1").await,
            Value::Int(1),
            "table dropped by {sql:?}"
        );
    }
    // A plain syntax error is reported once, as the server's error.
    let err = try_run(s.as_mut(), "SELEC 1").await.err().unwrap();
    assert_eq!(err.code, codes::DB_SERVER_ERROR);
    assert_eq!(err.params["sqlstate"], "42601");

    // COPY to/from the client would hang the protocol: refused up front.
    let err = try_run(s.as_mut(), "COPY ms FROM STDIN")
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, codes::RUN_COPY_STDIO_UNSUPPORTED, "{err:?}");

    // Server errors keep SQLSTATE and message; the session stays usable.
    let err = try_run(s.as_mut(), "SELECT * FROM nc_missing_table")
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, codes::DB_SERVER_ERROR);
    assert_eq!(err.params["sqlstate"], "42P01");
    assert!(err.detail.unwrap_or_default().contains("nc_missing_table"));

    // Sink break: stop after 100 rows, drain the rest, stay usable.
    let mut sink = Collect {
        stop_after_rows: Some(100),
        ..Collect::default()
    };
    s.execute(
        "SELECT g, md5(g::text) FROM generate_series(1, 20000) g",
        &ExecOptions { fetch_batch: 50 },
        &mut sink,
    )
    .await
    .expect("break is not an error");
    assert_eq!(sink.rows_seen, 100);
    assert!(
        !sink
            .events
            .iter()
            .any(|e| matches!(e, ExecEvent::ResultEnd { .. })),
        "no events after Break"
    );
    select_one(s.as_mut()).await;
    conn.close().await;
}

async fn pg_cancel_long_query(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    // Nothing running: a no-op that must not affect the next statement.
    s.canceller().cancel().await.expect("idle cancel");
    select_one(s.as_mut()).await;
    assert_cancel_works(s.as_mut()).await;

    // Inside a transaction the cancel aborts it; the session reports that.
    s.begin().await.expect("begin");
    assert_cancel_works_in_tx(s.as_mut()).await;
    assert!(s.in_transaction());
    s.rollback().await.expect("rollback");
    assert!(!s.in_transaction());
    select_one(s.as_mut()).await;
    conn.close().await;
}

async fn assert_cancel_works_in_tx(s: &mut dyn SqlSession) {
    let canceller = s.canceller();
    let cancel_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        canceller.cancel().await
    });
    let err = try_run(s, "SELECT pg_sleep(30)").await.err().unwrap();
    cancel_task.await.unwrap().expect("cancel ok");
    assert_eq!(err.code, codes::QUERY_CANCELED, "{err:?}");
    // The transaction is aborted until rolled back.
    let err = try_run(s, "SELECT 1").await.err().unwrap();
    assert_eq!(err.params["sqlstate"], "25P02", "{err:?}");
}

/// TCP proxy that turns into a black hole (bytes held back, no RST, like a
/// dead zero-trust link) as soon as a client sends bytes containing `trigger`.
async fn black_hole_proxy(host: String, port: u16, trigger: &'static [u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let local_port = listener.local_addr().unwrap().port();
    let frozen = Arc::new(AtomicBool::new(false));
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let Ok(server) = TcpStream::connect((host.as_str(), port)).await else {
                continue;
            };
            let (cr, cw) = client.into_split();
            let (sr, sw) = server.into_split();
            tokio::spawn(pump(cr, sw, Arc::clone(&frozen), Some(trigger)));
            tokio::spawn(pump(sr, cw, Arc::clone(&frozen), None));
        }
    });
    local_port
}

async fn pump(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    frozen: Arc<AtomicBool>,
    trigger: Option<&'static [u8]>,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if trigger.is_some_and(|t| buf[..n].windows(t.len()).any(|w| w == t)) {
            frozen.store(true, Ordering::SeqCst);
        }
        while frozen.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

/// The cancel request itself disappears into a black hole: `cancel` must
/// still return (`db.timeout`, bounded by the connect timeout) and release
/// its gate.
async fn pg_cancel_is_bounded_on_blackholed_network(version: &str) {
    let db = containers::postgres(version).await;
    // CancelRequest: length 16, request code 80877102.
    const CANCEL_REQUEST: &[u8] = &[0, 0, 0, 16, 0x04, 0xd2, 0x16, 0x2e];
    let port = black_hole_proxy(db.host.clone(), db.port, CANCEL_REQUEST).await;
    let mut p = params(&db, TlsMode::Disable);
    p.config.endpoint = Endpoint::Tcp {
        host: "127.0.0.1".into(),
        port,
    };
    p.config.timeouts.connect_secs = 2;
    let conn = try_connect(p).await.expect("connect");
    let mut s = default_session(conn.as_ref()).await;
    let canceller = s.canceller();
    let running = tokio::spawn(async move {
        let r = try_run(s.as_mut(), "SELECT pg_sleep(30)").await;
        (s, r)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;

    let started = Instant::now();
    let err = canceller.cancel().await.expect_err("cancel never answered");
    assert_eq!(err.code, codes::DB_TIMEOUT, "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
    // The gate was released: a second cancel is bounded as well.
    let started = Instant::now();
    let _ = canceller.cancel().await;
    assert!(started.elapsed() < Duration::from_secs(6));
    running.abort();
}

async fn pg_read_only_rejects_ddl_and_dml(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut rw = default_session(conn.as_ref()).await;
    run(rw.as_mut(), "CREATE TABLE ro_t (id int PRIMARY KEY)").await;
    let mut ro = session(
        conn.as_ref(),
        SessionOptions {
            database: None,
            read_only: true,
        },
    )
    .await;
    for sql in [
        "INSERT INTO ro_t VALUES (1)",
        "CREATE TABLE ro_new (id int)",
        "DROP TABLE ro_t",
    ] {
        let err = try_run(ro.as_mut(), sql)
            .await
            .err()
            .unwrap_or_else(|| panic!("read-only session ran `{sql}`"));
        assert_eq!(err.code, codes::READ_ONLY_TRANSACTION, "{sql}: {err:?}");
        assert_eq!(err.params["sqlstate"], "25006");
    }
    // Explicit transactions are read-only as well.
    ro.begin().await.expect("begin");
    let err = try_run(ro.as_mut(), "UPDATE ro_t SET id = 2")
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, codes::READ_ONLY_TRANSACTION);
    ro.rollback().await.expect("rollback");
    // Reads still work and nothing was written.
    assert_eq!(
        scalar(ro.as_mut(), "SELECT count(*) FROM ro_t").await,
        Value::Int(0)
    );
    conn.close().await;
}

async fn pg_exotic_types_roundtrip(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE TYPE mood AS ENUM ('sad', 'happy')").await;
    run(
        s.as_mut(),
        "CREATE TABLE exotic (
            id int PRIMARY KEY, iv interval, mo money, ip inet, ia int[], ta text[],
            en mood, ea mood[], tv tsvector, jb jsonb, js json, nu numeric(40,20),
            f8 float8, ba bytea, uu uuid, d date, t time, ts timestamp, tz timestamptz,
            b bool, ch char(3), vc varchar(10), tx text, i8 int8
        )",
    )
    .await;
    run(s.as_mut(), "SET TIME ZONE 'UTC'").await;
    run(
        s.as_mut(),
        r#"INSERT INTO exotic VALUES (1, '1 day 02:03:04', 1234.56, '192.168.0.1/24',
            '{1,NULL,3}', '{"a,b","c\"d",NULL,"NULL"}', 'happy', '{sad,happy}',
            to_tsvector('simple', 'fat cat'), '{"k": [1, 2], "big": 1e400}', '{"x": 1, "x": 2}',
            12345678901234567890.12345678901234567890, 'NaN', '\xdeadbeef',
            'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '2024-02-29', '13:14:15.5',
            '2024-01-02 03:04:05.123456', '2024-01-02 03:04:05+07', true, 'ab',
            'xin chào', '🐔 emoji', -9223372036854775808)"#,
    )
    .await;
    run(s.as_mut(), "INSERT INTO exotic (id) VALUES (2)").await;

    let c = run(s.as_mut(), "SELECT * FROM exotic ORDER BY id").await;
    let cols = c.result_starts()[0].clone();
    let types: BTreeMap<&str, &str> = cols
        .iter()
        .map(|c| (c.name.as_str(), c.db_type.as_str()))
        .collect();
    assert_eq!(types["iv"], "interval");
    assert_eq!(types["ia"], "int4[]");
    assert_eq!(types["en"], "mood");
    assert_eq!(types["ea"], "mood[]");
    assert_eq!(types["nu"], "numeric");

    let rows = c.rows();
    assert_eq!(rows.len(), 2);
    let row: BTreeMap<&str, &Value> = cols
        .iter()
        .map(|c| c.name.as_str())
        .zip(rows[0].iter())
        .collect();
    assert_eq!(row["iv"], &other("interval", "1 day 02:03:04"));
    assert_eq!(row["mo"], &other("money", "$1,234.56"));
    assert_eq!(row["ip"], &other("inet", "192.168.0.1/24"));
    assert_eq!(
        row["ia"],
        &Value::Array(vec![Value::Int(1), Value::Null, Value::Int(3)])
    );
    assert_eq!(
        row["ta"],
        &Value::Array(vec![text("a,b"), text("c\"d"), Value::Null, text("NULL")])
    );
    assert_eq!(row["en"], &other("mood", "happy"));
    assert_eq!(
        row["ea"],
        &Value::Array(vec![other("mood", "sad"), other("mood", "happy")])
    );
    assert_eq!(row["tv"], &other("tsvector", "'cat':2 'fat':1"));
    // 1e400 does not fit an f64: the server text is kept.
    match row["jb"] {
        Value::Other { type_name, text } => {
            assert_eq!(type_name, "jsonb");
            assert!(
                text.contains("1e400") || text.contains("1E+400") || text.contains("10000"),
                "{text}"
            );
        }
        v => panic!("jsonb with a huge number mapped to {v:?}"),
    }
    assert_eq!(row["js"], &other("json", r#"{"x": 1, "x": 2}"#));
    assert_eq!(
        row["nu"],
        &Value::Decimal("12345678901234567890.12345678901234567890".into())
    );
    assert_eq!(row["f8"], &other("float8", "NaN"));
    assert_eq!(row["ba"], &Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]));
    assert_eq!(
        row["uu"],
        &Value::Uuid("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".parse().unwrap())
    );
    assert_eq!(
        row["d"],
        &Value::Date(chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
    );
    assert_eq!(
        row["t"],
        &Value::Time(chrono::NaiveTime::from_hms_milli_opt(13, 14, 15, 500).unwrap())
    );
    assert_eq!(
        row["ts"],
        &Value::DateTime(
            chrono::NaiveDateTime::parse_from_str(
                "2024-01-02 03:04:05.123456",
                "%Y-%m-%d %H:%M:%S%.f"
            )
            .unwrap()
        )
    );
    assert_eq!(
        row["tz"],
        &Value::Timestamp(
            chrono::DateTime::parse_from_rfc3339("2024-01-01T20:04:05+00:00").unwrap()
        )
    );
    assert_eq!(row["b"], &Value::Bool(true));
    assert_eq!(row["ch"], &text("ab "));
    assert_eq!(row["vc"], &text("xin chào"));
    assert_eq!(row["tx"], &text("🐔 emoji"));
    assert_eq!(row["i8"], &Value::Int(i64::MIN));
    // Row 2: everything but the key is NULL.
    assert!(
        rows[1][1..].iter().all(|v| *v == Value::Null),
        "{:?}",
        rows[1]
    );

    // Non-finite floats and numerics survive as text.
    let c = run(
        s.as_mut(),
        "SELECT 'Infinity'::float8, '-Infinity'::float4, 'NaN'::numeric",
    )
    .await;
    assert_eq!(
        c.rows(),
        vec![vec![
            other("float8", "Infinity"),
            other("float4", "-Infinity"),
            other("numeric", "NaN"),
        ]]
    );
    conn.close().await;
}

async fn pg_tunnel_via_sshd_with_hostaddr(version: &str) {
    let pki = test_pki();
    let db = containers::postgres_tls(version, &pki.cert_pem, &pki.key_pem).await;
    let sshd = containers::sshd().await;
    let spec = TunnelSpec {
        ssh: SshConfig {
            host: sshd.host.clone(),
            port: sshd.port,
            username: sshd.user.clone(),
            auth: SshAuth::Password,
            keepalive_secs: 30,
        },
        target_host: db.network_alias.clone(),
        target_port: 5432,
        password: Some(SecretString::from(sshd.password.clone())),
        key_passphrase: None,
        private_key_pem: None,
    };
    let tunnel = Tunnel::start(spec, Arc::new(TrustAll), Duration::from_secs(10))
        .await
        .expect("tunnel up");
    // The configured host is the certificate's name (not resolvable from
    // here): the driver must dial the tunnel and check the cert against it.
    let mut p = tls_params(&db, PG_TLS_SAN_HOST, TlsMode::VerifyFull, &pki.ca_pem);
    p.config.endpoint = Endpoint::Tcp {
        host: PG_TLS_SAN_HOST.into(),
        port: 5432,
    };
    p.tcp_override = Some(tunnel.local_addr());
    let conn = try_connect(p).await.expect("VerifyFull via tunnel");
    assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
    conn.ping().await.expect("ping via tunnel");
    let mut s = default_session(conn.as_ref()).await;
    assert_eq!(ssl_in_use(s.as_mut()).await, Value::Bool(true));
    // The cancel request takes the same way (tunnel + TLS).
    assert_cancel_works(s.as_mut()).await;

    // A name the certificate does not cover is rejected through the tunnel too.
    let mut p = tls_params(&db, "wrong.nc.test", TlsMode::VerifyFull, &pki.ca_pem);
    p.config.endpoint = Endpoint::Tcp {
        host: "wrong.nc.test".into(),
        port: 5432,
    };
    p.tcp_override = Some(tunnel.local_addr());
    let err = try_connect(p).await.err().expect("wrong name");
    assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");
    conn.close().await;
    tunnel.close().await;
}

async fn pg_tls_modes(version: &str) {
    let pki = test_pki();
    let db = containers::postgres_tls(version, &pki.cert_pem, &pki.key_pem).await;
    let ok = |p: ConnectParams| async move {
        let conn = try_connect(p).await.expect("connect");
        let mut s = default_session(conn.as_ref()).await;
        assert_eq!(ssl_in_use(s.as_mut()).await, Value::Bool(true));
        assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
        conn.close().await;
    };
    // Require / Prefer: encrypted, certificate not checked.
    ok(tls_params(
        &db,
        "127.0.0.1",
        TlsMode::Require,
        &pki.other_ca_pem,
    ))
    .await;
    let mut p = params(&db, TlsMode::Prefer);
    p.config.endpoint = Endpoint::Tcp {
        host: "127.0.0.1".into(),
        port: db.port,
    };
    ok(p).await;
    // VerifyCa: chain checked, the name (127.0.0.1 is not in the cert) is not.
    ok(tls_params(&db, "127.0.0.1", TlsMode::VerifyCa, &pki.ca_pem)).await;
    // VerifyFull: chain and name.
    ok(tls_params(
        &db,
        "localhost",
        TlsMode::VerifyFull,
        &pki.ca_pem,
    ))
    .await;

    for (host, mode, ca) in [
        ("127.0.0.1", TlsMode::VerifyFull, &pki.ca_pem),
        ("127.0.0.1", TlsMode::VerifyCa, &pki.other_ca_pem),
        ("localhost", TlsMode::VerifyFull, &pki.other_ca_pem),
    ] {
        let err = try_connect(tls_params(&db, host, mode, ca))
            .await
            .err()
            .unwrap_or_else(|| panic!("{host} {mode:?} must fail"));
        assert_eq!(
            err.code,
            codes::TLS_HANDSHAKE_FAILED,
            "{host} {mode:?}: {err:?}"
        );
    }
}

async fn pg_use_database_reopens_session(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut admin = default_session(conn.as_ref()).await;
    run(admin.as_mut(), "CREATE DATABASE nc_other").await;

    let mut s = session(
        conn.as_ref(),
        SessionOptions {
            database: None,
            read_only: true,
        },
    )
    .await;
    assert_eq!(
        scalar(s.as_mut(), "SELECT current_database()::text").await,
        text("postgres")
    );
    s.use_database("nc_other").await.expect("switch");
    assert_eq!(
        scalar(s.as_mut(), "SELECT current_database()::text").await,
        text("nc_other")
    );
    // Still read-only after the reopen, and the canceller follows the new backend.
    let err = try_run(s.as_mut(), "CREATE TABLE x (id int)")
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, codes::READ_ONLY_TRANSACTION);
    assert_cancel_works(s.as_mut()).await;

    // Unknown database: error, and the session keeps its current database.
    let err = s.use_database("nc_missing_db").await.err().unwrap();
    assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");
    assert_eq!(
        scalar(s.as_mut(), "SELECT current_database()::text").await,
        text("nc_other")
    );

    // Not while a transaction is open.
    s.begin().await.expect("begin");
    let err = s.use_database("postgres").await.err().unwrap();
    assert_eq!(err.code, codes::SESSION_IN_TRANSACTION);
    assert!(s.in_transaction());
    s.rollback().await.expect("rollback");
    s.use_database("postgres").await.expect("switch back");

    // A database chosen when the session opens.
    let mut other = session(
        conn.as_ref(),
        SessionOptions {
            database: Some("nc_other".into()),
            read_only: false,
        },
    )
    .await;
    assert_eq!(
        scalar(other.as_mut(), "SELECT current_database()::text").await,
        text("nc_other")
    );
    conn.close().await;
}

/// `refresh_lexer_mode` reads `standard_conforming_strings`; the server
/// lexes strings the way the mode says; and in an aborted transaction (where
/// even SHOW fails) the last value read is kept, so ROLLBACK can still run.
async fn pg_session_refreshes_lexer_mode(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    let scs_on = LexerMode::for_flavor(SqlFlavor::Postgres);
    let scs_off = LexerMode {
        backslash_escapes: true,
        ansi_quotes: false,
    };
    assert_eq!(s.flavor(), SqlFlavor::Postgres);
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), scs_on);
    run(s.as_mut(), "SET standard_conforming_strings = off").await;
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), scs_off);
    // `\'` escapes the quote: one string holding `a'b`.
    assert_eq!(scalar(s.as_mut(), "SELECT 'a\\'b'").await, text("a'b"));
    // With the setting off, the driver's own one-statement check uses it.
    let err = try_run(s.as_mut(), "SELECT '\\''; SELECT 2")
        .await
        .err()
        .unwrap();
    assert!(
        err.code == codes::RUN_MULTIPLE_STATEMENTS || err.params["sqlstate"] == "42601",
        "{err:?}"
    );
    s.begin().await.expect("begin");
    let _ = try_run(s.as_mut(), "SELECT * FROM nc_missing_for_mode").await;
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), scs_off, "aborted tx");
    run(s.as_mut(), "ROLLBACK").await;
    run(s.as_mut(), "RESET standard_conforming_strings").await;
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), scs_on);
    // The client encoding is read along with it.
    assert_eq!(s.client_charset().as_deref(), Some("UTF8"));
    run(s.as_mut(), "SET client_encoding = 'SJIS'").await;
    s.refresh_lexer_mode().await.unwrap();
    assert_eq!(s.client_charset().as_deref(), Some("SJIS"));
    run(s.as_mut(), "SET client_encoding = 'UTF8'").await;
    s.refresh_lexer_mode().await.unwrap();
    assert_eq!(s.client_charset().as_deref(), Some("UTF8"));
    conn.close().await;
}

async fn pg_transaction_state(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE TABLE tx_t (id int)").await;
    assert!(!s.in_transaction());
    s.begin().await.expect("begin");
    assert!(s.in_transaction());
    run(s.as_mut(), "INSERT INTO tx_t VALUES (1)").await;
    s.rollback().await.expect("rollback");
    assert!(!s.in_transaction());
    assert_eq!(
        scalar(s.as_mut(), "SELECT count(*) FROM tx_t").await,
        Value::Int(0)
    );

    // Transaction statements typed in the editor are tracked too.
    run(s.as_mut(), "/* go */ BEGIN").await;
    assert!(s.in_transaction());
    run(s.as_mut(), "INSERT INTO tx_t VALUES (1)").await;
    run(s.as_mut(), "SAVEPOINT a").await;
    run(s.as_mut(), "ROLLBACK TO SAVEPOINT a").await;
    assert!(s.in_transaction());
    run(s.as_mut(), "COMMIT AND CHAIN").await;
    assert!(s.in_transaction());
    run(s.as_mut(), "end").await;
    assert!(!s.in_transaction());
    run(s.as_mut(), "START TRANSACTION ISOLATION LEVEL SERIALIZABLE").await;
    assert!(s.in_transaction());
    // A failing statement leaves the (aborted) transaction open, and the
    // error is the real one, not "current transaction is aborted".
    let err = try_run(s.as_mut(), "SELECT * FROM nc_missing_in_tx")
        .await
        .err()
        .unwrap();
    assert_eq!(err.params["sqlstate"], "42P01", "{err:?}");
    assert!(s.in_transaction());
    let err = try_run(s.as_mut(), "SELECT 1").await.err().unwrap();
    assert_eq!(err.params["sqlstate"], "25P02", "{err:?}");
    run(s.as_mut(), "ABORT").await;
    assert!(!s.in_transaction());
    s.begin().await.expect("begin");
    s.commit().await.expect("commit");
    assert!(!s.in_transaction());
    assert_eq!(
        scalar(s.as_mut(), "SELECT count(*) FROM tx_t").await,
        Value::Int(1)
    );
    conn.close().await;
}

async fn pg_lost_session_reports_connection_lost(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut victim = default_session(conn.as_ref()).await;
    let mut killer = default_session(conn.as_ref()).await;
    let pid = scalar(victim.as_mut(), "SELECT pg_backend_pid()").await;
    let Value::Int(pid) = pid else {
        panic!("{pid:?}")
    };
    victim.begin().await.expect("begin");
    run(
        killer.as_mut(),
        &format!("SELECT pg_terminate_backend({pid})"),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let err = try_run(victim.as_mut(), "SELECT 1")
        .await
        .err()
        .expect("terminated backend");
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST, "{err:?}");
    assert!(!victim.in_transaction());
    let again = try_run(victim.as_mut(), "SELECT 1").await.err().unwrap();
    assert_eq!(again.code, codes::SESSION_CONNECTION_LOST);
    assert_eq!(
        victim.begin().await.err().map(|e| e.code),
        Some(codes::SESSION_CONNECTION_LOST.to_owned())
    );
    assert!(!victim.is_alive().await);
    // The metadata pool and other sessions are unaffected.
    conn.ping().await.expect("pool still works");
    select_one(killer.as_mut()).await;
    assert!(killer.is_alive().await);
    conn.close().await;
}

// ------------------------------------------------- dialect and introspection

const SRC: &str = "nc src";

/// Objects of every kind in schema `"nc src"`, with the identifiers of Review
/// Focus #4. `order` has a dropped column (a gap in `attnum`), an identity
/// column, a generated column, a collation, a CHECK and a FOREIGN KEY, and
/// unique indexes that do (`uq_code`, `uq_mycol_code`, `uq_incl`) and do not
/// (nullable column, expression, partial) identify a row.
const FIXTURE: &[&str] = &[
    "CREATE TABLE parent (id int PRIMARY KEY)",
    "CREATE SCHEMA \"nc src\"",
    "CREATE TABLE \"nc src\".\"order\" (
        id int GENERATED BY DEFAULT AS IDENTITY,
        tenant int NOT NULL,
        dropme int,
        \"my-col\" varchar(50) NOT NULL,
        \"tên khách\" text COLLATE \"C\",
        \"a\"\"b\" integer,
        code varchar(20) NOT NULL DEFAULT 'x',
        email text,
        total numeric(12,2) DEFAULT 0 CHECK (total >= 0),
        doubled int GENERATED ALWAYS AS (tenant * 2) STORED,
        parent_id int REFERENCES parent (id) ON DELETE CASCADE,
        tags text[] DEFAULT '{}',
        PRIMARY KEY (id, tenant),
        CONSTRAINT uq_code UNIQUE (code),
        CONSTRAINT uq_email UNIQUE (email),
        CONSTRAINT \"uq code-email\" UNIQUE (code, email)
    )",
    "ALTER TABLE \"nc src\".\"order\" DROP COLUMN dropme",
    "CREATE UNIQUE INDEX uq_mycol_code ON \"nc src\".\"order\" (\"my-col\", code)",
    "CREATE UNIQUE INDEX uq_lower_code ON \"nc src\".\"order\" (lower(code))",
    "CREATE UNIQUE INDEX uq_partial ON \"nc src\".\"order\" (tenant) WHERE id > 0",
    "CREATE UNIQUE INDEX uq_incl ON \"nc src\".\"order\" (tenant, code) INCLUDE (email)",
    "CREATE INDEX \"ix tên\" ON \"nc src\".\"order\" (\"tên khách\" DESC)",
    "CREATE VIEW \"nc src\".\"v-order\" AS SELECT id, code FROM \"nc src\".\"order\"",
    "CREATE MATERIALIZED VIEW \"nc src\".mv AS SELECT 1 AS one",
    "CREATE SEQUENCE \"nc src\".\"seq-1\" START 5 INCREMENT 2",
    "CREATE FUNCTION \"nc src\".f_add(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT a + b'",
    "CREATE FUNCTION \"nc src\".f_add(a text, b text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT a || b'",
    "CREATE PROCEDURE \"nc src\".\"p\"\"proc\"() LANGUAGE sql AS 'SELECT 1'",
    "CREATE FUNCTION \"nc src\".trg_fn() RETURNS trigger LANGUAGE plpgsql AS \
     $$ BEGIN NEW.code := upper(NEW.code); RETURN NEW; END $$",
    "CREATE TRIGGER \"trg-order\" BEFORE INSERT ON \"nc src\".\"order\" \
     FOR EACH ROW EXECUTE FUNCTION \"nc src\".trg_fn()",
];

/// Columns of `"nc src"."order"`, in table order.
const ORDER_COLUMNS: &[&str] = &[
    "id",
    "tenant",
    "my-col",
    "tên khách",
    "a\"b",
    "code",
    "email",
    "total",
    "doubled",
    "parent_id",
    "tags",
];

async fn with_fixture(db: &TestDb) -> (Box<dyn Connection>, Box<dyn SqlSession>) {
    let conn = connect(db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in FIXTURE {
        run(s.as_mut(), sql).await;
    }
    (conn, s)
}

fn introspector(conn: &dyn Connection) -> Arc<dyn SchemaIntrospector> {
    conn.as_sql().expect("sql connection").introspector()
}

fn tref(db: &TestDb, schema: Option<&str>, name: &str) -> TableRef {
    TableRef {
        database: db.database.clone(),
        schema: schema.map(str::to_owned),
        name: name.to_owned(),
    }
}

fn oref(kind: ObjectKind, schema: &str, name: &str, parent: Option<&str>) -> ObjectRef {
    ObjectRef {
        kind,
        database: "postgres".into(),
        schema: Some(schema.to_owned()),
        name: name.to_owned(),
        parent: parent.map(str::to_owned),
        signature: None,
    }
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

/// `(name, parent)` of every object of `kind` in `database`.`schema`, sorted.
async fn objects(
    i: &dyn SchemaIntrospector,
    database: &str,
    schema: Option<&str>,
    kind: ObjectKind,
) -> Vec<(String, Option<String>)> {
    let scope = ObjectScope {
        database: database.to_owned(),
        schema: schema.map(str::to_owned),
        kind,
    };
    let list = i.list_objects(&scope).await.expect("list_objects");
    for o in &list {
        assert_eq!(o.kind, kind, "{o:?}");
        if kind != ObjectKind::Database {
            assert_eq!(o.database, database, "{o:?}");
        }
        if let (Some(want), ObjectKind::Table | ObjectKind::View) = (schema, kind) {
            assert_eq!(o.schema.as_deref(), Some(want), "{o:?}");
        }
    }
    let mut out: Vec<_> = list.into_iter().map(|o| (o.name, o.parent)).collect();
    out.sort();
    out
}

fn named(items: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    items
        .iter()
        .map(|(n, p)| ((*n).to_owned(), p.map(str::to_owned)))
        .collect()
}

async fn pg_list_objects_all_kinds(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, mut s) = with_fixture(&db).await;
    run(s.as_mut(), "CREATE DATABASE nc_other").await;
    // Creates this backend's pg_temp_N / pg_toast_temp_N schemas.
    run(s.as_mut(), "CREATE TEMP TABLE tmp_t (id int)").await;
    let i = introspector(conn.as_ref());
    let i = i.as_ref();

    let dbs = i.list_databases().await.expect("list_databases");
    assert_eq!(dbs, ["nc_other", "postgres"], "templates are not listed");

    let schemas = i.list_schemas(&db.database).await.expect("list_schemas");
    for want in [SRC, "public", "pg_catalog", "information_schema"] {
        assert!(schemas.iter().any(|s| s == want), "{want}: {schemas:?}");
    }
    assert!(
        schemas.iter().all(|s| s != "pg_toast"
            && !s.starts_with("pg_temp_")
            && !s.starts_with("pg_toast_temp_")),
        "{schemas:?}"
    );
    assert_eq!(
        i.list_schemas("nc_other").await.expect("other database"),
        ["information_schema", "pg_catalog", "public"]
    );

    use ObjectKind::*;
    let db_name = db.database.as_str();
    let src = Some(SRC);
    assert_eq!(
        objects(i, db_name, src, Table).await,
        named(&[("order", None)])
    );
    // Materialized views are views too.
    assert_eq!(
        objects(i, db_name, src, View).await,
        named(&[("mv", None), ("v-order", None)])
    );
    // One entry per overload; trigger functions are functions.
    assert_eq!(
        objects(i, db_name, src, Function).await,
        named(&[("f_add", None), ("f_add", None), ("trg_fn", None)])
    );
    assert_eq!(
        objects(i, db_name, src, Procedure).await,
        named(&[("p\"proc", None)])
    );
    assert_eq!(
        objects(i, db_name, src, Trigger).await,
        named(&[("trg-order", Some("order"))])
    );
    // The identity column's own sequence is not listed.
    assert_eq!(
        objects(i, db_name, src, Sequence).await,
        named(&[("seq-1", None)])
    );
    assert_eq!(
        objects(i, db_name, src, Index).await,
        named(&[
            ("ix tên", Some("order")),
            ("order_pkey", Some("order")),
            ("uq code-email", Some("order")),
            ("uq_code", Some("order")),
            ("uq_email", Some("order")),
            ("uq_incl", Some("order")),
            ("uq_lower_code", Some("order")),
            ("uq_mycol_code", Some("order")),
            ("uq_partial", Some("order")),
        ])
    );
    // Without a schema: the schemas on the search path (here `public`).
    assert_eq!(
        objects(i, db_name, None, Table).await,
        named(&[("parent", None)])
    );
    let schema_objs = objects(i, db_name, None, Schema).await;
    assert!(
        schema_objs.contains(&(SRC.to_owned(), None)),
        "{schema_objs:?}"
    );
    assert_eq!(
        objects(i, db_name, None, Database).await,
        named(&[("nc_other", None), ("postgres", None)])
    );
    // Another database is read through a connection to that database.
    let mut other = session(
        conn.as_ref(),
        SessionOptions {
            database: Some("nc_other".into()),
            read_only: false,
        },
    )
    .await;
    run(other.as_mut(), "CREATE TABLE only_in_other (id int)").await;
    assert_eq!(
        objects(i, "nc_other", Some("public"), Table).await,
        named(&[("only_in_other", None)])
    );
    let err = i
        .list_objects(&ObjectScope {
            database: "nc_missing_db".into(),
            schema: None,
            kind: Table,
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");
    conn.close().await;
}

async fn pg_list_objects_lists_each_overload(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, mut s) = with_fixture(&db).await;
    for sql in [
        "CREATE FUNCTION \"nc src\".f(integer) RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION \"nc src\".f(text) RETURNS int LANGUAGE sql AS 'SELECT 2'",
        "CREATE FUNCTION \"nc src\".f(a s_t.\"Tên\", VARIADIC b int[]) RETURNS int \
         LANGUAGE sql AS 'SELECT 3'",
        "CREATE FUNCTION public.g(integer) RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION public.g(text) RETURNS int LANGUAGE sql AS 'SELECT 2'",
        "CREATE PROCEDURE \"nc src\".pr(integer) LANGUAGE sql AS 'SELECT 1'",
        "CREATE PROCEDURE \"nc src\".pr(text) LANGUAGE sql AS 'SELECT 2'",
    ] {
        if sql.contains("s_t") {
            run(s.as_mut(), "CREATE SCHEMA s_t").await;
            run(s.as_mut(), "CREATE TYPE s_t.\"Tên\" AS (x int)").await;
        }
        run(s.as_mut(), sql).await;
    }
    let i = introspector(conn.as_ref());
    let list = |kind| {
        let i = i.clone();
        let scope = ObjectScope {
            database: db.database.clone(),
            schema: Some(SRC.into()),
            kind,
        };
        async move { i.list_objects(&scope).await.expect("list_objects") }
    };
    let functions = list(ObjectKind::Function).await;
    let f: Vec<&ObjectRef> = functions.iter().filter(|o| o.name == "f").collect();
    let signatures: Vec<Option<&str>> = f.iter().map(|o| o.signature.as_deref()).collect();
    assert_eq!(
        signatures,
        [
            Some("a s_t.\"Tên\", VARIADIC b integer[]"),
            Some("integer"),
            Some("text"),
        ]
    );
    assert!(
        functions
            .iter()
            .all(|o| o.signature.is_some() && o.schema.as_deref() == Some(SRC)),
        "{functions:?}"
    );
    // Each overload's DDL is its own CREATE only.
    for (o, own, other) in [
        (f[1], "f(integer)", "f(text)"),
        (f[2], "f(text)", "f(integer)"),
        (f[0], "f(a s_t.\"Tên\", VARIADIC b integer[])", "f(integer)"),
    ] {
        let ddl = i.object_ddl(o).await.expect("overload ddl");
        assert_eq!(
            ddl.matches("CREATE OR REPLACE FUNCTION").count(),
            1,
            "{ddl}"
        );
        assert!(ddl.contains(own), "{ddl}");
        assert!(!ddl.contains(other), "{ddl}");
    }
    // Other spellings of the same types name the same overload.
    let spelled = ObjectRef {
        signature: Some("x int4".into()),
        ..f[1].clone()
    };
    let ddl = i.object_ddl(&spelled).await.expect("int4");
    assert!(
        ddl.contains("f(integer)") && !ddl.contains("f(text)"),
        "{ddl}"
    );
    // Without a signature: every overload (Phase 1).
    let all = i
        .object_ddl(&ObjectRef {
            signature: None,
            ..f[1].clone()
        })
        .await
        .expect("all overloads");
    assert_eq!(
        all.matches("CREATE OR REPLACE FUNCTION").count(),
        3,
        "{all}"
    );
    // A signature that matches nothing, or that is no signature at all.
    for sig in [
        "bigint",
        "nosuchtype",
        "nosuchschema.t",
        "integer, integer",
        "integer); DROP TABLE \"nc src\".\"order\"; --",
        "a tbl.col%TYPE",
        "(integer)",
    ] {
        let missing = ObjectRef {
            signature: Some(sig.into()),
            ..f[1].clone()
        };
        let err = i.object_ddl(&missing).await.unwrap_err();
        assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{sig}: {err:?}");
        assert_eq!(err.params["name"], "f", "{sig}");
    }
    assert_eq!(
        scalar(s.as_mut(), "SELECT count(*) FROM \"nc src\".\"order\"").await,
        Value::Int(0)
    );
    // A function overload is not a procedure.
    let err = i
        .object_ddl(&ObjectRef {
            kind: ObjectKind::Procedure,
            ..f[1].clone()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{err:?}");

    let procedures = list(ObjectKind::Procedure).await;
    let pr: Vec<&ObjectRef> = procedures.iter().filter(|o| o.name == "pr").collect();
    assert_eq!(pr.len(), 2, "{procedures:?}");
    let ddl = i.object_ddl(pr[0]).await.expect("procedure overload");
    assert_eq!(
        ddl.matches("CREATE OR REPLACE PROCEDURE").count(),
        1,
        "{ddl}"
    );
    // PG 14+ prints `IN` for procedure arguments; both read the same.
    assert_eq!(
        nc_driver_postgres::pg_signature_types(pr[0].signature.as_deref().unwrap()),
        ["integer"]
    );

    // Without a schema the search path resolves the name.
    let g = ObjectRef {
        kind: ObjectKind::Function,
        database: db.database.clone(),
        schema: None,
        name: "g".into(),
        parent: None,
        signature: Some("text".into()),
    };
    let ddl = i.object_ddl(&g).await.expect("search path");
    assert!(
        ddl.contains("public.g(text)") && !ddl.contains("g(integer)"),
        "{ddl}"
    );

    // Dropping one overload leaves the others.
    let server = ServerVersion {
        product: SqlProduct::Postgres,
        major: version.parse().unwrap(),
        minor: 0,
        patch: 0,
    };
    let drop = PgDialect
        .render_object_op(
            &nc_core::ddl::ObjectOp::DropObject {
                object: f[1].clone(),
            },
            &server,
        )
        .expect("render drop");
    assert_eq!(drop[0].sql, "DROP FUNCTION \"nc src\".\"f\"(integer)");
    run(s.as_mut(), &drop[0].sql).await;
    let left: Vec<Option<String>> = list(ObjectKind::Function)
        .await
        .into_iter()
        .filter(|o| o.name == "f")
        .map(|o| o.signature)
        .collect();
    assert_eq!(
        left,
        [
            Some("a s_t.\"Tên\", VARIADIC b integer[]".to_owned()),
            Some("text".to_owned())
        ]
    );
    let err = i.object_ddl(f[1]).await.unwrap_err();
    assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{err:?}");
    let drop = PgDialect
        .render_object_op(
            &nc_core::ddl::ObjectOp::DropObject {
                object: f[0].clone(),
            },
            &server,
        )
        .expect("render drop");
    assert_eq!(
        drop[0].sql,
        "DROP FUNCTION \"nc src\".\"f\"(s_t.\"Tên\", VARIADIC integer[])"
    );
    run(s.as_mut(), &drop[0].sql).await;
    conn.close().await;
}

/// `pg_signature_types` of argument text as written equals that of the
/// identity the server prints for it, for every alias family.
async fn pg_signature_types_match_server_identity(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE DOMAIN nc_dom AS int").await;
    run(s.as_mut(), "CREATE TYPE \"Nc T\" AS (x int)").await;
    let cases: &[(&str, usize)] = &[
        (
            "a interval day to second, b interval year to month, c interval second(2), \
             d interval(3), e INTERVAL HOUR TO MINUTE",
            5,
        ),
        (
            "a nchar(3), b national character varying(4), c char varying(5), d bpchar, \
             e national char, f NCHAR VARYING(2), g character(4), h char",
            8,
        ),
        (
            "a int[][], b nc_dom, c \"Nc T\"[], d timestamp(3) with time zone, \
             e double precision, f nc_dom[]",
            6,
        ),
        (
            "a float(10), b float(30), c dec(5,2), d time(2) with time zone, \
             e bit varying(3), f varchar, g bit(4), h timestamptz, i int8, j serial4",
            10,
        ),
        ("INOUT a text, OUT b int, VARIADIC c numeric(4,1)[]", 2),
    ];
    for (i, (args, n)) in cases.iter().enumerate() {
        let (body, returns) = if args.contains("OUT b") {
            ("SELECT a, 1", "")
        } else {
            ("SELECT 1", "RETURNS int")
        };
        // `serial4` is not an argument type: the server says so.
        let args_sql = args.replace(", j serial4", ", j int4");
        run(
            s.as_mut(),
            &format!("CREATE FUNCTION nc_sig_{i}({args_sql}) {returns} LANGUAGE sql AS '{body}'"),
        )
        .await;
        let identity = match scalar(
            s.as_mut(),
            &format!("SELECT pg_catalog.pg_get_function_identity_arguments('nc_sig_{i}'::regproc)"),
        )
        .await
        {
            Value::Text(t) => t,
            other => panic!("{other:?}"),
        };
        let written = nc_driver_postgres::pg_signature_types(args);
        let printed = nc_driver_postgres::pg_signature_types(&identity);
        assert_eq!(written, printed, "{args} / {identity}");
        assert_eq!(written.len(), *n, "{written:?}");
    }
    // The server leaves out a schema on the search path; text that names
    // it does not match (a missed match, never another overload).
    assert_ne!(
        nc_driver_postgres::pg_signature_types("public.nc_dom"),
        nc_driver_postgres::pg_signature_types("nc_dom")
    );
    // A procedure prints `IN` (PG 14+).
    run(
        s.as_mut(),
        "CREATE PROCEDURE nc_sig_p(INOUT a nchar(2), b interval hour) LANGUAGE sql AS 'SELECT a'",
    )
    .await;
    let identity = match scalar(
        s.as_mut(),
        "SELECT pg_catalog.pg_get_function_identity_arguments('nc_sig_p'::regproc)",
    )
    .await
    {
        Value::Text(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        nc_driver_postgres::pg_signature_types(&identity),
        ["character", "interval"],
        "{identity}"
    );
    conn.close().await;
}

async fn pg_list_columns_and_table_keys(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, _s) = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let order = tref(&db, Some(SRC), "order");
    let cols = i.list_columns(&order).await.expect("columns");
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ORDER_COLUMNS);
    let ordinals: Vec<u32> = cols.iter().map(|c| c.ordinal).collect();
    assert_eq!(
        ordinals,
        (1..=11).collect::<Vec<u32>>(),
        "no gap for the dropped column"
    );
    let types: Vec<&str> = cols.iter().map(|c| c.db_type.as_str()).collect();
    assert_eq!(
        types,
        [
            "integer",
            "integer",
            "character varying(50)",
            "text",
            "integer",
            "character varying(20)",
            "text",
            "numeric(12,2)",
            "integer",
            "integer",
            "text[]"
        ]
    );
    let pk: Vec<bool> = cols.iter().map(|c| c.is_primary_key).collect();
    assert_eq!(
        pk,
        [
            true, true, false, false, false, false, false, false, false, false, false
        ]
    );
    let nullable: Vec<bool> = cols.iter().map(|c| c.nullable).collect();
    assert_eq!(
        nullable,
        [
            false, false, false, true, true, false, true, true, true, true, true
        ]
    );
    let defaults: Vec<Option<&str>> = cols.iter().map(|c| c.default.as_deref()).collect();
    assert_eq!(
        defaults,
        [
            None, // identity, not a default
            None,
            None,
            None,
            None,
            Some("'x'::character varying"),
            None,
            Some("0"),
            None, // generated, not a default
            None,
            Some("'{}'::text[]")
        ]
    );
    // Without a schema the table is found through the search path.
    let parent = i
        .list_columns(&tref(&db, None, "parent"))
        .await
        .expect("parent");
    assert_eq!(parent.len(), 1);
    assert!(parent[0].is_primary_key);
    for missing in [
        tref(&db, Some(SRC), "no_such_table"),
        tref(&db, Some("no_such_schema"), "order"),
        // Not on the search path.
        tref(&db, None, "order"),
    ] {
        let err = i.list_columns(&missing).await.unwrap_err();
        assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{missing:?}: {err:?}");
    }

    assert_eq!(
        i.table_keys(&order).await.expect("keys"),
        TableKeys {
            primary: strings(&["id", "tenant"]),
            // Not uq_email / "uq code-email" (nullable column), uq_lower_code
            // (expression) or uq_partial (partial). INCLUDE columns do not
            // count.
            unique_not_null: vec![
                strings(&["code"]),
                strings(&["tenant", "code"]),
                strings(&["my-col", "code"]),
            ],
        }
    );
    assert_eq!(
        i.table_keys(&tref(&db, None, "parent"))
            .await
            .expect("keys"),
        TableKeys {
            primary: strings(&["id"]),
            unique_not_null: vec![],
        }
    );
    assert_eq!(
        i.table_keys(&tref(&db, Some(SRC), "v-order"))
            .await
            .expect("keys"),
        TableKeys::default()
    );
    conn.close().await;
}

/// Runs every statement of `ddl` in `s`.
async fn run_script(s: &mut dyn SqlSession, ddl: &str) {
    for stmt in nc_core::sql::split(ddl, nc_core::SqlFlavor::Postgres) {
        run(s, &stmt.text).await;
    }
}

async fn pg_table_ddl_reconstruction_recreates_table(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, mut s) = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let ddl = i
        .object_ddl(&oref(ObjectKind::Table, SRC, "order", None))
        .await
        .expect("table ddl");
    assert!(
        ddl.starts_with("CREATE TABLE \"nc src\".\"order\" (\n"),
        "{ddl}"
    );
    for part in [
        "\"id\" integer GENERATED BY DEFAULT AS IDENTITY NOT NULL",
        "\"tên khách\" text COLLATE pg_catalog.\"C\"",
        "\"a\"\"b\" integer",
        "\"code\" character varying(20) DEFAULT 'x'::character varying NOT NULL",
        "\"doubled\" integer GENERATED ALWAYS AS ((tenant * 2)) STORED",
        "CONSTRAINT \"order_pkey\" PRIMARY KEY (id, tenant)",
        "CONSTRAINT \"uq code-email\" UNIQUE (code, email)",
        "CONSTRAINT \"order_total_check\" CHECK ((total >= (0)::numeric))",
        "REFERENCES parent(id) ON DELETE CASCADE",
        "CREATE UNIQUE INDEX uq_incl ON \"nc src\".\"order\" USING btree (tenant, code) INCLUDE (email);",
        "CREATE INDEX \"ix tên\" ON \"nc src\".\"order\" USING btree (\"tên khách\" DESC);",
    ] {
        assert!(ddl.contains(part), "missing `{part}` in:\n{ddl}");
    }
    assert!(!ddl.contains("dropme"), "{ddl}");
    // Indexes behind constraints are part of the constraint.
    assert!(!ddl.contains("CREATE UNIQUE INDEX order_pkey"), "{ddl}");
    assert!(!ddl.contains("CREATE UNIQUE INDEX uq_code "), "{ddl}");

    // The same DDL, run in another schema, gives the same table.
    run(s.as_mut(), "CREATE SCHEMA \"nc copy\"").await;
    let copy_ddl = ddl.replace("\"nc src\".", "\"nc copy\".");
    run_script(s.as_mut(), &copy_ddl).await;
    let src = tref(&db, Some(SRC), "order");
    let copy = tref(&db, Some("nc copy"), "order");
    assert_eq!(
        i.list_columns(&copy).await.expect("copy columns"),
        i.list_columns(&src).await.expect("src columns")
    );
    assert_eq!(
        i.table_keys(&copy).await.expect("copy keys"),
        i.table_keys(&src).await.expect("src keys")
    );
    // Reconstruction is a fixed point.
    let again = i
        .object_ddl(&oref(ObjectKind::Table, "nc copy", "order", None))
        .await
        .expect("copy ddl");
    assert_eq!(again, copy_ddl);
    // The copy behaves the same (identity, generated column, CHECK, keys).
    run(
        s.as_mut(),
        "INSERT INTO \"nc copy\".\"order\" (tenant, \"my-col\", code) VALUES (3, 'm', 'c')",
    )
    .await;
    assert_eq!(
        run(s.as_mut(), "SELECT id, doubled FROM \"nc copy\".\"order\"")
            .await
            .rows(),
        vec![vec![Value::Int(1), Value::Int(6)]]
    );
    let err = try_run(
        s.as_mut(),
        "INSERT INTO \"nc copy\".\"order\" (tenant, \"my-col\", code, total) VALUES (4, 'n', 'd', -1)",
    )
    .await
    .err()
    .unwrap();
    assert_eq!(err.params["sqlstate"], "23514", "{err:?}");
    conn.close().await;
}

async fn pg_object_ddl_other_kinds(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, _s) = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let ddl = |kind, name: &'static str, parent: Option<&'static str>| {
        let i = i.clone();
        let obj = oref(kind, SRC, name, parent);
        async move { i.object_ddl(&obj).await }
    };
    use ObjectKind::*;

    let view = ddl(View, "v-order", None).await.expect("view");
    assert!(
        view.starts_with("CREATE OR REPLACE VIEW \"nc src\".\"v-order\" AS\n"),
        "{view}"
    );
    assert!(view.contains("SELECT"), "{view}");
    assert!(view.ends_with(';'), "{view}");
    let mv = ddl(View, "mv", None).await.expect("materialized view");
    assert!(
        mv.starts_with("CREATE MATERIALIZED VIEW \"nc src\".\"mv\" AS\n"),
        "{mv}"
    );

    // Every overload of the name.
    let function = ddl(Function, "f_add", None).await.expect("function");
    assert!(
        function.contains("FUNCTION \"nc src\".f_add(a integer, b integer)"),
        "{function}"
    );
    assert!(
        function.contains("FUNCTION \"nc src\".f_add(a text, b text)"),
        "{function}"
    );
    let procedure = ddl(Procedure, "p\"proc", None).await.expect("procedure");
    assert!(
        procedure.contains("PROCEDURE \"nc src\".\"p\"\"proc\"()"),
        "{procedure}"
    );
    // A function is not a procedure.
    let err = ddl(Procedure, "f_add", None).await.unwrap_err();
    assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{err:?}");

    let trigger = ddl(Trigger, "trg-order", Some("order"))
        .await
        .expect("trigger");
    assert!(
        trigger.starts_with("CREATE TRIGGER \"trg-order\" BEFORE INSERT ON \"nc src\".\"order\""),
        "{trigger}"
    );
    let index = ddl(Index, "uq_lower_code", Some("order"))
        .await
        .expect("index");
    assert_eq!(
        index,
        "CREATE UNIQUE INDEX uq_lower_code ON \"nc src\".\"order\" USING btree (lower((code)::text));"
    );
    let sequence = ddl(Sequence, "seq-1", None).await.expect("sequence");
    assert!(
        sequence.starts_with("CREATE SEQUENCE \"nc src\".\"seq-1\""),
        "{sequence}"
    );
    assert!(sequence.contains("INCREMENT BY 2"), "{sequence}");
    assert!(sequence.contains("START WITH 5"), "{sequence}");

    for (kind, name) in [
        (Table, "no_such"),
        (Table, "v-order"),
        (View, "order"),
        (Function, "no_such"),
        (Procedure, "no_such"),
        (Trigger, "no_such"),
        (Index, "no_such"),
        (Sequence, "no_such"),
    ] {
        let err = ddl(kind, name, None).await.unwrap_err();
        assert_eq!(
            err.code,
            codes::OBJECT_NOT_FOUND,
            "{kind:?} {name}: {err:?}"
        );
    }
    conn.close().await;
}

async fn pg_completion_schema(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, _s) = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let table = |schema: &str, name: &str, cols: &[&str]| CompletionTable {
        schema: Some(schema.to_owned()),
        name: name.to_owned(),
        columns: strings(cols),
    };
    assert_eq!(
        i.completion_schema(&db.database, Some(SRC))
            .await
            .expect("completion"),
        vec![
            table(SRC, "mv", &["one"]),
            table(SRC, "order", ORDER_COLUMNS),
            table(SRC, "v-order", &["id", "code"]),
        ]
    );
    // Without a schema: the search path.
    assert_eq!(
        i.completion_schema(&db.database, None)
            .await
            .expect("completion"),
        vec![table("public", "parent", &["id"])]
    );
    assert!(
        i.completion_schema(&db.database, Some("no_such_schema"))
            .await
            .unwrap()
            .is_empty()
    );
    conn.close().await;
}

/// Number of this app's server connections per database.
async fn app_backends(s: &mut dyn SqlSession, database: &str) -> i64 {
    let v = scalar(
        s,
        &format!(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE application_name = 'navichicken' AND datname = '{database}'"
        ),
    )
    .await;
    match v {
        Value::Int(n) => n,
        other => panic!("{other:?}"),
    }
}

/// Metadata pools exist per database, for at most two databases at a time;
/// the least recently used one is closed.
async fn pg_metadata_pools_per_database(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut admin = default_session(conn.as_ref()).await;
    for name in ["nc_a", "nc_b", "nc_c"] {
        run(admin.as_mut(), &format!("CREATE DATABASE {name}")).await;
        let mut s = session(
            conn.as_ref(),
            SessionOptions {
                database: Some(name.into()),
                read_only: false,
            },
        )
        .await;
        run(s.as_mut(), &format!("CREATE TABLE t_{name} (id int)")).await;
    }
    let i = introspector(conn.as_ref());
    let tables = |database: &'static str| {
        let i = i.clone();
        async move {
            objects(i.as_ref(), database, Some("public"), ObjectKind::Table)
                .await
                .into_iter()
                .map(|(n, _)| n)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(tables("nc_a").await, ["t_nc_a"]);
    assert_eq!(tables("nc_b").await, ["t_nc_b"]);
    assert!(app_backends(admin.as_mut(), "nc_a").await >= 1);
    // A third database evicts the least recently used pool (nc_a).
    assert_eq!(tables("nc_c").await, ["t_nc_c"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app_backends(admin.as_mut(), "nc_a").await > 0 {
        assert!(Instant::now() < deadline, "nc_a pool still open");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for name in ["nc_b", "nc_c"] {
        let n = app_backends(admin.as_mut(), name).await;
        assert!((1..=2).contains(&n), "{name}: {n}");
    }
    // A database the server does not know never evicts a working pool.
    let missing = i
        .list_objects(&ObjectScope {
            database: "nc_missing".into(),
            schema: None,
            kind: ObjectKind::Table,
        })
        .await
        .unwrap_err();
    assert_eq!(missing.code, codes::DB_UNKNOWN_DATABASE, "{missing:?}");
    for name in ["nc_b", "nc_c"] {
        let n = app_backends(admin.as_mut(), name).await;
        assert!((1..=2).contains(&n), "{name} pool kept: {n}");
    }
    // An empty schema name means the search path, like no schema.
    let raw = |schema: Option<&str>| ObjectScope {
        database: "nc_c".into(),
        schema: schema.map(str::to_owned),
        kind: ObjectKind::Table,
    };
    assert_eq!(
        i.list_objects(&raw(Some(""))).await.unwrap(),
        i.list_objects(&raw(None)).await.unwrap()
    );
    assert_eq!(
        i.list_columns(&TableRef {
            database: "nc_c".into(),
            schema: Some(String::new()),
            name: "t_nc_c".into(),
        })
        .await
        .unwrap()
        .len(),
        1
    );
    // Used again, nc_a gets a new pool.
    assert_eq!(tables("nc_a").await, ["t_nc_a"]);
    // Concurrent calls never open more than two connections per database.
    let calls: Vec<_> = (0..8).map(|_| tables("nc_a")).collect();
    for got in futures_util::future::join_all(calls).await {
        assert_eq!(got, ["t_nc_a"]);
    }
    let n = app_backends(admin.as_mut(), "nc_a").await;
    assert!((1..=2).contains(&n), "nc_a: {n}");
    conn.ping().await.expect("ping");
    conn.close().await;
}

/// Statements built by nc-core with `PgDialect` run correctly with
/// `standard_conforming_strings` on and off, and store exactly the values
/// that were rendered.
async fn pg_dialect_statements_roundtrip_weird_identifiers(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE SCHEMA \"my schema\"").await;
    run(
        s.as_mut(),
        "CREATE TABLE \"my schema\".\"order\" (
            \"my-col\" text PRIMARY KEY,
            \"tên khách\" text,
            \"a\"\"b\" bytea,
            js jsonb,
            amount numeric(30,10),
            at timestamp(6),
            flag boolean,
            f float8,
            tags text[],
            u uuid
        )",
    )
    .await;
    run(s.as_mut(), "CREATE TABLE sentinel (id int PRIMARY KEY)").await;
    run(s.as_mut(), "INSERT INTO sentinel VALUES (1)").await;
    let d = conn.as_sql().unwrap().dialect();
    let t = tref(&db, Some("my schema"), "order");
    let at = NaiveDateTime::parse_from_str("2024-02-29 13:14:15.123456", "%Y-%m-%d %H:%M:%S%.f")
        .unwrap();
    let kv = |k: &str, v: Value| (k.to_owned(), v);
    let evil = "tab\t nl\n \\'; DROP TABLE sentinel; -- ";
    let json = serde_json::json!({ "k": "a\\b'c", "n": [1, null] });
    let tags = Value::Array(vec![
        Value::Text("q\"b\\'".into()),
        Value::Null,
        Value::Text("NULL".into()),
        Value::Text("".into()),
    ]);
    let uuid = uuid::Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);

    for scs in ["on", "off"] {
        run(
            s.as_mut(),
            &format!("SET standard_conforming_strings = {scs}"),
        )
        .await;
        for key in ["O'Reilly\\", "\\'; DROP TABLE sentinel; --"] {
            let key = Value::Text(key.into());
            let page = PageRequest {
                offset: 0,
                limit: 10,
                sort: vec![SortSpec {
                    column: "tên khách".into(),
                    desc: false,
                }],
                filters: vec![ColumnFilter {
                    column: "my-col".into(),
                    op: FilterOp::Eq,
                    value: Some(key.clone()),
                    values: Vec::new(),
                }],
                raw_where: None,
            };
            let row = vec![
                kv("my-col", key.clone()),
                kv("tên khách", Value::Text(evil.into())),
                kv("a\"b", Value::Bytes(vec![0x00, 0x27, 0x5c, 0xff])),
                kv("js", Value::Json(json.clone())),
                kv(
                    "amount",
                    Value::Decimal("12345678901234567890.0123456789".into()),
                ),
                kv("at", Value::DateTime(at)),
                kv("flag", Value::Bool(true)),
                kv("f", Value::Float(f64::INFINITY)),
                kv("tags", tags.clone()),
                kv("u", Value::Uuid(uuid)),
            ];
            let plan = plan_edits(d.as_ref(), &t, &[RowEdit::Insert { values: row }]).unwrap();
            assert_eq!(
                run(s.as_mut(), &plan[0].sql).await.affected(),
                [Some(1)],
                "scs={scs}"
            );

            let select = build_paged_select(d.as_ref(), &t, &page).unwrap();
            let expected = vec![
                key.clone(),
                Value::Text(evil.into()),
                Value::Bytes(vec![0x00, 0x27, 0x5c, 0xff]),
                Value::Json(json.clone()),
                Value::Decimal("12345678901234567890.0123456789".into()),
                Value::DateTime(at),
                Value::Bool(true),
                other("float8", "Infinity"),
                tags.clone(),
                Value::Uuid(uuid),
            ];
            assert_eq!(
                run(s.as_mut(), &select).await.rows(),
                vec![expected],
                "scs={scs}: {select}"
            );

            let bobby = Value::Text("Bobby'); DROP TABLE sentinel; -- ".into());
            let plan = plan_edits(
                d.as_ref(),
                &t,
                &[RowEdit::Update {
                    key: vec![kv("my-col", key.clone())],
                    changes: vec![
                        kv("tên khách", bobby.clone()),
                        kv("a\"b", Value::Null),
                        kv("f", Value::Float(-2.5e-10)),
                    ],
                }],
            )
            .unwrap();
            assert_eq!(
                run(s.as_mut(), &plan[0].sql).await.affected(),
                [plan[0].expect_affected]
            );
            let rows = run(s.as_mut(), &select).await.rows();
            assert_eq!(rows[0][1], bobby);
            assert_eq!(rows[0][2], Value::Null);
            assert_eq!(rows[0][7], Value::Float(-2.5e-10));

            let plan = plan_edits(
                d.as_ref(),
                &t,
                &[RowEdit::Delete {
                    key: vec![kv("my-col", key.clone())],
                }],
            )
            .unwrap();
            assert_eq!(
                run(s.as_mut(), &plan[0].sql).await.affected(),
                [plan[0].expect_affected]
            );
        }
        let count = run(s.as_mut(), "SELECT count(*) FROM \"my schema\".\"order\"").await;
        assert_eq!(count.rows(), vec![vec![Value::Int(0)]]);

        // NUL is not valid in text: the server rejects the literal.
        let plan = plan_edits(
            d.as_ref(),
            &t,
            &[RowEdit::Insert {
                values: vec![kv("my-col", Value::Text("a\0b".into()))],
            }],
        )
        .unwrap();
        let err = try_run(s.as_mut(), &plan[0].sql).await.err().unwrap();
        assert_eq!(err.code, codes::DB_SERVER_ERROR, "{err:?}");
    }

    // A NUL in an identifier cannot end the quoted name.
    let evil_name = "sentinel\0\" WHERE true; DROP TABLE sentinel; -- ";
    let page = PageRequest {
        offset: 0,
        limit: 10,
        sort: vec![],
        filters: vec![],
        raw_where: None,
    };
    let select = build_paged_select(d.as_ref(), &tref(&db, None, evil_name), &page).unwrap();
    assert!(!select.contains('\0'), "{select:?}");
    let err = try_run(s.as_mut(), &select).await.err().unwrap();
    assert_eq!(err.params["sqlstate"], "42P01", "{err:?}");
    let c = run(s.as_mut(), "SELECT id FROM sentinel").await;
    assert_eq!(c.rows(), vec![vec![Value::Int(1)]]);
    conn.close().await;
}

fn sources(cols: &[ColumnMeta]) -> Vec<Option<(String, Option<String>, String)>> {
    cols.iter()
        .map(|c| {
            c.source_table
                .as_ref()
                .map(|t| (t.database.clone(), t.schema.clone(), t.name.clone()))
        })
        .collect()
}

fn source_columns(cols: &[ColumnMeta]) -> Vec<Option<&str>> {
    cols.iter().map(|c| c.source_column.as_deref()).collect()
}

/// Another session's DDL (a table swap: rename the table, create a new one
/// with the old name) is seen by a session that already read the table, so
/// a grid edit built from `source_table` reaches the right table.
async fn pg_source_table_follows_other_sessions_ddl(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut a = default_session(conn.as_ref()).await;
    let mut b = default_session(conn.as_ref()).await;
    run(
        a.as_mut(),
        "CREATE TABLE swap_t (id int PRIMARY KEY, v text)",
    )
    .await;
    run(a.as_mut(), "INSERT INTO swap_t VALUES (1, 'old')").await;
    let c = run(a.as_mut(), "SELECT * FROM swap_t").await;
    assert_eq!(
        sources(c.result_starts()[0]),
        vec![
            Some((
                "postgres".to_owned(),
                Some("public".to_owned()),
                "swap_t".to_owned()
            ));
            2
        ]
    );

    // Session B swaps the table and renames a column.
    run(b.as_mut(), "ALTER TABLE swap_t RENAME TO swap_t_old").await;
    run(b.as_mut(), "ALTER TABLE swap_t_old RENAME COLUMN v TO w").await;
    run(
        b.as_mut(),
        "CREATE TABLE swap_t (id int PRIMARY KEY, v text)",
    )
    .await;
    run(
        b.as_mut(),
        "INSERT INTO swap_t SELECT id, w FROM swap_t_old",
    )
    .await;

    let c = run(a.as_mut(), "SELECT * FROM swap_t_old").await;
    let cols = c.result_starts()[0].clone();
    let old = Some((
        "postgres".to_owned(),
        Some("public".to_owned()),
        "swap_t_old".to_owned(),
    ));
    assert_eq!(sources(&cols), vec![old.clone(), old]);
    assert_eq!(source_columns(&cols), [Some("id"), Some("w")]);

    // A grid edit built from the result metadata changes swap_t_old only.
    let d = conn.as_sql().unwrap().dialect();
    let table = cols[0].source_table.clone().unwrap();
    let plan = plan_edits(
        d.as_ref(),
        &table,
        &[RowEdit::Update {
            key: vec![(cols[0].source_column.clone().unwrap(), Value::Int(1))],
            changes: vec![(cols[1].source_column.clone().unwrap(), text("edited"))],
        }],
    )
    .unwrap();
    assert_eq!(run(a.as_mut(), &plan[0].sql).await.affected(), [Some(1)]);
    assert_eq!(
        scalar(a.as_mut(), "SELECT w FROM swap_t_old").await,
        text("edited")
    );
    assert_eq!(
        scalar(a.as_mut(), "SELECT v FROM swap_t").await,
        text("old")
    );

    // Inside a transaction the lookups stay right as well.
    a.begin().await.expect("begin");
    let c = run(a.as_mut(), "SELECT id FROM swap_t").await;
    assert_eq!(source_columns(c.result_starts()[0]), [Some("id")]);
    assert_eq!(
        sources(c.result_starts()[0])[0]
            .as_ref()
            .map(|t| t.2.as_str()),
        Some("swap_t")
    );
    let c = run(a.as_mut(), "SELECT w FROM swap_t_old").await;
    assert_eq!(
        sources(c.result_starts()[0])[0]
            .as_ref()
            .map(|t| t.2.as_str()),
        Some("swap_t_old")
    );
    a.commit().await.expect("commit");
    conn.close().await;
}

async fn pg_result_columns_report_source_table(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE DATABASE nc_other").await;
    run(s.as_mut(), "CREATE SCHEMA \"my schema\"").await;
    run(
        s.as_mut(),
        "CREATE TABLE \"my schema\".\"order\" (\"my-col\" text PRIMARY KEY, v int)",
    )
    .await;
    run(
        s.as_mut(),
        "CREATE TABLE parent (id int, k int, PRIMARY KEY (k, id))",
    )
    .await;
    let src = |schema: &str, name: &str| {
        Some((
            "postgres".to_owned(),
            Some(schema.to_owned()),
            name.to_owned(),
        ))
    };

    let c = run(s.as_mut(), "SELECT * FROM \"my schema\".\"order\"").await;
    let cols = c.result_starts()[0];
    assert_eq!(
        sources(cols),
        vec![src("my schema", "order"), src("my schema", "order")]
    );
    let pk: Vec<bool> = cols.iter().map(|c| c.is_primary_key).collect();
    assert_eq!(pk, [true, false]);

    let c = run(
        s.as_mut(),
        "SELECT o.\"my-col\", o.v + 1 AS expr, p.id, p.k, now() \
         FROM \"my schema\".\"order\" o JOIN parent p ON true",
    )
    .await;
    let cols = c.result_starts()[0];
    assert_eq!(
        sources(cols),
        vec![
            src("my schema", "order"),
            None,
            src("public", "parent"),
            src("public", "parent"),
            None
        ]
    );
    let pk: Vec<bool> = cols.iter().map(|c| c.is_primary_key).collect();
    assert_eq!(pk, [true, false, true, true, false]);
    assert_eq!(
        source_columns(cols),
        [Some("my-col"), None, Some("id"), Some("k"), None]
    );
    assert_eq!(
        sources(run(s.as_mut(), "SELECT 1").await.result_starts()[0]),
        [None]
    );

    // Aliases keep the table's column name (the table is cached by now).
    let c = run(
        s.as_mut(),
        "SELECT \"my-col\" AS x, v AS \"y z\", v * 2 AS w FROM \"my schema\".\"order\"",
    )
    .await;
    let cols = c.result_starts()[0];
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["x", "y z", "w"]);
    assert_eq!(
        sources(cols),
        vec![src("my schema", "order"), src("my schema", "order"), None]
    );
    assert_eq!(source_columns(cols), [Some("my-col"), Some("v"), None]);
    let pk: Vec<bool> = cols.iter().map(|c| c.is_primary_key).collect();
    assert_eq!(pk, [true, false, false]);

    // A rename inside the session is seen (the cache is dropped after DDL).
    run(s.as_mut(), "ALTER TABLE parent RENAME TO parent2").await;
    let c = run(s.as_mut(), "SELECT id FROM parent2").await;
    assert_eq!(sources(c.result_starts()[0]), [src("public", "parent2")]);
    // Also when the DDL ran inside a transaction that was rolled back.
    s.begin().await.expect("begin");
    run(s.as_mut(), "ALTER TABLE parent2 RENAME TO parent3").await;
    let c = run(s.as_mut(), "SELECT id FROM parent3").await;
    assert_eq!(sources(c.result_starts()[0]), [src("public", "parent3")]);
    s.rollback().await.expect("rollback");
    let c = run(s.as_mut(), "SELECT id FROM parent2").await;
    assert_eq!(sources(c.result_starts()[0]), [src("public", "parent2")]);
    assert_eq!(source_columns(c.result_starts()[0]), [Some("id")]);
    // A renamed column is seen too.
    run(s.as_mut(), "ALTER TABLE parent2 RENAME COLUMN id TO ident").await;
    let c = run(s.as_mut(), "SELECT ident AS i FROM parent2").await;
    assert_eq!(source_columns(c.result_starts()[0]), [Some("ident")]);

    // After switching database, the database name follows.
    s.use_database("nc_other").await.expect("switch");
    run(s.as_mut(), "CREATE TABLE t (id int)").await;
    let c = run(s.as_mut(), "SELECT id FROM t").await;
    assert_eq!(
        sources(c.result_starts()[0]),
        [Some((
            "nc_other".to_owned(),
            Some("public".to_owned()),
            "t".to_owned()
        ))]
    );
    conn.close().await;
}

// ---------------------------------------------------------------- load_model

const SHOP: &str = "Cửa hàng";
const ITEMS: &str = "Order Items";
const CUSTOMERS: &str = "Khách \"VIP\"";

/// Schema `"Cửa hàng"`: `"Khách ""VIP"""` (one row) ← `"Order Items"` (empty,
/// a bit of everything) ← `returns`.
const SHOP_FIXTURE: &[&str] = &[
    "CREATE SCHEMA \"Cửa hàng\"",
    "CREATE TABLE \"Cửa hàng\".\"Khách \"\"VIP\"\"\" (id int PRIMARY KEY, email text NOT NULL)",
    "INSERT INTO \"Cửa hàng\".\"Khách \"\"VIP\"\"\" VALUES (1, 'a@b')",
    "CREATE TABLE \"Cửa hàng\".\"Order Items\" (
        id bigint GENERATED ALWAYS AS IDENTITY,
        \"khách_id\" int NOT NULL,
        \"Tên\" varchar(50) COLLATE \"C\" NOT NULL DEFAULT 'mới',
        qty int NOT NULL DEFAULT 1,
        price numeric(12,2),
        total numeric GENERATED ALWAYS AS (qty * price) STORED,
        \"a\"\"b\" text,
        created timestamptz NOT NULL DEFAULT now(),
        parent_id bigint,
        CONSTRAINT \"Order Items_pkey\" PRIMARY KEY (id),
        CONSTRAINT uq_name UNIQUE (\"Tên\", qty),
        CONSTRAINT fk_khach FOREIGN KEY (\"khách_id\") REFERENCES \"Cửa hàng\".\"Khách \"\"VIP\"\"\" (id)
            ON DELETE CASCADE ON UPDATE SET NULL,
        CONSTRAINT fk_parent FOREIGN KEY (parent_id) REFERENCES \"Cửa hàng\".\"Order Items\" (id),
        CONSTRAINT ck_qty CHECK (qty > 0)
    )",
    "CREATE UNIQUE INDEX ix_name_unique ON \"Cửa hàng\".\"Order Items\" (\"Tên\")",
    "CREATE INDEX ix_partial ON \"Cửa hàng\".\"Order Items\" (qty DESC, lower(\"a\"\"b\")) WHERE qty > 10",
    "COMMENT ON TABLE \"Cửa hàng\".\"Order Items\" IS 'Đơn hàng'",
    "COMMENT ON COLUMN \"Cửa hàng\".\"Order Items\".\"Tên\" IS 'tên món'",
    "CREATE TABLE \"Cửa hàng\".returns (item_id bigint REFERENCES \"Cửa hàng\".\"Order Items\" (id))",
];

async fn with_shop(db: &TestDb) -> (Box<dyn Connection>, Box<dyn SqlSession>) {
    let conn = connect(db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in SHOP_FIXTURE {
        run(s.as_mut(), sql).await;
    }
    (conn, s)
}

async fn try_load(
    conn: &dyn Connection,
    db: &TestDb,
    schema: Option<&str>,
    tables: Option<&[&str]>,
) -> NcResult<SchemaModel> {
    let scope = ModelScope {
        database: db.database.clone(),
        schema: schema.map(str::to_owned),
        tables: tables.map(strings),
        lock_timeout_secs: None,
    };
    introspector(conn).load_model(&scope).await
}

async fn load(
    conn: &dyn Connection,
    db: &TestDb,
    schema: Option<&str>,
    tables: Option<&[&str]>,
) -> SchemaModel {
    try_load(conn, db, schema, tables)
        .await
        .expect("load_model")
}

/// The one table `name` of `schema`.
async fn load_one(conn: &dyn Connection, db: &TestDb, schema: &str, name: &str) -> Table {
    let mut model = load(conn, db, Some(schema), Some(&[name])).await;
    assert_eq!(model.tables.len(), 1, "{name}");
    model.tables.remove(0)
}

fn assert_model_eq(a: &Table, b: &Table) {
    assert_eq!(table_fingerprint(a), table_fingerprint(b), "{a:#?}\n{b:#?}");
}

fn model_column<'a>(t: &'a Table, name: &str) -> &'a Column {
    t.columns
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

fn model_index<'a>(t: &'a Table, name: &str) -> &'a Index {
    t.indexes
        .iter()
        .find(|i| i.name == name)
        .unwrap_or_else(|| panic!("no index {name}"))
}

fn model_fk<'a>(t: &'a Table, name: &str) -> &'a ForeignKey {
    t.foreign_keys
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("no foreign key {name}"))
}

fn model_check<'a>(t: &'a Table, name: &str) -> &'a Check {
    t.checks
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no check {name}"))
}

fn part(column: &str, descending: bool) -> IndexPart {
    IndexPart {
        column: Some(column.into()),
        expression: None,
        length: None,
        descending,
    }
}

async fn pg_load_model_reads_everything(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, _s) = with_shop(&db).await;
    let t = load_one(conn.as_ref(), &db, SHOP, ITEMS).await;
    assert_eq!(t.table, tref(&db, Some(SHOP), ITEMS));

    let plain = |name: &str, data_type: &str, nullable: bool| Column {
        id: model_column(&t, name).id.clone(),
        name: name.into(),
        data_type: data_type.into(),
        nullable,
        default: None,
        auto_increment: false,
        identity: None,
        comment: None,
        charset: None,
        collation: None,
        generated: None,
        on_update: None,
        unsupported: vec![],
    };
    assert_eq!(
        t.columns,
        [
            Column {
                identity: Some(IdentityKind::Always),
                ..plain("id", "bigint", false)
            },
            plain("khách_id", "integer", false),
            Column {
                default: Some(ColumnDefault::Literal {
                    value: "mới".into()
                }),
                collation: Some("C".into()),
                comment: Some("tên món".into()),
                ..plain("Tên", "character varying(50)", false)
            },
            Column {
                default: Some(ColumnDefault::Literal { value: "1".into() }),
                ..plain("qty", "integer", false)
            },
            plain("price", "numeric(12,2)", true),
            Column {
                generated: Some(GeneratedColumn {
                    expression: "((qty)::numeric * price)".into(),
                    stored: true,
                }),
                ..plain("total", "numeric", true)
            },
            plain("a\"b", "text", true),
            Column {
                default: Some(ColumnDefault::Expression {
                    sql: "now()".into()
                }),
                ..plain("created", "timestamp with time zone", false)
            },
            plain("parent_id", "bigint", true),
        ]
    );

    let pk = t.primary_key.clone().expect("primary key");
    assert_eq!(pk.name.as_deref(), Some("Order Items_pkey"));
    assert_eq!(pk.columns, ["id"]);
    assert!(pk.unsupported.is_empty());

    let index = |name: &str, parts: Vec<IndexPart>, unique: bool, is_constraint: bool| Index {
        id: model_index(&t, name).id.clone(),
        name: name.into(),
        parts,
        unique,
        method: Some("btree".into()),
        is_constraint,
        predicate: None,
        unsupported: vec![],
    };
    let mut indexes = t.indexes.clone();
    indexes.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        indexes,
        [
            index("ix_name_unique", vec![part("Tên", false)], true, false),
            Index {
                predicate: Some("(qty > 10)".into()),
                ..index(
                    "ix_partial",
                    vec![
                        part("qty", true),
                        IndexPart {
                            column: None,
                            expression: Some("lower(\"a\"\"b\")".into()),
                            length: None,
                            descending: false,
                        },
                    ],
                    false,
                    false,
                )
            },
            index(
                "uq_name",
                vec![part("Tên", false), part("qty", false)],
                true,
                true
            ),
        ]
    );

    assert_eq!(
        model_fk(&t, "fk_khach"),
        &ForeignKey {
            id: model_fk(&t, "fk_khach").id.clone(),
            name: "fk_khach".into(),
            columns: strings(&["khách_id"]),
            ref_table: tref(&db, Some(SHOP), CUSTOMERS),
            ref_columns: strings(&["id"]),
            on_delete: FkAction::Cascade,
            on_update: FkAction::SetNull,
            unsupported: vec![],
        }
    );
    let parent = model_fk(&t, "fk_parent");
    assert_eq!(parent.ref_table, tref(&db, Some(SHOP), ITEMS));
    assert_eq!(
        (parent.on_delete, parent.on_update),
        (FkAction::NoAction, FkAction::NoAction)
    );
    assert_eq!(t.foreign_keys.len(), 2);
    assert_eq!(t.checks.len(), 1);
    assert_eq!(model_check(&t, "ck_qty").expression, "(qty > 0)");
    assert!(model_check(&t, "ck_qty").unsupported.is_empty());

    assert_eq!(
        t.options,
        TableOptions {
            comment: Some("Đơn hàng".into()),
            ..TableOptions::default()
        }
    );
    // The self-reference is a foreign key, not an inbound one.
    assert_eq!(
        t.referenced_by,
        [InboundForeignKey {
            name: "returns_item_id_fkey".into(),
            table: tref(&db, Some(SHOP), "returns"),
            columns: strings(&["item_id"]),
            ref_columns: strings(&["id"]),
        }]
    );
    assert_eq!(t.has_rows, Some(false));
    assert!(t.unsupported.is_empty(), "{:?}", t.unsupported);

    // The whole schema, in name order; the customers table has a row.
    let all = load(conn.as_ref(), &db, Some(SHOP), None).await;
    let names: Vec<&str> = all.tables.iter().map(|t| t.table.name.as_str()).collect();
    assert_eq!(names, [CUSTOMERS, ITEMS, "returns"]);
    let customers = &all.tables[0];
    assert_eq!(customers.has_rows, Some(true));
    assert_eq!(customers.referenced_by.len(), 1);
    assert_eq!(customers.referenced_by[0].name, "fk_khach");
    assert_model_eq(&all.tables[1], &t);

    // Asked-for order; missing names and names asked twice are left out once.
    let some = load(
        conn.as_ref(),
        &db,
        Some(SHOP),
        Some(&["returns", "nope", ITEMS, "returns"]),
    )
    .await;
    let names: Vec<&str> = some.tables.iter().map(|t| t.table.name.as_str()).collect();
    assert_eq!(names, ["returns", ITEMS]);
    // Without a schema: the search path, which does not hold the shop.
    assert!(
        load(conn.as_ref(), &db, None, Some(&[ITEMS]))
            .await
            .tables
            .is_empty()
    );
    let mut scope = ModelScope {
        database: "nc_no_such_db".into(),
        schema: None,
        tables: None,
        lock_timeout_secs: None,
    };
    let e = introspector(conn.as_ref())
        .load_model(&scope)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DB_UNKNOWN_DATABASE, "{e:?}");
    scope.database = db.database.clone();
    scope.tables = Some(vec![]);
    assert!(
        introspector(conn.as_ref())
            .load_model(&scope)
            .await
            .unwrap()
            .tables
            .is_empty()
    );
    conn.close().await;
}

async fn pg_load_model_partitioned_table_is_read_only_partition(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE ev (id int NOT NULL, at date NOT NULL, PRIMARY KEY (id, at)) \
         PARTITION BY RANGE (at)",
        "CREATE TABLE ev_2024 PARTITION OF ev FOR VALUES FROM ('2024-01-01') TO ('2025-01-01')",
        "INSERT INTO ev VALUES (1, '2024-05-05')",
        "CREATE TABLE ev_ref (id int, at date, FOREIGN KEY (id, at) REFERENCES ev)",
        "CREATE TABLE base (a int)",
        "CREATE TABLE child (b int) INHERITS (base)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let ev = load_one(conn.as_ref(), &db, "public", "ev").await;
    assert_eq!(ev.options.partition.as_deref(), Some("RANGE (at)"));
    // The rows live in the partitions.
    assert_eq!(ev.has_rows, Some(true));
    assert!(ev.unsupported.is_empty(), "{:?}", ev.unsupported);
    let pk = ev.primary_key.as_ref().expect("primary key");
    assert_eq!(pk.columns, ["id", "at"]);
    assert_eq!(ev.referenced_by.len(), 1, "{:?}", ev.referenced_by);
    assert_eq!(ev.referenced_by[0].table.name, "ev_ref");

    let part = load_one(conn.as_ref(), &db, "public", "ev_2024").await;
    assert_eq!(part.unsupported, ["partition_of"]);
    assert_eq!(part.options.partition, None);
    assert!(part.referenced_by.is_empty(), "{:?}", part.referenced_by);

    // One foreign key, not one per partition of the referenced table.
    let ev_ref = load_one(conn.as_ref(), &db, "public", "ev_ref").await;
    assert_eq!(ev_ref.foreign_keys.len(), 1, "{:?}", ev_ref.foreign_keys);
    assert_eq!(ev_ref.foreign_keys[0].ref_table.name, "ev");
    assert_eq!(ev_ref.foreign_keys[0].ref_columns, ["id", "at"]);

    for name in ["base", "child"] {
        let t = load_one(conn.as_ref(), &db, "public", name).await;
        assert_eq!(t.unsupported, ["inheritance"], "{name}");
    }
    conn.close().await;
}

async fn pg_load_model_same_fingerprint_on_reload(version: &str) {
    let db = containers::postgres(version).await;
    let (conn, mut s) = with_shop(&db).await;
    let first = load_one(conn.as_ref(), &db, SHOP, ITEMS).await;
    let again = load_one(conn.as_ref(), &db, SHOP, ITEMS).await;
    assert_ne!(first.id, again.id, "fresh ids");
    assert_eq!(table_fingerprint(&first), table_fingerprint(&again));
    run(
        s.as_mut(),
        "INSERT INTO \"Cửa hàng\".\"Order Items\" (\"khách_id\", price) VALUES (1, 2.5)",
    )
    .await;
    let after = load_one(conn.as_ref(), &db, SHOP, ITEMS).await;
    assert_eq!(after.has_rows, Some(true));
    assert_model_eq(&first, &after);
    conn.close().await;
}

async fn pg_load_model_marks_not_valid_constraint(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE r (id int PRIMARY KEY)",
        "CREATE TABLE fk_t (rid int)",
        "INSERT INTO fk_t VALUES (7)",
        "ALTER TABLE fk_t ADD CONSTRAINT fk FOREIGN KEY (rid) REFERENCES r NOT VALID",
        "CREATE TABLE ck_t (a int)",
        "ALTER TABLE ck_t ADD CONSTRAINT ck CHECK (a > 0) NOT VALID",
        "CREATE TABLE dup (a int)",
        "INSERT INTO dup VALUES (1), (1)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let fk_t = load_one(conn.as_ref(), &db, "public", "fk_t").await;
    assert_eq!(fk_t.unsupported, ["not_valid"]);
    assert_eq!(fk_t.foreign_keys.len(), 1);
    let ck_t = load_one(conn.as_ref(), &db, "public", "ck_t").await;
    assert_eq!(ck_t.unsupported, ["not_valid"]);
    run(s.as_mut(), "ALTER TABLE ck_t VALIDATE CONSTRAINT ck").await;
    let ck_t = load_one(conn.as_ref(), &db, "public", "ck_t").await;
    assert!(ck_t.unsupported.is_empty());

    // A failed CREATE INDEX CONCURRENTLY leaves an invalid index behind.
    let failed = try_run(s.as_mut(), "CREATE UNIQUE INDEX CONCURRENTLY ux ON dup (a)").await;
    assert!(failed.is_err());
    let dup = load_one(conn.as_ref(), &db, "public", "dup").await;
    assert_eq!(dup.unsupported, ["invalid_index"]);
    assert_eq!(dup.indexes.len(), 1);
    conn.close().await;
}

async fn pg_load_model_marks_unmodelled_constraint_attributes(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE r (a int, b int, PRIMARY KEY (a, b))",
        "CREATE TABLE c (
            id int, note text, a int, b int, x int,
            CONSTRAINT c_pkey PRIMARY KEY (id) INCLUDE (note),
            CONSTRAINT fk_full FOREIGN KEY (a, b) REFERENCES r MATCH FULL
                DEFERRABLE INITIALLY DEFERRED,
            CONSTRAINT fk_plain FOREIGN KEY (a, b) REFERENCES r,
            CONSTRAINT ck_ni CHECK (x > 0) NO INHERIT,
            CONSTRAINT ck_plain CHECK (x < 100),
            CONSTRAINT uq_incl UNIQUE (a) INCLUDE (note),
            CONSTRAINT uq_def UNIQUE (b) DEFERRABLE,
            CONSTRAINT uq_plain UNIQUE (x)
        )",
        "CREATE TABLE d (id int PRIMARY KEY DEFERRABLE INITIALLY DEFERRED)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let c = load_one(conn.as_ref(), &db, "public", "c").await;
    assert_eq!(c.primary_key.as_ref().unwrap().unsupported, ["include"]);
    assert_eq!(c.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(
        model_fk(&c, "fk_full").unsupported,
        ["deferrable", "initially_deferred", "match_full"]
    );
    assert!(model_fk(&c, "fk_plain").unsupported.is_empty());
    assert_eq!(model_check(&c, "ck_ni").unsupported, ["no_inherit"]);
    assert!(model_check(&c, "ck_plain").unsupported.is_empty());
    assert_eq!(model_index(&c, "uq_incl").unsupported, ["include"]);
    assert_eq!(model_index(&c, "uq_incl").parts, [part("a", false)]);
    assert_eq!(model_index(&c, "uq_def").unsupported, ["deferrable"]);
    assert!(model_index(&c, "uq_plain").unsupported.is_empty());
    assert!(c.unsupported.is_empty(), "{:?}", c.unsupported);
    let d = load_one(conn.as_ref(), &db, "public", "d").await;
    assert_eq!(
        d.primary_key.unwrap().unsupported,
        ["deferrable", "initially_deferred"]
    );
    conn.close().await;
}

/// Attributes an `ALTER` (or recreating an index or constraint) would lose
/// make their element read-only (controller ruling 1).
async fn pg_load_model_marks_attributes_an_alter_would_lose(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    let modern = version != "12";
    let mut script = vec![
        "CREATE TABLE \"Attr\" (id int PRIMARY KEY, a text, b text COLLATE \"C\", c int, \
         d int, e int, r int, rr int, k int, s text, kept text)",
        "ALTER TABLE \"Attr\" ALTER COLUMN s SET STORAGE EXTERNAL",
        // Kept by every planned ALTER: not flagged.
        "ALTER TABLE \"Attr\" ALTER COLUMN kept SET STATISTICS 500",
        "ALTER TABLE \"Attr\" ALTER COLUMN kept SET (n_distinct = 10)",
        "ALTER TABLE \"Attr\" SET (fillfactor = 70)",
        "CREATE INDEX ix_opclass ON \"Attr\" (a text_pattern_ops)",
        "CREATE INDEX ix_collate ON \"Attr\" (a COLLATE \"C\")",
        "CREATE INDEX ix_expr_collate ON \"Attr\" (lower(a) COLLATE \"C\")",
        // `lower(b)` takes `b`'s collation without a COLLATE clause.
        "CREATE INDEX ix_expr_inherits ON \"Attr\" (lower(b))",
        "CREATE INDEX ix_nulls ON \"Attr\" (c NULLS FIRST)",
        "CREATE INDEX ix_desc ON \"Attr\" (c DESC)",
        "CREATE INDEX ix_with ON \"Attr\" (d) WITH (fillfactor = 50)",
        "CREATE INDEX ix_comment ON \"Attr\" (e)",
        "COMMENT ON INDEX ix_comment IS 'why'",
        "CREATE INDEX ix_incl ON \"Attr\" (e) INCLUDE (a)",
        "CREATE UNIQUE INDEX ix_cluster ON \"Attr\" (k)",
        "ALTER TABLE \"Attr\" CLUSTER ON ix_cluster",
        "ALTER TABLE \"Attr\" ALTER COLUMN r SET NOT NULL",
        "CREATE UNIQUE INDEX ix_replica ON \"Attr\" (r)",
        "ALTER TABLE \"Attr\" REPLICA IDENTITY USING INDEX ix_replica",
        "ALTER TABLE \"Attr\" ADD CONSTRAINT ck_comment CHECK (c > 0)",
        "COMMENT ON CONSTRAINT ck_comment ON \"Attr\" IS 'why'",
        "CREATE TABLE ex (p int, EXCLUDE USING btree (p WITH =))",
        // A collation its bare name does not find (not on the search path).
        "CREATE SCHEMA hidden",
        "CREATE COLLATION hidden.mine (provider = libc, locale = 'C')",
        "CREATE TABLE coll (a text COLLATE hidden.mine)",
    ];
    if modern {
        script.extend([
            "ALTER TABLE \"Attr\" ALTER COLUMN a SET COMPRESSION pglz",
            "CREATE UNIQUE INDEX ix_nnd ON \"Attr\" (rr) NULLS NOT DISTINCT",
            "CREATE UNIQUE INDEX ix_attr_idk ON \"Attr\" (id, k)",
            "CREATE TABLE fk_cols (id int, x int, \
             FOREIGN KEY (id, x) REFERENCES \"Attr\" (id, k) ON DELETE SET NULL (x))",
        ]);
    }
    for sql in &script {
        run(s.as_mut(), sql).await;
    }
    let t = load_one(conn.as_ref(), &db, "public", "Attr").await;
    let flags = |name: &str| model_column(&t, name).unsupported.clone();
    assert_eq!(flags("s"), ["storage"]);
    assert!(flags("kept").is_empty());
    assert_eq!(flags("b"), Vec::<String>::new());
    assert_eq!(model_column(&t, "b").collation.as_deref(), Some("C"));
    if modern {
        assert_eq!(flags("a"), ["compression"]);
    } else {
        assert!(flags("a").is_empty());
    }
    let index_flags = |name: &str| model_index(&t, name).unsupported.clone();
    assert_eq!(index_flags("ix_opclass"), ["operator_class"]);
    assert_eq!(index_flags("ix_collate"), ["collation"]);
    assert_eq!(index_flags("ix_expr_collate"), ["collation"]);
    assert!(index_flags("ix_expr_inherits").is_empty());
    assert_eq!(index_flags("ix_nulls"), ["nulls_order"]);
    assert!(index_flags("ix_desc").is_empty());
    assert_eq!(model_index(&t, "ix_desc").parts, [part("c", true)]);
    assert_eq!(index_flags("ix_with"), ["storage_parameters"]);
    assert_eq!(index_flags("ix_comment"), ["comment"]);
    assert_eq!(index_flags("ix_incl"), ["include"]);
    assert_eq!(model_index(&t, "ix_incl").parts, [part("e", false)]);
    assert_eq!(index_flags("ix_cluster"), ["clustered"]);
    assert_eq!(index_flags("ix_replica"), ["replica_identity"]);
    assert_eq!(model_check(&t, "ck_comment").unsupported, ["comment"]);
    assert!(t.primary_key.as_ref().unwrap().unsupported.is_empty());
    assert!(t.unsupported.is_empty(), "{:?}", t.unsupported);
    if modern {
        assert_eq!(index_flags("ix_nnd"), ["nulls_not_distinct"]);
        let fk_cols = load_one(conn.as_ref(), &db, "public", "fk_cols").await;
        assert_eq!(fk_cols.foreign_keys[0].unsupported, ["set_columns"]);
        assert_eq!(fk_cols.foreign_keys[0].on_delete, FkAction::SetNull);
    }
    let coll = load_one(conn.as_ref(), &db, "public", "coll").await;
    assert_eq!(coll.columns[0].collation.as_deref(), Some("mine"));
    assert_eq!(coll.columns[0].unsupported, ["collation_schema"]);
    let ex = load_one(conn.as_ref(), &db, "public", "ex").await;
    assert_eq!(ex.unsupported, ["exclusion"]);
    assert!(ex.indexes.is_empty(), "{:?}", ex.indexes);
    conn.close().await;
}

/// Defaults print the same whatever the server's or role's output settings,
/// and the pinned settings do not stay on the pooled connection (fix round
/// 1). Casts to another type than the column's stay expressions.
async fn pg_load_model_pins_session_settings(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    let database = PgDialect.quote_ident(&db.database);
    for sql in [
        "CREATE TABLE settings_t (
            d date DEFAULT '2020-01-02',
            tz timestamptz DEFAULT '2020-01-01 00:00+07',
            iv interval DEFAULT '1 day 02:03:04',
            f float8 DEFAULT 0.1,
            tpad text DEFAULT 'ab   '::char(5),
            local_ts timestamptz DEFAULT '2020-01-01 00:00'::timestamp
        )"
        .to_owned(),
        format!("ALTER DATABASE {database} SET DateStyle = 'SQL, DMY'"),
        format!("ALTER DATABASE {database} SET TimeZone = 'Asia/Ho_Chi_Minh'"),
        format!("ALTER DATABASE {database} SET IntervalStyle = 'sql_standard'"),
    ] {
        run(s.as_mut(), &sql).await;
    }
    conn.close().await;
    // New connections take the database settings.
    let conn = connect(&db).await;
    let t = load_one(conn.as_ref(), &db, "public", "settings_t").await;
    let default = |name: &str| model_column(&t, name).default.clone();
    let lit = |v: &str| Some(ColumnDefault::Literal { value: v.into() });
    let expr = |v: &str| Some(ColumnDefault::Expression { sql: v.into() });
    assert_eq!(default("d"), lit("2020-01-02"));
    assert_eq!(default("tz"), lit("2019-12-31 17:00:00+00"));
    assert_eq!(default("iv"), lit("1 day 02:03:04"));
    assert_eq!(default("f"), lit("0.1"));
    assert_eq!(default("tpad"), expr("'ab   '::character(5)"));
    assert_eq!(
        default("local_ts"),
        expr("'2020-01-01 00:00:00'::timestamp without time zone")
    );
    // The same pooled connection prints with the database settings again.
    let cols = introspector(conn.as_ref())
        .list_columns(&tref(&db, Some("public"), "settings_t"))
        .await
        .expect("columns");
    assert_eq!(cols[0].default.as_deref(), Some("'02/01/2020'::date"));
    conn.close().await;
}

/// Every type as the server prints it (`format_type`) comes out of
/// `normalize_type` unchanged: built-in base, range and multirange types
/// and their arrays, parameterized ones with type modifiers, and user types
/// with names that need quoting (fix round 3).
async fn pg_normalize_type_keeps_server_spellings(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TYPE \"MixedCase\" AS ENUM ('a')",
        "CREATE TYPE \"with  space\" AS ENUM ('a')",
        "CREATE TYPE trạng_thái AS ENUM ('a')",
        "CREATE TYPE \"Ệ\" AS ENUM ('a')",
        "CREATE TYPE \"a$b\" AS ENUM ('a')",
        "CREATE TYPE \"order\" AS ENUM ('a')",
        "CREATE TYPE \"interval\" AS ENUM ('a')",
        "CREATE TYPE lowq AS ENUM ('a')",
        "CREATE TYPE _under AS ENUM ('a')",
        "CREATE DOMAIN \"Dom ain\" AS int",
        "CREATE SCHEMA \"Sch\"",
        "CREATE TYPE \"Sch\".hidden AS ENUM ('a')",
        "CREATE TABLE modded (a numeric(10,2), b numeric(10), c varchar(5), d char(5), \
         e bit(3), f varbit(3), g timestamp(3), h timestamptz(3), i time(3), j timetz(3), \
         k interval(3), l interval day to second(3), m interval year to month, n interval hour, \
         o char, p bit, q float(10), r varchar(5)[], s numeric(4,1)[][], t bpchar, u varchar)",
    ] {
        run(s.as_mut(), sql).await;
    }
    // Base, range, multirange (14+), enum and domain types of the catalog and
    // the test schemas, the arrays among them, and the modified columns.
    let sql = "SELECT pg_catalog.format_type(t.oid, -1) FROM pg_catalog.pg_type t \
         JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace \
         WHERE t.typtype IN ('b', 'r', 'm', 'e', 'd') \
           AND n.nspname IN ('pg_catalog', 'public', 'Sch') \
         UNION ALL \
         SELECT pg_catalog.format_type(a.atttypid, a.atttypmod) FROM pg_catalog.pg_attribute a \
         WHERE a.attrelid = 'modded'::regclass AND a.attnum > 0";
    let printed: Vec<String> = run(s.as_mut(), sql)
        .await
        .rows()
        .into_iter()
        .map(|r| match &r[0] {
            Value::Text(t) => t.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(printed.len() > 150, "{}", printed.len());
    let server = ServerVersion {
        product: SqlProduct::Postgres,
        major: version.parse().unwrap(),
        minor: 0,
        patch: 0,
    };
    let changed: Vec<(&String, String)> = printed
        .iter()
        .map(|t| (t, PgDialect.normalize_type(t, &server)))
        .filter(|(t, n)| *t != n)
        .collect();
    assert!(changed.is_empty(), "{changed:#?}");
    for expected in [
        "\"MixedCase\"",
        "\"with  space\"",
        "\"trạng_thái\"",
        "\"Ệ\"",
        "\"a$b\"",
        "\"order\"",
        // Shadowed by the built-in `interval` on the search path.
        "public.\"interval\"",
        "lowq[]",
        "\"Dom ain\"",
        "\"Sch\".hidden",
        "interval day to second(3)",
        "\"bit\"",
        "bpchar",
    ] {
        assert!(
            printed.iter().any(|t| t == expected),
            "{expected} not printed"
        );
    }
    conn.close().await;
}

/// `has_rows` as a less privileged user: unknown when the server refuses the
/// query or row level security may hide rows; never a false "empty".
async fn pg_load_model_has_rows_under_limited_privileges(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE ROLE nc_reader LOGIN PASSWORD 'nc-reader-pw'",
        "CREATE TABLE open_t (a int)",
        "CREATE TABLE secret_t (a int)",
        "CREATE TABLE rls_t (a int)",
        "INSERT INTO open_t VALUES (1)",
        "INSERT INTO secret_t VALUES (1)",
        "INSERT INTO rls_t VALUES (1)",
        "ALTER TABLE rls_t ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY none ON rls_t USING (false)",
        "GRANT SELECT ON open_t, rls_t TO nc_reader",
    ] {
        run(s.as_mut(), sql).await;
    }
    let mut p = params(&db, TlsMode::Disable);
    p.config.auth.username = Some("nc_reader".into());
    p.secrets.db_password = Some(SecretString::from("nc-reader-pw".to_owned()));
    let reader = try_connect(p).await.expect("connect as reader");
    let model = load(
        reader.as_ref(),
        &db,
        Some("public"),
        Some(&["open_t", "secret_t", "rls_t"]),
    )
    .await;
    let rows: Vec<(&str, Option<bool>)> = model
        .tables
        .iter()
        .map(|t| (t.table.name.as_str(), t.has_rows))
        .collect();
    assert_eq!(
        rows,
        [("open_t", Some(true)), ("secret_t", None), ("rls_t", None)]
    );
    // The owner is not subject to the policy.
    let owner = load_one(conn.as_ref(), &db, "public", "rls_t").await;
    assert_eq!(owner.has_rows, Some(true));
    reader.close().await;
    conn.close().await;
}

// --------------------------------------------------------------- render_changes

async fn ddl_options(conn: &dyn Connection) -> DdlOptions {
    DdlOptions {
        server: ServerVersion::parse(&conn.server_info().await.unwrap()).unwrap(),
        lock_mode: LockMode::Safe,
        lock_timeout_secs: 5,
        statement_timeout_secs: None,
    }
}

/// A session as the apply engine prepares it.
async fn ddl_session(conn: &dyn Connection) -> Box<dyn SqlSession> {
    let opts = ddl_options(conn).await;
    let mut s = default_session(conn).await;
    for sql in PgDialect.ddl_session_setup(&opts) {
        run(s.as_mut(), &sql).await;
    }
    s
}

/// The statements that turn `original` into `draft`, which
/// `validate_design` accepts.
async fn render_draft(
    conn: &dyn Connection,
    original: Option<&Table>,
    draft: &Table,
) -> Vec<DdlStatement> {
    let diff = nc_diff::diff_table(original, draft, None);
    let opts = ddl_options(conn).await;
    assert_eq!(
        PgDialect.validate_design(draft, &diff, &opts.server),
        vec![]
    );
    PgDialect.render_changes(&diff, &opts).unwrap()
}

/// Renders and runs `draft` as the apply engine does (the transactional
/// statements in one transaction, then each other one alone), and checks
/// that the table reads back as the draft. `s` comes from [`ddl_session`].
async fn apply_draft(
    conn: &dyn Connection,
    s: &mut dyn SqlSession,
    db: &TestDb,
    original: Option<&Table>,
    draft: &Table,
) -> Vec<DdlStatement> {
    let statements = render_draft(conn, original, draft).await;
    run(s, "BEGIN").await;
    for st in statements.iter().filter(|st| st.transactional) {
        run(s, &st.sql).await;
    }
    run(s, "COMMIT").await;
    for st in statements.iter().filter(|st| !st.transactional) {
        run(s, &st.sql).await;
    }
    let schema = draft.table.schema.as_deref().unwrap();
    let after = load_one(conn, db, schema, &draft.table.name).await;
    assert_model_eq(&after, draft);
    statements
}

/// A column the designer adds.
fn new_column(name: &str, data_type: &str) -> Column {
    Column {
        id: ElementId::new(),
        name: name.into(),
        data_type: data_type.into(),
        nullable: true,
        default: None,
        auto_increment: false,
        identity: None,
        comment: None,
        charset: None,
        collation: None,
        generated: None,
        on_update: None,
        unsupported: vec![],
    }
}

fn new_index(name: &str, parts: Vec<IndexPart>) -> Index {
    Index {
        id: ElementId::new(),
        name: name.into(),
        parts,
        unique: false,
        method: Some("btree".into()),
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    }
}

fn new_check(name: &str, expression: &str) -> Check {
    Check {
        id: ElementId::new(),
        name: name.into(),
        expression: expression.into(),
        unsupported: vec![],
    }
}

fn new_foreign_key(name: &str, column: &str, ref_table: TableRef, ref_column: &str) -> ForeignKey {
    ForeignKey {
        id: ElementId::new(),
        name: name.into(),
        columns: vec![column.into()],
        ref_table,
        ref_columns: vec![ref_column.into()],
        on_delete: FkAction::NoAction,
        on_update: FkAction::NoAction,
        unsupported: vec![],
    }
}

fn column_mut<'a>(t: &'a mut Table, name: &str) -> &'a mut Column {
    t.columns
        .iter_mut()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

/// A new table with every kind of column, key and check reads back as
/// drafted; on an empty table every statement is instant.
async fn pg_render_create_with_fk_roundtrip(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE SCHEMA \"Cửa hàng\"",
        "CREATE TABLE \"Cửa hàng\".customers (id integer PRIMARY KEY)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let mut ddl = ddl_session(conn.as_ref()).await;
    let t = |name: &str| TableRef {
        database: db.database.clone(),
        schema: Some("Cửa hàng".into()),
        name: name.into(),
    };
    let mut fk = new_foreign_key("fk_customer", "customer_id", t("customers"), "id");
    fk.on_delete = FkAction::Cascade;
    let draft = Table {
        id: ElementId::new(),
        table: t("Order Items"),
        columns: vec![
            Column {
                identity: Some(IdentityKind::ByDefault),
                nullable: false,
                ..new_column("id", "bigint")
            },
            Column {
                nullable: false,
                ..new_column("customer_id", "integer")
            },
            Column {
                nullable: false,
                default: Some(ColumnDefault::Literal { value: "0".into() }),
                ..new_column("qty", "integer")
            },
            Column {
                comment: Some("ghi chú".into()),
                collation: Some("C".into()),
                ..new_column("note", "character varying(40)")
            },
            Column {
                default: Some(ColumnDefault::Expression {
                    sql: "now()".into(),
                }),
                ..new_column("tên \"món\"", "timestamp with time zone")
            },
        ],
        primary_key: Some(PrimaryKey {
            id: ElementId::new(),
            name: Some("Order Items_pkey".into()),
            columns: vec!["id".into()],
            unsupported: vec![],
        }),
        indexes: vec![
            Index {
                unique: true,
                is_constraint: true,
                ..new_index(
                    "uq_customer_qty",
                    vec![part("customer_id", false), part("qty", false)],
                )
            },
            new_index("ix_qty", vec![part("qty", true)]),
            new_index(
                "ix_lower_note",
                vec![IndexPart {
                    column: None,
                    expression: Some("lower((note)::text)".into()),
                    length: None,
                    descending: false,
                }],
            ),
        ],
        foreign_keys: vec![fk],
        checks: vec![new_check("ck_qty", "(qty >= 0)")],
        options: TableOptions {
            comment: Some("Đơn hàng".into()),
            ..TableOptions::default()
        },
        referenced_by: vec![],
        has_rows: None,
        unsupported: vec![],
    };
    let statements = apply_draft(conn.as_ref(), ddl.as_mut(), &db, None, &draft).await;
    assert!(
        statements[0].sql.starts_with("CREATE TABLE"),
        "{statements:#?}"
    );
    for st in &statements {
        assert_eq!(
            (st.impact, st.transactional, st.requires_lock),
            (Impact::Instant, true, false),
            "{}",
            st.sql
        );
    }
    assert!(
        statements
            .iter()
            .any(|st| st.sql.contains("FOREIGN KEY") && !st.sql.ends_with("NOT VALID"))
    );
    conn.close().await;
    db.cleanup().await;
}

/// The rows survive a renamed column, and its index follows it.
async fn pg_render_rename_keeps_data(version: &str) {
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE people (id integer PRIMARY KEY, full_name text)",
        "CREATE INDEX ix_name ON people (full_name)",
        "INSERT INTO people VALUES (1, 'An'), (2, NULL), (3, 'Bình')",
    ] {
        run(s.as_mut(), sql).await;
    }
    let mut ddl = ddl_session(conn.as_ref()).await;
    let original = load_one(conn.as_ref(), &db, "public", "people").await;
    let mut draft = original.clone();
    draft.columns[1].name = "display_name".into();
    draft.indexes[0].parts[0].column = Some("display_name".into());
    let statements = apply_draft(conn.as_ref(), ddl.as_mut(), &db, Some(&original), &draft).await;
    assert_eq!(statements.len(), 1, "{statements:#?}");
    assert_eq!(
        statements[0].sql,
        "ALTER TABLE \"public\".\"people\" RENAME COLUMN \"full_name\" TO \"display_name\""
    );
    assert_eq!(statements[0].impact, Impact::Instant);
    let rows = run(
        s.as_mut(),
        "SELECT id, display_name FROM people ORDER BY id",
    )
    .await
    .rows();
    assert_eq!(
        rows,
        [
            vec![Value::Int(1), text("An")],
            vec![Value::Int(2), Value::Null],
            vec![Value::Int(3), text("Bình")],
        ]
    );
    conn.close().await;
    db.cleanup().await;
}

/// What a statement did on the server.
#[derive(Debug)]
struct Seen {
    /// A table (or partition) of the family got a new `relfilenode`.
    rewritten: bool,
    /// Rows the statement read (sequential scans and index builds), within
    /// its transaction; `None` for a `CONCURRENTLY` statement.
    rows_read: Option<i64>,
    /// A writer with a short `lock_timeout` timed out while the statement
    /// held its lock.
    writer_waits: bool,
}

/// Sessions that watch the apply session: catalog reads, a writer, and one
/// that holds a snapshot and a lock so that a concurrent statement waits.
struct Watch {
    obs: Box<dyn SqlSession>,
    writer: Box<dyn SqlSession>,
    holder: Box<dyn SqlSession>,
}

/// `<column> = t OR <column> IN (t's partitions)`.
fn family(column: &str, t: &TableRef) -> String {
    let regclass = format!(
        "{}::regclass",
        PgDialect.render_literal(&Value::Text(PgDialect.qualified(t)))
    );
    format!(
        "({column} = {regclass} OR {column} IN \
         (SELECT inhrelid FROM pg_catalog.pg_inherits WHERE inhparent = {regclass}))"
    )
}

/// Rows read in `s`'s transaction from `t` and its partitions.
async fn rows_read(s: &mut dyn SqlSession, t: &TableRef) -> i64 {
    let sql = format!(
        "SELECT coalesce(sum(seq_tup_read), 0)::bigint FROM pg_catalog.pg_stat_xact_user_tables \
         WHERE {}",
        family("relid", t)
    );
    match scalar(s, &sql).await {
        Value::Int(n) => n,
        other => panic!("{other:?}"),
    }
}

impl Watch {
    async fn new(conn: &dyn Connection) -> Self {
        let mut writer = default_session(conn).await;
        run(writer.as_mut(), "SET lock_timeout = '300ms'").await;
        Watch {
            obs: default_session(conn).await,
            writer,
            holder: default_session(conn).await,
        }
    }

    async fn files(&mut self, t: &TableRef) -> Value {
        let sql = format!(
            "SELECT string_agg(c.relname || '=' || c.relfilenode, ',' ORDER BY c.relname) \
             FROM pg_catalog.pg_class c WHERE {}",
            family("c.oid", t)
        );
        scalar(self.obs.as_mut(), &sql).await
    }

    async fn writer_waits(&mut self, t: &TableRef) -> bool {
        let sql = format!("UPDATE {} SET id = id WHERE false", PgDialect.qualified(t));
        match try_run(self.writer.as_mut(), &sql).await {
            Ok(_) => false,
            Err(e) if PgDialect.ddl_failure(&e) == DdlFailure::LockTimeout => true,
            Err(e) => panic!("{sql}: {e:?}"),
        }
    }

    /// Until a backend waits for a lock in a `CONCURRENTLY` statement.
    async fn until_waiting(&mut self) {
        let sql = "SELECT count(*) FROM pg_catalog.pg_stat_activity \
                   WHERE wait_event_type = 'Lock' AND pid <> pg_backend_pid() \
                   AND query LIKE '%CONCURRENTLY%'";
        for _ in 0..100 {
            if scalar(self.obs.as_mut(), sql).await == Value::Int(1) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("the concurrent statement never waited");
    }

    /// Runs `st` in `s` and watches it. A `CONCURRENTLY` statement runs
    /// while the holder keeps a snapshot and a lock on the table, so that
    /// it waits; the writer writes meanwhile. Any other statement runs in a
    /// transaction of its own; the writer tries while it is open.
    async fn run(
        &mut self,
        s: Box<dyn SqlSession>,
        t: &TableRef,
        st: &DdlStatement,
    ) -> (Box<dyn SqlSession>, Seen) {
        let before = self.files(t).await;
        let (s, rows_read, writer_waits) = if st.sql.contains(" CONCURRENTLY ") {
            run(
                self.holder.as_mut(),
                "BEGIN ISOLATION LEVEL REPEATABLE READ",
            )
            .await;
            let hold = format!("SELECT count(*) FROM {}", PgDialect.qualified(t));
            run(self.holder.as_mut(), &hold).await;
            let sql = st.sql.clone();
            let task = tokio::spawn(async move {
                let mut s = s;
                let result = try_run(s.as_mut(), &sql).await.map(|_| ());
                (s, result)
            });
            self.until_waiting().await;
            let waits = self.writer_waits(t).await;
            run(self.holder.as_mut(), "COMMIT").await;
            let (s, result) = task.await.unwrap();
            result.unwrap_or_else(|e| panic!("{}: {e:?}", st.sql));
            (s, None, waits)
        } else {
            let mut s = s;
            run(s.as_mut(), "BEGIN").await;
            let read = rows_read(s.as_mut(), t).await;
            run(s.as_mut(), &st.sql).await;
            let read = rows_read(s.as_mut(), t).await - read;
            let waits = self.writer_waits(t).await;
            run(s.as_mut(), "COMMIT").await;
            (s, Some(read), waits)
        };
        let rewritten = self.files(t).await != before;
        let seen = Seen {
            rewritten,
            rows_read,
            writer_waits,
        };
        (s, seen)
    }

    /// Applies `edit` to `name` of schema `lab` one statement at a time,
    /// checks every label against what the server did, and that the table
    /// reads back as drafted with its 50 rows. Returns the labels.
    async fn draft(
        &mut self,
        s: &mut Option<Box<dyn SqlSession>>,
        conn: &dyn Connection,
        db: &TestDb,
        name: &str,
        edit: impl FnOnce(&mut Table),
    ) -> Vec<Impact> {
        let original = load_one(conn, db, "lab", name).await;
        let mut draft = original.clone();
        edit(&mut draft);
        let statements = render_draft(conn, Some(&original), &draft).await;
        for st in &statements {
            let (back, seen) = self.run(s.take().unwrap(), &original.table, st).await;
            *s = Some(back);
            let what = format!("{} [{:?}]: {seen:?}", st.sql, st.impact);
            match st.impact {
                Impact::Instant => assert!(!seen.rewritten && seen.rows_read == Some(0), "{what}"),
                Impact::InPlace => {
                    assert!(!seen.rewritten && !seen.writer_waits, "{what}");
                    assert!(seen.rows_read.is_none_or(|n| n > 0), "{what}");
                }
                Impact::Locking => assert!(
                    !seen.rewritten && seen.writer_waits && seen.rows_read.is_some_and(|n| n > 0),
                    "{what}"
                ),
                Impact::Rewrite => assert!(seen.rewritten && seen.writer_waits, "{what}"),
            }
        }
        let after = load_one(conn, db, "lab", name).await;
        assert_model_eq(&after, &draft);
        let count = format!("SELECT count(*) FROM lab.{name}");
        assert_eq!(scalar(self.obs.as_mut(), &count).await, Value::Int(50));
        statements.iter().map(|st| st.impact).collect()
    }
}

const LABEL_FIXTURE: &[&str] = &[
    "CREATE SCHEMA lab",
    "CREATE TABLE lab.r (id integer PRIMARY KEY)",
    "INSERT INTO lab.r SELECT generate_series(1, 50)",
    "CREATE TABLE lab.items (id integer NOT NULL, v varchar(10), \
     cv varchar(10) CONSTRAINT items_cv_check CHECK (length(cv) < 9), e varchar(10), \
     n numeric(10,2), a integer, code integer)",
    "INSERT INTO lab.items SELECT g, 'v' || g, 'c' || g, 'e' || g, g, g, g \
     FROM generate_series(1, 50) g",
    "CREATE INDEX items_v ON lab.items (v)",
    "CREATE INDEX items_lower_e ON lab.items (lower(e))",
    "CREATE TABLE lab.events (id integer NOT NULL, v varchar(10), a integer, w varchar(10)) \
     PARTITION BY RANGE (id)",
    "CREATE TABLE lab.events_1 PARTITION OF lab.events FOR VALUES FROM (0) TO (25)",
    "CREATE TABLE lab.events_2 PARTITION OF lab.events FOR VALUES FROM (25) TO (100)",
    "INSERT INTO lab.events SELECT g, 'v' || g, g, 'w' || g FROM generate_series(1, 50) g",
    "CREATE INDEX events_v ON lab.events (v)",
    "CREATE INDEX events_id_w ON lab.events (id) INCLUDE (w)",
    "CREATE TABLE lab.inc (id integer NOT NULL, w varchar(10))",
    "INSERT INTO lab.inc SELECT g, 'w' || g FROM generate_series(1, 50) g",
    "CREATE INDEX inc_id_w ON lab.inc (id) INCLUDE (w)",
    // Partitions with a check and an index of their own, which the model
    // (the parent's) does not hold.
    "CREATE TABLE lab.split (id integer NOT NULL, v varchar(10), w varchar(10)) \
     PARTITION BY RANGE (id)",
    "CREATE TABLE lab.split_1 PARTITION OF lab.split FOR VALUES FROM (0) TO (25)",
    "CREATE TABLE lab.split_2 PARTITION OF lab.split FOR VALUES FROM (25) TO (100)",
    "INSERT INTO lab.split SELECT g, 'v' || g, 'w' || g FROM generate_series(1, 50) g",
    "ALTER TABLE lab.split_2 ADD CONSTRAINT split_2_v CHECK (length(v) < 9)",
    "CREATE INDEX split_1_lw ON lab.split_1 (lower(w))",
    // An existing directory the server owns, outside its data directory.
    "CREATE TABLESPACE nc_ts LOCATION '/var/lib/postgresql'",
];

/// Every kind of change runs on a table with rows (and on a partitioned
/// one) the way its label says (Task 8 ruling): `Instant` reads no row and
/// rewrites nothing, `InPlace` lets a writer through, `Locking` reads the
/// rows while a writer waits, `Rewrite` writes a new `relfilenode` while a
/// writer waits.
async fn pg_render_labels_match_the_server(version: &str) {
    use Impact::{InPlace, Instant, Locking, Rewrite};
    let db = containers::postgres(version).await;
    let conn = connect(&db).await;
    let c = conn.as_ref();
    let mut s = default_session(c).await;
    for sql in LABEL_FIXTURE {
        run(s.as_mut(), sql).await;
    }
    let mut w = Watch::new(c).await;
    let mut ddl = Some(ddl_session(c).await);
    let lab = |name: &str| TableRef {
        database: db.database.clone(),
        schema: Some("lab".into()),
        name: name.into(),
    };
    let d = &mut ddl;

    let adds = w
        .draft(d, c, &db, "items", |t| {
            t.columns.push(new_column("note", "text"));
            t.columns.push(Column {
                nullable: false,
                default: Some(ColumnDefault::Literal { value: "0".into() }),
                ..new_column("qty", "integer")
            });
            t.columns.push(Column {
                default: Some(ColumnDefault::Expression {
                    sql: "now()".into(),
                }),
                ..new_column("at", "timestamp with time zone")
            });
        })
        .await;
    assert_eq!(adds, [Instant, Instant, Instant]);
    let volatile = w
        .draft(d, c, &db, "items", |t| {
            t.columns.push(Column {
                default: Some(ColumnDefault::Expression {
                    sql: "random()".into(),
                }),
                ..new_column("r", "double precision")
            });
        })
        .await;
    assert_eq!(volatile, [Rewrite]);
    let identity = w
        .draft(d, c, &db, "items", |t| {
            t.columns.push(Column {
                identity: Some(IdentityKind::ByDefault),
                nullable: false,
                ..new_column("seq", "bigint")
            });
        })
        .await;
    assert_eq!(identity, [Rewrite]);
    // Longer types: `v` has a plain index, `n` nothing.
    let relabels = w
        .draft(d, c, &db, "items", |t| {
            column_mut(t, "v").data_type = "character varying(20)".into();
            column_mut(t, "n").data_type = "numeric(12,2)".into();
        })
        .await;
    assert_eq!(relabels, [Instant, Instant]);
    // The same, but `cv` has a check and `e` an index on an expression.
    let dependents = w
        .draft(d, c, &db, "items", |t| {
            column_mut(t, "cv").data_type = "character varying(20)".into();
            column_mut(t, "e").data_type = "character varying(20)".into();
        })
        .await;
    assert_eq!(dependents, [Locking, Locking]);
    let retype = w
        .draft(d, c, &db, "items", |t| {
            column_mut(t, "a").data_type = "bigint".into()
        })
        .await;
    assert_eq!(retype, [Rewrite]);
    let not_null = w
        .draft(d, c, &db, "items", |t| column_mut(t, "a").nullable = false)
        .await;
    assert_eq!(not_null, [Locking]);
    let metadata = w
        .draft(d, c, &db, "items", |t| {
            column_mut(t, "note").comment = Some("ghi chú".into());
            let qty = column_mut(t, "qty");
            qty.nullable = true;
            qty.default = Some(ColumnDefault::Literal { value: "1".into() });
        })
        .await;
    assert_eq!(metadata, [Instant, Instant, Instant]);
    let index = w
        .draft(d, c, &db, "items", |t| {
            t.indexes.push(new_index("items_a", vec![part("a", false)]));
        })
        .await;
    assert_eq!(index, [InPlace]);
    let unique = w
        .draft(d, c, &db, "items", |t| {
            t.indexes.push(Index {
                unique: true,
                is_constraint: true,
                ..new_index("items_id_key", vec![part("id", false)])
            });
        })
        .await;
    assert_eq!(unique, [InPlace, Instant]);
    let dropped = w
        .draft(d, c, &db, "items", |t| {
            t.indexes.retain(|i| i.name != "items_v")
        })
        .await;
    assert_eq!(dropped, [InPlace]);
    let renamed = w
        .draft(d, c, &db, "items", |t| {
            let i = t.indexes.iter_mut().find(|i| i.name == "items_lower_e");
            i.unwrap().name = "items_e_lower".into();
        })
        .await;
    assert_eq!(renamed, [Instant]);
    let pk = w
        .draft(d, c, &db, "items", |t| {
            t.primary_key = Some(PrimaryKey {
                id: ElementId::new(),
                name: Some("items_pkey".into()),
                columns: vec!["id".into()],
                unsupported: vec![],
            });
        })
        .await;
    assert_eq!(pk, [Locking]);
    let constraints = w
        .draft(d, c, &db, "items", |t| {
            let fk = new_foreign_key("items_code_fk", "code", lab("r"), "id");
            t.foreign_keys.push(fk);
            t.checks.push(new_check("items_a_check", "(a >= 0)"));
        })
        .await;
    assert_eq!(constraints, [Instant, Instant, InPlace, InPlace]);
    let drops = w
        .draft(d, c, &db, "items", |t| {
            t.foreign_keys.clear();
            t.checks.retain(|k| k.name != "items_a_check");
            t.primary_key = None;
        })
        .await;
    assert_eq!(drops, [Instant, Instant, Instant]);
    let columns = w
        .draft(d, c, &db, "items", |t| {
            column_mut(t, "note").name = "remark".into();
            t.columns.retain(|k| k.name != "r");
        })
        .await;
    assert_eq!(columns, [Instant, Instant]);
    let moved = w
        .draft(d, c, &db, "items", |t| {
            t.options.tablespace = Some("nc_ts".into())
        })
        .await;
    assert_eq!(moved, [Rewrite]);
    // Stored generated columns: added by a rewrite; a type change has no
    // USING and keeps the rows when the values fit.
    let generated = w
        .draft(d, c, &db, "items", |t| {
            for (name, data_type, expression) in [
                ("g", "integer", "(id * 2)"),
                ("gv", "character varying(10)", "('x'::text || id)"),
            ] {
                t.columns.push(Column {
                    generated: Some(GeneratedColumn {
                        expression: expression.into(),
                        stored: true,
                    }),
                    ..new_column(name, data_type)
                });
            }
        })
        .await;
    assert_eq!(generated, [Rewrite, Rewrite]);
    let generated_retype = w
        .draft(d, c, &db, "items", |t| {
            column_mut(t, "g").data_type = "bigint".into();
            column_mut(t, "gv").data_type = "character varying(20)".into();
        })
        .await;
    assert_eq!(generated_retype, [Rewrite, Instant]);
    // A column an index INCLUDEs: kept on a plain table.
    let included = w
        .draft(d, c, &db, "inc", |t| {
            column_mut(t, "w").data_type = "character varying(20)".into();
        })
        .await;
    assert_eq!(included, [Instant]);

    // A partitioned table: no CONCURRENTLY, no NOT VALID foreign key, and
    // its indexes are rebuilt by a type change that keeps the rows.
    let p_index = w
        .draft(d, c, &db, "events", |t| {
            t.indexes
                .push(new_index("events_a", vec![part("a", false)]));
        })
        .await;
    assert_eq!(p_index, [Locking]);
    let p_relabel = w
        .draft(d, c, &db, "events", |t| {
            column_mut(t, "v").data_type = "character varying(20)".into();
        })
        .await;
    assert_eq!(p_relabel, [Locking]);
    // Rebuilt on a partitioned table (review I1).
    let p_included = w
        .draft(d, c, &db, "events", |t| {
            column_mut(t, "w").data_type = "character varying(20)".into();
        })
        .await;
    assert_eq!(p_included, [Locking]);
    let p_constraints = w
        .draft(d, c, &db, "events", |t| {
            let fk = new_foreign_key("events_a_fk", "a", lab("r"), "id");
            t.foreign_keys.push(fk);
            t.checks.push(new_check("events_a_check", "(a >= 0)"));
        })
        .await;
    assert_eq!(p_constraints, [Instant, Locking, InPlace]);
    let p_retype = w
        .draft(d, c, &db, "events", |t| {
            column_mut(t, "a").data_type = "bigint".into()
        })
        .await;
    assert_eq!(p_retype, [Rewrite]);
    let p_metadata = w
        .draft(d, c, &db, "events", |t| {
            t.indexes.retain(|i| i.name != "events_v");
            t.columns.push(Column {
                default: Some(ColumnDefault::Literal { value: "1".into() }),
                ..new_column("b", "integer")
            });
        })
        .await;
    assert_eq!(p_metadata, [Instant, Instant]);
    let p_moved = w
        .draft(d, c, &db, "events", |t| {
            t.options.tablespace = Some("nc_ts".into())
        })
        .await;
    assert_eq!(p_moved, [Instant]);
    // Its partitions have only what the parent gave them.
    let events = load_one(c, &db, "lab", "events").await;
    assert!(
        !events.unsupported.contains(&"partition_objects".to_owned()),
        "{:?}",
        events.unsupported
    );

    // A partition's own check is checked, and its own index rebuilt, by a
    // type change that keeps the rows (review N1).
    let split = load_one(c, &db, "lab", "split").await;
    assert_eq!(split.unsupported, ["partition_objects"]);
    let p_own = w
        .draft(d, c, &db, "split", |t| {
            column_mut(t, "v").data_type = "character varying(20)".into();
            column_mut(t, "w").data_type = "character varying(20)".into();
        })
        .await;
    assert_eq!(p_own, [Locking, Locking]);
    // Dropping a column could drop them without a word: refused.
    let split = load_one(c, &db, "lab", "split").await;
    let mut draft = split.clone();
    draft.columns.retain(|k| k.name != "w");
    let diff = nc_diff::diff_table(Some(&split), &draft, None);
    let server = ddl_options(c).await.server;
    let attributes: Vec<String> = PgDialect
        .validate_design(&draft, &diff, &server)
        .into_iter()
        .filter_map(|i| i.params.get("attribute").cloned())
        .collect();
    assert_eq!(attributes, ["partition_objects"]);

    conn.close().await;
    db.cleanup().await;
}

/// In a session with `standard_conforming_strings` off: the check refuses
/// `x\y` and a new row gets the default `a\b`.
async fn check_escaped_rows(s: &mut dyn SqlSession, id: i64) {
    // `E'x\\y'` is `x\y` whatever the setting.
    let Err(e) = try_run(s, "INSERT INTO esc (id, code) VALUES (1, E'x\\\\y')").await else {
        panic!("`x\\y` passed the check");
    };
    assert_eq!(e.params["sqlstate"], "23514", "{e:?}");
    run(s, &format!("INSERT INTO esc (id, code) VALUES ({id}, 'z')")).await;
    let note = format!("SELECT note FROM esc WHERE id = {id}");
    assert_eq!(scalar(s, &note).await, text("a\\b"));
}

/// A default and a check holding a backslash keep their meaning when the
/// role reads strings the old way (`standard_conforming_strings = off`):
/// `load_model` reads and the apply session writes them under `on`.
async fn pg_render_backslashes_under_old_string_syntax(version: &str) {
    let db = containers::postgres(version).await;
    let setup = connect(&db).await;
    let mut s = default_session(setup.as_ref()).await;
    run(
        s.as_mut(),
        "ALTER ROLE CURRENT_USER SET standard_conforming_strings = off",
    )
    .await;
    drop(s);
    setup.close().await;
    // Sessions and pooled connections opened from now on start with it off.
    let conn = connect(&db).await;
    let c = conn.as_ref();
    let mut s = default_session(c).await;
    let setting = "SELECT current_setting('standard_conforming_strings')";
    assert_eq!(scalar(s.as_mut(), setting).await, text("off"));
    let mut ddl = ddl_session(c).await;
    assert_eq!(scalar(ddl.as_mut(), setting).await, text("on"));

    let draft = Table {
        id: ElementId::new(),
        table: TableRef {
            database: db.database.clone(),
            schema: Some("public".into()),
            name: "esc".into(),
        },
        columns: vec![
            Column {
                nullable: false,
                ..new_column("id", "integer")
            },
            Column {
                default: Some(ColumnDefault::Literal {
                    value: "a\\b".into(),
                }),
                ..new_column("note", "text")
            },
            new_column("code", "text"),
        ],
        primary_key: None,
        indexes: vec![],
        foreign_keys: vec![],
        // As `pg_get_expr` prints it with standard strings on.
        checks: vec![new_check("esc_code_check", "(code <> 'x\\y'::text)")],
        options: TableOptions::default(),
        referenced_by: vec![],
        has_rows: None,
        unsupported: vec![],
    };
    apply_draft(c, ddl.as_mut(), &db, None, &draft).await;
    check_escaped_rows(s.as_mut(), 2).await;

    // Written back from the model: the default is set again after a type
    // change, and the renamed check is added again from its text.
    let original = load_one(c, &db, "public", "esc").await;
    let mut draft = original.clone();
    column_mut(&mut draft, "note").data_type = "character varying".into();
    draft.checks[0].name = "esc_code_check2".into();
    let statements = apply_draft(c, ddl.as_mut(), &db, Some(&original), &draft).await;
    let rewritten = |needle: &str| statements.iter().any(|st| st.sql.contains(needle));
    assert!(rewritten("SET DEFAULT E'a\\\\b'"), "{statements:#?}");
    assert!(
        rewritten("CHECK ((code <> 'x\\y'::text))"),
        "{statements:#?}"
    );
    check_escaped_rows(s.as_mut(), 3).await;
    conn.close().await;
    db.cleanup().await;
}

// ---------------------------------------------------------------- matrix

macro_rules! versions {
    ($($case:ident),* $(,)?) => {
        mod v16 {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $case() {
                    super::$case("16").await
                }
            )*
        }
        mod v12 {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $case() {
                    super::$case("12").await
                }
            )*
        }
    };
}

versions!(
    pg_connect_ping,
    pg_tls_required_never_falls_back,
    pg_wrong_password_auth_failed,
    pg_multi_statement_results,
    pg_cancel_long_query,
    pg_cancel_is_bounded_on_blackholed_network,
    pg_read_only_rejects_ddl_and_dml,
    pg_exotic_types_roundtrip,
    pg_tunnel_via_sshd_with_hostaddr,
    pg_tls_modes,
    pg_use_database_reopens_session,
    pg_transaction_state,
    pg_session_refreshes_lexer_mode,
    pg_lost_session_reports_connection_lost,
    pg_list_objects_all_kinds,
    pg_list_objects_lists_each_overload,
    pg_signature_types_match_server_identity,
    pg_list_columns_and_table_keys,
    pg_table_ddl_reconstruction_recreates_table,
    pg_object_ddl_other_kinds,
    pg_completion_schema,
    pg_metadata_pools_per_database,
    pg_dialect_statements_roundtrip_weird_identifiers,
    pg_result_columns_report_source_table,
    pg_source_table_follows_other_sessions_ddl,
    pg_load_model_reads_everything,
    pg_load_model_partitioned_table_is_read_only_partition,
    pg_load_model_same_fingerprint_on_reload,
    pg_load_model_marks_not_valid_constraint,
    pg_load_model_marks_unmodelled_constraint_attributes,
    pg_load_model_marks_attributes_an_alter_would_lose,
    pg_load_model_has_rows_under_limited_privileges,
    pg_load_model_pins_session_settings,
    pg_normalize_type_keeps_server_spellings,
    pg_render_create_with_fk_roundtrip,
    pg_render_rename_keeps_data,
    pg_render_labels_match_the_server,
    pg_render_backslashes_under_old_string_syntax,
);
