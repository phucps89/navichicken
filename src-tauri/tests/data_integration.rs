//! Grid edits against real servers: update (including the key column),
//! insert and delete in one transaction, read back through table pages, and
//! an affected-row mismatch that rolls everything back. The table and a
//! column have names that need quoting (Review Focus #4).
//! Run with `cargo test -p nc-app --features integration --test data_integration`
//! (Docker, or `NC_TEST_MYSQL_URL` for MySQL).
#![cfg(feature = "integration")]

use nc_app::commands::profile::{self, NewProtectionInput};
use nc_app::engine::{ApplyOutcome, ConnectionStatus, Engine, PromptSink, RunMode, RunOutcome};
use nc_app::engine::{EngineCtx, HostKeyPrompt, StatusSink};
use nc_app::state::AppState;
use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment,
    IpcValue, PageRequest, RowEdit, SecretKind, TableRef, Timeouts, TlsConfig, TlsMode, Value,
    codes,
};
use nc_profile::{AppPaths, ConnectionRepo};
use nc_secrets::{InMemoryKeyVault, KeyVault};
use nc_testkit::containers::{self, TestDb};
use secrecy::SecretString;
use std::sync::Arc;

struct NoUi;

impl PromptSink for NoUi {
    fn host_key_prompt(&self, _prompt: HostKeyPrompt) {}
}

impl StatusSink for NoUi {
    fn connection_status(&self, _event: ConnectionStatus) {}
}

struct Setup {
    _dir: tempfile::TempDir,
    _st: AppState,
    engine: Engine,
    ctx: EngineCtx,
    conn_id: ConnectionId,
}

async fn setup(kind: DataSourceKind, db: &TestDb) -> Setup {
    nc_core::tls::ensure_crypto_provider();
    let dir = tempfile::tempdir().unwrap();
    let vault: Arc<dyn KeyVault> = Arc::new(InMemoryKeyVault::default());
    let st = AppState::new(AppPaths::new(dir.path()), Some(vault), Vec::new());
    let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
    profile::open(&st, meta.id, None).unwrap();
    let engine = Engine::new(Arc::new(NoUi), Arc::new(NoUi));
    let ctx = engine.context(
        profile::current(&st).unwrap(),
        st.registry.clone(),
        st.rds_ca.clone(),
    );
    let cfg = ConnectionConfig {
        id: ConnectionId::new(),
        name: "it".into(),
        kind,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint: Endpoint::Tcp {
            host: db.host.clone(),
            port: db.port,
        },
        auth: AuthConfig {
            username: Some(db.user.clone()),
            method: AuthMethod::Password,
        },
        default_database: Some(db.database.clone()),
        tls: TlsConfig {
            mode: TlsMode::Disable,
            ..TlsConfig::default()
        },
        ssh: None,
        timeouts: Timeouts::default(),
        options: Default::default(),
    };
    ConnectionRepo::save_with_secrets(
        &ctx.profile.db,
        &cfg,
        &[(
            SecretKind::DbPassword,
            Some(SecretString::from(db.password.clone())),
        )],
    )
    .unwrap();
    engine.open(&ctx, cfg.id).await.expect("open");
    Setup {
        _dir: dir,
        _st: st,
        engine,
        ctx,
        conn_id: cfg.id,
    }
}

impl Setup {
    async fn run(&self, database: &str, script: &str) {
        let sid = self
            .engine
            .open_editor_session(self.conn_id, Some(database.to_owned()))
            .await
            .unwrap();
        let out = self
            .engine
            .run_script(
                &self.ctx,
                sid,
                script.into(),
                RunMode::All,
                None,
                &mut |_| {},
            )
            .await
            .unwrap();
        assert!(matches!(out, RunOutcome::Completed { .. }), "{out:?}");
        self.engine.close_editor_session(sid).await;
    }

    /// Every row of the table as (id, name), in key order.
    async fn rows(&self, table: &TableRef) -> Vec<(i64, Option<String>)> {
        let page = self
            .engine
            .open_table_page(
                self.conn_id,
                table,
                PageRequest {
                    offset: 0,
                    limit: 100,
                    sort: Vec::new(),
                    filters: Vec::new(),
                    raw_where: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.key_columns, ["id"]);
        assert_eq!(page.read_only_reason, None);
        page.rows
            .iter()
            .map(|r| {
                let IpcValue::Int(id) = r[0] else {
                    panic!("id {:?}", r[0])
                };
                let name = match &r[1] {
                    IpcValue::Text(s) => Some(s.clone()),
                    IpcValue::Null => None,
                    other => panic!("name {other:?}"),
                };
                (id, name)
            })
            .collect()
    }
}

fn key(id: i64) -> Vec<(String, Value)> {
    vec![("id".into(), Value::Int(id))]
}

fn text(column: &str, v: &str) -> (String, Value) {
    (column.into(), Value::Text(v.into()))
}

async fn roundtrip(s: &Setup, table: &TableRef) {
    assert_eq!(
        s.rows(table).await,
        [
            (1, Some("An".into())),
            (2, Some("Bình".into())),
            (3, Some("Chi".into()))
        ]
    );
    let edits = [
        RowEdit::Update {
            key: key(1),
            changes: vec![text("tên khách", "Bé Na 'O\\Reilly'")],
        },
        // The key column itself: the WHERE still names the old key.
        RowEdit::Update {
            key: key(2),
            changes: vec![text("id", "20"), ("tên khách".into(), Value::Null)],
        },
        RowEdit::Delete { key: key(3) },
        RowEdit::Insert {
            values: vec![text("id", "4"), text("tên khách", "Dũng")],
        },
    ];
    let out = s
        .engine
        .apply_edits(s.conn_id, table, &edits, false, None)
        .await
        .unwrap();
    assert_eq!(out, ApplyOutcome::Applied { statements: 4 });
    let after = [
        (1, Some("Bé Na 'O\\Reilly'".into())),
        (4, Some("Dũng".into())),
        (20, None),
    ];
    assert_eq!(s.rows(table).await, after);

    // Setting a value it already has still matches the row (MySQL reports
    // found rows, not changed rows).
    let same = [RowEdit::Update {
        key: key(4),
        changes: vec![text("tên khách", "Dũng")],
    }];
    assert_eq!(
        s.engine
            .apply_edits(s.conn_id, table, &same, false, None)
            .await
            .unwrap(),
        ApplyOutcome::Applied { statements: 1 }
    );

    // A row that is gone: everything is rolled back, the first update too.
    let stale = [
        RowEdit::Update {
            key: key(1),
            changes: vec![text("tên khách", "changed")],
        },
        RowEdit::Delete { key: key(3) },
    ];
    let err = s
        .engine
        .apply_edits(s.conn_id, table, &stale, false, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH);
    assert_eq!(err.params["statement"], "2");
    assert_eq!(err.params["actual"], "0");
    assert_eq!(s.rows(table).await, after);
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_roundtrip_update_insert_delete_mysql() {
    let db = containers::mysql("8.0").await;
    let s = setup(DataSourceKind::MySql, &db).await;
    s.run(
        &db.database,
        "CREATE TABLE `order` (id INT PRIMARY KEY, `tên khách` VARCHAR(100) NULL); \
         INSERT INTO `order` VALUES (1, 'An'), (2, 'Bình'), (3, 'Chi');",
    )
    .await;
    let table = TableRef {
        database: db.database.clone(),
        schema: None,
        name: "order".into(),
    };
    roundtrip(&s, &table).await;
    s.engine.close(s.conn_id).await;
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_roundtrip_update_insert_delete_postgres() {
    let db = containers::postgres("16").await;
    let s = setup(DataSourceKind::Postgres, &db).await;
    s.run(
        &db.database,
        "CREATE TABLE \"order\" (id INT PRIMARY KEY, \"tên khách\" TEXT); \
         INSERT INTO \"order\" VALUES (1, 'An'), (2, 'Bình'), (3, 'Chi');",
    )
    .await;
    let table = TableRef {
        database: db.database.clone(),
        schema: Some("public".into()),
        name: "order".into(),
    };
    roundtrip(&s, &table).await;

    // A table with inheritance children is read-only in the table viewer.
    s.run(
        &db.database,
        "CREATE TABLE parent (id INT PRIMARY KEY); CREATE TABLE child () INHERITS (parent);",
    )
    .await;
    // Partitions do not count: a partitioned table's keys hold across them.
    s.run(
        &db.database,
        "CREATE TABLE part (id INT PRIMARY KEY) PARTITION BY RANGE (id); \
         CREATE TABLE part_1 PARTITION OF part FOR VALUES FROM (0) TO (100);",
    )
    .await;
    for (name, reason) in [
        ("parent", Some(codes::EDIT_INHERITED_TABLE)),
        ("part", None),
    ] {
        let t = TableRef {
            name: name.into(),
            ..table.clone()
        };
        let page = s
            .engine
            .open_table_page(
                s.conn_id,
                &t,
                PageRequest {
                    offset: 0,
                    limit: 10,
                    sort: Vec::new(),
                    filters: Vec::new(),
                    raw_where: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.read_only_reason.as_deref(), reason, "{name}");
    }

    // Edits of a parent with children: refused unless the rows were read
    // `FROM ONLY`; then `UPDATE ONLY` leaves the child's row of the same key.
    s.run(
        &db.database,
        "INSERT INTO parent VALUES (1); INSERT INTO child VALUES (1);",
    )
    .await;
    let parent = TableRef {
        name: "parent".into(),
        ..table.clone()
    };
    let bump = [RowEdit::Update {
        key: key(1),
        changes: vec![text("id", "2")],
    }];
    let err = s
        .engine
        .apply_edits(s.conn_id, &parent, &bump, false, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EDIT_INHERITED_TABLE);
    assert_eq!(
        s.engine
            .apply_edits(s.conn_id, &parent, &bump, true, None)
            .await
            .unwrap(),
        ApplyOutcome::Applied { statements: 1 }
    );
    s.engine.close(s.conn_id).await;
}
