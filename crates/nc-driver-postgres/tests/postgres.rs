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
use nc_core::{
    AuthConfig, AuthMethod, ColumnMeta, ConnectParams, Connection, ConnectionConfig, ConnectionId,
    DataSourceKind, Endpoint, Environment, ExecEvent, ExecOptions, ExecSink, NcError, NcResult,
    ResolvedSecrets, SessionOptions, SqlSession, SshAuth, SshConfig, Timeouts, TlsConfig,
    TlsMaterial, TlsMode, Value, codes,
};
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
    pg_lost_session_reports_connection_lost,
);
