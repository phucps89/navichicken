//! Integration tests against real MySQL servers (8.0, stock 5.7 and a TLS-capable 5.7).
//! Run with `cargo test -p nc-driver-mysql --features integration` (needs
//! Docker; the tunnel test also needs `scripts/build-test-images.sh`).
//! `NC_TEST_MYSQL_URL` points most tests at an external server instead; the
//! TLS tests always use a container because they need its generated CA.
#![cfg(feature = "integration")]

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{NaiveDate, NaiveDateTime};
use nc_core::ddl::{DdlFailure, DdlOptions, DdlStatement, Impact, LockMode, ServerVersion};
use nc_core::model::{
    Check, Column, ColumnDefault, ElementId, FkAction, ForeignKey, GeneratedColumn,
    InboundForeignKey, Index, IndexPart, ModelScope, PrimaryKey, SchemaModel, Table, TableOptions,
    ValidationIssue, table_fingerprint,
};
use nc_core::{
    AuthConfig, AuthMethod, ColumnFilter, ColumnMeta, CompletionTable, ConnectParams, Connection,
    ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment, ExecEvent, ExecOptions,
    ExecSink, FilterOp, LexerMode, NcError, NcResult, ObjectKind, ObjectRef, ObjectScope,
    PageRequest, ResolvedSecrets, RowEdit, SchemaIntrospector, SessionOptions, SortSpec,
    SqlDialect, SqlFlavor, SqlSession, SshAuth, SshConfig, TableKeys, TableRef, Timeouts,
    TlsConfig, TlsMaterial, TlsMode, Value, build_paged_select, codes, plan_edits,
};
use nc_driver_mysql::{MySqlConnection, MySqlDialect};
use nc_testkit::containers::{self, TestDb};
use nc_tunnel::{HostKeyInfo, HostKeyVerifier, Tunnel, TunnelSpec};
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

fn is_external(db: &TestDb) -> bool {
    db.network_alias == "host.docker.internal"
}

fn config(db: &TestDb, host: &str, port: u16, tls: TlsMode) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "it".into(),
        kind: DataSourceKind::MySql,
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
    nc_driver_mysql::driver()
        .connect(params(db, TlsMode::Disable))
        .await
        .expect("connect")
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

async fn select_one(s: &mut dyn SqlSession) {
    let c = run(s, "SELECT 1").await;
    assert_eq!(c.rows(), vec![vec![Value::Int(1)]]);
}

async fn docker_cat(container: &str, path: &str) -> Vec<u8> {
    let out = tokio::process::Command::new("docker")
        .args(["exec", container, "cat", path])
        .output()
        .await
        .expect("docker exec");
    assert!(out.status.success(), "cat {path} in {container} failed");
    out.stdout
}

/// Waits until the container has written its auto-generated TLS files.
async fn container_file(container: &str, path: &str) -> Vec<u8> {
    for _ in 0..60 {
        let out = tokio::process::Command::new("docker")
            .args(["exec", container, "test", "-s", path])
            .status()
            .await
            .expect("docker exec");
        if out.success() {
            return docker_cat(container, path).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{path} never appeared in {container}");
}

struct TrustAll;

#[async_trait]
impl HostKeyVerifier for TrustAll {
    async fn verify(&self, _host: &str, _port: u16, _key: &HostKeyInfo) -> Result<(), NcError> {
        Ok(())
    }
}

// ---------------------------------------------------------------- cases

async fn mysql_connect_ping_server_info(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    conn.ping().await.expect("ping");
    let info = conn.server_info().await.expect("server info");
    assert!(
        info.product == "MySQL" || info.product == "MariaDB",
        "{info:?}"
    );
    assert!(!info.version.is_empty());
    if !is_external(&db) {
        assert!(info.version.starts_with(version), "{info:?}");
    }
    assert!(conn.warnings().is_empty());
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_wrong_password_maps_to_auth_failed(version: &str) {
    let db = containers::mysql(version).await;
    let mut p = params(&db, TlsMode::Disable);
    p.secrets.db_password = Some(SecretString::from("wrong-pass-7731"));
    let err = nc_driver_mysql::driver()
        .connect(p)
        .await
        .err()
        .expect("must fail");
    assert_eq!(err.code, codes::DB_AUTH_FAILED, "{err:?}");
    let detail = err.detail.clone().unwrap_or_default();
    assert!(detail.contains("Access denied"), "{err:?}");
    assert!(!format!("{err:?}").contains("wrong-pass-7731"));
    db.cleanup().await;
}

async fn mysql_unknown_database_maps_code(version: &str) {
    let db = containers::mysql(version).await;
    let mut p = params(&db, TlsMode::Disable);
    p.config.default_database = Some("nc_no_such_db_4711".into());
    let err = nc_driver_mysql::driver()
        .connect(p)
        .await
        .err()
        .expect("must fail");
    assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");
    assert!(
        err.detail
            .unwrap_or_default()
            .contains("nc_no_such_db_4711")
    );
    db.cleanup().await;
}

async fn mysql_multi_result_sets_from_procedure(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE PROCEDURE two_sets() BEGIN SELECT 1 AS a; SELECT 'x' AS b, 2 AS c; END",
    )
    .await;
    let c = run(s.as_mut(), "CALL two_sets()").await;
    let starts = c.result_starts();
    assert_eq!(starts.len(), 2, "{:?}", c.events);
    assert_eq!(starts[0][0].name, "a");
    assert_eq!(starts[1].len(), 2);
    assert_eq!(
        c.rows(),
        vec![
            vec![Value::Int(1)],
            vec![Value::Text("x".into()), Value::Int(2)]
        ]
    );
    select_one(s.as_mut()).await;
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_large_result_respects_sink_break(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE TABLE big (id INT PRIMARY KEY, pad VARCHAR(32))",
    )
    .await;
    for chunk in 0..10 {
        let values: Vec<String> = (0..1000)
            .map(|i| format!("({}, 'row-{}')", chunk * 1000 + i, chunk * 1000 + i))
            .collect();
        run(
            s.as_mut(),
            &format!("INSERT INTO big VALUES {}", values.join(",")),
        )
        .await;
    }
    let mut sink = Collect {
        stop_after_rows: Some(100),
        ..Collect::default()
    };
    s.execute(
        "SELECT id, pad FROM big ORDER BY id",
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
    for batch in sink.events.iter().filter_map(|e| match e {
        ExecEvent::Rows(r) => Some(r),
        _ => None,
    }) {
        assert_eq!(batch.len(), 50);
    }
    select_one(s.as_mut()).await;
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_cancel_long_query(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    let canceller = s.canceller();
    // Nothing running: a no-op that must not affect the next statement.
    canceller.cancel().await.expect("idle cancel");
    select_one(s.as_mut()).await;

    let cancel_task = tokio::spawn({
        let canceller = Arc::clone(&canceller);
        async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            canceller.cancel().await
        }
    });
    let started = Instant::now();
    let err = try_run(s.as_mut(), "SELECT SLEEP(30)")
        .await
        .err()
        .expect("cancelled statement fails");
    let elapsed = started.elapsed();
    cancel_task.await.unwrap().expect("cancel ok");
    assert_eq!(err.code, codes::QUERY_CANCELED, "{err:?}");
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    select_one(s.as_mut()).await;
    conn.close().await;
    db.cleanup().await;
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

/// The KILL itself disappears into a black hole: `cancel` must still return
/// (`db.timeout`, bounded by the connect timeout) and release its gate.
async fn mysql_cancel_is_bounded_on_blackholed_network(version: &str) {
    let db = containers::mysql(version).await;
    let port = black_hole_proxy(db.host.clone(), db.port, b"KILL QUERY").await;
    let mut p = params(&db, TlsMode::Disable);
    p.config.endpoint = Endpoint::Tcp {
        host: "127.0.0.1".into(),
        port,
    };
    p.config.timeouts.connect_secs = 2;
    let conn = nc_driver_mysql::driver().connect(p).await.expect("connect");
    let mut s = default_session(conn.as_ref()).await;
    let canceller = s.canceller();
    let running = tokio::spawn(async move {
        let r = try_run(s.as_mut(), "SELECT SLEEP(30)").await;
        (s, r)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;

    let started = Instant::now();
    let err = canceller.cancel().await.expect_err("KILL never answered");
    let elapsed = started.elapsed();
    assert_eq!(err.code, codes::DB_TIMEOUT, "{err:?}");
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
    // The gate was released: a second cancel is bounded as well.
    let started = Instant::now();
    let _ = canceller.cancel().await;
    assert!(started.elapsed() < Duration::from_secs(6));
    running.abort();
    db.cleanup().await;
}

async fn mysql_read_only_session_rejects_dml(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut rw = default_session(conn.as_ref()).await;
    run(rw.as_mut(), "CREATE TABLE ro_t (id INT PRIMARY KEY)").await;
    let mut ro = session(
        conn.as_ref(),
        SessionOptions {
            database: None,
            read_only: true,
        },
    )
    .await;
    let err = try_run(ro.as_mut(), "INSERT INTO ro_t VALUES (1)")
        .await
        .err()
        .expect("read-only session rejects INSERT");
    assert_eq!(err.code, codes::READ_ONLY_TRANSACTION, "{err:?}");
    assert_eq!(
        err.params.get("server_code").map(String::as_str),
        Some("1792")
    );
    // Reads still work and nothing was written.
    let c = run(ro.as_mut(), "SELECT COUNT(*) FROM ro_t").await;
    assert_eq!(c.rows(), vec![vec![Value::Int(0)]]);
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_update_same_value_reports_found_rows(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE TABLE fr (id INT PRIMARY KEY, v INT)").await;
    let c = run(s.as_mut(), "INSERT INTO fr VALUES (1, 5), (2, 6)").await;
    assert_eq!(c.affected(), vec![Some(2)]);
    let c = run(s.as_mut(), "UPDATE fr SET v = 5 WHERE id = 1").await;
    assert_eq!(c.affected(), vec![Some(1)]);
    assert!(c.result_starts().is_empty());
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_exotic_types_roundtrip(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE TABLE exotic (
            id INT PRIMARY KEY,
            b1 BIT(1), b8 BIT(8), st SET('a','b','c'), en ENUM('x','y'), yr YEAR,
            geo GEOMETRY, js JSON, dec30 DECIMAL(30,10), ubig BIGINT UNSIGNED, bl BLOB,
            tx TEXT, dt DATETIME(6), ts TIMESTAMP NULL, da DATE, tm TIME, dbl DOUBLE,
            vb VARBINARY(8), sbig BIGINT, ti TINYINT
        ) DEFAULT CHARSET = utf8mb4",
    )
    .await;
    run(
        s.as_mut(),
        "INSERT INTO exotic VALUES (1, b'1', b'10100101', 'a,c', 'y', 2024,
            ST_GeomFromText('POINT(1 2)'), '{\"k\": [1, 2]}',
            12345678901234567890.0123456789, 18446744073709551615, X'00FF10',
            'xin chào 🐔', '2024-02-29 13:14:15.123456', '2024-01-02 03:04:05',
            '2024-02-29', '-838:59:59', 1.5, X'DEADBEEF', -9223372036854775808, -7)",
    )
    .await;
    run(s.as_mut(), "INSERT INTO exotic (id) VALUES (2)").await;

    let c = run(s.as_mut(), "SELECT * FROM exotic ORDER BY id").await;
    let cols = c.result_starts()[0].clone();
    let types: BTreeMap<&str, &str> = cols
        .iter()
        .map(|c| (c.name.as_str(), c.db_type.as_str()))
        .collect();
    assert_eq!(types["b1"], "BIT");
    assert_eq!(types["st"], "SET");
    assert_eq!(types["en"], "ENUM");
    assert_eq!(types["yr"], "YEAR");
    assert_eq!(types["geo"], "GEOMETRY");
    assert_eq!(types["js"], "JSON");
    assert_eq!(types["dec30"], "DECIMAL");
    assert_eq!(types["ubig"], "BIGINT UNSIGNED");
    assert_eq!(types["bl"], "BLOB");
    assert_eq!(types["tx"], "TEXT");
    let id = cols.iter().find(|c| c.name == "id").unwrap();
    assert!(id.is_primary_key);
    assert_eq!(id.nullable, Some(false));
    assert_eq!(
        id.source_table.as_ref().map(|t| t.name.as_str()),
        Some("exotic")
    );

    let rows = c.rows();
    assert_eq!(rows.len(), 2);
    let row: BTreeMap<&str, &Value> = cols
        .iter()
        .map(|c| c.name.as_str())
        .zip(rows[0].iter())
        .collect();
    assert_eq!(row["b1"], &Value::Bool(true));
    assert_eq!(row["b8"], &Value::Bytes(vec![0xA5]));
    assert_eq!(row["st"], &Value::Text("a,c".into()));
    assert_eq!(row["en"], &Value::Text("y".into()));
    assert_eq!(row["yr"], &Value::Int(2024));
    match row["geo"] {
        Value::Other { type_name, text } => {
            assert_eq!(type_name, "geometry");
            // SRID 0 + WKB point(1 2), little endian.
            assert_eq!(text, "000000000101000000000000000000f03f0000000000000040");
        }
        other => panic!("geometry mapped to {other:?}"),
    }
    assert_eq!(row["js"], &Value::Json(serde_json::json!({"k": [1, 2]})));
    assert_eq!(
        row["dec30"],
        &Value::Decimal("12345678901234567890.0123456789".into())
    );
    assert_eq!(row["ubig"], &Value::UInt(u64::MAX));
    assert_eq!(row["bl"], &Value::Bytes(vec![0x00, 0xFF, 0x10]));
    assert_eq!(row["tx"], &Value::Text("xin chào 🐔".into()));
    assert_eq!(
        row["dt"],
        &Value::DateTime(
            NaiveDateTime::parse_from_str("2024-02-29 13:14:15.123456", "%Y-%m-%d %H:%M:%S%.f")
                .unwrap()
        )
    );
    assert_eq!(
        row["ts"],
        &Value::DateTime(
            NaiveDateTime::parse_from_str("2024-01-02 03:04:05", "%Y-%m-%d %H:%M:%S").unwrap()
        )
    );
    assert_eq!(
        row["da"],
        &Value::Date(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
    );
    assert_eq!(
        row["tm"],
        &Value::Other {
            type_name: "time".into(),
            text: "-838:59:59".into()
        }
    );
    assert_eq!(row["dbl"], &Value::Float(1.5));
    assert_eq!(row["vb"], &Value::Bytes(vec![0xDE, 0xAD, 0xBE, 0xEF]));
    assert_eq!(row["sbig"], &Value::Int(i64::MIN));
    assert_eq!(row["ti"], &Value::Int(-7));
    // Row 2: everything but the key is NULL.
    assert!(
        rows[1][1..].iter().all(|v| *v == Value::Null),
        "{:?}",
        rows[1]
    );
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_transaction_state_and_use_database(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE TABLE tx_t (id INT PRIMARY KEY)").await;
    assert!(!s.in_transaction());
    s.begin().await.expect("begin");
    assert!(s.in_transaction());
    run(s.as_mut(), "INSERT INTO tx_t VALUES (1)").await;
    s.rollback().await.expect("rollback");
    assert!(!s.in_transaction());
    let c = run(s.as_mut(), "SELECT COUNT(*) FROM tx_t").await;
    assert_eq!(c.rows(), vec![vec![Value::Int(0)]]);
    // A transaction started by a statement is tracked too.
    run(s.as_mut(), "START TRANSACTION").await;
    assert!(s.in_transaction());
    run(s.as_mut(), "INSERT INTO tx_t VALUES (2)").await;
    s.commit().await.expect("commit");
    assert!(!s.in_transaction());

    s.use_database("information_schema").await.expect("use");
    let c = run(s.as_mut(), "SELECT DATABASE()").await;
    assert_eq!(
        c.rows(),
        vec![vec![Value::Text("information_schema".into())]]
    );
    let err = s.use_database("nc_no_such_db_4711").await.unwrap_err();
    assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE, "{err:?}");
    // A `USE` run as a statement is what `current_database` reports.
    run(s.as_mut(), "USE mysql").await;
    assert_eq!(
        s.current_database().await.expect("current database"),
        Some("mysql".to_owned())
    );

    let mut other = session(
        conn.as_ref(),
        SessionOptions {
            database: Some("information_schema".into()),
            read_only: false,
        },
    )
    .await;
    let c = run(other.as_mut(), "SELECT DATABASE()").await;
    assert_eq!(
        c.rows(),
        vec![vec![Value::Text("information_schema".into())]]
    );
    assert!(s.is_alive().await);
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_server_error_keeps_message(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    let err = try_run(s.as_mut(), "SELECT * FROM nc_missing_table")
        .await
        .err()
        .expect("missing table");
    assert_eq!(err.code, codes::DB_SERVER_ERROR, "{err:?}");
    assert_eq!(
        err.params.get("server_code").map(String::as_str),
        Some("1146")
    );
    assert_eq!(
        err.params.get("sqlstate").map(String::as_str),
        Some("42S02")
    );
    assert!(err.detail.unwrap_or_default().contains("nc_missing_table"));
    select_one(s.as_mut()).await;
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_lost_session_reports_connection_lost(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut victim = default_session(conn.as_ref()).await;
    let mut killer = default_session(conn.as_ref()).await;
    let c = run(victim.as_mut(), "SELECT CONNECTION_ID()").await;
    let id = match &c.rows()[0][0] {
        Value::UInt(v) => *v,
        Value::Int(v) => u64::try_from(*v).unwrap(),
        other => panic!("{other:?}"),
    };
    victim.begin().await.expect("begin");
    run(killer.as_mut(), &format!("KILL {id}")).await;
    let err = try_run(victim.as_mut(), "SELECT 1")
        .await
        .err()
        .expect("killed connection");
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST, "{err:?}");
    assert!(!victim.in_transaction());
    let again = try_run(victim.as_mut(), "SELECT 1").await.err().unwrap();
    assert_eq!(again.code, codes::SESSION_CONNECTION_LOST);
    assert!(!victim.is_alive().await);
    // The metadata pool and other sessions are unaffected.
    conn.ping().await.expect("pool still works");
    select_one(killer.as_mut()).await;
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_session_tracks_no_backslash_escapes(version: &str) {
    let db = containers::mysql(version).await;
    let conn = MySqlConnection::connect(params(&db, TlsMode::Disable))
        .await
        .expect("connect");
    let mut s = conn
        .open_mysql_session(SessionOptions::default())
        .await
        .expect("session");
    assert!(!s.no_backslash_escapes());
    run(
        &mut s,
        "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
    )
    .await;
    assert!(s.no_backslash_escapes());
    run(&mut s, "SET SESSION sql_mode = ''").await;
    assert!(!s.no_backslash_escapes());
    Connection::close(&conn).await;
    db.cleanup().await;
}

/// `refresh_lexer_mode` reads `sql_mode` (ANSI_QUOTES has no status flag),
/// and the server really lexes strings the way the mode says.
async fn mysql_session_refreshes_lexer_mode(version: &str) {
    let db = containers::mysql(version).await;
    let conn = MySqlConnection::connect(params(&db, TlsMode::Disable))
        .await
        .expect("connect");
    let mut s = conn
        .open_mysql_session(SessionOptions::default())
        .await
        .expect("session");
    let mode = |backslash_escapes, ansi_quotes| LexerMode {
        backslash_escapes,
        ansi_quotes,
    };
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), mode(true, false));
    run(&mut s, "SET SESSION sql_mode = 'ANSI_QUOTES'").await;
    assert!(!s.lexer_mode().ansi_quotes, "not seen before the refresh");
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), mode(true, true));
    // `"a"` is an identifier now: the column, not a string.
    let rows = run(&mut s, "SELECT \"a\" FROM (SELECT 7 AS a) AS t")
        .await
        .rows();
    assert_eq!(rows, [[Value::Int(7)]]);
    run(&mut s, "SET SESSION sql_mode = 'ANSI,NO_BACKSLASH_ESCAPES'").await;
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), mode(false, true));
    // A backslash is an ordinary character: '\' is a complete string.
    let rows = run(&mut s, "SELECT 'x\\'").await.rows();
    assert_eq!(rows, [[Value::Text("x\\".into())]]);
    run(&mut s, "SET SESSION sql_mode = ''").await;
    assert_eq!(s.refresh_lexer_mode().await.unwrap(), mode(true, false));
    assert_eq!(s.flavor(), SqlFlavor::MySql);
    // The client charset is read along with it.
    assert_eq!(s.client_charset().as_deref(), Some("utf8mb4"));
    run(&mut s, "SET NAMES gbk").await;
    s.refresh_lexer_mode().await.unwrap();
    assert_eq!(s.client_charset().as_deref(), Some("gbk"));
    run(&mut s, "SET NAMES utf8mb4").await;
    s.refresh_lexer_mode().await.unwrap();
    assert_eq!(s.client_charset().as_deref(), Some("utf8mb4"));
    Connection::close(&conn).await;
    db.cleanup().await;
}

async fn mysql_tunnel_via_sshd(version: &str) {
    let db = containers::mysql(version).await;
    let sshd = containers::sshd().await;
    let target_port = if is_external(&db) { db.port } else { 3306 };
    let spec = TunnelSpec {
        ssh: SshConfig {
            host: sshd.host.clone(),
            port: sshd.port,
            username: sshd.user.clone(),
            auth: SshAuth::Password,
            keepalive_secs: 30,
        },
        target_host: db.network_alias.clone(),
        target_port,
        password: Some(SecretString::from(sshd.password.clone())),
        key_passphrase: None,
        private_key_pem: None,
    };
    let tunnel = Tunnel::start(spec, Arc::new(TrustAll), Duration::from_secs(10))
        .await
        .expect("tunnel up");
    let mut p = params(&db, TlsMode::Disable);
    p.config.endpoint = Endpoint::Tcp {
        host: db.network_alias.clone(),
        port: target_port,
    };
    p.tcp_override = Some(tunnel.local_addr());
    let conn = nc_driver_mysql::driver()
        .connect(p)
        .await
        .expect("connect via tunnel");
    conn.ping().await.expect("ping via tunnel");
    let mut s = default_session(conn.as_ref()).await;
    select_one(s.as_mut()).await;
    conn.close().await;
    tunnel.close().await;
    db.cleanup().await;
}

/// TLS params using the container's own auto-generated CA (or `ca_file`).
async fn tls_params(db: &TestDb, mode: TlsMode, ca_file: &str) -> ConnectParams {
    let roots = container_file(&db.network_alias, ca_file).await;
    let mut p = params(db, mode);
    p.config.tls.mode = mode;
    p.tls = Some(TlsMaterial {
        mode,
        roots_pem: vec![roots],
        client_cert_pem: None,
        client_key_pem: None,
    });
    p
}

async fn ssl_cipher(conn: &dyn Connection) -> Value {
    let mut s = default_session(conn).await;
    let c = run(s.as_mut(), "SHOW SESSION STATUS LIKE 'Ssl_cipher'").await;
    c.rows()[0][1].clone()
}

/// The stock `mysql:5.7` image links OpenSSL 1.0.2 without ECDHE, and rustls
/// only does ECDHE key exchange, so there is no TLS with that server build.
fn stock_image_without_ecdhe(version: &str) -> bool {
    version.starts_with("5.")
}

/// Against a server we cannot speak TLS to: verifying modes fail with
/// `tls.handshake_failed`; `Prefer` falls back to plaintext with a warning.
async fn assert_tls_unavailable(db: &TestDb) {
    let ca = "/var/lib/mysql/ca.pem";
    for mode in [TlsMode::VerifyCa, TlsMode::VerifyFull] {
        let err = nc_driver_mysql::driver()
            .connect(tls_params(db, mode, ca).await)
            .await
            .err()
            .expect("no common cipher");
        assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{mode:?}: {err:?}");
    }
    let mut p = params(db, TlsMode::Require);
    p.config.tls.mode = TlsMode::Require;
    let err = nc_driver_mysql::driver()
        .connect(p)
        .await
        .err()
        .expect("require");
    assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");

    let mut p = params(db, TlsMode::Prefer);
    p.config.tls.mode = TlsMode::Prefer;
    let conn = nc_driver_mysql::driver()
        .connect(p)
        .await
        .expect("prefer falls back");
    let warnings = conn.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].code, codes::TLS_PREFER_PLAINTEXT_FALLBACK);
    assert_eq!(ssl_cipher(conn.as_ref()).await, Value::Text(String::new()));
    conn.close().await;
}

async fn mysql_tls_verify_ca_with_container_ca(version: &str) {
    let db = containers::mysql_container(version).await;
    if stock_image_without_ecdhe(version) {
        return assert_tls_unavailable(&db).await;
    }
    let ca = "/var/lib/mysql/ca.pem";

    // The right CA: chain is verified, the host name (127.0.0.1 vs the
    // auto-generated CN) is not.
    let conn = nc_driver_mysql::driver()
        .connect(tls_params(&db, TlsMode::VerifyCa, ca).await)
        .await
        .expect("verify-ca with container CA");
    let cipher = ssl_cipher(conn.as_ref()).await;
    assert!(
        matches!(&cipher, Value::Text(t) if !t.is_empty()),
        "{cipher:?}"
    );
    conn.close().await;

    // A certificate that is not the server's issuer → handshake fails.
    let wrong = tls_params(&db, TlsMode::VerifyCa, "/var/lib/mysql/client-cert.pem").await;
    let err = nc_driver_mysql::driver()
        .connect(wrong)
        .await
        .err()
        .expect("wrong CA");
    assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");

    // VerifyFull also checks the name, which the auto-generated cert lacks.
    let full = tls_params(&db, TlsMode::VerifyFull, ca).await;
    let err = nc_driver_mysql::driver()
        .connect(full)
        .await
        .err()
        .expect("name check");
    assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");

    // Require encrypts without verifying anything; Prefer behaves the same
    // when the server supports TLS.
    for mode in [TlsMode::Require, TlsMode::Prefer] {
        let mut p = params(&db, mode);
        p.config.tls.mode = mode;
        let conn = nc_driver_mysql::driver()
            .connect(p)
            .await
            .unwrap_or_else(|e| panic!("{mode:?}: {e:?}"));
        let cipher = ssl_cipher(conn.as_ref()).await;
        assert!(
            matches!(&cipher, Value::Text(t) if !t.is_empty()),
            "{mode:?}"
        );
        assert!(conn.warnings().is_empty(), "{mode:?}");
        conn.close().await;
    }
    // Disable → plaintext.
    let conn = connect(&db).await;
    assert_eq!(ssl_cipher(conn.as_ref()).await, Value::Text(String::new()));
    conn.close().await;
}

async fn mysql_tls_verify_full_via_tunnel_checks_original_host(version: &str) {
    let db = containers::mysql_container(version).await;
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
        target_port: 3306,
        password: Some(SecretString::from(sshd.password.clone())),
        key_passphrase: None,
        private_key_pem: None,
    };
    let tunnel = Tunnel::start(spec, Arc::new(TrustAll), Duration::from_secs(10))
        .await
        .expect("tunnel up");
    let mut p = tls_params(&db, TlsMode::VerifyFull, "/var/lib/mysql/ca.pem").await;
    p.config.endpoint = Endpoint::Tcp {
        host: db.network_alias.clone(),
        port: 3306,
    };
    p.tcp_override = Some(tunnel.local_addr());
    let err = nc_driver_mysql::driver()
        .connect(p.clone())
        .await
        .err()
        .expect("auto-generated cert has no name for the host");
    assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");
    // The name checked is the configured host, not the tunnel's 127.0.0.1.
    let detail = err.detail.unwrap_or_default();
    assert!(detail.contains(&db.network_alias), "{detail}");

    // VerifyCa through the tunnel works and needs no warning.
    p.config.tls.mode = TlsMode::VerifyCa;
    if let Some(m) = p.tls.as_mut() {
        m.mode = TlsMode::VerifyCa;
    }
    let conn = nc_driver_mysql::driver()
        .connect(p)
        .await
        .expect("verify-ca via tunnel");
    assert!(conn.warnings().is_empty());
    conn.close().await;
    tunnel.close().await;
}

// ------------------------------- MySQL 5.7 with a TLS-capable OpenSSL build

/// TLS params for the `nc-test-mysql57-tls` server trusting `ca_pem`.
fn tls57_params(db: &TestDb, mode: TlsMode, ca_pem: &std::path::Path) -> ConnectParams {
    let mut p = params(db, mode);
    p.config.tls.mode = mode;
    p.tls = Some(TlsMaterial {
        mode,
        roots_pem: vec![std::fs::read(ca_pem).expect("read test CA")],
        client_cert_pem: None,
        client_key_pem: None,
    });
    p
}

async fn assert_cipher_negotiated(conn: &dyn Connection) {
    let cipher = ssl_cipher(conn).await;
    assert!(
        matches!(&cipher, Value::Text(t) if !t.is_empty()),
        "{cipher:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql57_tls_require_connects() {
    let db = containers::mysql57_tls().await;
    let mut p = params(&db, TlsMode::Require);
    p.config.tls.mode = TlsMode::Require;
    let conn = nc_driver_mysql::driver().connect(p).await.expect("require");
    let mut s = default_session(conn.as_ref()).await;
    select_one(s.as_mut()).await;
    assert_cipher_negotiated(conn.as_ref()).await;
    conn.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql57_tls_verify_ca_with_test_ca() {
    let db = containers::mysql57_tls().await;
    let p = tls57_params(&db, TlsMode::VerifyCa, &containers::mysql57_tls_ca_pem());
    let conn = nc_driver_mysql::driver()
        .connect(p)
        .await
        .expect("verify-ca");
    assert_cipher_negotiated(conn.as_ref()).await;
    conn.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql57_tls_verify_full_localhost() {
    let db = containers::mysql57_tls().await;
    let mut p = tls57_params(&db, TlsMode::VerifyFull, &containers::mysql57_tls_ca_pem());
    p.config.endpoint = Endpoint::Tcp {
        host: "localhost".into(),
        port: db.port,
    };
    let conn = nc_driver_mysql::driver()
        .connect(p)
        .await
        .expect("verify-full on localhost (in the SAN)");
    assert_cipher_negotiated(conn.as_ref()).await;
    conn.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql57_tls_verify_full_wrong_host_rejected() {
    let db = containers::mysql57_tls().await;
    let mut p = tls57_params(&db, TlsMode::VerifyFull, &containers::mysql57_tls_ca_pem());
    // Reach the server at its real address, but expect a name that is not in the SAN.
    p.config.endpoint = Endpoint::Tcp {
        host: "wrong.example".into(),
        port: db.port,
    };
    p.tcp_override = Some(std::net::SocketAddr::from(([127, 0, 0, 1], db.port)));
    let err = nc_driver_mysql::driver()
        .connect(p)
        .await
        .err()
        .expect("name mismatch");
    assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql57_tls_verify_ca_wrong_ca_rejected() {
    let db = containers::mysql57_tls().await;
    let p = tls57_params(
        &db,
        TlsMode::VerifyCa,
        &containers::mysql57_tls_other_ca_pem(),
    );
    let err = nc_driver_mysql::driver()
        .connect(p)
        .await
        .err()
        .expect("untrusted issuer");
    assert_eq!(err.code, codes::TLS_HANDSHAKE_FAILED, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql57_tls_prefer_uses_tls() {
    let db = containers::mysql57_tls().await;
    let mut p = params(&db, TlsMode::Prefer);
    p.config.tls.mode = TlsMode::Prefer;
    let conn = nc_driver_mysql::driver().connect(p).await.expect("prefer");
    assert_cipher_negotiated(conn.as_ref()).await;
    assert!(conn.warnings().is_empty(), "{:?}", conn.warnings());
    conn.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql57_tls_via_tunnel_verify_full() {
    let db = containers::mysql57_tls().await;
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
        target_port: 3306,
        password: Some(SecretString::from(sshd.password.clone())),
        key_passphrase: None,
        private_key_pem: None,
    };
    let tunnel = Tunnel::start(spec, Arc::new(TrustAll), Duration::from_secs(10))
        .await
        .expect("tunnel up");
    let mut p = tls57_params(&db, TlsMode::VerifyFull, &containers::mysql57_tls_ca_pem());
    // The name checked is the configured host (in the SAN), not the tunnel's
    // 127.0.0.1 and not the container name the tunnel dials.
    p.config.endpoint = Endpoint::Tcp {
        host: containers::MYSQL57_TLS_SAN_HOST.into(),
        port: 3306,
    };
    p.tcp_override = Some(tunnel.local_addr());
    let conn = nc_driver_mysql::driver()
        .connect(p)
        .await
        .expect("verify-full via tunnel");
    assert_cipher_negotiated(conn.as_ref()).await;
    assert!(conn.warnings().is_empty());
    conn.close().await;
    tunnel.close().await;
}

// ------------------------------------------- introspection and dialect

/// One object of every kind, with awkward names (reserved word, dash,
/// Vietnamese, backtick).
const FIXTURE: &[&str] = &[
    "CREATE TABLE `order` (
        id INT NOT NULL,
        tenant INT NOT NULL,
        `my-col` VARCHAR(50) NOT NULL,
        `tên khách` VARCHAR(100) NULL,
        `a``b` INT NULL,
        code VARCHAR(20) NOT NULL DEFAULT 'x',
        email VARCHAR(100) NULL,
        PRIMARY KEY (id, tenant),
        UNIQUE KEY uq_code (code),
        UNIQUE KEY uq_email (email),
        UNIQUE KEY uq_code_email (code, email),
        UNIQUE KEY uq_mycol_code (`my-col`, code),
        KEY ix_name (`tên khách`)
    ) DEFAULT CHARSET = utf8mb4",
    "CREATE TABLE nokey (a INT NULL, b INT NOT NULL, UNIQUE KEY uq_a (a), UNIQUE KEY uq_b (b))",
    "CREATE VIEW `v-order` AS SELECT id, code FROM `order`",
    "CREATE PROCEDURE `p``proc`() BEGIN SELECT 1; END",
    "CREATE FUNCTION f_add(a INT, b INT) RETURNS INT DETERMINISTIC NO SQL RETURN a + b",
    "CREATE TRIGGER `trg-order` BEFORE INSERT ON `order` FOR EACH ROW SET NEW.code = UPPER(NEW.code)",
];

async fn with_fixture(db: &TestDb) -> Box<dyn Connection> {
    let conn = connect(db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in FIXTURE {
        run(s.as_mut(), sql).await;
    }
    conn
}

fn introspector(conn: &dyn Connection) -> Arc<dyn SchemaIntrospector> {
    conn.as_sql().expect("sql connection").introspector()
}

fn tref(db: &TestDb, name: &str) -> TableRef {
    TableRef {
        database: db.database.clone(),
        schema: None,
        name: name.to_owned(),
    }
}

fn oref(db: &TestDb, kind: ObjectKind, name: &str, parent: Option<&str>) -> ObjectRef {
    ObjectRef {
        kind,
        database: db.database.clone(),
        schema: None,
        name: name.to_owned(),
        parent: parent.map(str::to_owned),
        signature: None,
    }
}

/// `(name, parent)` of every object of `kind`, sorted (the server's order
/// depends on its collation).
async fn objects(
    i: &dyn SchemaIntrospector,
    db: &TestDb,
    kind: ObjectKind,
) -> Vec<(String, Option<String>)> {
    let scope = ObjectScope {
        database: db.database.clone(),
        schema: None,
        kind,
    };
    let list = i.list_objects(&scope).await.expect("list_objects");
    for o in &list {
        assert_eq!(o.kind, kind, "{o:?}");
        assert_eq!(o.database, db.database, "{o:?}");
        assert_eq!(o.schema, None, "{o:?}");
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

async fn mysql_list_objects_all_kinds(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let i = i.as_ref();

    let dbs = i.list_databases().await.expect("list_databases");
    assert!(dbs.contains(&db.database), "{dbs:?}");
    // System schemas are listed too; hiding them is up to the UI.
    assert!(dbs.iter().any(|d| d == "information_schema"), "{dbs:?}");
    assert!(i.list_schemas(&db.database).await.unwrap().is_empty());

    use ObjectKind::*;
    assert_eq!(
        objects(i, &db, Table).await,
        named(&[("nokey", None), ("order", None)])
    );
    assert_eq!(objects(i, &db, View).await, named(&[("v-order", None)]));
    assert_eq!(objects(i, &db, Procedure).await, named(&[("p`proc", None)]));
    assert_eq!(objects(i, &db, Function).await, named(&[("f_add", None)]));
    assert_eq!(
        objects(i, &db, Trigger).await,
        named(&[("trg-order", Some("order"))])
    );
    assert_eq!(
        objects(i, &db, Index).await,
        named(&[
            ("PRIMARY", Some("order")),
            ("ix_name", Some("order")),
            ("uq_a", Some("nokey")),
            ("uq_b", Some("nokey")),
            ("uq_code", Some("order")),
            ("uq_code_email", Some("order")),
            ("uq_email", Some("order")),
            ("uq_mycol_code", Some("order")),
        ])
    );
    // MySQL has no schemas and no sequences.
    assert!(objects(i, &db, Schema).await.is_empty());
    assert!(objects(i, &db, Sequence).await.is_empty());
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_list_columns_of_weird_table(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let cols = i.list_columns(&tref(&db, "order")).await.expect("columns");
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "id",
            "tenant",
            "my-col",
            "tên khách",
            "a`b",
            "code",
            "email"
        ]
    );
    let ordinals: Vec<u32> = cols.iter().map(|c| c.ordinal).collect();
    assert_eq!(ordinals, [1, 2, 3, 4, 5, 6, 7]);
    // 5.7 shows a display width (`int(11)`), 8.0 does not.
    assert!(cols[0].db_type.starts_with("int"), "{:?}", cols[0]);
    assert_eq!(cols[2].db_type, "varchar(50)");
    let pk: Vec<bool> = cols.iter().map(|c| c.is_primary_key).collect();
    assert_eq!(pk, [true, true, false, false, false, false, false]);
    let nullable: Vec<bool> = cols.iter().map(|c| c.nullable).collect();
    assert_eq!(nullable, [false, false, false, true, true, false, true]);
    assert_eq!(cols[5].default.as_deref(), Some("x"));
    assert_eq!(cols[4].default, None);

    // `nokey.b` is a NOT NULL unique column: information_schema shows it as
    // `PRI`, but it is not a primary key.
    let cols = i.list_columns(&tref(&db, "nokey")).await.expect("columns");
    assert!(cols.iter().all(|c| !c.is_primary_key), "{cols:?}");

    let err = i
        .list_columns(&tref(&db, "no_such_table"))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{err:?}");
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_table_keys_pk_and_unique_not_null(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        i.table_keys(&tref(&db, "order")).await.expect("keys"),
        TableKeys {
            primary: s(&["id", "tenant"]),
            // uq_email and uq_code_email contain a nullable column.
            unique_not_null: vec![s(&["code"]), s(&["my-col", "code"])],
        }
    );
    assert_eq!(
        i.table_keys(&tref(&db, "nokey")).await.expect("keys"),
        TableKeys {
            primary: vec![],
            unique_not_null: vec![s(&["b"])],
        }
    );
    assert_eq!(
        i.table_keys(&tref(&db, "v-order")).await.expect("keys"),
        TableKeys::default()
    );
    conn.close().await;
    db.cleanup().await;
}

/// Creates `create` (a trigger `trigger` on `table`), checks that its SHOW
/// CREATE TRIGGER text splits into one balanced statement, edits it by
/// replacing `from` with `to`, runs the edit plan, and returns the session
/// for the caller's checks.
async fn edit_trigger_roundtrip(
    db: &TestDb,
    conn: &dyn Connection,
    s: &mut dyn SqlSession,
    trigger: &str,
    table: &str,
    create: &str,
    (from, to): (&str, &str),
) {
    use nc_core::ddl::{ObjectEdit, ObjectStep};
    use nc_core::sql::split_object_statements_checked;
    run(s, create).await;
    let i = introspector(conn);
    let obj = oref(db, ObjectKind::Trigger, trigger, Some(table));
    let ddl = i.object_ddl(&obj).await.expect("trigger ddl");
    let mode = LexerMode::for_flavor(SqlFlavor::MySql);
    let c = split_object_statements_checked(&format!("{ddl};\nSELECT 1;"), SqlFlavor::MySql, mode);
    assert!(c.balanced, "{ddl}");
    let texts: Vec<_> = c.spans.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, [ddl.as_str(), "SELECT 1"]);

    let text = ddl.replacen(from, to, 1);
    assert_ne!(text, ddl);
    let statements: Vec<String> = split_object_statements_checked(&text, SqlFlavor::MySql, mode)
        .spans
        .into_iter()
        .map(|s| s.text)
        .collect();
    let edit = ObjectEdit {
        original: Some(obj.clone()),
        kind: ObjectKind::Trigger,
        database: db.database.clone(),
        schema: None,
        text,
        original_fingerprint: None,
    };
    let server = ServerVersion::parse(&conn.server_info().await.unwrap()).unwrap();
    let plan = MySqlDialect
        .plan_object_apply(&edit, &statements, &server, mode)
        .expect("plan");
    for step in &plan.steps {
        match step {
            ObjectStep::RequireDefiner { definer } => {
                assert!(i.definer_allowed(definer).await.unwrap(), "{definer}");
            }
            ObjectStep::Run { statement, .. } => {
                run(s, &statement.sql).await;
            }
            ObjectStep::Probe { .. } => panic!("no probe for a trigger"),
        }
    }
    assert!(i.object_ddl(&obj).await.unwrap().contains(to));
}

/// Task 13 fix rounds 1-3: triggers whose bodies use a column named `end`
/// (review C1), a quoted nested label and a digit label on a nested REPEAT
/// (re-reviews) round-trip
/// through SHOW CREATE TRIGGER and the object splitter as one statement,
/// and their edit plans recreate them.
async fn mysql_object_split_roundtrips_show_create_trigger(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE TABLE ranges_t (id INT, start INT, end INT, x INT)",
    )
    .await;
    edit_trigger_roundtrip(
        &db,
        conn.as_ref(),
        s.as_mut(),
        "trg_end",
        "ranges_t",
        "CREATE TRIGGER trg_end BEFORE INSERT ON ranges_t FOR EACH ROW BEGIN\n  \
           SET NEW.end = NEW.start + 1;\n  \
           IF NEW.end > 5 THEN SET NEW.x = CASE WHEN NEW.end > 9 THEN 2 ELSE NEW.end END; END IF;\n\
         END",
        ("NEW.start + 1", "NEW.start + 2"),
    )
    .await;
    run(s.as_mut(), "INSERT INTO ranges_t (id, start) VALUES (1, 8)").await;
    let got = run(s.as_mut(), "SELECT end, x FROM ranges_t WHERE id = 1").await;
    assert_eq!(got.rows(), vec![vec![Value::Int(10), Value::Int(2)]]);

    run(s.as_mut(), "CREATE TABLE labels_t (id INT, x INT, y INT)").await;
    edit_trigger_roundtrip(
        &db,
        conn.as_ref(),
        s.as_mut(),
        "trg_label",
        "labels_t",
        "CREATE TRIGGER trg_label BEFORE INSERT ON labels_t FOR EACH ROW BEGIN \
           `l1`: BEGIN SET NEW.x = 1; END `l1`; \
           `l 2`: LOOP SET NEW.y = 7; LEAVE `l 2`; END LOOP `l 2`; \
         END",
        ("SET NEW.x = 1", "SET NEW.x = 3"),
    )
    .await;
    run(s.as_mut(), "INSERT INTO labels_t (id) VALUES (1)").await;
    let got = run(s.as_mut(), "SELECT x, y FROM labels_t WHERE id = 1").await;
    assert_eq!(got.rows(), vec![vec![Value::Int(3), Value::Int(7)]]);

    // Re-review 2: a digit label on a nested REPEAT (the reader once cut
    // here and the edit dropped the trigger). Read whole, it applies.
    run(s.as_mut(), "CREATE TABLE repeat_t (id INT, x INT, y INT)").await;
    edit_trigger_roundtrip(
        &db,
        conn.as_ref(),
        s.as_mut(),
        "trg_nested",
        "repeat_t",
        "CREATE TRIGGER trg_nested BEFORE INSERT ON repeat_t FOR EACH ROW REPEAT\n  \
           1a: REPEAT SET NEW.x = NEW.x + 1; UNTIL NEW.x > 2 END REPEAT 1a;\n  \
           SET NEW.y = 7;\n\
         UNTIL 1 END REPEAT",
        ("SET NEW.y = 7", "SET NEW.y = 8"),
    )
    .await;
    run(s.as_mut(), "INSERT INTO repeat_t (id, x) VALUES (1, 0)").await;
    let got = run(s.as_mut(), "SELECT x, y FROM repeat_t WHERE id = 1").await;
    assert_eq!(got.rows(), vec![vec![Value::Int(3), Value::Int(8)]]);
}

async fn mysql_object_ddl_table_and_view(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let ddl = |kind, name: &'static str, parent: Option<&'static str>| {
        let i = i.clone();
        let obj = oref(&db, kind, name, parent);
        async move { i.object_ddl(&obj).await }
    };

    let table = ddl(ObjectKind::Table, "order", None).await.expect("table");
    assert!(table.starts_with("CREATE TABLE `order`"), "{table}");
    assert!(table.contains("`tên khách`"), "{table}");
    assert!(table.contains("`a``b`"), "{table}");
    assert!(table.contains("PRIMARY KEY (`id`,`tenant`)"), "{table}");

    let view = ddl(ObjectKind::View, "v-order", None).await.expect("view");
    assert!(view.starts_with("CREATE "), "{view}");
    assert!(view.contains("VIEW `v-order` AS"), "{view}");

    let procedure = ddl(ObjectKind::Procedure, "p`proc", None)
        .await
        .expect("procedure");
    assert!(procedure.contains("PROCEDURE `p``proc`()"), "{procedure}");
    let function = ddl(ObjectKind::Function, "f_add", None)
        .await
        .expect("function");
    assert!(function.contains("FUNCTION `f_add`("), "{function}");
    assert!(function.contains("RETURN a + b"), "{function}");
    let trigger = ddl(ObjectKind::Trigger, "trg-order", Some("order"))
        .await
        .expect("trigger");
    assert!(trigger.contains("TRIGGER `trg-order`"), "{trigger}");
    assert!(trigger.contains("UPPER(NEW.code)"), "{trigger}");
    let database = ddl(ObjectKind::Database, "", None).await;
    // `name` is ignored for a database; the scope's database is used.
    let database = database.expect("database");
    assert!(
        database.starts_with(&format!("CREATE DATABASE `{}`", db.database)),
        "{database}"
    );

    for (kind, name) in [
        (ObjectKind::Table, "no_such"),
        (ObjectKind::View, "no_such"),
        (ObjectKind::Procedure, "no_such"),
        (ObjectKind::Function, "no_such"),
        (ObjectKind::Trigger, "no_such"),
    ] {
        let err = ddl(kind, name, None).await.unwrap_err();
        assert_eq!(err.code, codes::OBJECT_NOT_FOUND, "{kind:?}: {err:?}");
    }
    let err = ddl(ObjectKind::Index, "PRIMARY", Some("order"))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::DB_NOT_IMPLEMENTED, "{err:?}");
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_completion_schema_lists_columns(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_fixture(&db).await;
    let i = introspector(conn.as_ref());
    let table = |name: &str, cols: &[&str]| CompletionTable {
        schema: None,
        name: name.to_owned(),
        columns: cols.iter().map(|c| (*c).to_owned()).collect(),
    };
    assert_eq!(
        i.completion_schema(&db.database, None)
            .await
            .expect("completion"),
        vec![
            table("nokey", &["a", "b"]),
            table(
                "order",
                &[
                    "id",
                    "tenant",
                    "my-col",
                    "tên khách",
                    "a`b",
                    "code",
                    "email"
                ]
            ),
            table("v-order", &["id", "code"]),
        ]
    );
    assert!(
        i.completion_schema("nc_no_such_db_4711", None)
            .await
            .unwrap()
            .is_empty()
    );
    conn.close().await;
    db.cleanup().await;
}

/// Statements built by nc-core with `MySqlDialect` run correctly on the
/// server, in the default sql_mode and under `NO_BACKSLASH_ESCAPES`, and
/// store exactly the values that were rendered.
async fn mysql_dialect_statements_roundtrip_weird_identifiers(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE TABLE `order` (
            `my-col` VARCHAR(200) NOT NULL PRIMARY KEY,
            `tên khách` TEXT NULL,
            `a``b` VARBINARY(16) NULL,
            js JSON NULL,
            amount DECIMAL(30,10) NULL,
            at DATETIME(6) NULL,
            flag TINYINT NULL
        ) DEFAULT CHARSET = utf8mb4",
    )
    .await;
    let d = conn.as_sql().unwrap().dialect();
    let t = tref(&db, "order");
    let key = Value::Text("O'Reilly\\".into());
    let at = NaiveDateTime::parse_from_str("2024-02-29 13:14:15.123456", "%Y-%m-%d %H:%M:%S%.f")
        .unwrap();
    let kv = |k: &str, v: Value| (k.to_owned(), v);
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

    run(s.as_mut(), "SET @nc_base_mode = @@SESSION.sql_mode").await;
    for (no_backslash_escapes, ansi_quotes) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut extra = Vec::new();
        if no_backslash_escapes {
            extra.push("NO_BACKSLASH_ESCAPES");
        }
        if ansi_quotes {
            extra.push("ANSI_QUOTES");
        }
        run(
            s.as_mut(),
            &format!(
                "SET SESSION sql_mode = CONCAT_WS(',', NULLIF(@nc_base_mode, ''), NULLIF('{}', ''))",
                extra.join(",")
            ),
        )
        .await;
        let mode = run(
            s.as_mut(),
            "SELECT FIND_IN_SET('NO_BACKSLASH_ESCAPES', @@SESSION.sql_mode) > 0, \
                    FIND_IN_SET('ANSI_QUOTES', @@SESSION.sql_mode) > 0",
        )
        .await;
        assert_eq!(
            mode.rows(),
            vec![vec![
                Value::Int(i64::from(no_backslash_escapes)),
                Value::Int(i64::from(ansi_quotes))
            ]]
        );

        let evil = Value::Text("nul\0 tab\t nl\n \\'; DROP TABLE `order`; -- ".into());
        let json = serde_json::json!({ "k": "a\\b'c\u{0}" });
        let row = vec![
            kv("my-col", key.clone()),
            kv("tên khách", evil.clone()),
            kv("a`b", Value::Bytes(vec![0x00, 0x27, 0x5c, 0xff])),
            kv("js", Value::Json(json.clone())),
            kv(
                "amount",
                Value::Decimal("12345678901234567890.0123456789".into()),
            ),
            kv("at", Value::DateTime(at)),
            kv("flag", Value::Bool(true)),
        ];
        let plan = plan_edits(d.as_ref(), &t, &[RowEdit::Insert { values: row }]).unwrap();
        assert_eq!(run(s.as_mut(), &plan[0].sql).await.affected(), [Some(1)]);

        let select = build_paged_select(d.as_ref(), &t, &page).unwrap();
        let expected = vec![
            key.clone(),
            evil.clone(),
            Value::Bytes(vec![0x00, 0x27, 0x5c, 0xff]),
            Value::Json(json.clone()),
            Value::Decimal("12345678901234567890.0123456789".into()),
            Value::DateTime(at),
            Value::Int(1),
        ];
        assert_eq!(run(s.as_mut(), &select).await.rows(), vec![expected]);

        // IN / NOT IN lists carry the same literals in every sql_mode.
        let listed = |op: FilterOp, values: Vec<Value>| PageRequest {
            filters: vec![ColumnFilter {
                column: "my-col".into(),
                op,
                value: None,
                values,
            }],
            ..page.clone()
        };
        let in_list = listed(
            FilterOp::In,
            vec![Value::Text("other".into()), key.clone(), Value::Null],
        );
        let in_select = build_paged_select(d.as_ref(), &t, &in_list).unwrap();
        assert_eq!(
            run(s.as_mut(), &in_select).await.rows().len(),
            1,
            "{in_select}"
        );
        let not_in = listed(FilterOp::NotIn, vec![key.clone(), evil.clone()]);
        let not_in_select = build_paged_select(d.as_ref(), &t, &not_in).unwrap();
        assert!(
            run(s.as_mut(), &not_in_select).await.rows().is_empty(),
            "{not_in_select}"
        );
        let others = listed(FilterOp::NotIn, vec![Value::Text("other".into())]);
        let others_select = build_paged_select(d.as_ref(), &t, &others).unwrap();
        assert_eq!(run(s.as_mut(), &others_select).await.rows().len(), 1);

        // Plain-quoted text (no backslash) in SET, hex text in WHERE.
        let bobby = Value::Text("Bobby'); DROP TABLE `order`; -- ".into());
        let plan = plan_edits(
            d.as_ref(),
            &t,
            &[RowEdit::Update {
                key: vec![kv("my-col", key.clone())],
                changes: vec![kv("tên khách", bobby.clone()), kv("a`b", Value::Null)],
            }],
        )
        .unwrap();
        assert!(plan[0].sql.contains("'Bobby''); DROP"), "{}", plan[0].sql);
        assert_eq!(
            run(s.as_mut(), &plan[0].sql).await.affected(),
            [plan[0].expect_affected]
        );
        let rows = run(s.as_mut(), &select).await.rows();
        assert_eq!(rows[0][1], bobby);
        assert_eq!(rows[0][2], Value::Null);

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
        let count = run(s.as_mut(), "SELECT COUNT(*) FROM `order`").await;
        assert_eq!(count.rows(), vec![vec![Value::Int(0)]]);
    }
    conn.close().await;
    db.cleanup().await;
}

/// A NUL inside an identifier must not end the quoted name and let the rest
/// run as SQL (multi-statements are always on): every statement built from
/// such a name fails, and a sentinel table survives.
async fn mysql_nul_in_identifier_cannot_inject(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "CREATE TABLE sentinel (id INT PRIMARY KEY)").await;
    run(s.as_mut(), "INSERT INTO sentinel VALUES (1)").await;
    let d = conn.as_sql().unwrap().dialect();
    let i = introspector(conn.as_ref());
    let evil = "sentinel\0` WHERE 1; DROP TABLE sentinel; -- ";

    let page = PageRequest {
        offset: 0,
        limit: 10,
        sort: vec![SortSpec {
            column: evil.into(),
            desc: false,
        }],
        filters: vec![],
        raw_where: None,
    };
    let select = build_paged_select(d.as_ref(), &tref(&db, evil), &page).unwrap();
    assert!(!select.contains('\0'), "{select:?}");
    let err = try_run(s.as_mut(), &select).await.err().expect("must fail");
    assert_eq!(err.code, codes::DB_SERVER_ERROR, "{err:?}");
    // The same name as a sort column of the real table.
    let select = build_paged_select(d.as_ref(), &tref(&db, "sentinel"), &page).unwrap();
    assert!(try_run(s.as_mut(), &select).await.is_err());
    let plan = plan_edits(
        d.as_ref(),
        &tref(&db, evil),
        &[RowEdit::Delete {
            key: vec![(evil.to_owned(), Value::Int(1))],
        }],
    )
    .unwrap();
    assert!(try_run(s.as_mut(), &plan[0].sql).await.is_err());

    for kind in [
        ObjectKind::Table,
        ObjectKind::View,
        ObjectKind::Procedure,
        ObjectKind::Function,
        ObjectKind::Trigger,
    ] {
        // Not found, or 1103 "Incorrect table name" (it ends in a space).
        let err = i
            .object_ddl(&oref(&db, kind, evil, None))
            .await
            .unwrap_err();
        assert!(
            [codes::OBJECT_NOT_FOUND, codes::DB_SERVER_ERROR].contains(&err.code.as_str()),
            "{kind:?}: {err:?}"
        );
    }
    let mut evil_db = oref(&db, ObjectKind::Database, evil, None);
    evil_db.database = format!("{}\0`; DROP TABLE sentinel; -- ", db.database);
    assert!(i.object_ddl(&evil_db).await.is_err());

    let c = run(s.as_mut(), "SELECT id FROM sentinel").await;
    assert_eq!(c.rows(), vec![vec![Value::Int(1)]]);
    conn.close().await;
    db.cleanup().await;
}

/// `(database, name)` of each result column's source table.
fn sources(cols: &[ColumnMeta]) -> Vec<Option<(String, String)>> {
    cols.iter()
        .map(|c| {
            c.source_table.as_ref().map(|t| {
                assert_eq!(t.schema, None, "{t:?}");
                (t.database.clone(), t.name.clone())
            })
        })
        .collect()
}

fn source_columns(cols: &[ColumnMeta]) -> Vec<Option<&str>> {
    cols.iter().map(|c| c.source_column.as_deref()).collect()
}

async fn mysql_result_columns_report_source_table(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE TABLE `my-src` (id INT PRIMARY KEY, `tên` VARCHAR(10) NULL)",
    )
    .await;
    run(s.as_mut(), "CREATE TABLE other (id INT NOT NULL)").await;
    let src = |name: &str| Some((db.database.clone(), name.to_owned()));

    let c = run(s.as_mut(), "SELECT * FROM `my-src`").await;
    assert_eq!(
        sources(c.result_starts()[0]),
        vec![src("my-src"), src("my-src")]
    );

    let c = run(
        s.as_mut(),
        "SELECT m.id, m.id + 1 AS expr, o.id AS oid, NOW() FROM `my-src` m JOIN other o ON 1 = 1",
    )
    .await;
    assert_eq!(
        sources(c.result_starts()[0]),
        vec![src("my-src"), None, src("other"), None]
    );
    assert_eq!(
        source_columns(c.result_starts()[0]),
        [Some("id"), None, Some("id"), None]
    );
    assert_eq!(
        sources(run(s.as_mut(), "SELECT 1").await.result_starts()[0]),
        [None]
    );

    // An alias keeps the table's column name as `source_column`.
    let c = run(s.as_mut(), "SELECT id AS x, `tên` AS `y z` FROM `my-src`").await;
    let cols = c.result_starts()[0];
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["x", "y z"]);
    assert_eq!(sources(cols), vec![src("my-src"), src("my-src")]);
    assert_eq!(source_columns(cols), [Some("id"), Some("tên")]);
    conn.close().await;
    db.cleanup().await;
}

// -------------------------------------------------------- table model

async fn load(conn: &dyn Connection, db: &TestDb, tables: Option<&[&str]>) -> SchemaModel {
    let scope = ModelScope {
        database: db.database.clone(),
        schema: None,
        tables: tables.map(|t| t.iter().map(|n| (*n).to_owned()).collect()),
        lock_timeout_secs: None,
    };
    introspector(conn)
        .load_model(&scope)
        .await
        .expect("load_model")
}

async fn load_table(conn: &dyn Connection, db: &TestDb, name: &str) -> Table {
    let mut model = load(conn, db, Some(&[name])).await;
    assert_eq!(model.tables.len(), 1, "{name}");
    model.tables.remove(0)
}

/// Same table apart from ids, the `AUTO_INCREMENT` value and `has_rows`.
fn assert_model_eq(a: &Table, b: &Table) {
    assert_eq!(table_fingerprint(a), table_fingerprint(b), "{a:#?}\n{b:#?}");
}

fn column<'a>(t: &'a Table, name: &str) -> &'a Column {
    t.columns
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

fn index<'a>(t: &'a Table, name: &str) -> &'a Index {
    t.indexes
        .iter()
        .find(|i| i.name == name)
        .unwrap_or_else(|| panic!("no index {name}"))
}

fn literal(v: &str) -> Option<ColumnDefault> {
    Some(ColumnDefault::Literal { value: v.into() })
}

fn expression(sql: &str) -> Option<ColumnDefault> {
    Some(ColumnDefault::Expression { sql: sql.into() })
}

fn index_part(column: &str, length: Option<u32>) -> IndexPart {
    IndexPart {
        column: Some(column.into()),
        expression: None,
        length,
        descending: false,
    }
}

/// `customers` ← `orders` ← `order_items`.
async fn with_orders(db: &TestDb, version: &str) -> Box<dyn Connection> {
    let conn = connect(db).await;
    let mut s = default_session(conn.as_ref()).await;
    let check = if version == "8.0" {
        ", CONSTRAINT ck_qty CHECK (qty > 0)"
    } else {
        ""
    };
    for sql in [
        "CREATE TABLE customers (id INT NOT NULL PRIMARY KEY) DEFAULT CHARSET = utf8mb4".to_owned(),
        format!(
            "CREATE TABLE orders (
                id BIGINT(20) UNSIGNED NOT NULL AUTO_INCREMENT,
                customer_id INT(11) NOT NULL,
                code VARCHAR(40) NOT NULL DEFAULT 'it''s \\\\ NULL' COMMENT 'mã đơn',
                legacy VARCHAR(20) CHARACTER SET latin1 COLLATE latin1_bin NULL,
                exact VARCHAR(20) COLLATE utf8mb4_bin NULL DEFAULT '',
                qty INT NULL DEFAULT 1,
                double_qty INT GENERATED ALWAYS AS (qty * 2) STORED,
                updated DATETIME(3) NULL DEFAULT CURRENT_TIMESTAMP(3)
                    ON UPDATE CURRENT_TIMESTAMP(3),
                PRIMARY KEY (id),
                UNIQUE KEY uq_code (code),
                KEY ix_prefix (customer_id, code(10)),
                CONSTRAINT fk_customer FOREIGN KEY (customer_id) REFERENCES customers (id)
                    ON DELETE CASCADE ON UPDATE NO ACTION
                {check}
            ) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci
              COMMENT = 'đơn hàng' AUTO_INCREMENT = 100"
        ),
        "CREATE TABLE order_items (
            id INT NOT NULL PRIMARY KEY,
            order_id BIGINT UNSIGNED NOT NULL,
            CONSTRAINT fk_items_order FOREIGN KEY (order_id) REFERENCES orders (id)
        ) DEFAULT CHARSET = utf8mb4"
            .to_owned(),
    ] {
        run(s.as_mut(), &sql).await;
    }
    conn
}

async fn mysql_load_model_reads_everything(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_orders(&db, version).await;
    let model = load(conn.as_ref(), &db, Some(&["orders"])).await;
    assert!(model.defaults.charset.is_some() && model.defaults.collation.is_some());
    assert!(model.views.is_empty() && model.triggers.is_empty() && model.routines.is_empty());
    assert_eq!(model.tables.len(), 1);
    let t = &model.tables[0];

    assert_eq!(t.table, tref(&db, "orders"));
    let plain = |name: &str, data_type: &str, nullable: bool| Column {
        id: column(t, name).id.clone(),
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
                auto_increment: true,
                ..plain("id", "bigint unsigned", false)
            },
            plain("customer_id", "int", false),
            Column {
                default: literal("it's \\ NULL"),
                comment: Some("mã đơn".into()),
                ..plain("code", "varchar(40)", false)
            },
            Column {
                charset: Some("latin1".into()),
                collation: Some("latin1_bin".into()),
                ..plain("legacy", "varchar(20)", true)
            },
            Column {
                default: literal(""),
                collation: Some("utf8mb4_bin".into()),
                ..plain("exact", "varchar(20)", true)
            },
            Column {
                default: literal("1"),
                ..plain("qty", "int", true)
            },
            Column {
                generated: Some(GeneratedColumn {
                    expression: "(`qty` * 2)".into(),
                    stored: true,
                }),
                ..plain("double_qty", "int", true)
            },
            Column {
                default: expression("CURRENT_TIMESTAMP(3)"),
                on_update: Some("CURRENT_TIMESTAMP(3)".into()),
                ..plain("updated", "datetime(3)", true)
            },
        ]
    );

    let pk = t.primary_key.as_ref().expect("primary key");
    assert_eq!(
        (&pk.name, pk.columns.as_slice()),
        (&None, &["id".to_owned()][..])
    );
    assert!(pk.unsupported.is_empty());

    let plain_index = |name: &str, unique: bool, parts: Vec<IndexPart>| Index {
        id: index(t, name).id.clone(),
        name: name.into(),
        parts,
        unique,
        method: Some("BTREE".into()),
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    };
    assert_eq!(
        t.indexes,
        [
            plain_index(
                "ix_prefix",
                false,
                vec![
                    index_part("customer_id", None),
                    index_part("code", Some(10))
                ]
            ),
            plain_index("uq_code", true, vec![index_part("code", None)]),
        ]
    );

    assert_eq!(t.foreign_keys.len(), 1);
    let fk = &t.foreign_keys[0];
    assert_eq!(fk.name, "fk_customer");
    assert_eq!(fk.columns, ["customer_id"]);
    assert_eq!(fk.ref_table, tref(&db, "customers"));
    assert_eq!(fk.ref_columns, ["id"]);
    assert_eq!(fk.on_delete, FkAction::Cascade);
    assert_eq!(fk.on_update, FkAction::NoAction);
    assert!(fk.unsupported.is_empty());

    let checks: Vec<(&str, &str)> = t
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.expression.as_str()))
        .collect();
    if version == "8.0" {
        assert_eq!(checks, [("ck_qty", "(`qty` > 0)")]);
        assert!(t.checks[0].unsupported.is_empty());
    } else {
        assert!(checks.is_empty());
    }

    assert_eq!(
        t.options,
        TableOptions {
            engine: Some("InnoDB".into()),
            charset: Some("utf8mb4".into()),
            collation: Some("utf8mb4_unicode_ci".into()),
            comment: Some("đơn hàng".into()),
            auto_increment: Some(100),
            tablespace: None,
            partition: None,
        }
    );
    assert_eq!(
        t.referenced_by,
        [InboundForeignKey {
            name: "fk_items_order".into(),
            table: tref(&db, "order_items"),
            columns: vec!["order_id".into()],
            ref_columns: vec!["id".into()],
        }]
    );
    assert_eq!(t.unsupported, Vec::<String>::new());
    assert_eq!(t.has_rows, Some(false));

    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "INSERT INTO customers VALUES (1)").await;
    run(s.as_mut(), "INSERT INTO orders (customer_id) VALUES (1)").await;
    let after = load_table(conn.as_ref(), &db, "orders").await;
    assert_eq!(after.has_rows, Some(true));
    // Not the statistics 8.0 caches for a day.
    assert_eq!(after.options.auto_increment, Some(101));
    assert_model_eq(t, &after);
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_load_model_same_fingerprint_on_reload(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_orders(&db, version).await;
    let first = load(conn.as_ref(), &db, None).await;
    let names: Vec<&str> = first.tables.iter().map(|t| t.table.name.as_str()).collect();
    assert_eq!(names, ["customers", "order_items", "orders"]);
    let second = load(
        conn.as_ref(),
        &db,
        Some(&["orders", "customers", "order_items"]),
    )
    .await;
    for a in &first.tables {
        let b = second.tables.iter().find(|b| b.table == a.table).unwrap();
        assert_model_eq(a, b);
        assert_ne!(a.id, b.id, "ids are fresh");
    }
    let mut s = default_session(conn.as_ref()).await;
    run(s.as_mut(), "ALTER TABLE orders COMMENT = 'x'").await;
    let changed = load_table(conn.as_ref(), &db, "orders").await;
    let before = second.tables.iter().find(|t| t.table == changed.table);
    assert_ne!(
        table_fingerprint(before.unwrap()),
        table_fingerprint(&changed)
    );
    conn.close().await;
    db.cleanup().await;
}

/// Views and missing tables are left out; a missing database is an error.
async fn mysql_load_model_scope(version: &str) {
    let db = containers::mysql(version).await;
    let conn = with_fixture(&db).await;
    let all = load(conn.as_ref(), &db, None).await;
    let names: Vec<&str> = all.tables.iter().map(|t| t.table.name.as_str()).collect();
    assert_eq!(names, ["nokey", "order"]);
    let some = load(
        conn.as_ref(),
        &db,
        Some(&["order", "v-order", "no_such_table", "ORDER"]),
    )
    .await;
    assert_eq!(some.tables.len(), 1);
    let order = &some.tables[0];
    assert_eq!(order.table, tref(&db, "order"));
    assert_eq!(
        order.primary_key.as_ref().unwrap().columns,
        ["id", "tenant"]
    );
    assert!(column(order, "a`b").nullable && column(order, "tên khách").nullable);
    assert!(load(conn.as_ref(), &db, Some(&[])).await.tables.is_empty());

    let scope = ModelScope {
        database: "nc_no_such_db_4711".into(),
        schema: None,
        tables: None,
        lock_timeout_secs: None,
    };
    let e = introspector(conn.as_ref())
        .load_model(&scope)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DB_UNKNOWN_DATABASE, "{e:?}");
    conn.close().await;
    db.cleanup().await;
}

/// Text the server mangles in `information_schema` (non-ASCII and quoted
/// expressions on 8.0, characters outside the BMP, binary defaults) is read
/// intact, and running it again gives the same table.
async fn mysql_load_model_text_is_lossless(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE TABLE src (
            `tên` VARCHAR(20) NULL,
            `odd``\n  KEY ``x`` (``a``)` INT NULL,
            emoji VARCHAR(20) NOT NULL DEFAULT '😀?',
            question VARCHAR(20) NULL DEFAULT 'why?',
            now_text VARCHAR(20) NULL DEFAULT 'CURRENT_TIMESTAMP',
            multi VARCHAR(20) NULL DEFAULT 'a\\nb) DEFAULT (',
            raw VARBINARY(10) NULL DEFAULT X'FF00',
            padded BINARY(4) NOT NULL DEFAULT 'ab',
            bits BIT(3) NULL DEFAULT b'101',
            kind ENUM('Đỏ','it''s','A,b') NOT NULL DEFAULT 'Đỏ',
            lost ENUM('😀','ok') NULL,
            zf INT(5) ZEROFILL NULL,
            g VARCHAR(80) GENERATED ALWAYS AS (concat(`tên`, 'đường 😀 \\'\\\\')) VIRTUAL
        ) DEFAULT CHARSET = utf8mb4",
    )
    .await;
    let t = load_table(conn.as_ref(), &db, "src").await;
    // 5.7 tells this default only once the table has a row.
    let emoji_known = version != "5.7";
    assert_eq!(column(&t, "emoji").unsupported.is_empty(), emoji_known);
    run(s.as_mut(), "INSERT INTO src (zf) VALUES (1)").await;
    let t = load_table(conn.as_ref(), &db, "src").await;
    assert!(column(&t, "emoji").unsupported.is_empty());
    let default = |name: &str| column(&t, name).default.clone();
    assert_eq!(t.columns[1].name, "odd`\n  KEY `x` (`a`)");
    assert_eq!(default("emoji"), literal("😀?"));
    assert_eq!(default("question"), literal("why?"));
    assert_eq!(default("now_text"), literal("CURRENT_TIMESTAMP"));
    assert_eq!(default("multi"), literal("a\nb) DEFAULT ("));
    assert_eq!(default("raw"), expression("0xFF00"));
    assert_eq!(default("padded"), expression("0x61620000"));
    assert_eq!(default("bits"), expression("b'101'"));
    assert_eq!(default("kind"), literal("Đỏ"));
    assert_eq!(column(&t, "kind").data_type, "enum('Đỏ','it''s','A,b')");
    assert!(column(&t, "kind").unsupported.is_empty());
    assert_eq!(column(&t, "zf").data_type, "int(5) unsigned zerofill");
    // Not readable from the server at all: must not be redefined.
    assert_eq!(column(&t, "lost").unsupported, ["unreadable_labels"]);

    let g = column(&t, "g").generated.clone().expect("generated");
    assert!(!g.stored);
    assert!(g.expression.contains("đường 😀 \\'\\\\"), "{g:?}");
    assert!(g.expression.contains("`tên`"), "{g:?}");
    let (raw, emoji) = ("0xFF00", "'😀?'");
    run(
        s.as_mut(),
        &format!(
            "ALTER TABLE src
                MODIFY g VARCHAR(80) GENERATED ALWAYS AS ({}) VIRTUAL,
                MODIFY raw VARBINARY(10) NULL DEFAULT {raw},
                MODIFY padded BINARY(4) NOT NULL DEFAULT 0x61620000,
                MODIFY emoji VARCHAR(20) NOT NULL DEFAULT {emoji}",
            g.expression
        ),
    )
    .await;
    assert_model_eq(&t, &load_table(conn.as_ref(), &db, "src").await);
    conn.close().await;
    db.cleanup().await;
}

/// Attributes without a field in the model are named in `unsupported`.
async fn mysql_load_model_names_unmodelled_attributes(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE odd (
            name VARCHAR(100) NOT NULL,
            body TEXT NULL,
            place POINT NOT NULL,
            fmt VARCHAR(10) COLUMN_FORMAT FIXED NULL,
            self_name VARCHAR(100) NULL,
            PRIMARY KEY (name(20)),
            KEY ix_note (fmt) COMMENT 'n',
            FULLTEXT KEY ft_body (body) WITH PARSER ngram,
            FULLTEXT KEY ft_plain (name),
            SPATIAL KEY sp (place)
        ) DEFAULT CHARSET = utf8mb4 ROW_FORMAT = COMPRESSED KEY_BLOCK_SIZE = 8",
        "CREATE TABLE tree (id INT PRIMARY KEY, parent INT NULL,
            CONSTRAINT fk_parent FOREIGN KEY (parent) REFERENCES tree (id) ON DELETE SET NULL)",
        "CREATE TABLE parts (id INT NOT NULL, v INT NULL) COMMENT 'PARTITION BY'
            PARTITION BY RANGE (id)
            (PARTITION p0 VALUES LESS THAN (10), PARTITION p1 VALUES LESS THAN MAXVALUE)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let odd = load_table(conn.as_ref(), &db, "odd").await;
    let pk = odd.primary_key.as_ref().unwrap();
    assert_eq!(
        (pk.columns.as_slice(), pk.unsupported.as_slice()),
        (&["name".to_owned()][..], &["prefix".to_owned()][..])
    );
    assert_eq!(column(&odd, "fmt").unsupported, ["column_format"]);
    assert!(column(&odd, "place").unsupported.is_empty());
    assert_eq!(index(&odd, "ix_note").unsupported, ["comment"]);
    assert_eq!(index(&odd, "ft_body").unsupported, ["fulltext_parser"]);
    assert_eq!(index(&odd, "ft_body").method.as_deref(), Some("FULLTEXT"));
    assert!(index(&odd, "ft_plain").unsupported.is_empty());
    let sp = index(&odd, "sp");
    assert_eq!(sp.method.as_deref(), Some("SPATIAL"));
    assert_eq!(sp.parts, [index_part("place", None)]);
    let mut options = odd.unsupported.clone();
    options.sort();
    assert_eq!(options, ["KEY_BLOCK_SIZE=8", "row_format=COMPRESSED"]);

    // A self-reference is this table's own key, not another table's.
    let tree = load_table(conn.as_ref(), &db, "tree").await;
    assert_eq!(tree.foreign_keys[0].ref_table, tree.table);
    assert_eq!(tree.foreign_keys[0].on_delete, FkAction::SetNull);
    assert!(tree.referenced_by.is_empty());

    let parts = load_table(conn.as_ref(), &db, "parts").await;
    let partition = parts.options.partition.clone().expect("partition");
    assert!(partition.starts_with("PARTITION BY RANGE ("), "{partition}");
    assert!(
        partition.ends_with("MAXVALUE ENGINE = InnoDB)"),
        "{partition}"
    );
    assert!(parts.unsupported.is_empty());
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_load_model_marks_not_enforced_check(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "CREATE TABLE c (qty INT, name VARCHAR(20),
            CONSTRAINT a_loose CHECK (qty > 0) NOT ENFORCED,
            CONSTRAINT b_strict CHECK (name <> 'đường \\'😀'))",
    )
    .await;
    let t = load_table(conn.as_ref(), &db, "c").await;
    let checks: Vec<&Check> = t.checks.iter().collect();
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].name, "a_loose");
    assert_eq!(checks[0].expression, "(`qty` > 0)");
    assert_eq!(checks[0].unsupported, ["not_enforced"]);
    assert_eq!(checks[1].name, "b_strict");
    assert_eq!(checks[1].expression, "(`name` <> _utf8mb4'đường \\'😀')");
    assert!(checks[1].unsupported.is_empty());
    conn.close().await;
    db.cleanup().await;
}

async fn mysql_load_model_reads_8_0_attributes(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE parent (id INT, b INT, UNIQUE KEY u (id, b))",
        "CREATE TABLE n (
            id INT NOT NULL,
            b INT NULL,
            hidden INT NULL INVISIBLE,
            place GEOMETRY NOT NULL SRID 4326,
            u CHAR(36) NOT NULL DEFAULT (uuid()),
            at DATETIME NULL DEFAULT (now()),
            txt TEXT DEFAULT (concat('đỏ', 'a\\'b')),
            PRIMARY KEY (id DESC),
            KEY fx (b, (concat(u, 'đ'))),
            KEY hid (b) INVISIBLE,
            KEY down (b DESC, u(3)),
            CONSTRAINT fk FOREIGN KEY (id, b) REFERENCES parent (id, b) MATCH FULL
        ) DEFAULT CHARSET = utf8mb4",
    ] {
        run(s.as_mut(), sql).await;
    }
    let t = load_table(conn.as_ref(), &db, "n").await;
    assert_eq!(column(&t, "hidden").unsupported, ["invisible"]);
    assert_eq!(column(&t, "place").unsupported, ["srid"]);
    assert_eq!(column(&t, "u").default, expression("(uuid())"));
    assert_eq!(column(&t, "at").default, expression("(now())"));
    assert_eq!(
        column(&t, "txt").default,
        expression("(concat(_utf8mb4'đỏ',_utf8mb4'a\\'b'))")
    );
    assert_eq!(t.primary_key.as_ref().unwrap().unsupported, ["descending"]);
    let fx = index(&t, "fx");
    assert_eq!(fx.unsupported, ["expression"]);
    assert_eq!(fx.parts[0], index_part("b", None));
    assert_eq!(
        fx.parts[1].expression.as_deref(),
        Some("concat(`u`,_utf8mb4'đ')")
    );
    assert_eq!(index(&t, "hid").unsupported, ["invisible"]);
    let down = index(&t, "down");
    assert!(down.parts[0].descending && down.unsupported.is_empty());
    assert_eq!(down.parts[1].length, Some(3));
    assert_eq!(t.foreign_keys[0].unsupported, ["match_full"]);
    assert_model_eq(&t, &load_table(conn.as_ref(), &db, "n").await);
    conn.close().await;
    db.cleanup().await;
}

/// The server's configuration changes neither the model nor, after reading
/// one, what other queries on the same pool see.
async fn mysql_load_model_ignores_global_sql_mode(version: &str) {
    let db = containers::mysql_container(version).await;
    let conn = with_orders(&db, version).await;
    let before = load_table(conn.as_ref(), &db, "orders").await;
    let mut s = default_session(conn.as_ref()).await;
    run(
        s.as_mut(),
        "SET GLOBAL sql_mode = 'ANSI_QUOTES,NO_BACKSLASH_ESCAPES'",
    )
    .await;
    let other = connect(&db).await;
    assert_model_eq(&before, &load_table(other.as_ref(), &db, "orders").await);
    let ddl = introspector(other.as_ref())
        .object_ddl(&oref(&db, ObjectKind::Table, "orders", None))
        .await
        .expect("object_ddl");
    assert!(ddl.starts_with("CREATE TABLE \"orders\""), "{ddl}");
    other.close().await;
    conn.close().await;
    db.cleanup().await;
}

/// A user who may alter a table but not read it gets its structure, with
/// what could not be read marked as such.
async fn mysql_load_model_without_select(version: &str) {
    let db = containers::mysql_container(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, q VARCHAR(4) NULL DEFAULT 'a?') DEFAULT CHARSET = utf8mb4",
        "CREATE USER 'ddl'@'%' IDENTIFIED BY 'test-pass'",
        "GRANT ALTER, CREATE, DROP, INDEX, INSERT ON test.* TO 'ddl'@'%'",
    ] {
        run(s.as_mut(), sql).await;
    }
    let mut p = params(&db, TlsMode::Prefer);
    p.config.auth.username = Some("ddl".into());
    let limited = nc_driver_mysql::driver().connect(p).await.expect("connect");
    let t = load_table(limited.as_ref(), &db, "t").await;
    assert_eq!(t.has_rows, None);
    assert_eq!(column(&t, "q").unsupported, ["unreadable_default"]);
    limited.close().await;
    conn.close().await;
    db.cleanup().await;
}

/// 5.7 sorts names without regard to accents, which mixes the parts of these
/// keys (8.0 refuses such a pair of foreign key names).
async fn mysql_load_model_keys_differing_by_accent(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE gia (a INT, b INT, c INT, d INT, KEY ab (a, b), KEY cd (c, d))",
        "CREATE TABLE ban (a INT, b INT, c INT, d INT,
            KEY ix_gia (a, b), KEY ix_giá (c, d),
            CONSTRAINT fk_gia FOREIGN KEY (a, b) REFERENCES gia (a, b) ON DELETE CASCADE,
            CONSTRAINT fk_giá FOREIGN KEY (c, d) REFERENCES gia (c, d) ON DELETE SET NULL)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let cols = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let t = load_table(conn.as_ref(), &db, "ban").await;
    assert_eq!(
        index(&t, "ix_gia").parts,
        [index_part("a", None), index_part("b", None)]
    );
    assert_eq!(
        index(&t, "ix_giá").parts,
        [index_part("c", None), index_part("d", None)]
    );
    assert_eq!(t.indexes.len(), 2);
    let keys: Vec<_> = t
        .foreign_keys
        .iter()
        .map(|k| {
            (
                k.name.as_str(),
                k.columns.clone(),
                k.ref_columns.clone(),
                k.on_delete,
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            (
                "fk_gia",
                cols(&["a", "b"]),
                cols(&["a", "b"]),
                FkAction::Cascade
            ),
            (
                "fk_giá",
                cols(&["c", "d"]),
                cols(&["c", "d"]),
                FkAction::SetNull
            ),
        ]
    );
    let inbound: Vec<_> = load_table(conn.as_ref(), &db, "gia")
        .await
        .referenced_by
        .into_iter()
        .map(|k| (k.name, k.columns, k.ref_columns))
        .collect();
    assert_eq!(
        inbound,
        [
            ("fk_gia".to_owned(), cols(&["a", "b"]), cols(&["a", "b"])),
            ("fk_giá".to_owned(), cols(&["c", "d"]), cols(&["c", "d"])),
        ]
    );
    conn.close().await;
    db.cleanup().await;
}

/// A table that cannot be read from but whose structure is known loads with
/// unknown `has_rows`; one whose structure the server does not give fails the
/// call, by name. Neither changes what is said about a healthy table.
async fn mysql_load_model_with_broken_tables(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE discarded (id INT PRIMARY KEY, q VARCHAR(9) DEFAULT 'a?')
            DEFAULT CHARSET = utf8mb4 COMMENT = 'd'",
        "ALTER TABLE discarded DISCARD TABLESPACE",
        // A foreign key whose table is gone.
        "CREATE TABLE gone (id INT PRIMARY KEY)",
        "CREATE TABLE orphan (id INT, CONSTRAINT fk_gone FOREIGN KEY (id) REFERENCES gone (id))",
        "SET foreign_key_checks = 0",
        "DROP TABLE gone",
        "CREATE TABLE ok_table (id INT) COMMENT = 'fine'",
        "INSERT INTO ok_table VALUES (1)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let model = load(conn.as_ref(), &db, None).await;
    let table = |name: &str| model.tables.iter().find(|t| t.table.name == name).unwrap();
    assert_eq!(model.tables.len(), 3);
    assert_eq!(table("discarded").has_rows, None);
    assert_eq!(table("discarded").options.comment.as_deref(), Some("d"));
    assert_eq!(table("orphan").foreign_keys[0].ref_table, tref(&db, "gone"));
    assert_eq!(table("ok_table").has_rows, Some(true));
    assert_eq!(table("ok_table").options.comment.as_deref(), Some("fine"));

    for sql in [
        "CREATE TABLE child (id INT NOT NULL) ENGINE = MyISAM",
        "CREATE TABLE merged (id INT NOT NULL) ENGINE = MERGE UNION = (child)",
        "DROP TABLE child",
    ] {
        run(s.as_mut(), sql).await;
    }
    let scope = |tables: Option<Vec<String>>| ModelScope {
        database: db.database.clone(),
        schema: None,
        tables,
        lock_timeout_secs: None,
    };
    // `SHOW CREATE TABLE` fails for it too: no partial list.
    let i = introspector(conn.as_ref());
    let e = i.load_model(&scope(None)).await.unwrap_err();
    assert_eq!(e.code, codes::DB_SERVER_ERROR, "{e:?}");
    assert_eq!(e.params["server_code"], "1168", "{e:?}");
    assert_eq!(e.params["table"], "merged", "{e:?}");
    let ok = load_table(conn.as_ref(), &db, "ok_table").await;
    assert_model_eq(table("ok_table"), &ok);
    conn.close().await;
    db.cleanup().await;
}

/// `ALTER` shows the DDL, but `information_schema` only has the columns the
/// user has a privilege on. No retry helps, so the error does not offer one.
async fn mysql_load_model_hidden_columns(version: &str) {
    let db = containers::mysql_container(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT)",
        "CREATE USER 'part'@'%' IDENTIFIED BY 'test-pass'",
        "GRANT SELECT (id), ALTER ON test.t TO 'part'@'%'",
        "CREATE USER 'alter_only'@'%' IDENTIFIED BY 'test-pass'",
        "GRANT ALTER ON test.t TO 'alter_only'@'%'",
    ] {
        run(s.as_mut(), sql).await;
    }
    for (user, hidden) in [("part", "`a`, `b`"), ("alter_only", "`a`, `b`, `id`")] {
        let mut p = params(&db, TlsMode::Prefer);
        p.config.auth.username = Some(user.into());
        let limited = nc_driver_mysql::driver().connect(p).await.expect("connect");
        let scope = ModelScope {
            database: db.database.clone(),
            schema: None,
            tables: Some(vec!["t".into()]),
            lock_timeout_secs: None,
        };
        let e = introspector(limited.as_ref())
            .load_model(&scope)
            .await
            .unwrap_err();
        assert_eq!(e.code, codes::DB_SERVER_ERROR, "{e:?}");
        assert_eq!(e.params["reason"], "columns_hidden", "{e:?}");
        assert_eq!(e.params["table"], "t", "{e:?}");
        assert!(e.detail.as_deref().unwrap().ends_with(hidden), "{e:?}");
        limited.close().await;
    }
    conn.close().await;
    db.cleanup().await;
}

// --------------------------------------------------------------- render_changes

async fn ddl_options(conn: &dyn Connection, lock_mode: LockMode) -> DdlOptions {
    DdlOptions {
        server: ServerVersion::parse(&conn.server_info().await.unwrap()).unwrap(),
        lock_mode,
        lock_timeout_secs: 5,
        statement_timeout_secs: None,
    }
}

/// A session as the apply engine prepares it, from one with
/// `NO_BACKSLASH_ESCAPES`.
async fn ddl_session(conn: &dyn Connection) -> Box<dyn SqlSession> {
    let opts = ddl_options(conn, LockMode::Safe).await;
    let mut s = default_session(conn).await;
    run(
        s.as_mut(),
        "SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')",
    )
    .await;
    for sql in MySqlDialect.ddl_session_setup(&opts) {
        run(s.as_mut(), &sql).await;
    }
    let mode = run(s.as_mut(), "SELECT @@sql_mode").await.rows();
    let Value::Text(mode) = &mode[0][0] else {
        panic!("{mode:?}")
    };
    assert!(
        mode.contains("STRICT_TRANS_TABLES") && !mode.contains("BACKSLASH"),
        "{mode}"
    );
    s
}

/// Applies the edits of `draft` to `original`. Every label is checked on the
/// way: in safe mode the server runs a statement exactly when it is not
/// labelled Locking (or is a Locking one that asks for the lock opt-in,
/// `ALGORITHM=COPY`), and one it refuses runs without its clause.
///
/// `s` comes from [`ddl_session`].
async fn run_draft(
    conn: &dyn Connection,
    s: &mut dyn SqlSession,
    original: Option<&Table>,
    draft: &Table,
) -> Vec<DdlStatement> {
    let diff = nc_diff::diff_table(original, draft, None);
    let safe = ddl_options(conn, LockMode::Safe).await;
    let locking = ddl_options(conn, LockMode::AllowLocking).await;
    assert_eq!(
        MySqlDialect.validate_design(draft, &diff, &safe.server),
        vec![]
    );
    let statements = MySqlDialect.render_changes(&diff, &safe).unwrap();
    let unguarded = MySqlDialect.render_changes(&diff, &locking).unwrap();
    assert_eq!(statements.len(), unguarded.len());
    for (statement, unguarded) in statements.iter().zip(&unguarded) {
        match try_run(s, &statement.sql).await {
            Ok(_) => assert!(
                statement.impact != Impact::Locking || statement.requires_lock,
                "{}",
                statement.sql
            ),
            Err(e) => {
                assert_eq!(
                    MySqlDialect.ddl_failure(&e),
                    DdlFailure::AlgorithmUnsupported,
                    "{}: {e:?}",
                    statement.sql
                );
                assert_eq!(statement.impact, Impact::Locking, "{}", statement.sql);
                run(s, &unguarded.sql).await;
            }
        }
    }
    statements
}

/// [`run_draft`], after which the table is what the draft says.
async fn apply_draft(
    conn: &dyn Connection,
    s: &mut dyn SqlSession,
    db: &TestDb,
    original: Option<&Table>,
    draft: &Table,
) -> (Vec<DdlStatement>, Table) {
    let statements = run_draft(conn, s, original, draft).await;
    let after = load_table(conn, db, &draft.table.name).await;
    assert_model_eq(&after, &with_default_methods(draft));
    (statements, after)
}

/// `draft` with the method the engine gives an index that names none:
/// `load_model` always reports one. Task 10 does this before it diffs a
/// draft with the table read back.
fn with_default_methods(draft: &Table) -> Table {
    let mut t = draft.clone();
    let engine = t.options.engine.as_deref().unwrap_or("InnoDB");
    let default = if engine.eq_ignore_ascii_case("memory") {
        "HASH"
    } else {
        "BTREE"
    };
    for index in t.indexes.iter_mut().filter(|i| i.method.is_none()) {
        index.method = Some(default.into());
    }
    t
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

/// `CREATE TABLE` and `ALTER TABLE` give what the draft says, keep the rows
/// and run the way their labels promise.
async fn mysql_render_columns_roundtrip(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut ddl = ddl_session(conn.as_ref()).await;
    let is_8_0 = version == "8.0";
    let draft = Table {
        id: ElementId::new(),
        table: tref(&db, "đơn `hàng`"),
        columns: vec![
            Column {
                nullable: false,
                comment: Some("it's \\ 'mã'\nhai".into()),
                ..new_column("mã `số`", "bigint unsigned")
            },
            Column {
                default: literal("it's C:\\path"),
                charset: Some("utf8mb3".into()),
                collation: Some("utf8mb3_bin".into()),
                ..new_column("note", "varchar(20)")
            },
            Column {
                nullable: false,
                default: literal("a\\b"),
                ..new_column("state", "enum('a\\\\b','c''d')")
            },
            Column {
                default: expression("b'101'"),
                ..new_column("flags", "bit(8)")
            },
            Column {
                default: expression("0xFF00"),
                ..new_column("raw", "varbinary(8)")
            },
            Column {
                nullable: false,
                default: expression("CURRENT_TIMESTAMP(3)"),
                on_update: Some("CURRENT_TIMESTAMP(3)".into()),
                ..new_column("at", "timestamp(3)")
            },
            Column {
                default: literal("1.50"),
                ..new_column("amount", "decimal(10,2)")
            },
            new_column("body", "text"),
        ],
        primary_key: None,
        indexes: vec![],
        foreign_keys: vec![],
        checks: vec![],
        options: TableOptions {
            engine: Some("InnoDB".into()),
            charset: Some("utf8mb4".into()),
            collation: Some("utf8mb4_unicode_ci".into()),
            comment: Some("ghi \\ 'chú'".into()),
            ..TableOptions::default()
        },
        referenced_by: vec![],
        has_rows: None,
        unsupported: vec![],
    };
    let (_, created) = apply_draft(conn.as_ref(), ddl.as_mut(), &db, None, &draft).await;
    let mut s = default_session(conn.as_ref()).await;
    let name = MySqlDialect.qualified(&draft.table);
    for id in [1, 2] {
        let insert = format!("INSERT INTO {name} (`mã ``số```) VALUES ({id})");
        run(s.as_mut(), &insert).await;
    }

    // One change per column: each label is right on its own.
    let mut edited = created.clone();
    edited.columns[0].comment = Some("khác".into());
    edited.columns[1].default = literal("");
    edited.columns[2].data_type = "enum('a\\\\b','c''d','mới')".into();
    edited.columns[3].default = None;
    edited.columns[4].data_type = "varbinary(16)".into();
    edited.columns[5].comment = Some("khi nào".into());
    edited.columns[6].data_type = "decimal(12,2)".into();
    edited.columns.push(Column {
        default: literal("x"),
        ..new_column("extra", "varchar(10)")
    });
    edited.options.comment = None;
    let (statements, after) =
        apply_draft(conn.as_ref(), ddl.as_mut(), &db, Some(&created), &edited).await;
    let impacts: Vec<Impact> = statements.iter().map(|s| s.impact).collect();
    let add = if is_8_0 {
        Impact::Instant
    } else {
        Impact::Rewrite
    };
    assert_eq!(
        impacts,
        [
            Impact::InPlace, // comment
            Impact::Instant, // default
            Impact::Instant, // label
            Impact::Instant, // default
            Impact::InPlace, // length
            Impact::InPlace, // comment
            Impact::Locking, // type
            Impact::Instant, // table comment
            add,
        ]
    );

    // Renames, moves, nullability and drops.
    let mut edited = after.clone();
    edited.columns[1].name = "ghi `chú`".into();
    edited.columns[1].nullable = false;
    edited.columns[5].default = literal("2020-01-01 00:00:00.000");
    edited.columns.remove(7);
    let moved = edited.columns.pop().unwrap();
    edited.columns.insert(0, moved);
    edited.columns.insert(2, new_column("giữa", "int"));
    let (statements, after) =
        apply_draft(conn.as_ref(), ddl.as_mut(), &db, Some(&after), &edited).await;
    let lossy: Vec<&str> = statements
        .iter()
        .filter(|s| s.data_loss)
        .map(|s| s.explain_key.as_str())
        .collect();
    assert_eq!(
        lossy,
        [
            if is_8_0 {
                "mysql_drop_column_instant"
            } else {
                "mysql_drop_column_rewrite"
            },
            "mysql_column_not_null",
        ]
    );
    let rows = run(
        s.as_mut(),
        &format!("SELECT `mã ``số```, `ghi ``chú```, state, amount FROM {name} ORDER BY 1"),
    )
    .await
    .rows();
    let row = |id: u64| {
        vec![
            Value::UInt(id),
            Value::Text("it's C:\\path".into()),
            Value::Text("a\\b".into()),
            Value::Decimal("1.50".into()),
        ]
    };
    assert_eq!(rows, [row(1), row(2)]);

    let mut edited = after.clone();
    edited.options.engine = Some("MyISAM".into());
    edited.columns.push(new_column("cuối", "int"));
    apply_draft(conn.as_ref(), ddl.as_mut(), &db, Some(&after), &edited).await;
    db.cleanup().await;
}

type Edit = fn(&mut Table);

/// Edits the designer makes to a table with the columns of
/// [`mysql_render_labels_per_table_kind`], each a diff of its own.
fn designer_edits() -> Vec<(&'static str, Edit)> {
    fn col<'a>(t: &'a mut Table, name: &str) -> &'a mut Column {
        t.columns.iter_mut().find(|c| c.name == name).unwrap()
    }
    vec![
        ("default", |t| col(t, "qty").default = literal("5")),
        ("comment", |t| {
            col(t, "long_note").comment = Some("ghi chú".into())
        }),
        ("longer text", |t| {
            col(t, "long_note").data_type = "varchar(200)".into()
        }),
        ("label", |t| {
            col(t, "state").data_type = "enum('a','b','c')".into()
        }),
        ("table comment", |t| t.options.comment = Some("bảng".into())),
        ("rename", |t| {
            col(t, "long_note").name = "longer_note".into();
            let parts = t.indexes.iter_mut().flat_map(|i| &mut i.parts);
            for part in parts.filter(|p| p.column.as_deref() == Some("long_note")) {
                part.column = Some("longer_note".into());
            }
        }),
        ("not null", |t| col(t, "qty").nullable = false),
        ("nullable", |t| col(t, "qty").nullable = true),
        ("type", |t| col(t, "qty").data_type = "bigint".into()),
        ("move", |t| {
            let moved = t.columns.remove(2);
            t.columns.insert(1, moved);
        }),
        ("move last", |t| {
            let moved = t.columns.remove(1);
            t.columns.push(moved);
        }),
        ("add last", |t| t.columns.push(new_column("z1", "int"))),
        ("add two last", |t| {
            t.columns.push(new_column("z2", "int"));
            t.columns.push(new_column("z3", "varchar(10)"));
        }),
        ("add first", |t| {
            t.columns.insert(0, new_column("a0", "int"))
        }),
        ("add between", |t| {
            t.columns.insert(2, new_column("m1", "int"))
        }),
        ("drop", |t| t.columns.retain(|c| c.name != "m1")),
        ("several at once", |t| {
            t.columns.insert(2, new_column("m2", "int"));
            col(t, "qty").comment = Some("sl".into());
            col(t, "longer_note").data_type = "varchar(300)".into();
            t.columns.retain(|c| c.name != "z1");
        }),
    ]
}

/// The label tells whether the server runs a change online, whatever the
/// table is: [`apply_draft`] checks that for every statement.
async fn mysql_render_labels_per_table_kind(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    let is_8_0 = version == "8.0";
    // Name, more columns, more keys, options.
    let mut kinds = vec![
        ("plain", "", "", "ENGINE = InnoDB"),
        (
            "full_text",
            "",
            ", FULLTEXT KEY ft (body)",
            "ENGINE = InnoDB",
        ),
        ("spatial", "", ", SPATIAL KEY sp (place)", "ENGINE = InnoDB"),
        (
            "compressed",
            "",
            "",
            "ENGINE = InnoDB ROW_FORMAT = COMPRESSED",
        ),
        ("key_block", "", "", "ENGINE = InnoDB KEY_BLOCK_SIZE = 8"),
        (
            "virtual_column",
            ", twice INT GENERATED ALWAYS AS (id * 2) VIRTUAL",
            "",
            "ENGINE = InnoDB",
        ),
        (
            "virtual_indexed",
            ", twice INT GENERATED ALWAYS AS (id * 2) VIRTUAL",
            ", KEY ix_twice (twice)",
            "ENGINE = InnoDB",
        ),
        ("myisam", "", "", "ENGINE = MyISAM"),
        (
            "everything",
            ", twice INT GENERATED ALWAYS AS (id * 2) VIRTUAL",
            ", FULLTEXT KEY ft (body), SPATIAL KEY sp (place)",
            "ENGINE = InnoDB",
        ),
    ];
    if is_8_0 {
        kinds.push((
            "expression_index",
            "",
            ", KEY ex ((id + 1))",
            "ENGINE = InnoDB",
        ));
    }
    for (kind, columns, keys, options) in kinds {
        let sql = format!(
            "CREATE TABLE `{kind}` (
                id INT NOT NULL, qty INT NULL, long_note VARCHAR(100) NULL,
                state ENUM('a','b') NULL, body TEXT NULL, place POINT NOT NULL{columns},
                PRIMARY KEY (id), KEY ix_note (long_note(10)){keys}
            ) {options} DEFAULT CHARSET = utf8mb4"
        );
        run(s.as_mut(), &sql).await;
        let sql = format!(
            "INSERT INTO `{kind}` (id, qty, long_note, state, body, place) VALUES
                (1, 1, 'x', 'a', 'b', ST_GeomFromText('POINT(1 1)')),
                (2, 2, 'y', 'b', 'c', ST_GeomFromText('POINT(2 2)'))"
        );
        run(s.as_mut(), &sql).await;
        check_designer_edits(conn.as_ref(), &db, kind).await;
        check_key_edits(conn.as_ref(), &db, kind).await;
        if is_8_0 {
            check_check_edits(conn.as_ref(), &db, kind).await;
        }
        let rows = run(
            s.as_mut(),
            &format!("SELECT id, qty, longer_note, state, body FROM `{kind}` ORDER BY id"),
        )
        .await
        .rows();
        let text = |v: &str| Value::Text(v.into());
        assert_eq!(
            rows,
            [
                vec![
                    Value::Int(1),
                    Value::Int(1),
                    text("x"),
                    text("a"),
                    text("b")
                ],
                vec![
                    Value::Int(2),
                    Value::Int(2),
                    text("y"),
                    text("b"),
                    text("c")
                ],
            ],
            "{kind}"
        );
    }
    check_referenced_table(conn.as_ref(), &db).await;
    // Neither text nor geometry columns go with partitions and full text.
    run(
        s.as_mut(),
        "CREATE TABLE partitioned (
            id INT NOT NULL, qty INT NULL, long_note VARCHAR(100) NULL, state ENUM('a','b') NULL,
            PRIMARY KEY (id)
        ) DEFAULT CHARSET = utf8mb4 PARTITION BY HASH (id) PARTITIONS 2",
    )
    .await;
    check_designer_edits(conn.as_ref(), &db, "partitioned").await;
    check_key_edits(conn.as_ref(), &db, "partitioned").await;
    if is_8_0 {
        check_check_edits(conn.as_ref(), &db, "partitioned").await;
    }
    db.cleanup().await;
}

/// A table that another one and it itself point at. The server takes the
/// rename of such a column in place, not instantly.
async fn check_referenced_table(conn: &dyn Connection, db: &TestDb) {
    let mut s = default_session(conn).await;
    for sql in [
        "CREATE TABLE parent (
            id INT NOT NULL, code INT NOT NULL, up INT NULL, qty INT NULL,
            long_note VARCHAR(100) NULL, state ENUM('a','b') NULL,
            PRIMARY KEY (id), UNIQUE KEY ux_code (code), KEY ix_up (up),
            CONSTRAINT fk_up FOREIGN KEY (up) REFERENCES parent (code)
        ) DEFAULT CHARSET = utf8mb4",
        "CREATE TABLE child (
            id INT NOT NULL PRIMARY KEY, parent_id INT NULL,
            CONSTRAINT fk_parent FOREIGN KEY (parent_id) REFERENCES parent (id)
        ) DEFAULT CHARSET = utf8mb4",
        "INSERT INTO parent (id, code, up, qty) VALUES (1, 10, NULL, 1), (2, 20, 10, 2)",
        "INSERT INTO child VALUES (1, 2)",
    ] {
        run(s.as_mut(), sql).await;
    }
    let mut ddl = ddl_session(conn).await;
    let mut current = load_table(conn, db, "parent").await;
    assert_eq!(current.referenced_by.len(), 1);
    // Both in one diff: the second rename meets the keys as the first left
    // them. `up` only points at another column.
    for renames in [
        vec![("id", "key_id"), ("code", "key_code")],
        vec![("key_id", "key_code"), ("key_code", "key_id")],
        vec![("up", "upper")],
    ] {
        let mut draft = current.clone();
        let target = |name: &str| {
            let found = renames.iter().find(|(from, _)| *from == name);
            found.map_or(name.to_owned(), |(_, to)| (*to).to_owned())
        };
        for c in &mut draft.columns {
            c.name = target(&c.name);
        }
        let all = |names: &mut Vec<String>| {
            for name in names.iter_mut() {
                *name = target(name);
            }
        };
        all(&mut draft.primary_key.as_mut().unwrap().columns);
        for part in draft.indexes.iter_mut().flat_map(|i| &mut i.parts) {
            part.column = part.column.as_deref().map(target);
        }
        for fk in &mut draft.foreign_keys {
            all(&mut fk.columns);
            all(&mut fk.ref_columns);
        }
        for fk in &mut draft.referenced_by {
            all(&mut fk.ref_columns);
        }
        let (statements, after) = apply_draft(conn, ddl.as_mut(), db, Some(&current), &draft).await;
        assert!(statements.iter().all(|s| s.impact != Impact::Locking));
        current = after;
    }
    check_designer_edits(conn, db, "parent").await;
}

/// On 5.7 a `TIMESTAMP NOT NULL` whose default is dropped is given `ON UPDATE
/// CURRENT_TIMESTAMP`, so that every later UPDATE overwrites it: refused.
async fn mysql_render_timestamp_without_default(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut ddl = ddl_session(conn.as_ref()).await;
    run(
        ddl.as_mut(),
        "CREATE TABLE logs (
            id INT NOT NULL PRIMARY KEY, n INT NULL,
            made TIMESTAMP NOT NULL DEFAULT '2020-01-01 00:00:00',
            seen TIMESTAMP NULL DEFAULT '2020-01-01 00:00:00'
        )",
    )
    .await;
    run(
        ddl.as_mut(),
        "INSERT INTO logs VALUES (1, 1, '2019-05-05 05:05:05', NULL)",
    )
    .await;
    let mut current = load_table(conn.as_ref(), &db, "logs").await;
    let mut draft = current.clone();
    draft.columns[2].default = None;
    if version == "5.7" {
        let opts = ddl_options(conn.as_ref(), LockMode::Safe).await;
        let diff = nc_diff::diff_table(Some(&current), &draft, None);
        let issues = MySqlDialect.validate_design(&draft, &diff, &opts.server);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].params["attribute"], "timestamp_without_default");
        let refused = MySqlDialect.render_changes(&diff, &opts).unwrap_err();
        assert_eq!(refused.code, codes::DDL_VALIDATION_FAILED);
    } else {
        let (_, after) =
            apply_draft(conn.as_ref(), ddl.as_mut(), &db, Some(&current), &draft).await;
        current = after;
    }
    // What is allowed adds nothing either: the model comes back as asked.
    let mut draft = current.clone();
    draft.columns[3].default = None;
    draft.columns[2].default = literal("2021-01-01 00:00:00");
    apply_draft(conn.as_ref(), ddl.as_mut(), &db, Some(&current), &draft).await;
    run(ddl.as_mut(), "UPDATE logs SET n = 2").await;
    let made = run(ddl.as_mut(), "SELECT CAST(made AS CHAR) FROM logs").await;
    assert_eq!(
        made.rows(),
        [vec![Value::Text("2019-05-05 05:05:05".into())]]
    );
    db.cleanup().await;
}

/// A text column with a charset of its own becomes another type, and the
/// change is not offered again once the table is reloaded. (8.0 takes a
/// `varbinary` of the same length class in place, which the label does not
/// promise: hence the longer one.)
async fn mysql_render_retyped_text_column(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut ddl = ddl_session(conn.as_ref()).await;
    for (i, to) in [
        "int",
        "json",
        "blob",
        "varbinary(400)",
        "text",
        "enum('1','2')",
    ]
    .into_iter()
    .enumerate()
    {
        for renamed in [false, true] {
            let name = format!("t{i}_{renamed}");
            let sql = format!(
                "CREATE TABLE {name} (id INT NOT NULL PRIMARY KEY,
                    v VARCHAR(20) CHARACTER SET latin1 COLLATE latin1_bin NULL
                ) DEFAULT CHARSET = utf8mb4"
            );
            run(ddl.as_mut(), &sql).await;
            run(ddl.as_mut(), &format!("INSERT INTO {name} VALUES (1, '1')")).await;
            let original = load_table(conn.as_ref(), &db, &name).await;
            let mut draft = original.clone();
            draft.columns[1].data_type = to.into();
            if renamed {
                draft.columns[1].name = "w".into();
            }
            run_draft(conn.as_ref(), ddl.as_mut(), Some(&original), &draft).await;
            let fresh = load_table(conn.as_ref(), &db, &name).await;
            let ran = nc_diff::diff_table(Some(&original), &draft, None).changes;
            for applied in [None, Some(ran.as_slice())] {
                let merged = nc_diff::merge_draft(&original, &draft, &fresh, applied);
                assert_eq!(merged.conflicts, [], "{to}");
                assert_model_eq(&merged.draft, &fresh);
                let left = nc_diff::diff_table(Some(&merged.original), &merged.draft, None);
                assert_eq!(left.changes, [], "{to}");
            }
        }
    }
    db.cleanup().await;
}

async fn check_designer_edits(conn: &dyn Connection, db: &TestDb, table: &str) {
    let mut ddl = ddl_session(conn).await;
    let mut current = load_table(conn, db, table).await;
    for (name, edit) in designer_edits() {
        let mut draft = current.clone();
        edit(&mut draft);
        let (statements, after) = apply_draft(conn, ddl.as_mut(), db, Some(&current), &draft).await;
        assert!(!statements.is_empty(), "{table}: {name}");
        current = after;
    }
}

// ------------------------------------------------------- render_changes: keys

fn key_part(column: &str, descending: bool) -> IndexPart {
    IndexPart {
        descending,
        ..index_part(column, None)
    }
}

/// An index the designer adds.
fn new_index(name: &str, columns: &[&str]) -> Index {
    Index {
        id: ElementId::new(),
        name: name.into(),
        parts: columns.iter().map(|c| index_part(c, None)).collect(),
        unique: false,
        method: None,
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    }
}

fn new_primary_key(columns: &[&str]) -> PrimaryKey {
    PrimaryKey {
        id: ElementId::new(),
        name: None,
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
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

fn issue_codes(issues: &[ValidationIssue]) -> Vec<(&str, Vec<(&str, &str)>)> {
    issues
        .iter()
        .map(|i| {
            let params = i.params.iter().map(|(k, v)| (k.as_str(), v.as_str()));
            (i.code.as_str(), params.collect())
        })
        .collect()
}

/// `diff_table(None, draft)` with every kind of key, foreign keys to this
/// database and another one, runs and loads back as the draft.
async fn mysql_render_create_with_fk_roundtrip(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let is_8_0 = version == "8.0";
    let other = format!("{}_ref", db.database);
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        format!("CREATE DATABASE `{other}`"),
        format!(
            "CREATE TABLE `{other}`.buyers (code VARCHAR(20) NOT NULL PRIMARY KEY)
             DEFAULT CHARSET = utf8mb4 COLLATE = utf8mb4_unicode_ci"
        ),
        "CREATE TABLE customers (id INT NOT NULL PRIMARY KEY) DEFAULT CHARSET = utf8mb4".into(),
    ] {
        run(s.as_mut(), &sql).await;
    }
    let mut ddl = ddl_session(conn.as_ref()).await;
    let mut parts = new_index("ix_parts", &[]);
    parts.parts = vec![
        IndexPart {
            length: Some(10),
            ..key_part("note", is_8_0)
        },
        key_part("qty", false),
    ];
    parts.method = Some("BTREE".into());
    let mut buyer = new_foreign_key(
        "fk_buyer",
        "buyer_code",
        TableRef {
            database: other.clone(),
            schema: None,
            name: "buyers".into(),
        },
        "code",
    );
    buyer.on_delete = FkAction::SetNull;
    buyer.on_update = FkAction::Cascade;
    let draft = Table {
        id: ElementId::new(),
        table: tref(&db, "orders"),
        columns: vec![
            Column {
                nullable: false,
                ..new_column("id", "int")
            },
            new_column("customer_id", "int"),
            new_column("buyer_code", "varchar(20)"),
            new_column("note", "varchar(40)"),
            Column {
                nullable: false,
                ..new_column("qty", "int")
            },
        ],
        primary_key: Some(new_primary_key(&["id"])),
        indexes: vec![
            new_index("ix_customer", &["customer_id"]),
            parts,
            Index {
                unique: true,
                ..new_index("ux_buyer", &["buyer_code"])
            },
        ],
        foreign_keys: vec![
            new_foreign_key("fk_customer", "customer_id", tref(&db, "customers"), "id"),
            buyer,
        ],
        // As the server prints it back.
        checks: if is_8_0 {
            vec![Check {
                id: ElementId::new(),
                name: "ck_qty".into(),
                expression: "(`qty` > 0)".into(),
                unsupported: vec![],
            }]
        } else {
            vec![]
        },
        options: TableOptions {
            engine: Some("InnoDB".into()),
            charset: Some("utf8mb4".into()),
            collation: Some("utf8mb4_unicode_ci".into()),
            ..TableOptions::default()
        },
        referenced_by: vec![],
        has_rows: None,
        unsupported: vec![],
    };
    let (statements, created) = apply_draft(conn.as_ref(), ddl.as_mut(), &db, None, &draft).await;
    let labels: Vec<(Impact, bool, bool)> = statements
        .iter()
        .map(|s| {
            (
                s.impact,
                s.sql.ends_with(", ALGORITHM=COPY"),
                s.requires_lock,
            )
        })
        .collect();
    let added = (Impact::InPlace, false, false);
    let fk = (Impact::Instant, true, false);
    assert_eq!(
        labels,
        [(Impact::Instant, false, false), added, added, added, fk, fk]
    );
    assert!(statements[0].sql.contains("CREATE TABLE"));
    // Both rules are written: 5.7 would read a missing one as RESTRICT.
    let fk = created
        .foreign_keys
        .iter()
        .find(|f| f.name == "fk_customer")
        .unwrap();
    assert_eq!(
        (fk.on_delete, fk.on_update),
        (FkAction::NoAction, FkAction::NoAction)
    );
    assert_eq!(
        index(&created, "ix_customer").method.as_deref(),
        Some("BTREE")
    );
    run(s.as_mut(), "DROP TABLE orders").await;
    run(s.as_mut(), &format!("DROP DATABASE `{other}`")).await;
    db.cleanup().await;
}

/// The rows survive a renamed column (`CHANGE COLUMN` on 5.7).
async fn mysql_render_rename_keeps_data(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let mut s = default_session(conn.as_ref()).await;
    for sql in [
        "CREATE TABLE people (id INT NOT NULL PRIMARY KEY, full_name VARCHAR(40) NULL,
            KEY ix_name (full_name)) DEFAULT CHARSET = utf8mb4",
        "INSERT INTO people VALUES (1, 'An'), (2, NULL), (3, 'Bình')",
    ] {
        run(s.as_mut(), sql).await;
    }
    let mut ddl = ddl_session(conn.as_ref()).await;
    let original = load_table(conn.as_ref(), &db, "people").await;
    let mut draft = original.clone();
    draft.columns[1].name = "display_name".into();
    draft.indexes[0].parts[0].column = Some("display_name".into());
    let (statements, _) =
        apply_draft(conn.as_ref(), ddl.as_mut(), &db, Some(&original), &draft).await;
    assert_eq!(statements.len(), 1);
    let verb = if version == "8.0" {
        "RENAME COLUMN `full_name` TO `display_name`"
    } else {
        "CHANGE COLUMN `full_name` `display_name`"
    };
    assert!(statements[0].sql.contains(verb), "{}", statements[0].sql);
    let rows = run(
        s.as_mut(),
        "SELECT id, display_name FROM people ORDER BY id",
    )
    .await
    .rows();
    assert_eq!(
        rows,
        [
            vec![Value::Int(1), Value::Text("An".into())],
            vec![Value::Int(2), Value::Null],
            vec![Value::Int(3), Value::Text("Bình".into())],
        ]
    );
    db.cleanup().await;
}

/// Key changes of tables with rows run as labelled; what the server would
/// add, drop or refuse on its own around a foreign key never happens.
async fn mysql_render_key_changes(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let conn = conn.as_ref();
    let is_8_0 = version == "8.0";
    let mut s = default_session(conn).await;
    for sql in [
        "CREATE TABLE customers (id INT NOT NULL PRIMARY KEY) DEFAULT CHARSET = utf8mb4",
        "INSERT INTO customers VALUES (1), (2)",
        "CREATE TABLE orders (id INT NOT NULL, customer_id INT NULL, note VARCHAR(40) NULL,
            qty INT NOT NULL, PRIMARY KEY (id)) DEFAULT CHARSET = utf8mb4",
        "INSERT INTO orders VALUES (1, 1, 'a', 1), (2, 2, 'b', 2), (3, NULL, 'c', 3)",
        // The primary key backs the foreign key.
        "CREATE TABLE order_lines (order_id INT NOT NULL, id INT NOT NULL, PRIMARY KEY (order_id, id),
            CONSTRAINT fk_line_order FOREIGN KEY (order_id) REFERENCES orders (id)
            ON DELETE NO ACTION ON UPDATE NO ACTION) DEFAULT CHARSET = utf8mb4",
        "INSERT INTO order_lines VALUES (1, 1), (2, 2)",
        // The server makes an index for this foreign key.
        "CREATE TABLE items (id INT NOT NULL PRIMARY KEY, order_id INT NULL)
            DEFAULT CHARSET = utf8mb4",
        "INSERT INTO items VALUES (1, 1), (2, 3)",
        "ALTER TABLE items ADD CONSTRAINT fk_item_order FOREIGN KEY (order_id)
            REFERENCES orders (id) ON DELETE NO ACTION ON UPDATE NO ACTION",
        "CREATE TABLE notes (id INT NOT NULL PRIMARY KEY, order_id INT NULL,
            KEY ix_order (order_id)) DEFAULT CHARSET = utf8mb4",
    ] {
        run(s.as_mut(), sql).await;
    }
    let mut ddl = ddl_session(conn).await;
    let s = ddl.as_mut();
    let server = ddl_options(conn, LockMode::Safe).await.server;
    let issues = |original: &Table, draft: &Table| {
        let diff = nc_diff::diff_table(Some(original), draft, None);
        MySqlDialect.validate_design(draft, &diff, &server)
    };
    let labels = |statements: &[DdlStatement]| -> Vec<(Impact, bool, bool)> {
        statements
            .iter()
            .map(|s| (s.impact, s.data_loss, s.requires_lock))
            .collect()
    };
    const IN_PLACE: (Impact, bool, bool) = (Impact::InPlace, false, false);
    const INSTANT: (Impact, bool, bool) = (Impact::Instant, false, false);
    const LOCKING: (Impact, bool, bool) = (Impact::Locking, false, false);

    // A foreign key on a table with rows, and its index first.
    let orders = load_table(conn, &db, "orders").await;
    let mut draft = orders.clone();
    draft
        .indexes
        .push(new_index("ix_customer", &["customer_id"]));
    let customers = tref(&db, "customers");
    let fk = new_foreign_key("fk_customer", "customer_id", customers.clone(), "id");
    draft.foreign_keys.push(fk);
    let (statements, orders) = apply_draft(conn, s, &db, Some(&orders), &draft).await;
    assert_eq!(
        labels(&statements),
        [IN_PLACE, (Impact::Locking, false, true)]
    );
    assert!(statements[1].sql.ends_with(", ALGORITHM=COPY"));

    // Its index changed: dropped and added in one statement (1553 else).
    let mut draft = orders.clone();
    draft.indexes[0].parts.push(index_part("qty", None));
    let (statements, orders) = apply_draft(conn, s, &db, Some(&orders), &draft).await;
    assert_eq!(labels(&statements), [IN_PLACE]);
    assert!(
        statements[0]
            .sql
            .contains("DROP INDEX `ix_customer`, ADD INDEX `ix_customer`")
    );

    // Left without one: refused before anything runs.
    let mut draft = orders.clone();
    draft.indexes.clear();
    assert_eq!(
        issue_codes(&issues(&orders, &draft)),
        [(
            codes::DDL_FK_NEEDS_INDEX,
            vec![("columns", "customer_id"), ("foreign_key", "fk_customer")]
        )]
    );

    // Dropped; its index stays.
    let mut draft = orders.clone();
    draft.foreign_keys.clear();
    let (statements, orders) = apply_draft(conn, s, &db, Some(&orders), &draft).await;
    assert_eq!(labels(&statements), [INSTANT]);

    // A unique index: dropping it may let rows repeat.
    let mut draft = orders.clone();
    draft.indexes.push(Index {
        unique: true,
        ..new_index("ux_note", &["note"])
    });
    let (_, with_unique) = apply_draft(conn, s, &db, Some(&orders), &draft).await;
    let without = |t: &Table, index: &str| {
        let mut t = t.clone();
        t.indexes.retain(|i| i.name != index);
        t
    };
    let draft = without(&with_unique, "ux_note");
    let (statements, orders) = apply_draft(conn, s, &db, Some(&with_unique), &draft).await;
    assert_eq!(labels(&statements), [(Impact::Instant, true, false)]);

    // Full text, then descending and expression parts where the server has
    // them, and checks.
    let mut draft = orders.clone();
    draft.indexes.push(Index {
        method: Some("FULLTEXT".into()),
        ..new_index("ft_note", &["note"])
    });
    let (statements, with_full_text) = apply_draft(conn, s, &db, Some(&orders), &draft).await;
    assert_eq!(labels(&statements), [LOCKING]);
    let draft = without(&with_full_text, "ft_note");
    let (statements, orders) = apply_draft(conn, s, &db, Some(&with_full_text), &draft).await;
    assert_eq!(labels(&statements), [INSTANT]);
    let mut draft = orders.clone();
    let mut descending = new_index("ix_qty_desc", &[]);
    descending.parts = vec![key_part("qty", true)];
    draft.indexes.push(descending);
    if is_8_0 {
        let (statements, _) = apply_draft(conn, s, &db, Some(&orders), &draft).await;
        assert_eq!(labels(&statements), [IN_PLACE]);
        let mut draft = orders.clone();
        let mut expression = new_index("ix_expr", &[]);
        expression.parts = vec![IndexPart {
            column: None,
            expression: Some("`qty` + 1".into()),
            length: None,
            descending: false,
        }];
        draft.indexes.push(expression);
        let statements = run_draft(conn, s, Some(&orders), &draft).await;
        assert_eq!(labels(&statements), [LOCKING]);

        let orders = load_table(conn, &db, "orders").await;
        let mut draft = orders.clone();
        draft.checks.push(Check {
            id: ElementId::new(),
            name: "ck_qty".into(),
            expression: "(`qty` > 0)".into(),
            unsupported: vec![],
        });
        let (statements, with_check) = apply_draft(conn, s, &db, Some(&orders), &draft).await;
        assert_eq!(labels(&statements), [LOCKING]);
        let mut draft = with_check.clone();
        draft.checks.clear();
        let (statements, _) = apply_draft(conn, s, &db, Some(&with_check), &draft).await;
        assert_eq!(labels(&statements), [INSTANT]);
    } else {
        let found = issues(&orders, &draft);
        let attribute = issue_codes(&found);
        assert_eq!(attribute[0].0, codes::DDL_UNSUPPORTED_ATTRIBUTE);
        assert!(attribute[0].1.contains(&("attribute", "descending")));
    }

    // The primary key backs a foreign key: replaced together with the index
    // that backs it next.
    let lines = load_table(conn, &db, "order_lines").await;
    let mut draft = lines.clone();
    draft.primary_key.as_mut().unwrap().columns = vec!["id".into()];
    draft.indexes.push(new_index("ix_order", &["order_id"]));
    let (statements, _) = apply_draft(conn, s, &db, Some(&lines), &draft).await;
    assert_eq!(statements.len(), 1, "{statements:?}");
    assert_eq!(statements[0].impact, Impact::Rewrite);

    // The index the server made for `fk_item_order` goes as soon as another
    // one backs it: the draft must drop it too, and both run together.
    let items = load_table(conn, &db, "items").await;
    assert_eq!(
        items
            .indexes
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>(),
        ["fk_item_order"]
    );
    let mut draft = items.clone();
    draft
        .indexes
        .push(new_index("ix_wide", &["order_id", "id"]));
    assert_eq!(
        issue_codes(&issues(&items, &draft)),
        [(
            codes::DDL_FK_INDEX_REPLACED,
            vec![("foreign_key", "fk_item_order"), ("index", "fk_item_order")]
        )]
    );
    draft.indexes.remove(0);
    let (statements, _) = apply_draft(conn, s, &db, Some(&items), &draft).await;
    assert_eq!(labels(&statements), [IN_PLACE]);
    assert!(
        statements[0]
            .sql
            .contains("DROP INDEX `fk_item_order`, ADD INDEX `ix_wide`")
    );

    // Task-6 re-review ruling: a primary key change that touches the index
    // a foreign key needs, with columns the old key loses, is one statement.
    // The data repeats what it can: a part-way order would hit 1553, 1062 or
    // 1068 here. `apply_draft` checks every label and that the table loads
    // back as drafted.
    check_primary_key_changes(conn, s, &db).await;

    // An empty table takes a foreign key without a lock.
    let notes = load_table(conn, &db, "notes").await;
    let mut draft = notes.clone();
    let fk = new_foreign_key("fk_note_order", "order_id", tref(&db, "orders"), "id");
    draft.foreign_keys.push(fk);
    let (statements, _) = apply_draft(conn, s, &db, Some(&notes), &draft).await;
    assert_eq!(labels(&statements), [INSTANT]);
    assert!(statements[0].sql.ends_with(", ALGORITHM=COPY"));
    db.cleanup().await;
}

/// The primary key changes of Task-6 re-review, each on a table of its own
/// with repeated values: `(name, columns and keys, rows, edit, labels)`.
async fn check_primary_key_changes(conn: &dyn Connection, s: &mut dyn SqlSession, db: &TestDb) {
    fn drop_code(t: &mut Table) {
        t.columns.retain(|c| c.name != "code");
    }
    fn backing_index(t: &mut Table) {
        t.indexes = vec![new_index("ix_c", &["customer_id"])];
    }
    let pair_key = "customer_id INT NOT NULL, code INT NOT NULL, id INT NOT NULL,
        PRIMARY KEY (customer_id, code)";
    let repeated = "(1, 10, 1), (1, 11, 2)";
    let cases: Vec<(&str, &str, &str, Edit, Impact)> = vec![
        (
            "pk_new_index",
            pair_key,
            repeated,
            |t| {
                drop_code(t);
                t.primary_key = Some(new_primary_key(&["id"]));
                backing_index(t);
            },
            Impact::Rewrite,
        ),
        (
            "pk_surrogate",
            pair_key,
            repeated,
            |t| {
                drop_code(t);
                t.columns.insert(
                    0,
                    Column {
                        nullable: false,
                        auto_increment: true,
                        ..new_column("sid", "int")
                    },
                );
                t.primary_key = Some(new_primary_key(&["sid"]));
                backing_index(t);
            },
            Impact::Locking,
        ),
        // N2: the final key forbids repeated `customer_id`.
        (
            "pk_shrinks",
            pair_key,
            "(1, 10, 1), (2, 11, 2)",
            |t| {
                drop_code(t);
                t.primary_key = Some(new_primary_key(&["customer_id"]));
            },
            Impact::Rewrite,
        ),
        (
            "pk_keeps_first",
            pair_key,
            repeated,
            |t| {
                drop_code(t);
                t.primary_key = Some(new_primary_key(&["customer_id", "id"]));
            },
            Impact::Rewrite,
        ),
        (
            "pk_dropped",
            pair_key,
            repeated,
            |t| {
                drop_code(t);
                t.primary_key = None;
                backing_index(t);
            },
            Impact::Locking,
        ),
        // N1: the old key backs nothing and loses `code`; `note` repeats.
        (
            "pk_n1",
            "customer_id INT NOT NULL, note VARCHAR(10) NOT NULL, code INT NOT NULL,
                id INT NOT NULL, PRIMARY KEY (note, code), KEY ix_customer (customer_id)",
            "(1, 'a', 10, 1), (1, 'a', 11, 2)",
            |t| {
                drop_code(t);
                t.indexes.clear();
                t.primary_key = Some(new_primary_key(&["customer_id", "id"]));
            },
            Impact::Rewrite,
        ),
    ];
    let mut plain = default_session(conn).await;
    for (table, columns, rows, edit, impact) in cases {
        for sql in [
            format!(
                "CREATE TABLE {table} ({columns},
                    CONSTRAINT fk_{table} FOREIGN KEY (customer_id) REFERENCES customers (id)
                    ON DELETE NO ACTION ON UPDATE NO ACTION) DEFAULT CHARSET = utf8mb4"
            ),
            format!("INSERT INTO {table} VALUES {rows}"),
        ] {
            run(plain.as_mut(), &sql).await;
        }
        let original = load_table(conn, db, table).await;
        let mut draft = original.clone();
        edit(&mut draft);
        let (statements, _) = apply_draft(conn, s, db, Some(&original), &draft).await;
        assert_eq!(statements.len(), 1, "{table}: {statements:?}");
        assert!(statements[0].sql.contains("DROP PRIMARY KEY"), "{table}");
        assert!(statements[0].sql.contains("DROP COLUMN `code`"), "{table}");
        assert_eq!(statements[0].impact, impact, "{table}");
        assert!(statements[0].data_loss, "{table}");
    }
}

/// Task-6 re-review 2, rule 3: drafts that replace what backs a foreign key
/// (a composite primary key with repeated leading values, or an index), each
/// alone and with an edit that a misorder would break. For every row the
/// renderer refuses it before anything runs, or every statement runs as
/// labelled (`apply_draft`) and the table loads back as drafted. Fix round 4
/// adds two key replacements that drop no column, the deferred Task 2 case
/// (`task2`) and four edits that rename key columns (re-review 3: I-1, I-2,
/// N3 remainder (a)); the rows are those of `nc-diff`'s `backing_rows`.
async fn mysql_render_backing_key_matrix(version: &str) {
    let db = containers::mysql(version).await;
    let conn = connect(&db).await;
    let conn = conn.as_ref();
    let mut plain = default_session(conn).await;
    for sql in [
        "CREATE TABLE customers (id INT NOT NULL PRIMARY KEY) DEFAULT CHARSET = utf8mb4",
        "INSERT INTO customers VALUES (1), (2)",
    ] {
        run(plain.as_mut(), sql).await;
    }
    let mut ddl = ddl_session(conn).await;
    let server = ddl_options(conn, LockMode::Safe).await;
    fn drop_code(t: &mut Table) {
        t.columns.retain(|c| c.name != "code");
    }
    fn set_key(t: &mut Table, columns: &[&str]) {
        t.primary_key = Some(new_primary_key(columns));
    }
    /// Renames a column everywhere the draft names it.
    fn rename(t: &mut Table, from: &str, to: &str) {
        let names = t.columns.iter_mut().map(|c| &mut c.name);
        let names = names.chain(t.primary_key.iter_mut().flat_map(|pk| &mut pk.columns));
        let names = names.chain(t.foreign_keys.iter_mut().flat_map(|fk| &mut fk.columns));
        let parts = t.indexes.iter_mut().flat_map(|i| &mut i.parts);
        let names = names.chain(parts.filter_map(|p| p.column.as_mut()));
        for name in names.filter(|n| *n == from) {
            *name = to.into();
        }
    }
    /// The column of the old key each edit works on.
    fn key_column(shape: &str) -> &'static str {
        match shape {
            "n1" | "replace" | "replace bridge" => "note",
            "bridge" => "id",
            "task2" => "code",
            _ => "customer_id",
        }
    }
    let pair = "PRIMARY KEY (customer_id, code)";
    let repeated = "(1, 'a', 10, 1, 1, 1), (1, 'b', 11, 2, 2, 2)";
    type Shape = (&'static str, &'static str, &'static str, Edit);
    let shapes: Vec<Shape> = vec![
        ("i2", pair, repeated, |t| {
            drop_code(t);
            set_key(t, &["id"]);
            t.indexes.push(new_index("ix_c", &["customer_id"]));
        }),
        ("surrogate", pair, repeated, |t| {
            drop_code(t);
            t.columns.insert(
                0,
                Column {
                    nullable: false,
                    auto_increment: true,
                    ..new_column("sid", "int")
                },
            );
            set_key(t, &["sid"]);
            t.indexes.push(new_index("ix_c", &["customer_id"]));
        }),
        // The final key forbids repeated `customer_id`.
        (
            "n2",
            pair,
            "(1, 'a', 10, 1, 1, 1), (2, 'b', 11, 2, 2, 2)",
            |t| {
                drop_code(t);
                set_key(t, &["customer_id"]);
            },
        ),
        ("ab", pair, repeated, |t| {
            drop_code(t);
            set_key(t, &["customer_id", "id"]);
        }),
        ("dropped", pair, repeated, |t| {
            drop_code(t);
            t.primary_key = None;
            t.indexes.push(new_index("ix_c", &["customer_id"]));
        }),
        (
            "n1",
            "PRIMARY KEY (note, code), KEY ix_customer (customer_id)",
            "(1, 'a', 10, 1, 1, 1), (2, 'a', 11, 2, 2, 2)",
            |t| {
                drop_code(t);
                t.indexes.retain(|i| i.name != "ix_customer");
                set_key(t, &["customer_id", "id"]);
            },
        ),
        (
            "bridge",
            "PRIMARY KEY (id), KEY ix_customer (customer_id)",
            repeated,
            |t| {
                t.indexes.retain(|i| i.name != "ix_customer");
                t.indexes.push(new_index("ix_c2", &["customer_id", "alt"]));
            },
        ),
        // Re-review 3, P4b: no column dropped, so a `ReplacePrimaryKey`.
        (
            "replace",
            "PRIMARY KEY (customer_id, note)",
            repeated,
            |t| {
                set_key(t, &["id"]);
                t.indexes.push(new_index("ix_c", &["customer_id"]));
            },
        ),
        // Re-review 3, P5.
        (
            "replace bridge",
            "PRIMARY KEY (note, id), KEY ix_customer (customer_id)",
            repeated,
            |t| {
                t.indexes.retain(|i| i.name != "ix_customer");
                set_key(t, &["customer_id", "id"]);
            },
        ),
        // The deferred Task 2 case with `key column nullable`: no group.
        (
            "task2",
            "PRIMARY KEY (id, code), KEY ix_customer (customer_id)",
            repeated,
            |t| set_key(t, &["id"]),
        ),
    ];
    type Extra = fn(&str, &mut Table);
    let edits: Vec<(&str, Extra)> = vec![
        ("plain", |_, _| {}),
        ("re-added", |_, t| {
            t.columns.push(new_column("code", "varchar(5)"))
        }),
        ("renamed into", |_, t| {
            for c in t.columns.iter_mut().filter(|c| c.name == "alt") {
                c.name = "code".into();
            }
            for p in t.indexes.iter_mut().flat_map(|i| &mut i.parts) {
                if p.column.as_deref() == Some("alt") {
                    p.column = Some("code".into());
                }
            }
        }),
        ("key column nullable", |shape, t| {
            let name = key_column(shape);
            for c in t.columns.iter_mut().filter(|c| c.name == name) {
                c.nullable = true;
            }
        }),
        ("index name reused", |_, t| {
            t.indexes.push(new_index("ix_customer", &["alt"]));
        }),
        ("unrelated", |_, t| {
            for c in t.columns.iter_mut().filter(|c| c.name == "extra") {
                c.comment = Some("x".into());
            }
            t.indexes.push(new_index("ix_extra", &["extra"]));
        }),
        ("renamed into, retyped", |_, t| {
            rename(t, "alt", "code");
            for c in t.columns.iter_mut().filter(|c| c.name == "code") {
                c.data_type = "bigint".into();
            }
        }),
        ("key column renamed, commented", |shape, t| {
            let name = key_column(shape);
            rename(t, name, "memo");
            for c in t.columns.iter_mut().filter(|c| c.name == "memo") {
                c.comment = Some("m".into());
            }
        }),
        ("key column swapped", |shape, t| {
            let name = key_column(shape);
            rename(t, name, "swap");
            rename(t, "extra", name);
            rename(t, "swap", "extra");
        }),
        ("key column renamed, moved", |shape, t| {
            let name = key_column(shape);
            rename(t, name, "memo");
            let at = t.columns.iter().position(|c| c.name == "memo").unwrap();
            let c = t.columns.remove(at);
            t.columns.insert(0, c);
        }),
        ("key column renamed into", |shape, t| {
            rename(t, key_column(shape), "code");
        }),
    ];
    // A column of the key the draft keeps or adds, made nullable; the
    // foreign key's column renamed into the name the group frees (InnoDB
    // refuses to rename it in the statement that drops its index, 1553).
    let refused = [
        "n2 + key column nullable",
        "ab + key column nullable",
        "bridge + key column nullable",
        "i2 + key column renamed into",
        "surrogate + key column renamed into",
        "n2 + key column renamed into",
        "ab + key column renamed into",
        "dropped + key column renamed into",
    ];
    let (mut n, mut tried) = (0, 0);
    for (shape, keys, rows, change) in &shapes {
        for (edit, extra) in &edits {
            n += 1;
            let row = format!("{shape} + {edit}");
            let table = format!("m{n}");
            for sql in [
                format!(
                    "CREATE TABLE {table} (customer_id INT NOT NULL, note VARCHAR(10) NOT NULL,
                        code INT NOT NULL, id INT NOT NULL, alt INT NULL, extra INT NULL, {keys},
                        CONSTRAINT fk_{table} FOREIGN KEY (customer_id) REFERENCES customers (id)
                        ON DELETE NO ACTION ON UPDATE NO ACTION) DEFAULT CHARSET = utf8mb4"
                ),
                format!("INSERT INTO {table} VALUES {rows}"),
            ] {
                run(plain.as_mut(), &sql).await;
            }
            let original = load_table(conn, &db, &table).await;
            let mut draft = original.clone();
            change(&mut draft);
            extra(shape, &mut draft);
            // A shape that keeps `code` (or `ix_customer`) has no room for a
            // second one: no valid draft.
            let unique = |mut names: Vec<String>| {
                let n = names.len();
                names.sort();
                names.dedup();
                names.len() == n
            };
            let columns = draft.columns.iter().map(|c| c.name.to_lowercase());
            let indexes = draft.indexes.iter().map(|i| i.name.to_lowercase());
            if !unique(columns.collect()) || !unique(indexes.collect()) {
                continue;
            }
            tried += 1;
            let diff = nc_diff::diff_table(Some(&original), &draft, None);
            let issues = MySqlDialect.validate_design(&draft, &diff, &server.server);
            if refused.contains(&row.as_str()) {
                assert!(!issues.is_empty(), "{row}");
                assert!(
                    MySqlDialect.render_changes(&diff, &server).is_err(),
                    "{row}"
                );
                assert_model_eq(&load_table(conn, &db, &table).await, &original);
                continue;
            }
            assert_eq!(issues, vec![], "{row}");
            apply_draft(conn, ddl.as_mut(), &db, Some(&original), &draft).await;
        }
    }
    assert_eq!(tried, 94);
    db.cleanup().await;
}

/// Key edits on a table of [`mysql_render_labels_per_table_kind`], each a
/// diff of its own, after [`designer_edits`].
fn key_edits() -> Vec<(&'static str, Edit)> {
    fn find<'a>(t: &'a mut Table, name: &str) -> &'a mut Index {
        t.indexes.iter_mut().find(|i| i.name == name).unwrap()
    }
    vec![
        ("add index", |t| {
            t.indexes.push(new_index("ix_qty", &["qty"]))
        }),
        ("rename index", |t| {
            find(t, "ix_qty").name = "ix_amount".into()
        }),
        ("change index", |t| {
            find(t, "ix_amount").parts.push(index_part("id", None))
        }),
        ("add unique", |t| {
            t.indexes.push(Index {
                unique: true,
                ..new_index("ux_id_qty", &["id", "qty"])
            })
        }),
        ("drop unique", |t| {
            t.indexes.retain(|i| i.name != "ux_id_qty")
        }),
        ("drop index", |t| {
            t.indexes.retain(|i| i.name != "ix_amount")
        }),
        ("replace primary key", |t| {
            t.columns
                .iter_mut()
                .find(|c| c.name == "qty")
                .unwrap()
                .nullable = false;
            t.primary_key.as_mut().unwrap().columns = vec!["id".into(), "qty".into()];
        }),
        ("primary key back", |t| {
            t.primary_key.as_mut().unwrap().columns = vec!["id".into()];
        }),
        ("drop primary key", |t| t.primary_key = None),
        ("add primary key", |t| {
            t.primary_key = Some(new_primary_key(&["id"]))
        }),
    ]
}

/// A check added and dropped again (8.0): only InnoDB drops it instantly
/// (Task-6-review I1).
async fn check_check_edits(conn: &dyn Connection, db: &TestDb, table: &str) {
    let mut ddl = ddl_session(conn).await;
    let current = load_table(conn, db, table).await;
    let mut draft = current.clone();
    draft.checks.push(Check {
        id: ElementId::new(),
        name: "ck_qty".into(),
        expression: "(`qty` > 0)".into(),
        unsupported: vec![],
    });
    let (statements, with_check) =
        apply_draft(conn, ddl.as_mut(), db, Some(&current), &draft).await;
    assert_eq!(statements[0].impact, Impact::Locking, "{table}");
    let mut draft = with_check.clone();
    draft.checks.clear();
    let (statements, _) = apply_draft(conn, ddl.as_mut(), db, Some(&with_check), &draft).await;
    let innodb = with_check.options.engine.as_deref() == Some("InnoDB");
    let expected = if innodb {
        Impact::Instant
    } else {
        Impact::Locking
    };
    assert_eq!(statements[0].impact, expected, "{table}");
}

async fn check_key_edits(conn: &dyn Connection, db: &TestDb, table: &str) {
    let mut ddl = ddl_session(conn).await;
    let mut current = load_table(conn, db, table).await;
    for (name, edit) in key_edits() {
        let mut draft = current.clone();
        edit(&mut draft);
        let (statements, after) = apply_draft(conn, ddl.as_mut(), db, Some(&current), &draft).await;
        assert!(!statements.is_empty(), "{table}: {name}");
        current = after;
    }
}

// ---------------------------------------------------------------- matrix

macro_rules! versions {
    (all: [$($case:ident),* $(,)?], v8_0_only: [$($only:ident),* $(,)?],
     v5_7_only: [$($old:ident),* $(,)?] $(,)?) => {
        mod v8_0 {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $case() {
                    super::$case("8.0").await
                }
            )*
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $only() {
                    super::$only("8.0").await
                }
            )*
        }
        mod v5_7 {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $case() {
                    super::$case("5.7").await
                }
            )*
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $old() {
                    super::$old("5.7").await
                }
            )*
        }
    };
}

versions!(
    all: [
        mysql_connect_ping_server_info,
        mysql_wrong_password_maps_to_auth_failed,
        mysql_unknown_database_maps_code,
        mysql_multi_result_sets_from_procedure,
        mysql_large_result_respects_sink_break,
        mysql_cancel_long_query,
        mysql_cancel_is_bounded_on_blackholed_network,
        mysql_read_only_session_rejects_dml,
        mysql_update_same_value_reports_found_rows,
        mysql_exotic_types_roundtrip,
        mysql_transaction_state_and_use_database,
        mysql_server_error_keeps_message,
        mysql_lost_session_reports_connection_lost,
        mysql_session_tracks_no_backslash_escapes,
        mysql_session_refreshes_lexer_mode,
        mysql_tunnel_via_sshd,
        // On 5.7 this checks the no-TLS behaviour (see `assert_tls_unavailable`).
        mysql_tls_verify_ca_with_container_ca,
        mysql_list_objects_all_kinds,
        mysql_list_columns_of_weird_table,
        mysql_table_keys_pk_and_unique_not_null,
        mysql_object_ddl_table_and_view,
        mysql_object_split_roundtrips_show_create_trigger,
        mysql_completion_schema_lists_columns,
        mysql_dialect_statements_roundtrip_weird_identifiers,
        mysql_nul_in_identifier_cannot_inject,
        mysql_result_columns_report_source_table,
        mysql_load_model_reads_everything,
        mysql_load_model_same_fingerprint_on_reload,
        mysql_load_model_scope,
        mysql_load_model_text_is_lossless,
        mysql_load_model_names_unmodelled_attributes,
        mysql_load_model_ignores_global_sql_mode,
        mysql_load_model_without_select,
        mysql_load_model_with_broken_tables,
        mysql_load_model_hidden_columns,
        mysql_render_columns_roundtrip,
        mysql_render_labels_per_table_kind,
        mysql_render_retyped_text_column,
        mysql_render_timestamp_without_default,
        mysql_render_create_with_fk_roundtrip,
        mysql_render_rename_keeps_data,
        mysql_render_key_changes,
        mysql_render_backing_key_matrix,
    ],
    v8_0_only: [
        // Needs a TLS handshake, which the stock 5.7 image cannot do with rustls.
        mysql_tls_verify_full_via_tunnel_checks_original_host,
        // 5.7 parses CHECK and drops it.
        mysql_load_model_marks_not_enforced_check,
        mysql_load_model_reads_8_0_attributes,
    ],
    v5_7_only: [mysql_load_model_keys_differing_by_accent],
);
