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
    fresh.execute("SELECT 3", &opts, &mut buf).await.unwrap();
    assert_eq!(fake.executed(), ["SELECT 1", "SELECT 3"]);
}

#[tokio::test]
async fn fake_driver_cancel_stops_slow_execute() {
    let fake = fake_with_users(1);
    fake.slow_execute(Duration::from_secs(30));
    let mut s = open_session(&fake).await;
    let canceller = s.canceller();
    let started = Instant::now();
    let task = tokio::spawn(async move {
        let mut buf = ResultBuffer::new(10, usize::MAX);
        s.execute("SELECT SLEEP(30)", &ExecOptions::default(), &mut buf)
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    canceller.cancel().await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("execute did not stop after cancel")
        .unwrap();
    assert_eq!(res.unwrap_err().code, codes::QUERY_CANCELED);
    assert!(started.elapsed() < Duration::from_secs(3));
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
    s.use_database("other").await.unwrap();
    assert_eq!(fake.sessions_opened(), [opts]);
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
