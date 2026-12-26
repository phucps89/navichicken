use nc_core::{AuthConfig, AuthMethod, Endpoint, ResolvedSecrets, TlsConfig};
use nc_core::{
    ColumnInfo, ConnectParams, ConnectionConfig, ConnectionId, DataSourceKind, Driver, Environment,
    ExecOptions, NcError, ObjectKind, ObjectScope, ResultBuffer, SessionOptions, SqlSession,
    TableRef, Value, codes,
};
use nc_testkit::{FakeDriver, TxEvent};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn config() -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "fake".into(),
        kind: DataSourceKind::MySql,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint: Endpoint::Tcp {
            host: "localhost".into(),
            port: 3306,
        },
        auth: AuthConfig {
            username: None,
            method: AuthMethod::None,
        },
        default_database: None,
        tls: TlsConfig::default(),
        ssh: None,
        timeouts: Default::default(),
        options: Default::default(),
    }
}

fn params() -> ConnectParams {
    ConnectParams {
        config: config(),
        tcp_override: None,
        secrets: ResolvedSecrets::default(),
        tls: None,
    }
}

fn users() -> TableRef {
    TableRef {
        database: "shop".into(),
        schema: None,
        name: "users".into(),
    }
}

fn column(name: &str, ordinal: u32, pk: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        db_type: "INT".into(),
        nullable: !pk,
        default: None,
        is_primary_key: pk,
        ordinal,
    }
}

fn fake_with_users(n: i64) -> FakeDriver {
    let rows = (0..n)
        .map(|i| vec![Value::Int(i), Value::Text(format!("u{i}"))])
        .collect();
    FakeDriver::new().with_table(
        users(),
        vec![column("id", 1, true), column("name", 2, false)],
        rows,
    )
}

async fn open_session(driver: &FakeDriver) -> Box<dyn SqlSession> {
    let conn = driver.connect(params()).await.unwrap();
    conn.as_sql()
        .unwrap()
        .open_session(SessionOptions::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn fake_driver_executes_and_records() {
    let fake = fake_with_users(3);
    let mut s = open_session(&fake).await;
    let mut buf = ResultBuffer::new(100, usize::MAX);
    s.execute("SELECT * FROM users", &ExecOptions::default(), &mut buf)
        .await
        .unwrap();
    s.execute(
        "UPDATE users SET name = 'x'",
        &ExecOptions::default(),
        &mut buf,
    )
    .await
    .unwrap();

    let r = buf.results();
    assert_eq!(r.len(), 2);
    let names: Vec<_> = r[0].columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "name"]);
    assert_eq!(r[0].columns[0].source_table, Some(users()));
    assert!(r[0].columns[0].is_primary_key);
    assert_eq!(r[0].rows.len(), 3);
    assert_eq!(r[0].rows[2], vec![Value::Int(2), Value::Text("u2".into())]);
    assert!(r[0].complete);
    assert!(r[1].columns.is_empty());
    assert!(r[1].affected.is_some());
    assert_eq!(
        fake.executed(),
        ["SELECT * FROM users", "UPDATE users SET name = 'x'"]
    );
}

#[tokio::test]
async fn fake_driver_streams_in_batches_and_honours_break() {
    let fake = fake_with_users(25);
    let mut s = open_session(&fake).await;
    let mut buf = ResultBuffer::new(7, usize::MAX);
    let opts = ExecOptions { fetch_batch: 4 };
    s.execute("select id from shop.users;", &opts, &mut buf)
        .await
        .unwrap();
    let r = &buf.results()[0];
    assert_eq!(r.rows.len(), 7);
    assert!(r.truncated);
    assert!(!r.complete);
}

#[tokio::test]
async fn fake_driver_tracks_transactions() {
    let fake = fake_with_users(0);
    let mut s = open_session(&fake).await;
    assert!(!s.in_transaction());
    s.begin().await.unwrap();
    assert!(s.in_transaction());
    s.commit().await.unwrap();
    assert!(!s.in_transaction());
    s.begin().await.unwrap();
    s.rollback().await.unwrap();
    let mut buf = ResultBuffer::new(10, usize::MAX);
    s.execute("START TRANSACTION", &ExecOptions::default(), &mut buf)
        .await
        .unwrap();
    assert!(s.in_transaction());
    s.execute("commit", &ExecOptions::default(), &mut buf)
        .await
        .unwrap();
    assert!(!s.in_transaction());
    assert_eq!(
        fake.transactions(),
        [
            TxEvent::Begin,
            TxEvent::Commit,
            TxEvent::Begin,
            TxEvent::Rollback,
            TxEvent::Begin,
            TxEvent::Commit
        ]
    );
}

#[tokio::test]
async fn fake_driver_fail_next_execute_fails_once() {
    let fake = fake_with_users(1);
    let mut s = open_session(&fake).await;
    fake.fail_next_execute(NcError::new("db.syntax_error"));
    let mut buf = ResultBuffer::new(10, usize::MAX);
    let e = s
        .execute("SELEC 1", &ExecOptions::default(), &mut buf)
        .await
        .unwrap_err();
    assert_eq!(e.code, "db.syntax_error");
    s.execute("SELECT * FROM users", &ExecOptions::default(), &mut buf)
        .await
        .unwrap();
    assert_eq!(fake.executed(), ["SELEC 1", "SELECT * FROM users"]);
}

#[tokio::test]
async fn fake_driver_drop_connection_after() {
    let fake = fake_with_users(1);
    fake.drop_connection_after(1);
    let mut s = open_session(&fake).await;
    let mut buf = ResultBuffer::new(10, usize::MAX);
    let opts = ExecOptions::default();
    s.execute("SELECT 1", &opts, &mut buf).await.unwrap();
    let e = s.execute("SELECT 2", &opts, &mut buf).await.unwrap_err();
    assert_eq!(e.code, codes::SESSION_CONNECTION_LOST);
    assert!(!s.is_alive().await);
    assert_eq!(fake.executed(), ["SELECT 1"]);

    let mut fresh = open_session(&fake).await;
    assert!(fresh.is_alive().await);
    fresh.begin().await.unwrap();
    fresh.execute("SELECT 3", &opts, &mut buf).await.unwrap();
    assert_eq!(fake.executed(), ["SELECT 1", "SELECT 3"]);
}

#[tokio::test]
async fn fake_driver_dropped_session_loses_transaction() {
    let fake = fake_with_users(1);
    fake.drop_connection_after(1);
    let mut s = open_session(&fake).await;
    let mut buf = ResultBuffer::new(10, usize::MAX);
    let opts = ExecOptions::default();
    s.begin().await.unwrap();
    s.execute("UPDATE users SET name = 'a'", &opts, &mut buf)
        .await
        .unwrap();
    assert!(s.in_transaction());

    let e = s.execute("SELECT 1", &opts, &mut buf).await.unwrap_err();
    assert_eq!(e.code, codes::SESSION_CONNECTION_LOST);
    assert!(!s.in_transaction());
    for e in [
        s.commit().await.unwrap_err(),
        s.rollback().await.unwrap_err(),
        s.begin().await.unwrap_err(),
        s.use_database("shop").await.unwrap_err(),
        s.execute("SELECT 1", &opts, &mut buf).await.unwrap_err(),
    ] {
        assert_eq!(e.code, codes::SESSION_CONNECTION_LOST);
    }
    assert!(!s.in_transaction());
    // Only the successful begin reached the server; nothing was re-run.
    assert_eq!(fake.transactions(), [TxEvent::Begin]);
    assert_eq!(fake.executed(), ["UPDATE users SET name = 'a'"]);
}

#[tokio::test]
async fn fake_driver_read_only_session_rejects_writes() {
    let fake = fake_with_users(2);
    let conn = fake.connect(params()).await.unwrap();
    let mut s = conn
        .as_sql()
        .unwrap()
        .open_session(SessionOptions {
            database: None,
            read_only: true,
        })
        .await
        .unwrap();
    let mut buf = ResultBuffer::new(10, usize::MAX);
    let opts = ExecOptions::default();
    let e = s
        .execute("DELETE FROM users", &opts, &mut buf)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::READ_ONLY_TRANSACTION);
    assert_eq!(e.code, "db.read_only_transaction");
    // Reads still work, and the rejected statement did reach the server.
    s.execute("SELECT * FROM users", &opts, &mut buf)
        .await
        .unwrap();
    assert_eq!(buf.results()[0].rows.len(), 2);
    assert_eq!(
        fake.executed(),
        ["DELETE FROM users", "SELECT * FROM users"]
    );
}

#[tokio::test]
async fn fake_driver_cancel_stops_slow_execute() {
    let fake = fake_with_users(1);
    fake.slow_execute(Duration::from_secs(30));
    let mut s = open_session(&fake).await;
    let canceller = s.canceller();
    // Nothing running: an Ok no-op.
    canceller.cancel().await.unwrap();
    let started = Instant::now();
    let task = tokio::spawn(async move {
        let mut buf = ResultBuffer::new(10, usize::MAX);
        let res = s
            .execute("SELECT SLEEP(30)", &ExecOptions::default(), &mut buf)
            .await;
        (s, res)
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    canceller.cancel().await.unwrap();
    let (mut s, res) = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("execute did not stop after cancel")
        .unwrap();
    assert_eq!(res.unwrap_err().code, codes::QUERY_CANCELED);
    assert!(started.elapsed() < Duration::from_secs(3));

    // The session stays usable after a cancel.
    fake.slow_execute(Duration::ZERO);
    let mut buf = ResultBuffer::new(10, usize::MAX);
    s.execute("SELECT * FROM users", &ExecOptions::default(), &mut buf)
        .await
        .unwrap();
    assert!(s.is_alive().await);
    assert_eq!(buf.results()[0].rows.len(), 1);
}

#[tokio::test]
async fn fake_driver_records_session_options() {
    let fake = fake_with_users(0);
    let conn = fake.connect(params()).await.unwrap();
    let opts = SessionOptions {
        database: Some("shop".into()),
        read_only: true,
    };
    let mut s = conn
        .as_sql()
        .unwrap()
        .open_session(opts.clone())
        .await
        .unwrap();
    assert_eq!(fake.sessions_opened(), [opts]);

    // Unqualified names resolve in the current database.
    let mut buf = ResultBuffer::new(10, usize::MAX);
    let exec = ExecOptions::default();
    s.execute("SELECT * FROM users", &exec, &mut buf)
        .await
        .unwrap();
    assert_eq!(buf.results()[0].columns.len(), 2);

    s.use_database("other").await.unwrap();
    s.execute("SELECT * FROM users", &exec, &mut buf)
        .await
        .unwrap();
    assert!(
        buf.results()[1].columns.is_empty(),
        "users is not in `other`"
    );
    s.execute("SELECT * FROM shop.users", &exec, &mut buf)
        .await
        .unwrap();
    assert_eq!(buf.results()[2].columns.len(), 2);

    s.use_database("shop").await.unwrap();
    s.execute("SELECT * FROM users", &exec, &mut buf)
        .await
        .unwrap();
    assert_eq!(buf.results()[3].columns.len(), 2);
}

#[tokio::test]
async fn fake_driver_introspects_configured_tables() {
    let fake = fake_with_users(0);
    let conn = fake.connect(params()).await.unwrap();
    let sql = conn.as_sql().unwrap();
    let intro = sql.introspector();
    assert_eq!(intro.list_databases().await.unwrap(), ["shop"]);
    let objects = intro
        .list_objects(&ObjectScope {
            database: "shop".into(),
            schema: None,
            kind: ObjectKind::Table,
        })
        .await
        .unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].name, "users");
    assert_eq!(intro.list_columns(&users()).await.unwrap().len(), 2);
    assert_eq!(intro.table_keys(&users()).await.unwrap().primary, ["id"]);
    let completion = intro.completion_schema("shop", None).await.unwrap();
    assert_eq!(completion[0].columns, ["id", "name"]);
    let missing = TableRef {
        name: "nope".into(),
        ..users()
    };
    assert!(intro.list_columns(&missing).await.is_err());

    let dialect = sql.dialect();
    assert_eq!(dialect.quote_ident("a`b"), "`a``b`");
    assert_eq!(dialect.qualified(&users()), "`shop`.`users`");
    assert_eq!(
        dialect.render_literal(&Value::Text("it's".into())),
        "'it''s'"
    );
    assert_eq!(dialect.render_literal(&Value::Null), "NULL");
}

#[tokio::test]
async fn fake_driver_is_usable_as_trait_object() {
    let fake = fake_with_users(0);
    let driver: Arc<dyn Driver> = Arc::new(fake.clone());
    assert_eq!(driver.info().kind, DataSourceKind::MySql);
    assert!(driver.validate(&config()).is_ok());
    let conn = driver.connect(params()).await.unwrap();
    assert!(conn.ping().await.is_ok());
    assert!(!conn.server_info().await.unwrap().product.is_empty());
    conn.close().await;
}

#[tokio::test]
async fn fake_driver_fail_next_connect_fails_once_and_records_params() {
    let driver = FakeDriver::new();
    driver.fail_next_connect(NcError::new(codes::DB_AUTH_FAILED));
    let mut p = params();
    p.tcp_override = Some("127.0.0.1:40000".parse().unwrap());
    let e = driver.connect(p.clone()).await.err().unwrap();
    assert_eq!(e.code, codes::DB_AUTH_FAILED);
    driver.connect(p).await.unwrap();
    let seen = driver.connect_params();
    assert_eq!(seen.len(), 2, "failed attempts are recorded too");
    assert_eq!(
        seen[1].tcp_override,
        Some("127.0.0.1:40000".parse().unwrap())
    );
}

#[tokio::test(start_paused = true)]
async fn fake_driver_slow_connect_and_ping_wait() {
    let driver = FakeDriver::new();
    driver.slow_connect(Duration::from_secs(30));
    driver.slow_ping(Duration::from_secs(5));
    let started = tokio::time::Instant::now();
    let conn = driver.connect(params()).await.unwrap();
    assert!(started.elapsed() >= Duration::from_secs(30));
    assert_eq!(conn.ping().await.unwrap(), Duration::from_secs(5));
    assert!(started.elapsed() >= Duration::from_secs(35));
}

#[tokio::test]
async fn fake_driver_connection_warnings_and_close_count() {
    let driver = FakeDriver::new();
    driver.connect_warnings(vec![NcError::new(codes::TLS_PREFER_PLAINTEXT_FALLBACK)]);
    let conn = driver.connect(params()).await.unwrap();
    assert_eq!(
        conn.warnings()
            .iter()
            .map(|w| w.code.as_str())
            .collect::<Vec<_>>(),
        [codes::TLS_PREFER_PLAINTEXT_FALLBACK]
    );
    assert_eq!(driver.closed_connections(), 0);
    conn.close().await;
    assert_eq!(driver.closed_connections(), 1);
}

#[tokio::test]
async fn limit_offset_count_and_queued_affected() {
    let driver = fake_with_users(10);
    let mut s = open_session(&driver).await;
    let opts = ExecOptions::default();
    let mut buf = ResultBuffer::new(1000, 1 << 20);
    s.execute("SELECT * FROM shop.users LIMIT 3 OFFSET 8", &opts, &mut buf)
        .await
        .unwrap();
    let ids: Vec<Value> = buf.results()[0].rows.iter().map(|r| r[0].clone()).collect();
    assert_eq!(ids, vec![Value::Int(8), Value::Int(9)]);

    let mut buf = ResultBuffer::new(1000, 1 << 20);
    s.execute("SELECT COUNT(*) FROM shop.users WHERE x", &opts, &mut buf)
        .await
        .unwrap();
    assert_eq!(buf.results()[0].rows, vec![vec![Value::Int(10)]]);

    driver.write_result(7, None).queue_affected(&[1, 0]);
    let mut affected = Vec::new();
    for _ in 0..3 {
        let mut buf = ResultBuffer::new(10, 1 << 20);
        s.execute("UPDATE shop.users SET name = 'x'", &opts, &mut buf)
            .await
            .unwrap();
        affected.push(buf.results()[0].affected);
    }
    assert_eq!(affected, vec![Some(1), Some(0), Some(7)]);

    let conn = driver
        .clone()
        .with_inheritance_children(&users())
        .connect(params())
        .await
        .unwrap();
    let i = conn.as_sql().unwrap().introspector();
    assert!(i.has_inheritance_children(&users()).await.unwrap());
}

fn model(has_rows: Option<bool>) -> nc_core::model::Table {
    nc_core::model::Table {
        id: nc_core::model::ElementId::new(),
        table: users(),
        columns: Vec::new(),
        primary_key: None,
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
        checks: Vec::new(),
        options: Default::default(),
        referenced_by: Vec::new(),
        has_rows,
        unsupported: Vec::new(),
    }
}

#[tokio::test]
async fn fake_driver_scripts_ddl_hooks() {
    use nc_core::ddl::{DdlFailure, DdlOptions, DdlStatement, Impact, LockMode, ServerVersion};
    use nc_core::model::{ModelScope, SchemaChange, SchemaDiff};

    let rendered = vec![DdlStatement::new(
        "ALTER TABLE users ADD c int",
        Impact::Instant,
        "k",
    )];
    let original = model(Some(false));
    let driver = FakeDriver::new()
        .with_model(original.clone())
        .with_rendered(rendered.clone())
        .with_ddl_setup(vec!["SET fake_lock_timeout = 5".into()])
        .with_server("MySQL", "8.0.36");
    let conn = driver.connect(params()).await.unwrap();

    let info = conn.server_info().await.unwrap();
    assert_eq!(
        (info.product.as_str(), info.version.as_str()),
        ("MySQL", "8.0.36")
    );
    let server = ServerVersion::parse(&info).unwrap();
    assert_eq!((server.major, server.minor, server.patch), (8, 0, 36));

    let sql = conn.as_sql().unwrap();
    let scope = ModelScope {
        database: "shop".into(),
        schema: None,
        tables: Some(vec!["users".into()]),
        lock_timeout_secs: None,
    };
    let loaded = sql.introspector().load_model(&scope).await.unwrap();
    assert_eq!(loaded.tables, vec![original]);
    driver.set_model(model(Some(true)));
    let loaded = sql.introspector().load_model(&scope).await.unwrap();
    assert_eq!(loaded.tables.len(), 1);
    assert_eq!(loaded.tables[0].has_rows, Some(true));
    let other = ModelScope {
        tables: Some(vec!["orders".into()]),
        ..scope
    };
    assert!(
        sql.introspector()
            .load_model(&other)
            .await
            .unwrap()
            .tables
            .is_empty()
    );

    let dialect = sql.dialect();
    let opts = DdlOptions {
        server,
        lock_mode: LockMode::Safe,
        lock_timeout_secs: 5,
        statement_timeout_secs: None,
    };
    assert!(
        dialect
            .render_changes(&SchemaDiff::default(), &opts)
            .unwrap()
            .is_empty()
    );
    let diff = SchemaDiff {
        changes: vec![SchemaChange::DropTable { table: users() }],
        tables: Vec::new(),
    };
    assert_eq!(dialect.render_changes(&diff, &opts).unwrap(), rendered);
    let op = nc_core::ddl::ObjectOp::DropDatabase { name: "x".into() };
    assert_eq!(
        dialect.render_object_op(&op, &opts.server).unwrap(),
        rendered
    );
    assert!(driver.released().is_empty());
    sql.check_object_op(&op).await.unwrap();
    sql.release_for_object_op(&op);
    assert_eq!(driver.released(), std::slice::from_ref(&op));
    let options = nc_core::ddl::DatabaseOptions::Postgres {
        roles: vec!["app".into()],
        current_user: "app".into(),
        encodings: vec!["UTF8".into()],
        templates: vec!["template0".into()],
        locales: vec!["C".into()],
    };
    let e = sql.introspector().database_options().await.unwrap_err();
    assert_eq!(e.code, nc_core::codes::DB_NOT_IMPLEMENTED);
    let with_options = FakeDriver::new().with_database_options(options.clone());
    let options_conn = with_options.connect(params()).await.unwrap();
    let options_sql = options_conn.as_sql().unwrap();
    assert_eq!(
        options_sql.introspector().database_options().await.unwrap(),
        options
    );
    // Nothing scripted: not implemented.
    let e = options_sql
        .dialect()
        .render_object_op(&op, &opts.server)
        .unwrap_err();
    assert_eq!(e.code, nc_core::codes::DB_NOT_IMPLEMENTED);
    // `with_rendered_when_rows`: only for a change whose table may have rows.
    let when_rows = vec![DdlStatement::new("rows", Impact::Locking, "k")];
    let rows_driver = FakeDriver::new()
        .with_rendered(rendered.clone())
        .with_rendered_when_rows(when_rows.clone());
    let rows_conn = rows_driver.connect(params()).await.unwrap();
    let rows_dialect = rows_conn.as_sql().unwrap().dialect();
    let alter = |has_rows| SchemaDiff {
        changes: vec![SchemaChange::AlterTable {
            table: users(),
            has_rows,
            change: nc_core::model::TableChange::SetOption {
                option: nc_core::model::TableOption::Comment { comment: None },
            },
            group: None,
        }],
        tables: Vec::new(),
    };
    assert_eq!(
        rows_dialect
            .render_changes(&alter(Some(false)), &opts)
            .unwrap(),
        rendered
    );
    for has_rows in [Some(true), None] {
        assert_eq!(
            rows_dialect
                .render_changes(&alter(has_rows), &opts)
                .unwrap(),
            when_rows
        );
    }
    assert_eq!(
        dialect.ddl_session_setup(&opts),
        vec!["SET fake_lock_timeout = 5"]
    );
    assert_eq!(
        dialect.ddl_failure(&NcError::new(nc_testkit::FAKE_ALGORITHM)),
        DdlFailure::AlgorithmUnsupported
    );
    assert_eq!(
        dialect.ddl_failure(&NcError::new(nc_testkit::FAKE_LOCK_TIMEOUT)),
        DdlFailure::LockTimeout
    );
    assert_eq!(
        dialect.ddl_failure(&NcError::new(codes::DB_SERVER_ERROR)),
        DdlFailure::Other
    );

    // A failing statement fails every time, and is recorded as sent.
    driver.fail_statement("ALTER TABLE users ADD c int", NcError::new("fake.boom"));
    let mut session = sql.open_session(SessionOptions::default()).await.unwrap();
    let mut buf = ResultBuffer::new(10, 1 << 20);
    for _ in 0..2 {
        let e = session
            .execute(
                "ALTER TABLE users ADD c int",
                &ExecOptions::default(),
                &mut buf,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code, "fake.boom");
    }
    session
        .execute(
            "ALTER TABLE users ADD d int",
            &ExecOptions::default(),
            &mut buf,
        )
        .await
        .unwrap();
    assert_eq!(driver.executed().len(), 3);

    // Transactional DDL: the fake speaks Postgres.
    assert_eq!(session.flavor(), nc_core::SqlFlavor::MySql);
    let pg = FakeDriver::new().with_transactional_ddl(true);
    let conn = pg.connect(params()).await.unwrap();
    let sql = conn.as_sql().unwrap();
    assert_eq!(sql.dialect().flavor(), nc_core::SqlFlavor::Postgres);
    let session = sql.open_session(SessionOptions::default()).await.unwrap();
    assert_eq!(session.flavor(), nc_core::SqlFlavor::Postgres);
    // The default server is one `ServerVersion::parse` refuses.
    let info = FakeDriver::new()
        .connect(params())
        .await
        .unwrap()
        .server_info()
        .await
        .unwrap();
    assert!(ServerVersion::parse(&info).is_err());
}

#[tokio::test]
async fn fake_driver_scripts_object_edit_hooks() {
    use nc_core::ddl::{
        DdlStatement, Impact, ObjectEdit, ObjectPlan, ObjectStep, ServerVersion, SqlProduct,
    };
    use nc_core::{LexerMode, ObjectKind, ObjectRef, SqlFlavor};

    let view = ObjectRef {
        kind: ObjectKind::View,
        database: "shop".into(),
        schema: None,
        name: "v".into(),
        parent: None,
        signature: None,
    };
    let plan = ObjectPlan::new(
        vec![ObjectStep::Run {
            statement: DdlStatement::new("CREATE VIEW v AS SELECT 1", Impact::Instant, "k"),
            recreates: false,
        }],
        view.clone(),
    );
    let driver = FakeDriver::new();
    let conn = driver.connect(params()).await.unwrap();
    let sql = conn.as_sql().unwrap();
    let edit = ObjectEdit {
        original: None,
        kind: ObjectKind::View,
        database: "shop".into(),
        schema: None,
        text: "CREATE VIEW v AS SELECT 1".into(),
        original_fingerprint: None,
    };
    let server = ServerVersion {
        product: SqlProduct::MySql,
        major: 8,
        minor: 0,
        patch: 36,
    };
    let mode = LexerMode::for_flavor(SqlFlavor::MySql);
    let statements = vec![edit.text.clone()];
    // Nothing scripted: not implemented, and the call is kept.
    let e = sql
        .dialect()
        .plan_object_apply(&edit, &statements, &server, mode)
        .unwrap_err();
    assert_eq!(e.code, codes::DB_NOT_IMPLEMENTED);
    driver.with_object_plan(Ok(plan.clone()));
    assert_eq!(
        sql.dialect()
            .plan_object_apply(&edit, &statements, &server, mode)
            .unwrap(),
        plan
    );
    assert_eq!(driver.planned(), vec![(statements.clone(), mode); 2]);

    let introspector = sql.introspector();
    assert!(introspector.definer_allowed("`root`@`%`").await.unwrap());
    driver.deny_definer("`root`@`%`");
    assert!(!introspector.definer_allowed("`root`@`%`").await.unwrap());
    assert!(introspector.definer_allowed("`app`@`%`").await.unwrap());

    let e = sql
        .dialect()
        .object_header("CREATE VIEW v AS SELECT 1")
        .unwrap_err();
    assert_eq!(e.code, codes::DB_NOT_IMPLEMENTED);
    let header = nc_core::ddl::ObjectHeader {
        kind: ObjectKind::View,
        schema: None,
        name: "v".into(),
        signature: None,
        definer: Some("`root`@`%`".into()),
        or_replace: false,
        name_span: (12, 13),
        table: None,
        table_span: None,
    };
    driver.with_object_header(header.clone());
    assert_eq!(
        sql.dialect()
            .object_header("CREATE VIEW v AS SELECT 1")
            .unwrap(),
        header
    );

    // Scripted rows for one exact statement, replaced by a later script.
    let show = "SHOW CREATE VIEW `shop`.`v`";
    let mut session = sql.open_session(SessionOptions::default()).await.unwrap();
    for (n, text) in [
        (1, "CREATE VIEW v AS SELECT 1"),
        (2, "CREATE VIEW v AS SELECT 2"),
    ] {
        driver.with_rows_on(
            show,
            &["View", "Create View"],
            vec![vec![
                nc_core::Value::Text("v".into()),
                nc_core::Value::Text(text.into()),
            ]],
        );
        let mut buf = ResultBuffer::new(10, 1 << 20);
        session
            .execute(show, &ExecOptions::default(), &mut buf)
            .await
            .unwrap();
        let results = buf.into_results();
        assert_eq!(results[0].columns[1].name, "Create View");
        assert_eq!(results[0].rows.len(), 1, "{n}");
        assert_eq!(results[0].rows[0][1], nc_core::Value::Text(text.into()));
    }

    let e = introspector.object_ddl(&view).await.unwrap_err();
    assert_eq!(e.code, codes::OBJECT_NOT_FOUND);
    driver.with_object_ddl(view.clone(), "CREATE VIEW v AS SELECT 0");
    assert_eq!(
        introspector.object_ddl(&view).await.unwrap(),
        "CREATE VIEW v AS SELECT 0"
    );
}
