//! The table designer against real servers (MySQL 5.7 / 8.0, PostgreSQL 12 /
//! 16), through the engine methods the commands call: create with foreign
//! keys (one to a table in another database or schema), renames that keep
//! the data, the lock policy, lock timeouts, concurrent changes, partial
//! failures and the applied log, failed concurrent indexes and validations,
//! defaults that round-trip, and attributes the designer does not model.
//! Also database, schema and object operations: create, alter and drop a
//! database (on throwaway containers only, F23), schemas with `CASCADE`,
//! renaming and dropping tables. Run with `cargo test -p nc-app --features integration --test
//! ddl_integration -- --test-threads=1` (Docker).
#![cfg(feature = "integration")]

use nc_app::commands::profile::{self, NewProtectionInput};
use nc_app::engine::ddl::DdlApplyReport;
use nc_app::engine::objects::{ObjectPreview, ObjectSource};
use nc_app::engine::{
    ConnectionStatus, DesignRequest, Engine, EngineCtx, GatedOutcome, HostKeyPrompt, PromptSink,
    StatusSink, TableDesign, TablePreview,
};
use nc_app::state::AppState;
use nc_core::ddl::{CharsetChoice, DatabaseOptions, LockMode, ObjectEdit, ObjectOp};
use nc_core::model::{
    Check, Column, ColumnDefault, ConflictReason, ElementId, FkAction, ForeignKey, Index,
    IndexPart, PrimaryKey, SchemaChange, Table, TableChange,
};
use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment,
    ExecOptions, ObjectKind, ObjectRef, PageRequest, ResultBuffer, SecretKind, SessionOptions,
    SqlSession, TableRef, Timeouts, TlsConfig, TlsMode, Value, codes,
};
use nc_diff::diff_table;
use nc_profile::{AppPaths, ConnectionRepo, ProfileSettingsRepo};
use nc_secrets::{InMemoryKeyVault, KeyVault};
use nc_testkit::containers::{self, TestDb};
use secrecy::SecretString;
use std::sync::Arc;
use std::time::{Duration, Instant};

use DataSourceKind::{MySql, Postgres};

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
    kind: DataSourceKind,
    version: String,
    db: TestDb,
}

async fn setup(kind: DataSourceKind, version: &str) -> Setup {
    let db = match kind {
        MySql => containers::mysql(version).await,
        _ => containers::postgres(version).await,
    };
    setup_on(kind, version, db).await
}

/// [`setup`] on a container of its own, never the shared server of
/// `NC_TEST_MYSQL_URL`: for tests that create other databases (F23).
async fn setup_isolated(kind: DataSourceKind, version: &str) -> Setup {
    let db = match kind {
        MySql => containers::mysql_container(version).await,
        _ => containers::postgres(version).await,
    };
    setup_on(kind, version, db).await
}

/// A connection to `db` as `user`.
fn connection_config(kind: DataSourceKind, db: &TestDb, user: &str) -> ConnectionConfig {
    ConnectionConfig {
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
            username: Some(user.to_owned()),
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
    }
}

fn save_password(ctx: &EngineCtx, cfg: &ConnectionConfig, password: &str) {
    ConnectionRepo::save_with_secrets(
        &ctx.profile.db,
        cfg,
        &[(
            SecretKind::DbPassword,
            Some(SecretString::from(password.to_owned())),
        )],
    )
    .unwrap();
}

async fn setup_on(kind: DataSourceKind, version: &str, db: TestDb) -> Setup {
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
    let cfg = connection_config(kind, &db, &db.user);
    save_password(&ctx, &cfg, &db.password);
    engine.open(&ctx, cfg.id).await.expect("open");
    Setup {
        _dir: dir,
        _st: st,
        engine,
        ctx,
        conn_id: cfg.id,
        kind,
        version: version.to_owned(),
        db,
    }
}

impl Setup {
    fn pg(&self) -> bool {
        self.kind == Postgres
    }

    fn tref(&self, name: &str) -> TableRef {
        TableRef {
            database: self.db.database.clone(),
            schema: self.pg().then(|| "public".to_owned()),
            name: name.into(),
        }
    }

    /// A session of its own in the test database.
    async fn session(&self) -> Box<dyn SqlSession> {
        let conn = self.engine.connection(self.conn_id).unwrap();
        conn.sql()
            .unwrap()
            .open_session(SessionOptions {
                database: Some(self.db.database.clone()),
                read_only: false,
            })
            .await
            .unwrap()
    }

    /// Runs each statement on `session`; the rows of the last one.
    async fn exec(session: &mut dyn SqlSession, statements: &[&str]) -> Vec<Vec<Value>> {
        let mut rows = Vec::new();
        for sql in statements {
            let mut buf = ResultBuffer::new(1000, 1 << 22);
            session
                .execute(sql, &ExecOptions::default(), &mut buf)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
            rows = buf
                .into_results()
                .into_iter()
                .next()
                .map(|r| r.rows)
                .unwrap_or_default();
        }
        rows
    }

    /// Runs each statement on a new session; the rows of the last one.
    async fn sql(&self, statements: &[&str]) -> Vec<Vec<Value>> {
        let mut session = self.session().await;
        Self::exec(session.as_mut(), statements).await
    }

    /// The single text cell of `sql`'s first row (`SHOW CREATE TABLE`'s
    /// second column).
    async fn text(&self, sql: &str, column: usize) -> String {
        match &self.sql(&[sql]).await[0][column] {
            Value::Text(s) => s.clone(),
            Value::Bytes(b) => String::from_utf8(b.clone()).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    async fn count(&self, sql: &str) -> i64 {
        match &self.sql(&[sql]).await[0][0] {
            Value::Int(n) => *n,
            Value::UInt(n) => i64::try_from(*n).unwrap(),
            Value::Decimal(s) | Value::Text(s) => s.parse().unwrap(),
            other => panic!("{other:?}"),
        }
    }

    async fn load(&self, name: &str) -> TableDesign {
        self.engine
            .load_table_model(&self.ctx, self.conn_id, &self.tref(name))
            .await
            .unwrap()
    }

    async fn preview(&self, req: &DesignRequest) -> TablePreview {
        self.engine
            .preview_table_changes(&self.ctx, self.conn_id, req.clone())
            .await
            .unwrap()
    }

    /// Applies `req` (confirming once when the gate asks).
    async fn apply(
        &self,
        req: &DesignRequest,
        fingerprint: &str,
        hash: &str,
    ) -> nc_core::NcResult<GatedOutcome<DdlApplyReport>> {
        let run = |token| {
            self.engine.apply_table_changes(
                &self.ctx,
                self.conn_id,
                req.clone(),
                fingerprint.to_owned(),
                hash.to_owned(),
                token,
            )
        };
        match run(None).await? {
            GatedOutcome::NeedsConfirmation { token, .. } => run(Some(token)).await,
            other => Ok(other),
        }
    }

    /// Previews and applies `draft` over `design` (`None`: a new table);
    /// the preview and the report.
    async fn design(
        &self,
        design: Option<&TableDesign>,
        draft: Table,
        lock_mode: LockMode,
    ) -> (TablePreview, DdlApplyReport) {
        let req = request(design, draft, lock_mode);
        let preview = self.preview(&req).await;
        assert!(preview.issues.is_empty(), "{:?}", preview.issues);
        let fp = design.map_or("", |d| d.fingerprint.as_str());
        let out = self.apply(&req, fp, &preview.preview_hash).await.unwrap();
        (preview, done(out))
    }

    async fn finish(self) {
        self.engine.close(self.conn_id).await;
        self.db.cleanup().await;
    }

    /// `name` quoted as an identifier of the server.
    fn q(&self, name: &str) -> String {
        let conn = self.engine.connection(self.conn_id).unwrap();
        conn.sql().unwrap().dialect().quote_ident(name)
    }

    /// `text` as a string literal of the server.
    fn lit(&self, text: &str) -> String {
        let conn = self.engine.connection(self.conn_id).unwrap();
        conn.sql()
            .unwrap()
            .dialect()
            .render_literal(&Value::Text(text.to_owned()))
    }

    /// Applies `op` (confirming once when the gate asks).
    async fn object_op(&self, op: ObjectOp) -> nc_core::NcResult<DdlApplyReport> {
        let run = |token| {
            self.engine
                .apply_object_op(&self.ctx, self.conn_id, op.clone(), token)
        };
        let out = match run(None).await? {
            GatedOutcome::NeedsConfirmation { token, .. } => run(Some(token)).await?,
            other => other,
        };
        Ok(done(out))
    }

    /// Opens another connection to the test server as `user`.
    async fn connect_as(&self, user: &str, password: &str) -> ConnectionId {
        let cfg = connection_config(self.kind, &self.db, user);
        save_password(&self.ctx, &cfg, password);
        self.engine.open(&self.ctx, cfg.id).await.expect("open");
        cfg.id
    }

    /// An object editor's text over `original` (`None`: a new object) in
    /// the test database (Postgres: in `schema`, else `public`).
    fn object_edit(&self, original: Option<ObjectRef>, kind: ObjectKind, text: &str) -> ObjectEdit {
        ObjectEdit {
            schema: original.as_ref().map_or_else(
                || self.pg().then(|| "public".to_owned()),
                |o| o.schema.clone(),
            ),
            original,
            kind,
            database: self.db.database.clone(),
            text: text.to_owned(),
            original_fingerprint: None,
        }
    }

    /// The test database's `kind` object `name` (Postgres: in `public`).
    fn object(&self, kind: ObjectKind, name: &str) -> ObjectRef {
        ObjectRef {
            kind,
            database: self.db.database.clone(),
            schema: self.pg().then(|| "public".to_owned()),
            name: name.to_owned(),
            parent: None,
            signature: None,
        }
    }

    /// `object`'s text and fingerprint, as an editor tab opens it.
    async fn edit_source(&self, object: &ObjectRef) -> ObjectSource {
        self.engine
            .object_edit_source(self.conn_id, object)
            .await
            .unwrap()
    }

    async fn preview_edit(&self, edit: &ObjectEdit) -> nc_core::NcResult<ObjectPreview> {
        self.engine
            .preview_object_ddl(&self.ctx, self.conn_id, edit.clone())
            .await
    }

    /// Applies `edit` on `conn_id` (confirming once when the gate asks).
    async fn apply_edit_on(
        &self,
        conn_id: ConnectionId,
        edit: &ObjectEdit,
    ) -> nc_core::NcResult<DdlApplyReport> {
        let run = |token| {
            self.engine
                .apply_object_ddl(&self.ctx, conn_id, edit.clone(), token)
        };
        let out = match run(None).await? {
            GatedOutcome::NeedsConfirmation { token, .. } => run(Some(token)).await?,
            other => other,
        };
        Ok(done(out))
    }

    async fn apply_edit(&self, edit: &ObjectEdit) -> nc_core::NcResult<DdlApplyReport> {
        self.apply_edit_on(self.conn_id, edit).await
    }

    /// Lists the schemas of `database` through the introspector, as the
    /// explorer does when it is expanded (the metadata pool keeps idle
    /// connections to it).
    async fn browse(&self, database: &str) {
        let conn = self.engine.connection(self.conn_id).unwrap();
        let introspector = conn.sql().unwrap().introspector();
        introspector.list_schemas(database).await.unwrap();
    }

    /// Runs each statement on a new session in `database`.
    async fn sql_in(&self, database: &str, statements: &[&str]) {
        let conn = self.engine.connection(self.conn_id).unwrap();
        let mut session = conn
            .sql()
            .unwrap()
            .open_session(SessionOptions {
                database: Some(database.to_owned()),
                read_only: false,
            })
            .await
            .unwrap();
        Self::exec(session.as_mut(), statements).await;
    }

    /// Reads the first page of `public.<table>` in `database` through the
    /// engine's table-data path, as the grid does (it keeps an idle data
    /// session in that database).
    async fn page(&self, database: &str, table: &str) {
        let table = TableRef {
            database: database.to_owned(),
            schema: Some("public".to_owned()),
            name: table.to_owned(),
        };
        let req = PageRequest {
            offset: 0,
            limit: 10,
            sort: Vec::new(),
            filters: Vec::new(),
            raw_where: None,
        };
        self.engine
            .open_table_page(self.conn_id, &table, req)
            .await
            .unwrap();
    }

    /// Tables named `name` in the test database (and schema).
    async fn tables_named(&self, name: &str) -> i64 {
        let schema = if self.pg() {
            "public"
        } else {
            &self.db.database
        };
        let sql = format!(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = {} AND table_name = {}",
            self.lit(schema),
            self.lit(name)
        );
        self.count(&sql).await
    }
}

fn request(design: Option<&TableDesign>, draft: Table, lock_mode: LockMode) -> DesignRequest {
    DesignRequest {
        table: design.map_or_else(|| draft.table.clone(), |d| d.table.table.clone()),
        original: design.map(|d| d.table.clone()),
        draft,
        convert_charset: None,
        lock_mode,
    }
}

fn done(out: GatedOutcome<DdlApplyReport>) -> DdlApplyReport {
    match out {
        GatedOutcome::Done { value } => value,
        other => panic!("{other:?}"),
    }
}

/// A report in which every statement ran.
fn all_ran(report: &DdlApplyReport) {
    assert_eq!(report.failure, None, "{report:?}");
    assert_eq!(report.executed, report.total);
}

fn column(name: &str, data_type: &str) -> Column {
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

fn not_null(name: &str, data_type: &str) -> Column {
    Column {
        nullable: false,
        ..column(name, data_type)
    }
}

fn primary_key(columns: &[&str]) -> PrimaryKey {
    PrimaryKey {
        id: ElementId::new(),
        name: None,
        columns: columns.iter().map(|c| c.to_string()).collect(),
        unsupported: vec![],
    }
}

fn index(name: &str, columns: &[&str], unique: bool) -> Index {
    Index {
        id: ElementId::new(),
        name: name.into(),
        parts: columns
            .iter()
            .map(|c| IndexPart {
                column: Some(c.to_string()),
                expression: None,
                length: None,
                descending: false,
            })
            .collect(),
        unique,
        method: None,
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    }
}

fn foreign_key(name: &str, column: &str, ref_table: TableRef, ref_column: &str) -> ForeignKey {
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

fn col<'t>(t: &'t Table, name: &str) -> &'t Column {
    t.columns
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

fn col_mut<'t>(t: &'t mut Table, name: &str) -> &'t mut Column {
    t.columns.iter_mut().find(|c| c.name == name).unwrap()
}

fn names(t: &Table) -> Vec<&str> {
    t.columns.iter().map(|c| c.name.as_str()).collect()
}

fn kinds(changes: &[SchemaChange]) -> Vec<&'static str> {
    changes
        .iter()
        .map(|c| match c {
            SchemaChange::CreateTable { .. } => "CreateTable",
            SchemaChange::AlterTable { change, .. } => match change {
                TableChange::AddColumn { .. } => "AddColumn",
                TableChange::RenameColumn { .. } => "RenameColumn",
                TableChange::AlterColumn { .. } => "AlterColumn",
                TableChange::AddIndex { .. } => "AddIndex",
                TableChange::AddForeignKey { .. } => "AddForeignKey",
                TableChange::AddCheck { .. } => "AddCheck",
                _ => "other",
            },
            _ => "other",
        })
        .collect()
}

/// No statement and no issue when the draft is the table as loaded (sent
/// through JSON, as the UI sends it).
async fn assert_no_false_diff(s: &Setup, design: &TableDesign) {
    let json = serde_json::to_string(&design.table).unwrap();
    let draft: Table = serde_json::from_str(&json).unwrap();
    assert!(diff_table(Some(&design.table), &draft, None).is_empty());
    let p = s
        .preview(&request(Some(design), draft, LockMode::Safe))
        .await;
    assert!(
        p.statements.is_empty() && p.issues.is_empty(),
        "{:?} {:?}",
        p.statements,
        p.issues
    );
}

// ------------------------------------------------------------------ tests

/// A new table with two foreign keys, one to a table in another database
/// (MySQL) or schema (Postgres), which the preview loads for validation.
async fn design_create_table_with_fk_roundtrip(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    let other = if s.pg() {
        "other".to_owned()
    } else {
        format!("{}_other", s.db.database)
    };
    s.sql(&[
        "CREATE TABLE customers (id INT NOT NULL PRIMARY KEY)",
        &if s.pg() {
            format!("CREATE SCHEMA {other}")
        } else {
            format!("CREATE DATABASE `{other}`")
        },
        &if s.pg() {
            format!("CREATE TABLE {other}.buyers (code VARCHAR(20) NOT NULL PRIMARY KEY)")
        } else {
            format!("CREATE TABLE `{other}`.buyers (code VARCHAR(20) NOT NULL PRIMARY KEY)")
        },
    ])
    .await;
    let buyers = TableRef {
        database: if s.pg() {
            s.db.database.clone()
        } else {
            other.clone()
        },
        schema: s.pg().then(|| other.clone()),
        name: "buyers".into(),
    };
    let new = s
        .engine
        .new_table_design(s.conn_id, s.db.database.clone(), s.tref("x").schema)
        .await
        .unwrap();
    assert_eq!(new.fingerprint, "");
    let mut draft = new.table.clone();
    draft.table.name = "orders".into();
    draft.columns = vec![
        not_null("id", "int"),
        column("customer_id", "int"),
        // Not the type of `buyers.code`.
        column("buyer_code", "int"),
    ];
    draft.primary_key = Some(primary_key(&["id"]));
    draft.indexes = vec![
        index("ix_customer", &["customer_id"], false),
        index("ix_buyer", &["buyer_code"], false),
    ];
    draft.foreign_keys = vec![
        foreign_key("fk_customer", "customer_id", s.tref("customers"), "id"),
        foreign_key("fk_buyer", "buyer_code", buyers.clone(), "code"),
    ];
    let p = s
        .preview(&request(None, draft.clone(), LockMode::Safe))
        .await;
    let codes: Vec<&str> = p.issues.iter().map(|i| i.code.as_str()).collect();
    assert_eq!(codes, [codes::DDL_FK_TYPE_MISMATCH], "{:?}", p.issues);
    assert!(p.statements.is_empty());

    col_mut(&mut draft, "buyer_code").data_type = "varchar(20)".into();
    let (p, report) = s.design(None, draft, LockMode::Safe).await;
    assert_eq!(p.server_fingerprint, None);
    all_ran(&report);
    assert_eq!(
        kinds(report.applied.as_deref().unwrap()),
        [
            "CreateTable",
            "AddIndex",
            "AddIndex",
            "AddForeignKey",
            "AddForeignKey"
        ]
    );

    let loaded = s.load("orders").await;
    assert_eq!(names(&loaded.table), ["id", "customer_id", "buyer_code"]);
    let mut refs: Vec<(&str, &TableRef)> = loaded
        .table
        .foreign_keys
        .iter()
        .map(|fk| (fk.name.as_str(), &fk.ref_table))
        .collect();
    refs.sort_by_key(|(name, _)| *name);
    assert_eq!(
        refs,
        [("fk_buyer", &buyers), ("fk_customer", &s.tref("customers"))]
    );
    assert_no_false_diff(&s, &loaded).await;
    if s.pg() {
        let n = s
            .count(
                "SELECT count(*) FROM pg_constraint \
                 WHERE contype = 'f' AND conname IN ('fk_customer', 'fk_buyer')",
            )
            .await;
        assert_eq!(n, 2);
    } else {
        let ddl = s.text("SHOW CREATE TABLE orders", 1).await;
        assert!(
            ddl.contains("FOREIGN KEY (`customer_id`) REFERENCES `customers` (`id`)"),
            "{ddl}"
        );
        assert!(
            ddl.contains(&format!(
                "FOREIGN KEY (`buyer_code`) REFERENCES `{other}`.`buyers` (`code`)"
            )),
            "{ddl}"
        );
        s.sql(&["DROP TABLE orders", &format!("DROP DATABASE `{other}`")])
            .await;
    }
    s.finish().await;
}

async fn design_rename_column_keeps_data(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE people (id INT NOT NULL PRIMARY KEY, full_name VARCHAR(40) NULL)",
        "INSERT INTO people VALUES (1, 'An'), (2, NULL), (3, 'Bình')",
    ])
    .await;
    let design = s.load("people").await;
    let mut draft = design.table.clone();
    col_mut(&mut draft, "full_name").name = "display_name".into();
    let (p, report) = s.design(Some(&design), draft, LockMode::Safe).await;
    all_ran(&report);
    assert_eq!(p.statements.len(), 1);
    let verb = if s.version == "5.7" {
        "CHANGE COLUMN"
    } else {
        "RENAME COLUMN"
    };
    assert!(
        p.statements[0].sql.contains(verb),
        "{}",
        p.statements[0].sql
    );
    let rows = s
        .sql(&["SELECT id, display_name FROM people ORDER BY id"])
        .await;
    assert_eq!(
        rows,
        [
            vec![Value::Int(1), Value::Text("An".into())],
            vec![Value::Int(2), Value::Null],
            vec![Value::Int(3), Value::Text("Bình".into())],
        ]
    );
    s.finish().await;
}

async fn mysql_locking_alter_refused_then_runs_with_lock(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, n INT NULL)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ])
    .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    col_mut(&mut draft, "n").data_type = "bigint".into();
    let (p, report) = s.design(Some(&design), draft.clone(), LockMode::Safe).await;
    assert!(p.statements[0].sql.contains("ALGORITHM="), "{p:?}");
    let failure = report.failure.as_ref().expect("refused");
    assert_eq!(failure.error.code, codes::DDL_ALGORITHM_UNSUPPORTED);
    assert!(failure.retry_with_lock);
    assert_eq!(report.applied, Some(vec![]));
    assert_eq!(col(&s.load("t").await.table, "n").data_type, "int");

    // "Run again with lock": reload, preview without the online clause.
    let reload = s
        .engine
        .reload_table_design(
            &s.ctx,
            s.conn_id,
            &s.tref("t"),
            design.table.clone(),
            draft,
            report.applied,
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty());
    let (p, report) = s
        .design(Some(&reload.design), reload.draft, LockMode::AllowLocking)
        .await;
    assert!(!p.statements[0].sql.contains("ALGORITHM="), "{p:?}");
    all_ran(&report);
    assert_eq!(col(&s.load("t").await.table, "n").data_type, "bigint");
    s.finish().await;
}

async fn pg_rewrite_blocked_by_default_then_runs_with_lock(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, n INTEGER NULL)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ])
    .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    col_mut(&mut draft, "n").data_type = "bigint".into();
    let req = request(Some(&design), draft.clone(), LockMode::Safe);
    let p = s.preview(&req).await;
    assert!(p.statements.iter().any(|st| st.requires_lock), "{p:?}");
    let out = s
        .apply(&req, &design.fingerprint, &p.preview_hash)
        .await
        .unwrap();
    assert_eq!(
        out,
        GatedOutcome::Blocked {
            code: codes::DDL_LOCK_REQUIRED.into()
        }
    );
    assert_eq!(col(&s.load("t").await.table, "n").data_type, "integer");
    let (_, report) = s.design(Some(&design), draft, LockMode::AllowLocking).await;
    all_ran(&report);
    assert_eq!(col(&s.load("t").await.table, "n").data_type, "bigint");
    s.finish().await;
}

/// The error a busy table gave: `ddl.table_busy` from the reload (reading the
/// table) or from the ALTER (the report's failure), whichever waited first.
fn busy_error(out: nc_core::NcResult<GatedOutcome<DdlApplyReport>>) -> (String, String) {
    match out {
        Err(e) => (e.code, e.params.get("secs").cloned().unwrap_or_default()),
        Ok(GatedOutcome::Done { value }) => {
            assert_eq!(value.executed, 0, "{value:?}");
            let e = value.failure.expect("busy").error;
            (e.code, e.params.get("secs").cloned().unwrap_or_default())
        }
        Ok(other) => panic!("{other:?}"),
    }
}

/// Applies `req` while `lock` holds the table in another session: the
/// designer answers `ddl.table_busy` within 10 s and nothing ran.
async fn assert_busy(s: &Setup, lock: &[&str], unlock: &str, design: &TableDesign) {
    let mut draft = design.table.clone();
    draft.columns.push(column("note", "varchar(20)"));
    let req = request(Some(design), draft, LockMode::Safe);
    let p = s.preview(&req).await;
    let mut other = s.session().await;
    Setup::exec(other.as_mut(), lock).await;
    let started = Instant::now();
    let out = s.apply(&req, &design.fingerprint, &p.preview_hash).await;
    let elapsed = started.elapsed();
    Setup::exec(other.as_mut(), &[unlock]).await;
    assert_eq!(
        busy_error(out),
        (codes::DDL_TABLE_BUSY.to_owned(), "1".to_owned())
    );
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    assert_eq!(names(&s.load("t").await.table), ["id"]);
}

async fn pg_lock_timeout_reports_table_busy(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY)",
        "INSERT INTO t VALUES (1)",
    ])
    .await;
    ProfileSettingsRepo::set_ddl_lock_timeout_secs(&s.ctx.profile.db, 1).unwrap();
    let design = s.load("t").await;
    // An exclusive lock: even reading the table (whether it has rows) waits.
    assert_busy(
        &s,
        &["BEGIN", "LOCK TABLE t IN ACCESS EXCLUSIVE MODE"],
        "ROLLBACK",
        &design,
    )
    .await;
    // An open reader: the reload reads the table, the ALTER waits.
    assert_busy(
        &s,
        &["BEGIN", "LOCK TABLE t IN ACCESS SHARE MODE"],
        "ROLLBACK",
        &design,
    )
    .await;
    s.finish().await;
}

async fn mysql_lock_tables_reports_table_busy(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY)",
        "INSERT INTO t VALUES (1)",
    ])
    .await;
    ProfileSettingsRepo::set_ddl_lock_timeout_secs(&s.ctx.profile.db, 1).unwrap();
    let design = s.load("t").await;
    assert_busy(&s, &["LOCK TABLES t WRITE"], "UNLOCK TABLES", &design).await;
    s.finish().await;
}

async fn design_concurrent_change_detected_and_draft_merged(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&["CREATE TABLE orders (id INT NOT NULL PRIMARY KEY, customer_id INT NULL)"])
        .await;
    let design = s.load("orders").await;
    let mut draft = design.table.clone();
    col_mut(&mut draft, "customer_id").name = "customer".into();
    let req = request(Some(&design), draft.clone(), LockMode::Safe);
    let p = s.preview(&req).await;
    s.sql(&["ALTER TABLE orders ADD COLUMN note VARCHAR(20) NULL"])
        .await;
    let e = s
        .apply(&req, &design.fingerprint, &p.preview_hash)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_FINGERPRINT_MISMATCH);
    assert_eq!(
        names(&s.load("orders").await.table),
        ["id", "customer_id", "note"]
    );

    let reload = s
        .engine
        .reload_table_design(
            &s.ctx,
            s.conn_id,
            &s.tref("orders"),
            design.table,
            draft,
            None,
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty(), "{:?}", reload.conflicts);
    let diff = diff_table(Some(&reload.design.table), &reload.draft, None);
    assert_eq!(kinds(&diff.changes), ["RenameColumn"]);
    let (_, report) = s
        .design(Some(&reload.design), reload.draft, LockMode::Safe)
        .await;
    all_ran(&report);
    assert_eq!(
        names(&s.load("orders").await.table),
        ["id", "customer", "note"]
    );
    s.finish().await;
}

async fn mysql_partial_failure_reports_executed(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, email VARCHAR(50) NULL)",
        "INSERT INTO t VALUES (1, 'a@x'), (2, 'a@x')",
    ])
    .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    draft.columns.push(column("x", "int"));
    draft.indexes.push(index("ux_email", &["email"], true));
    let (_, report) = s.design(Some(&design), draft.clone(), LockMode::Safe).await;
    assert_eq!((report.executed, report.total), (1, 2), "{report:?}");
    assert!(report.failure.is_some());
    let applied = report.applied.unwrap();
    assert_eq!(kinds(&applied), ["AddColumn"]);

    let reload = s
        .engine
        .reload_table_design(
            &s.ctx,
            s.conn_id,
            &s.tref("t"),
            design.table,
            draft,
            Some(applied),
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty(), "{:?}", reload.conflicts);
    let p = s
        .preview(&request(Some(&reload.design), reload.draft, LockMode::Safe))
        .await;
    assert_eq!(p.statements.len(), 1, "{:?}", p.statements);
    assert!(
        p.statements[0].sql.contains("ux_email"),
        "{:?}",
        p.statements
    );
    s.finish().await;
}

/// (Final review M1) A draft that converts the table and edits one column's
/// collation: the edit is set after `CONVERT TO`, so it is kept. A column
/// changed otherwise keeps the type the conversion gave it, and one with an
/// unedited collation of its own is converted.
async fn mysql_convert_keeps_a_column_collation_edit(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, a VARCHAR(20) NULL, b TEXT NULL, \
         c VARCHAR(20) CHARACTER SET latin1 COLLATE latin1_bin NULL) DEFAULT CHARSET=latin1",
        "INSERT INTO t VALUES (1, 'café', 'b', 'c')",
    ])
    .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    let a = col_mut(&mut draft, "a");
    a.charset = Some("utf8mb4".into());
    a.collation = Some("utf8mb4_bin".into());
    col_mut(&mut draft, "b").nullable = false;
    let req = DesignRequest {
        convert_charset: Some(CharsetChoice {
            charset: "utf8mb4".into(),
            collation: None,
        }),
        ..request(Some(&design), draft, LockMode::AllowLocking)
    };
    let p = s.preview(&req).await;
    assert!(p.issues.is_empty(), "{:?}", p.issues);
    let sql: Vec<&str> = p.statements.iter().map(|st| st.sql.as_str()).collect();
    assert_eq!(sql.len(), 3, "{sql:?}");
    assert!(
        sql[1].contains("CONVERT TO CHARACTER SET utf8mb4"),
        "{sql:?}"
    );
    assert!(sql[2].contains("COLLATE utf8mb4_bin"), "{sql:?}");
    let report = done(
        s.apply(&req, &design.fingerprint, &p.preview_hash)
            .await
            .unwrap(),
    );
    all_ran(&report);

    let after = s.load("t").await.table;
    assert_eq!(after.options.charset.as_deref(), Some("utf8mb4"));
    assert_eq!(col(&after, "a").collation.as_deref(), Some("utf8mb4_bin"));
    assert_eq!(col(&after, "b").data_type, "mediumtext");
    assert!(!col(&after, "b").nullable);
    assert_eq!(col(&after, "c").collation, None);
    assert_eq!(
        s.text("SELECT a FROM t WHERE id = 1", 0).await,
        "café".to_owned()
    );
    s.finish().await;
}

async fn mysql_swap_then_failure_is_not_reoffered(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, a VARCHAR(50) NULL, b VARCHAR(50) NULL)",
        "INSERT INTO t VALUES (1, 'x', 'dup'), (2, 'y', 'dup')",
    ])
    .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    col_mut(&mut draft, "a").name = "tmp".into();
    col_mut(&mut draft, "b").name = "a".into();
    col_mut(&mut draft, "tmp").name = "b".into();
    // Over the old `b`, which has duplicates.
    draft.indexes.push(index("ux_a", &["a"], true));
    let (p, report) = s.design(Some(&design), draft.clone(), LockMode::Safe).await;
    let failure = report.failure.as_ref().expect("the index fails");
    assert_eq!(failure.statement_index + 1, report.total, "{p:?}");
    let applied = report.applied.unwrap();
    assert_eq!(
        kinds(&applied),
        ["RenameColumn", "RenameColumn", "RenameColumn"]
    );

    let reload = s
        .engine
        .reload_table_design(
            &s.ctx,
            s.conn_id,
            &s.tref("t"),
            design.table,
            draft,
            Some(applied),
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty(), "{:?}", reload.conflicts);
    let p = s
        .preview(&request(
            Some(&reload.design),
            reload.draft.clone(),
            LockMode::Safe,
        ))
        .await;
    assert_eq!(p.statements.len(), 1, "{:?}", p.statements);
    assert!(p.statements[0].sql.contains("ux_a"), "{:?}", p.statements);

    s.sql(&["DELETE FROM t WHERE id = 2"]).await;
    let (_, report) = s
        .design(Some(&reload.design), reload.draft, LockMode::Safe)
        .await;
    all_ran(&report);
    let rows = s.sql(&["SELECT a, b FROM t"]).await;
    assert_eq!(
        rows,
        [vec![Value::Text("dup".into()), Value::Text("x".into())]]
    );
    s.finish().await;
}

async fn pg_failed_concurrent_index_leaves_no_invalid_index(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, email TEXT NULL)",
        "INSERT INTO t VALUES (1, 'a@x'), (2, 'a@x')",
    ])
    .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    draft.indexes.push(index("ux_email", &["email"], true));
    let (p, report) = s.design(Some(&design), draft, LockMode::Safe).await;
    assert!(p.statements[0].sql.contains("CONCURRENTLY"), "{p:?}");
    let failure = report.failure.expect("duplicates");
    assert_eq!(failure.error.code, codes::DDL_CONCURRENT_INDEX_FAILED);
    assert_eq!(failure.error.params["index"], "ux_email");
    assert_eq!(
        s.count("SELECT count(*) FROM pg_index WHERE NOT indisvalid")
            .await,
        0
    );
    s.finish().await;
}

async fn pg_failed_validate_leaves_no_constraint(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE parent (id INT NOT NULL PRIMARY KEY)",
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, parent_id INT NULL)",
        "INSERT INTO t VALUES (1, 99)",
    ])
    .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    draft
        .foreign_keys
        .push(foreign_key("fk", "parent_id", s.tref("parent"), "id"));
    let (p, report) = s.design(Some(&design), draft, LockMode::Safe).await;
    assert!(
        p.statements.iter().any(|st| st.sql.contains("NOT VALID"))
            && p.statements.iter().any(|st| st.sql.contains("VALIDATE")),
        "{p:?}"
    );
    let failure = report.failure.expect("an orphan row");
    // The server's error, as it gave it.
    assert_eq!(failure.error.code, codes::DB_SERVER_ERROR, "{failure:?}");
    assert_eq!(failure.error.params["sqlstate"], "23503");
    assert_eq!(
        s.count("SELECT count(*) FROM pg_constraint WHERE conname = 'fk'")
            .await,
        0
    );
    s.finish().await;
}

async fn mysql_auto_increment_with_primary_key_order(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&["CREATE TABLE t (id INT NOT NULL, x INT NULL)"])
        .await;
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    col_mut(&mut draft, "id").auto_increment = true;
    draft.primary_key = Some(primary_key(&["id"]));
    let (_, report) = s.design(Some(&design), draft, LockMode::AllowLocking).await;
    all_ran(&report);
    let design = s.load("t").await;
    assert!(col(&design.table, "id").auto_increment);
    assert!(design.table.primary_key.is_some());

    let mut draft = design.table.clone();
    col_mut(&mut draft, "id").auto_increment = false;
    draft.primary_key = None;
    let (_, report) = s.design(Some(&design), draft, LockMode::AllowLocking).await;
    all_ran(&report);
    let design = s.load("t").await;
    assert!(!col(&design.table, "id").auto_increment);
    assert_eq!(design.table.primary_key, None);
    s.finish().await;
}

async fn design_defaults_roundtrip_without_false_diff(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&["CREATE TABLE t (id INT NOT NULL PRIMARY KEY)"])
        .await;
    if s.pg() {
        s.sql(&["CREATE SEQUENCE t_seq"]).await;
    }
    let lit = |v: &str| Some(ColumnDefault::Literal { value: v.into() });
    let expr = |v: &str| Some(ColumnDefault::Expression { sql: v.into() });
    let with = |name: &str, data_type: &str, default| Column {
        default,
        ..column(name, data_type)
    };
    let mut added = vec![
        with("quote", "varchar(20)", lit("it's")),
        with("path", "varchar(20)", lit("C:\\path")),
        with("empty", "varchar(20)", lit("")),
    ];
    if s.pg() {
        added.push(with("ts", "timestamp(3)", expr("CURRENT_TIMESTAMP(3)")));
        added.push(with("seq", "bigint", expr("nextval('t_seq'::regclass)")));
    } else {
        added.push(with("ts", "datetime(3)", expr("CURRENT_TIMESTAMP(3)")));
    }
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    draft.columns.extend(added);
    // Postgres rewrites the table for a default that may differ per row.
    let lock = if s.pg() {
        LockMode::AllowLocking
    } else {
        LockMode::Safe
    };
    let (p, report) = s.design(Some(&design), draft.clone(), lock).await;
    all_ran(&report);
    if !s.pg() {
        let path = p
            .statements
            .iter()
            .find(|st| st.sql.contains("`path`"))
            .unwrap();
        assert!(path.sql.contains("_utf8mb4 X'"), "{}", path.sql);
    }
    // Without the log, the draft only merges without a diff when every
    // default reads back as typed.
    let reload = s
        .engine
        .reload_table_design(&s.ctx, s.conn_id, &s.tref("t"), design.table, draft, None)
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty(), "{:?}", reload.conflicts);
    let diff = diff_table(Some(&reload.design.table), &reload.draft, None);
    assert!(diff.is_empty(), "{:?}", diff.changes);
    assert_no_false_diff(&s, &reload.design).await;

    if s.version == "8.0" {
        // An expression default (8.0.13+): MySQL refuses to add a column
        // with a nondeterministic one to a table (error 1674), so in a new
        // table.
        let new = s
            .engine
            .new_table_design(s.conn_id, s.db.database.clone(), None)
            .await
            .unwrap();
        let mut draft = new.table;
        draft.table.name = "u".into();
        draft.columns = vec![
            not_null("id", "int"),
            with("uid", "char(36)", expr("(uuid())")),
        ];
        draft.primary_key = Some(primary_key(&["id"]));
        let (_, report) = s.design(None, draft, LockMode::Safe).await;
        all_ran(&report);
        let loaded = s.load("u").await;
        assert_eq!(col(&loaded.table, "uid").default, expr("(uuid())"));
        assert_no_false_diff(&s, &loaded).await;
    }
    s.finish().await;
}

async fn unrelated_change_preserves_generated_and_partition(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    if s.pg() {
        s.sql(&[
            "CREATE TABLE t (id INT NOT NULL, qty INT NULL, \
             total INT GENERATED ALWAYS AS (qty * 2) STORED, PRIMARY KEY (id)) \
             PARTITION BY RANGE (id)",
            "CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (0) TO (100)",
        ])
        .await;
    } else {
        s.sql(&["CREATE TABLE t (id INT NOT NULL, qty INT NULL, \
             total INT GENERATED ALWAYS AS (qty * 2) VIRTUAL, PRIMARY KEY (id)) \
             PARTITION BY HASH (id) PARTITIONS 2"])
            .await;
    }
    let design = s.load("t").await;
    assert!(col(&design.table, "total").generated.is_some());
    assert!(design.table.options.partition.is_some());
    let mut draft = design.table.clone();
    col_mut(&mut draft, "qty").comment = Some("how many".into());
    let (_, report) = s.design(Some(&design), draft, LockMode::Safe).await;
    all_ran(&report);
    let after = s.load("t").await;
    assert_eq!(
        col(&after.table, "qty").comment.as_deref(),
        Some("how many")
    );
    assert_eq!(
        col(&after.table, "total").generated,
        col(&design.table, "total").generated
    );
    assert_eq!(
        after.table.options.partition,
        design.table.options.partition
    );
    s.finish().await;
}

/// Controller ruling 2: a check typed in a spelling MySQL 8.0 prints
/// otherwise (`qty > 0` reads back as ``(`qty` > 0)``).
async fn mysql_respelled_check_after_apply(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t (id INT NOT NULL PRIMARY KEY, qty INT NULL, email VARCHAR(50) NULL)",
        "INSERT INTO t VALUES (1, 1, 'a@x'), (2, 2, 'a@x')",
    ])
    .await;
    let check = |name: &str| Check {
        id: ElementId::new(),
        name: name.into(),
        expression: "qty > 0".into(),
        unsupported: vec![],
    };
    // Everything ran: the server's table, nothing pending. (MySQL copies
    // the rows to add a check: it needs the lock.)
    let design = s.load("t").await;
    let mut draft = design.table.clone();
    draft.checks.push(check("ck_qty"));
    let (_, report) = s
        .design(Some(&design), draft.clone(), LockMode::AllowLocking)
        .await;
    all_ran(&report);
    // The documented limit: without the log the respelled check is pending.
    let no_log = s
        .engine
        .reload_table_design(
            &s.ctx,
            s.conn_id,
            &s.tref("t"),
            design.table.clone(),
            draft.clone(),
            None,
        )
        .await
        .unwrap();
    let reasons: Vec<_> = no_log.conflicts.iter().map(|c| &c.reason).collect();
    assert_eq!(reasons, [&ConflictReason::NameTakenOnServer]);
    let diff = diff_table(Some(&no_log.design.table), &no_log.draft, None);
    assert_eq!(kinds(&diff.changes), ["AddCheck"]);
    let reload = s
        .engine
        .reload_table_design(
            &s.ctx,
            s.conn_id,
            &s.tref("t"),
            design.table,
            draft,
            report.applied,
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty());
    assert_eq!(reload.design.table.checks[0].expression, "(`qty` > 0)");
    assert_eq!(reload.draft, reload.design.table);
    assert_no_false_diff(&s, &reload.design).await;

    // A partial apply: the check runs, a second one that a row breaks
    // fails; the merge replays the applied check on the reloaded table.
    let design = reload.design;
    let mut draft = design.table.clone();
    draft.checks.push(check("ck_qty2"));
    draft.checks.push(Check {
        expression: "qty > 1".into(),
        ..check("ck_bad")
    });
    let (p, report) = s
        .design(Some(&design), draft.clone(), LockMode::AllowLocking)
        .await;
    let applied = report.applied.clone().unwrap();
    assert_eq!(kinds(&applied), ["AddCheck"], "{p:?} {report:?}");
    let reload = s
        .engine
        .reload_table_design(
            &s.ctx,
            s.conn_id,
            &s.tref("t"),
            design.table,
            draft,
            Some(applied),
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty(), "{:?}", reload.conflicts);
    let ck = |t: &Table, name: &str| {
        t.checks
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.expression.clone())
    };
    assert_eq!(
        ck(&reload.design.table, "ck_qty2").as_deref(),
        Some("(`qty` > 0)")
    );
    // Only the failed check is pending: the respelled one is not
    // re-offered (the log replays it, and the draft takes the server's
    // text for a field it did not change since).
    let diff = diff_table(Some(&reload.design.table), &reload.draft, None);
    assert_eq!(kinds(&diff.changes), ["AddCheck"], "{:?}", diff.changes);
    assert_eq!(
        ck(&reload.draft, "ck_qty2"),
        ck(&reload.design.table, "ck_qty2")
    );
    assert_eq!(ck(&reload.draft, "ck_bad").as_deref(), Some("qty > 1"));
    s.finish().await;
}

/// Names and values with quotes, backticks, semicolons and Vietnamese text.
const ODD_NAME: &str = "nc q'\"`;Việt";

fn create_database(name: &str, set: impl FnOnce(&mut [Option<String>; 6])) -> ObjectOp {
    let mut v: [Option<String>; 6] = Default::default();
    set(&mut v);
    let [charset, collation, owner, encoding, locale, template] = v;
    ObjectOp::CreateDatabase {
        name: name.into(),
        charset,
        collation,
        owner,
        encoding,
        locale,
        template,
    }
}

async fn mysql_create_alter_drop_database(kind: DataSourceKind, v: &str) {
    let s = setup_isolated(kind, v).await;
    let options = s.engine.database_options(s.conn_id).await.unwrap();
    let DatabaseOptions::MySql { charsets, .. } = &options else {
        panic!("{options:?}")
    };
    let utf8mb4 = charsets.iter().find(|c| c.name == "utf8mb4").unwrap();
    assert!(
        utf8mb4
            .collations
            .contains(&"utf8mb4_unicode_ci".to_owned())
    );
    assert!(charsets.iter().any(|c| c.name == "latin1"));
    // The model's names on every version, written as the server knows them.
    let utf8mb3 = charsets.iter().find(|c| c.name == "utf8mb3").unwrap();
    assert!(utf8mb3.collations.contains(&"utf8mb3_bin".to_owned()));
    let old = create_database("nc_utf8", |a| {
        a[0] = Some("utf8mb3".into());
        a[1] = Some("utf8mb3_bin".into());
    });
    all_ran(&s.object_op(old).await.unwrap());
    let created = s.text("SHOW CREATE DATABASE nc_utf8", 1).await;
    assert!(created.contains("utf8"), "{created}");
    let drop = ObjectOp::DropDatabase {
        name: "nc_utf8".into(),
    };
    all_ran(&s.object_op(drop).await.unwrap());

    let show = format!("SHOW CREATE DATABASE {}", s.q(ODD_NAME));
    let report = s
        .object_op(create_database(ODD_NAME, |a| {
            a[0] = Some("utf8mb4".into());
            a[1] = Some("utf8mb4_unicode_ci".into());
        }))
        .await
        .unwrap();
    all_ran(&report);
    assert!(s.text(&show, 1).await.contains("utf8mb4_unicode_ci"));

    let alter = ObjectOp::AlterDatabase {
        name: ODD_NAME.into(),
        charset: "latin1".into(),
        collation: None,
    };
    all_ran(&s.object_op(alter).await.unwrap());
    assert!(s.text(&show, 1).await.contains("latin1"));

    // A value the server does not offer never reaches it.
    let evil = "utf8mb4; DROP DATABASE test; --";
    let e = s
        .object_op(create_database("other", |a| a[0] = Some(evil.into())))
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_OPTION_NOT_OFFERED);
    let e = s
        .object_op(ObjectOp::DropDatabase {
            name: "mysql".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_SYSTEM_OBJECT);

    let databases = |name: &str| {
        format!(
            "SELECT COUNT(*) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {}",
            s.lit(name)
        )
    };
    assert_eq!(s.count(&databases("test")).await, 1);
    let drop = ObjectOp::DropDatabase {
        name: ODD_NAME.into(),
    };
    all_ran(&s.object_op(drop).await.unwrap());
    assert_eq!(s.count(&databases(ODD_NAME)).await, 0);

    // `MySQL` is not the system database on this server, which keeps the
    // case of names (`lower_case_table_names = 0`), and 64 Vietnamese
    // characters (192 bytes) is a name it keeps whole.
    let longest = "ệ".repeat(64);
    for name in ["MySQL", longest.as_str()] {
        all_ran(&s.object_op(create_database(name, |_| {})).await.unwrap());
        assert_eq!(s.count(&databases(name)).await, 1, "{name}");
        let drop = ObjectOp::DropDatabase { name: name.into() };
        all_ran(&s.object_op(drop).await.unwrap());
        assert_eq!(s.count(&databases(name)).await, 0, "{name}");
    }
    assert_eq!(s.count(&databases("mysql")).await, 1);
    let too_long = "ệ".repeat(65);
    let e = s
        .object_op(create_database(&too_long, |_| {}))
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_NAME_TOO_LONG);
    s.finish().await;
}

async fn pg_create_database_with_owner_and_encoding(kind: DataSourceKind, v: &str) {
    let s = setup_isolated(kind, v).await;
    let role = "nc owner \"q`;Việt";
    s.sql(&[&format!("CREATE ROLE {}", s.q(role))]).await;
    let options = s.engine.database_options(s.conn_id).await.unwrap();
    let DatabaseOptions::Postgres {
        roles,
        current_user,
        encodings,
        templates,
        locales,
    } = &options
    else {
        panic!("{options:?}")
    };
    assert!(roles.contains(&role.to_owned()), "{roles:?}");
    assert!(!roles.iter().any(|r| r.starts_with("pg_")), "{roles:?}");
    assert_eq!(current_user, "postgres");
    assert!(encodings.contains(&"UTF8".to_owned()) && encodings.contains(&"LATIN1".to_owned()));
    assert!(
        !encodings.contains(&"SJIS".to_owned()),
        "client-only encoding"
    );
    assert!(templates.contains(&"template0".to_owned()));
    assert!(locales.contains(&"C".to_owned()), "{locales:?}");

    let report = s
        .object_op(create_database(ODD_NAME, |a| {
            a[2] = Some(role.into());
            a[3] = Some("UTF8".into());
            a[4] = Some("C".into());
            a[5] = Some("template0".into());
        }))
        .await
        .unwrap();
    all_ran(&report);
    let row = s
        .sql(&[&format!(
            "SELECT pg_get_userbyid(datdba)::text, pg_encoding_to_char(encoding)::text, \
             datcollate::text, datctype::text FROM pg_database WHERE datname = {}",
            s.lit(ODD_NAME)
        )])
        .await;
    let texts: Vec<Value> = ["UTF8", "C", "C"]
        .iter()
        .map(|t| Value::Text((*t).into()))
        .collect();
    assert_eq!(row[0][0], Value::Text(role.into()));
    assert_eq!(row[0][1..], texts[..]);

    let e = s
        .object_op(create_database("other", |a| {
            a[2] = Some("postgres\"; DROP ROLE x; --".into())
        }))
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_OPTION_NOT_OFFERED);
    let alter = ObjectOp::AlterDatabase {
        name: ODD_NAME.into(),
        charset: "UTF8".into(),
        collation: None,
    };
    assert_eq!(
        s.object_op(alter).await.unwrap_err().code,
        codes::DB_NOT_IMPLEMENTED
    );
    let e = s
        .object_op(ObjectOp::DropDatabase {
            name: "template1".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_SYSTEM_OBJECT);

    let databases = |name: &str| {
        format!(
            "SELECT COUNT(*) FROM pg_database WHERE datname = {}",
            s.lit(name)
        )
    };
    let drop_db = |name: &str| ObjectOp::DropDatabase { name: name.into() };
    // The apply session is connected to the default database: the server
    // refuses to drop it, and says why.
    let report = s.object_op(drop_db(&s.db.database)).await.unwrap();
    assert_eq!(report.executed, 0);
    let failure = report.failure.expect("refused");
    assert_eq!(failure.error.code, codes::DDL_DATABASE_IN_USE);
    let detail = failure.error.detail.clone().unwrap_or_default();
    assert!(
        detail.contains("currently open database"),
        "{:?}",
        failure.error
    );
    assert_eq!(s.count(&databases(&s.db.database)).await, 1);

    // Browsing a database keeps an idle metadata pool on it, and browsing a
    // template too: the app closes its own pools before it drops or copies.
    s.browse(ODD_NAME).await;
    s.browse("template1").await;
    // Reading a table page keeps the engine's idle data session there too.
    for db in [ODD_NAME, "template1"] {
        s.sql_in(db, &["CREATE TABLE nc_page (id int PRIMARY KEY)"])
            .await;
        s.page(db, "nc_page").await;
    }
    let copy = "nc từ template1";
    let report = s
        .object_op(create_database(copy, |a| a[5] = Some("template1".into())))
        .await
        .unwrap();
    all_ran(&report);
    s.browse(copy).await;
    s.page(copy, "nc_page").await;
    all_ran(&s.object_op(drop_db(copy)).await.unwrap());
    assert_eq!(s.count(&databases(copy)).await, 0);

    // Another session (an editor tab) is left alone: the server's refusal
    // comes back as `ddl.database_in_use`, and nothing is dropped.
    let conn = s.engine.connection(s.conn_id).unwrap();
    let tab = conn
        .sql()
        .unwrap()
        .open_session(SessionOptions {
            database: Some(ODD_NAME.into()),
            read_only: false,
        })
        .await
        .unwrap();
    let report = s.object_op(drop_db(ODD_NAME)).await.unwrap();
    let failure = report.failure.expect("refused");
    assert_eq!(failure.error.code, codes::DDL_DATABASE_IN_USE);
    assert_eq!(failure.error.params["database"], ODD_NAME);
    let detail = failure.error.detail.clone().unwrap_or_default();
    assert!(detail.contains("other users"), "{:?}", failure.error);
    assert_eq!(s.count(&databases(ODD_NAME)).await, 1);
    drop(tab);

    s.browse(ODD_NAME).await;
    s.page(ODD_NAME, "nc_page").await;
    all_ran(&s.object_op(drop_db(ODD_NAME)).await.unwrap());
    assert_eq!(s.count(&databases(ODD_NAME)).await, 0);

    // 21 three-byte letters (63 bytes) are kept whole; one byte more is
    // refused rather than cut short.
    let longest = "ệ".repeat(21);
    all_ran(
        &s.object_op(create_database(&longest, |_| {}))
            .await
            .unwrap(),
    );
    assert_eq!(s.count(&databases(&longest)).await, 1);
    all_ran(&s.object_op(drop_db(&longest)).await.unwrap());
    let e = s
        .object_op(create_database(&format!("{longest}a"), |_| {}))
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_NAME_TOO_LONG);
    s.sql(&[&format!("DROP ROLE {}", s.q(role))]).await;
    s.finish().await;
}

async fn pg_create_and_drop_schema_cascade(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    let schema = "s q'\"`;Việt";
    let op = |cascade: Option<bool>| match cascade {
        None => ObjectOp::CreateSchema {
            database: s.db.database.clone(),
            name: schema.into(),
        },
        Some(cascade) => ObjectOp::DropSchema {
            database: s.db.database.clone(),
            name: schema.into(),
            cascade,
        },
    };
    all_ran(&s.object_op(op(None)).await.unwrap());
    s.sql(&[&format!(
        "CREATE TABLE {}.t (id int PRIMARY KEY)",
        s.q(schema)
    )])
    .await;
    let schemas = format!(
        "SELECT COUNT(*) FROM pg_namespace WHERE nspname = {}",
        s.lit(schema)
    );
    // Without CASCADE the server refuses a schema that holds a table.
    let report = s.object_op(op(Some(false))).await.unwrap();
    assert_eq!(report.executed, 0);
    assert!(report.failure.is_some());
    assert_eq!(s.count(&schemas).await, 1);
    all_ran(&s.object_op(op(Some(true))).await.unwrap());
    assert_eq!(s.count(&schemas).await, 0);

    let system = ObjectOp::DropSchema {
        database: s.db.database.clone(),
        name: "pg_catalog".into(),
        cascade: true,
    };
    assert_eq!(
        s.object_op(system).await.unwrap_err().code,
        codes::DDL_SYSTEM_OBJECT
    );
    s.finish().await;
}

async fn drop_and_rename_table(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE t_old (id INT NOT NULL PRIMARY KEY)",
        "INSERT INTO t_old VALUES (1), (2)",
        "CREATE TABLE parent (id INT NOT NULL PRIMARY KEY)",
        "CREATE TABLE child (id INT NOT NULL PRIMARY KEY, parent_id INT NOT NULL, \
         CONSTRAINT fk_parent FOREIGN KEY (parent_id) REFERENCES parent (id))",
        "CREATE VIEW v AS SELECT id FROM parent",
    ])
    .await;
    let new_name = "t;new`Việt'";
    let rename = ObjectOp::RenameTable {
        table: s.tref("t_old"),
        new_name: new_name.into(),
    };
    all_ran(&s.object_op(rename).await.unwrap());
    assert_eq!(s.tables_named("t_old").await, 0);
    let renamed = s.tref(new_name);
    let qualified = if s.pg() {
        format!("public.{}", s.q(new_name))
    } else {
        s.q(new_name)
    };
    assert_eq!(
        s.count(&format!("SELECT COUNT(*) FROM {qualified}")).await,
        2,
        "rows kept"
    );

    let drop = |kind: ObjectKind, t: &TableRef| ObjectOp::DropObject {
        object: ObjectRef {
            kind,
            database: t.database.clone(),
            schema: t.schema.clone(),
            name: t.name.clone(),
            parent: None,
            signature: None,
        },
    };
    // Other tables' foreign keys reference `parent`: the server refuses,
    // and nothing is dropped.
    let report = s
        .object_op(drop(ObjectKind::Table, &s.tref("parent")))
        .await
        .unwrap();
    assert_eq!(report.executed, 0);
    assert!(report.failure.is_some(), "{report:?}");
    assert_eq!(s.tables_named("parent").await, 1);

    all_ran(
        &s.object_op(drop(ObjectKind::Table, &renamed))
            .await
            .unwrap(),
    );
    assert_eq!(s.tables_named(new_name).await, 0);
    all_ran(
        &s.object_op(drop(ObjectKind::View, &s.tref("v")))
            .await
            .unwrap(),
    );
    assert_eq!(s.tables_named("v").await, 0);
    s.finish().await;
}

// Object edits: views, routines and triggers (Task 14).

/// The user without `SUPER` / `SET_USER_ID` the definer tests connect as.
const LOW_USER: &str = "nc_low";
const LOW_PASSWORD: &str = "low-pass";

/// Creates [`LOW_USER`] with `grants` on the test database and connects as
/// it. Only on a container of its own (F23).
async fn low_user(s: &Setup, grants: &str) -> ConnectionId {
    let db = s.q(&s.db.database);
    s.sql(&[
        &format!("CREATE USER '{LOW_USER}'@'%' IDENTIFIED BY '{LOW_PASSWORD}'"),
        &format!("GRANT {grants} ON {db}.* TO '{LOW_USER}'@'%'"),
    ])
    .await;
    s.connect_as(LOW_USER, LOW_PASSWORD).await
}

async fn drop_low_user(s: &Setup, low: ConnectionId) {
    s.engine.close(low).await;
    s.sql(&[&format!("DROP USER '{LOW_USER}'@'%'")]).await;
}

/// Leftover probes (`<name>__nc_probe_<hex>`) in the test database.
async fn probes_left(s: &Setup) -> i64 {
    s.count(
        "SELECT COUNT(*) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE() \
         AND ROUTINE_NAME LIKE '%\\_\\_nc\\_probe\\_%'",
    )
    .await
}

async fn mysql_edit_routine_with_foreign_definer_stops_before_drop(kind: DataSourceKind, v: &str) {
    let s = setup_isolated(kind, v).await;
    s.sql(&["CREATE DEFINER=`root`@`%` PROCEDURE p() SELECT 1 AS r"])
        .await;
    let show = "SHOW CREATE PROCEDURE p";
    let original = s.text(show, 2).await;
    let low = low_user(&s, "CREATE ROUTINE, ALTER ROUTINE, EXECUTE").await;
    let edit = s.object_edit(
        Some(s.object(ObjectKind::Procedure, "p")),
        ObjectKind::Procedure,
        &original.replace("SELECT 1", "SELECT 2"),
    );
    let e = s.apply_edit_on(low, &edit).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_PROBE_FAILED, "{e:?}");
    assert!(e.params["object"].starts_with("p__nc_probe_"), "{e:?}");
    assert_eq!(s.text(show, 2).await, original);
    assert_eq!(probes_left(&s).await, 0);
    drop_low_user(&s, low).await;
    s.finish().await;
}

/// A procedure like the Task 21 template: a `BEGIN .. END` body of several
/// statements, without `DELIMITER` lines.
const MULTI_STATEMENT_PROCEDURE: &str = "CREATE PROCEDURE new_procedure()
BEGIN
  DECLARE n INT DEFAULT 1;
  SET n = n + 1;
  SELECT n AS r;
END";

async fn mysql_create_and_edit_multi_statement_routine(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    let new = s.object_edit(None, ObjectKind::Procedure, MULTI_STATEMENT_PROCEDURE);
    let preview = s.preview_edit(&new).await.unwrap();
    assert_eq!(preview.statements.len(), 1, "{preview:?}");
    assert_eq!(
        preview.identity,
        s.object(ObjectKind::Procedure, "new_procedure")
    );
    let report = s.apply_edit(&new).await.unwrap();
    all_ran(&report);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert_eq!(s.count("CALL new_procedure()").await, 2);

    let show = s.text("SHOW CREATE PROCEDURE new_procedure", 2).await;
    let edit = s.object_edit(
        Some(preview.identity),
        ObjectKind::Procedure,
        &show.replace("SET n = n + 1", "SET n = n + 41"),
    );
    all_ran(&s.apply_edit(&edit).await.unwrap());
    assert_eq!(s.count("CALL new_procedure()").await, 42);
    assert_eq!(probes_left(&s).await, 0);
    s.finish().await;
}

async fn mysql_edit_trigger_definer_not_allowed(kind: DataSourceKind, v: &str) {
    let s = setup_isolated(kind, v).await;
    s.sql(&[
        "CREATE TABLE tt (a INT, b INT)",
        "CREATE DEFINER=`root`@`%` TRIGGER trg BEFORE INSERT ON tt FOR EACH ROW SET NEW.b = 1",
    ])
    .await;
    let show = "SHOW CREATE TRIGGER trg";
    let original = s.text(show, 2).await;
    let low = low_user(&s, "TRIGGER, SELECT, INSERT").await;
    let trigger = ObjectRef {
        parent: Some("tt".into()),
        ..s.object(ObjectKind::Trigger, "trg")
    };
    let edit = s.object_edit(
        Some(trigger),
        ObjectKind::Trigger,
        &original.replace("SET NEW.b = 1", "SET NEW.b = 2"),
    );
    let e = s.apply_edit_on(low, &edit).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_DEFINER_NOT_ALLOWED, "{e:?}");
    assert!(e.params["definer"].contains("root"), "{e:?}");
    assert_eq!(s.text(show, 2).await, original);

    // Taking ownership (no DEFINER: nc_low's own): the new definer passes,
    // but nc_low could not create root's original again if the new one
    // failed after the DROP, so nothing runs.
    let take = ObjectEdit {
        text: original
            .replace("DEFINER=`root`@`%` ", "")
            .replace("SET NEW.b = 1", "SET NEW.b = 2"),
        ..edit
    };
    assert!(!take.text.contains("DEFINER"), "{}", take.text);
    let e = s.apply_edit_on(low, &take).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_RESTORE_NOT_POSSIBLE, "{e:?}");
    assert!(e.params["definer"].contains("root"), "{e:?}");
    assert_eq!(s.text(show, 2).await, original);
    s.sql(&["INSERT INTO tt (a) VALUES (1)"]).await;
    assert_eq!(s.count("SELECT b FROM tt").await, 1);
    drop_low_user(&s, low).await;
    s.finish().await;
}

async fn mysql_edit_routine_recreates_without_leftover_probe(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&["CREATE PROCEDURE p2() SELECT 1 AS r"]).await;
    let p2 = s.object(ObjectKind::Procedure, "p2");
    // The tab opens p2; then another session changes it.
    let opened = s.edit_source(&p2).await;
    s.sql(&["DROP PROCEDURE p2", "CREATE PROCEDURE p2() SELECT 7 AS r"])
        .await;
    let stale = ObjectEdit {
        original_fingerprint: Some(opened.fingerprint),
        ..s.object_edit(
            Some(p2.clone()),
            ObjectKind::Procedure,
            &opened.text.replace("SELECT 1", "SELECT 2"),
        )
    };
    let e = s.apply_edit(&stale).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_OBJECT_CHANGED_ON_SERVER, "{e:?}");
    assert_eq!(s.count("CALL p2()").await, 7);

    let source = s.edit_source(&p2).await;
    let edit = ObjectEdit {
        original_fingerprint: Some(source.fingerprint),
        ..s.object_edit(
            Some(p2),
            ObjectKind::Procedure,
            &source.text.replace("SELECT 7", "SELECT 2"),
        )
    };
    let preview = s.preview_edit(&edit).await.unwrap();
    assert!(preview.recreates);
    let probe = preview.probe.clone().unwrap();
    assert!(probe.starts_with("p2__nc_probe_"), "{probe}");
    let report = s.apply_edit(&edit).await.unwrap();
    all_ran(&report);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert_eq!(s.count("CALL p2()").await, 2);
    assert_eq!(probes_left(&s).await, 0);
    s.finish().await;
}

async fn mysql_edit_view_uses_or_replace(kind: DataSourceKind, v: &str) {
    // Another database (F23: a container of its own): the view's
    // unqualified table must resolve there, not in the connection's.
    let s = setup_isolated(kind, v).await;
    s.sql(&[
        "CREATE DATABASE other",
        "CREATE TABLE other.vt (a INT)",
        "INSERT INTO other.vt VALUES (1)",
        "CREATE VIEW other.v1 AS SELECT a FROM other.vt",
    ])
    .await;
    let view = ObjectRef {
        database: "other".into(),
        ..s.object(ObjectKind::View, "v1")
    };
    let edit = ObjectEdit {
        database: "other".into(),
        ..s.object_edit(
            Some(view),
            ObjectKind::View,
            "CREATE VIEW v1 AS SELECT a + 1 AS a FROM vt",
        )
    };
    let preview = s.preview_edit(&edit).await.unwrap();
    assert!(!preview.recreates);
    assert_eq!(preview.statements.len(), 1);
    assert!(
        preview.statements[0].sql.contains("OR REPLACE"),
        "{preview:?}"
    );
    all_ran(&s.apply_edit(&edit).await.unwrap());
    assert_eq!(s.count("SELECT a FROM other.v1").await, 2);
    s.sql(&["DROP DATABASE other"]).await;
    s.finish().await;
}

async fn mysql_failed_trigger_edit_restores_original(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE TABLE rt (a INT, b INT)",
        "CREATE TRIGGER rtrg BEFORE INSERT ON rt FOR EACH ROW SET NEW.b = NEW.a * 10",
    ])
    .await;
    let show = "SHOW CREATE TRIGGER rtrg";
    let original = s.text(show, 2).await;
    let trigger = ObjectRef {
        parent: Some("rt".into()),
        ..s.object(ObjectKind::Trigger, "rtrg")
    };
    // The server rejects the new body after the DROP ran.
    let edit = s.object_edit(
        Some(trigger),
        ObjectKind::Trigger,
        &original.replace("SET NEW.b = NEW.a * 10", "SET NEW.nope = 1"),
    );
    let report = s.apply_edit(&edit).await.unwrap();
    let failure = report.failure.expect("the CREATE fails");
    assert_eq!(
        failure.error.code,
        codes::DDL_RECREATE_FAILED,
        "{failure:?}"
    );
    assert_eq!(failure.error.params["restored"], "true", "{failure:?}");
    assert_eq!(failure.error.params["reason"], "restored", "{failure:?}");
    assert_eq!(failure.original_ddl.as_deref(), Some(original.as_str()));
    // Back, unchanged, and it fires.
    assert_eq!(s.text(show, 2).await, original);
    s.sql(&["INSERT INTO rt (a) VALUES (3)"]).await;
    assert_eq!(s.count("SELECT b FROM rt").await, 30);
    s.finish().await;
}

async fn mysql_ansi_quotes_objects_keep_their_sql_mode(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    let mut session = s.session().await;
    // Text that parses only under ANSI_QUOTES.
    Setup::exec(
        session.as_mut(),
        &[
            "SET SESSION sql_mode = 'ANSI_QUOTES'",
            "CREATE TABLE qt (\"a\" INT, \"b\" INT)",
            "CREATE TRIGGER qtrg BEFORE INSERT ON qt FOR EACH ROW SET NEW.\"b\" = NEW.\"a\" * 10",
            "CREATE PROCEDURE qp() SELECT COUNT(*) FROM \"qt\"",
        ],
    )
    .await;
    drop(session);
    let stored = |table: &str, column: &str, name: &str| {
        format!(
            "SELECT SQL_MODE FROM information_schema.{table} \
             WHERE {column}_SCHEMA = DATABASE() AND {column}_NAME = '{name}'"
        )
    };
    let trigger_mode = stored("TRIGGERS", "TRIGGER", "qtrg");
    let routine_mode = stored("ROUTINES", "ROUTINE", "qp");
    assert_eq!(s.text(&trigger_mode, 0).await, "ANSI_QUOTES");
    let show_trigger = "SHOW CREATE TRIGGER qtrg";
    let trigger = ObjectRef {
        parent: Some("qt".into()),
        ..s.object(ObjectKind::Trigger, "qtrg")
    };

    // An edit the server accepts.
    let original = s.text(show_trigger, 2).await;
    let edit = s.object_edit(
        Some(trigger.clone()),
        ObjectKind::Trigger,
        &original.replace("* 10", "* 100"),
    );
    all_ran(&s.apply_edit(&edit).await.unwrap());
    assert_eq!(s.text(&trigger_mode, 0).await, "ANSI_QUOTES");
    s.sql(&["INSERT INTO qt (a) VALUES (1)"]).await;
    assert_eq!(s.count("SELECT MAX(b) FROM qt").await, 100);

    // A body the server rejects after the DROP: the original comes back,
    // under its own sql_mode.
    let original = s.text(show_trigger, 2).await;
    let edit = s.object_edit(
        Some(trigger),
        ObjectKind::Trigger,
        &original.replace("NEW.\"b\" = NEW.\"a\" * 100", "NEW.\"nope\" = 1"),
    );
    assert_ne!(edit.text, original);
    let failure = s
        .apply_edit(&edit)
        .await
        .unwrap()
        .failure
        .expect("rejected");
    assert_eq!(
        failure.error.code,
        codes::DDL_RECREATE_FAILED,
        "{failure:?}"
    );
    assert_eq!(failure.error.params["reason"], "restored", "{failure:?}");
    assert_eq!(s.text(show_trigger, 2).await, original);
    assert_eq!(s.text(&trigger_mode, 0).await, "ANSI_QUOTES");
    s.sql(&["INSERT INTO qt (a) VALUES (2)"]).await;
    assert_eq!(s.count("SELECT MAX(b) FROM qt").await, 200);

    // The routine: an accepted edit keeps its mode.
    let show_routine = "SHOW CREATE PROCEDURE qp";
    let qp = s.object(ObjectKind::Procedure, "qp");
    let original = s.text(show_routine, 2).await;
    let edit = s.object_edit(
        Some(qp.clone()),
        ObjectKind::Procedure,
        &original.replace("COUNT(*)", "COUNT(*) + 40"),
    );
    all_ran(&s.apply_edit(&edit).await.unwrap());
    assert_eq!(s.text(&routine_mode, 0).await, "ANSI_QUOTES");
    assert_eq!(s.count("CALL qp()").await, 42);
    // A body the server rejects is caught by the trial copy before the
    // DROP (the restore after a routine's failed CREATE is the same code
    // path as the trigger's, covered by the FakeDriver tests).
    let original = s.text(show_routine, 2).await;
    let edit = s.object_edit(
        Some(qp),
        ObjectKind::Procedure,
        &original.replace("FROM \"qt\"", "FROM \"qt\" WHERE"),
    );
    let e = s.apply_edit(&edit).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_PROBE_FAILED, "{e:?}");
    assert_eq!(s.text(show_routine, 2).await, original);
    assert_eq!(s.text(&routine_mode, 0).await, "ANSI_QUOTES");
    assert_eq!(probes_left(&s).await, 0);
    s.finish().await;
}

/// MySQL 5.7 (`lower_case_table_names = 0`) keeps triggers whose names
/// differ only in case apart; 8.0 refuses the second one.
async fn mysql_trigger_names_differing_in_case(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    let mut session = s.session().await;
    Setup::exec(
        session.as_mut(),
        &[
            "CREATE TABLE ct (a INT, b INT, c INT)",
            "SET SESSION sql_mode = ''",
            "CREATE TRIGGER trg BEFORE INSERT ON ct FOR EACH ROW SET NEW.b = NEW.a * 10",
            "SET SESSION sql_mode = 'ANSI_QUOTES'",
            "CREATE TRIGGER TRG BEFORE UPDATE ON ct FOR EACH ROW SET NEW.\"c\" = NEW.\"a\" * 100",
        ],
    )
    .await;
    drop(session);
    let mode = |name: &str| {
        format!(
            "SELECT SQL_MODE FROM information_schema.TRIGGERS \
             WHERE TRIGGER_SCHEMA = DATABASE() AND BINARY TRIGGER_NAME = '{name}'"
        )
    };
    let lower_mode = s.text(&mode("trg"), 0).await;
    assert_eq!(s.text(&mode("TRG"), 0).await, "ANSI_QUOTES");
    let upper = ObjectRef {
        parent: Some("ct".into()),
        ..s.object(ObjectKind::Trigger, "TRG")
    };
    let both_fire = |a: i32, b: i64, c: i64| {
        let s = &s;
        async move {
            s.sql(&[
                "DELETE FROM ct",
                &format!("INSERT INTO ct (a) VALUES ({a})"),
                "UPDATE ct SET a = a",
            ])
            .await;
            assert_eq!(s.count("SELECT b FROM ct").await, b);
            assert_eq!(s.count("SELECT c FROM ct").await, c);
            assert_eq!(
                s.count("SELECT COUNT(*) FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE()")
                    .await,
                2
            );
        }
    };

    // An accepted edit of TRG: TRG keeps ANSI_QUOTES, trg keeps its own.
    let original = s.text("SHOW CREATE TRIGGER TRG", 2).await;
    let edit = s.object_edit(
        Some(upper.clone()),
        ObjectKind::Trigger,
        &original.replace("* 100", "* 1000"),
    );
    all_ran(&s.apply_edit(&edit).await.unwrap());
    assert_eq!(s.text(&mode("TRG"), 0).await, "ANSI_QUOTES");
    assert_eq!(s.text(&mode("trg"), 0).await, lower_mode);
    both_fire(1, 10, 1000).await;

    // A body the server rejects after the DROP: TRG comes back, trg is
    // untouched.
    let original = s.text("SHOW CREATE TRIGGER TRG", 2).await;
    let edit = s.object_edit(
        Some(upper),
        ObjectKind::Trigger,
        &original.replace("NEW.\"c\" = NEW.\"a\" * 1000", "NEW.\"nope\" = 1"),
    );
    assert_ne!(edit.text, original);
    let failure = s
        .apply_edit(&edit)
        .await
        .unwrap()
        .failure
        .expect("rejected");
    assert_eq!(failure.error.params["reason"], "restored", "{failure:?}");
    assert_eq!(s.text("SHOW CREATE TRIGGER TRG", 2).await, original);
    assert_eq!(s.text(&mode("TRG"), 0).await, "ANSI_QUOTES");
    assert_eq!(s.text(&mode("trg"), 0).await, lower_mode);
    both_fire(2, 20, 2000).await;
    s.finish().await;
}

async fn pg_edit_function_signature_change_drops_old_overload(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql AS $$ SELECT a $$",
        "CREATE FUNCTION f(a text) RETURNS text LANGUAGE sql AS $$ SELECT a $$",
    ])
    .await;
    let f = ObjectRef {
        signature: Some("integer".into()),
        ..s.object(ObjectKind::Function, "f")
    };
    let text = "CREATE FUNCTION f(a bigint) RETURNS bigint LANGUAGE sql AS $$ SELECT a $$";
    // The tab opens f(integer); then another session changes it.
    let opened = s.edit_source(&f).await;
    s.sql(&["CREATE OR REPLACE FUNCTION f(a int) RETURNS int LANGUAGE sql AS $$ SELECT a + 1 $$"])
        .await;
    let stale = ObjectEdit {
        original_fingerprint: Some(opened.fingerprint),
        ..s.object_edit(Some(f.clone()), ObjectKind::Function, text)
    };
    let e = s.apply_edit(&stale).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_OBJECT_CHANGED_ON_SERVER, "{e:?}");
    assert_eq!(s.count("SELECT f(1)").await, 2);
    let edit = ObjectEdit {
        original_fingerprint: Some(s.edit_source(&f).await.fingerprint),
        ..s.object_edit(Some(f), ObjectKind::Function, text)
    };
    let preview = s.preview_edit(&edit).await.unwrap();
    assert!(preview.recreates);
    assert_eq!(preview.identity.signature.as_deref(), Some("bigint"));
    all_ran(&s.apply_edit(&edit).await.unwrap());
    let overloads = |args: &str| {
        format!(
            "SELECT COUNT(*) FROM pg_proc WHERE proname = 'f' \
             AND pg_get_function_identity_arguments(oid) = '{args}'"
        )
    };
    assert_eq!(s.count(&overloads("a integer")).await, 0);
    assert_eq!(s.count(&overloads("a text")).await, 1);
    assert_eq!(s.count(&overloads("a bigint")).await, 1);
    s.finish().await;
}

async fn pg_edit_rename_refused(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&["CREATE VIEW rv AS SELECT 1 AS x"]).await;
    let edit = s.object_edit(
        Some(s.object(ObjectKind::View, "rv")),
        ObjectKind::View,
        "CREATE VIEW rv2 AS SELECT 1 AS x",
    );
    let e = s.apply_edit(&edit).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_OBJECT_RENAMED);
    assert_eq!(s.tables_named("rv2").await, 0);
    // A BEGIN ATOMIC body gets its own message (refused before the server).
    let atomic = s.object_edit(
        None,
        ObjectKind::Function,
        "CREATE FUNCTION fa() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END",
    );
    let e = s.preview_edit(&atomic).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_BEGIN_ATOMIC_UNSUPPORTED);
    s.finish().await;
}

async fn pg_edit_trigger(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    let function = |name: &str, b: i32| {
        format!(
            "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN NEW.b := {b}; RETURN NEW; END $$"
        )
    };
    s.sql(&[
        "CREATE TABLE tt (a int, b int)",
        &function("tf1", 1),
        &function("tf2", 2),
        "CREATE TRIGGER trg BEFORE INSERT ON tt FOR EACH ROW EXECUTE FUNCTION tf1()",
    ])
    .await;
    let trigger = ObjectRef {
        parent: Some("tt".into()),
        ..s.object(ObjectKind::Trigger, "trg")
    };
    let edit = s.object_edit(
        Some(trigger),
        ObjectKind::Trigger,
        "CREATE TRIGGER trg BEFORE INSERT ON tt FOR EACH ROW EXECUTE FUNCTION tf2()",
    );
    let preview = s.preview_edit(&edit).await.unwrap();
    if s.version == "12" {
        assert_eq!(preview.statements.len(), 2, "{preview:?}");
        assert!(preview.statements[0].sql.starts_with("DROP TRIGGER"));
        assert!(preview.recreates);
    } else {
        assert_eq!(preview.statements.len(), 1, "{preview:?}");
        assert!(preview.statements[0].sql.contains("OR REPLACE"));
    }
    all_ran(&s.apply_edit(&edit).await.unwrap());
    s.sql(&["INSERT INTO tt (a) VALUES (1)"]).await;
    assert_eq!(s.count("SELECT b FROM tt").await, 2);
    s.finish().await;
}

async fn pg_edit_view_resolves_names_in_its_schema(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&[
        "CREATE SCHEMA s2",
        "CREATE TABLE s2.t (a int)",
        "INSERT INTO s2.t VALUES (5)",
        // The connection's search_path finds this one first.
        "CREATE TABLE public.t (b int)",
        "CREATE VIEW s2.v AS SELECT a FROM s2.t",
    ])
    .await;
    let view = ObjectRef {
        schema: Some("s2".into()),
        ..s.object(ObjectKind::View, "v")
    };
    let edit = s.object_edit(
        Some(view),
        ObjectKind::View,
        "CREATE OR REPLACE VIEW v AS SELECT a, a + 1 AS c FROM t",
    );
    all_ran(&s.apply_edit(&edit).await.unwrap());
    assert_eq!(s.count("SELECT c FROM s2.v").await, 6);
    // Only that transaction had the original's schema first.
    assert_eq!(s.count("SELECT COUNT(*) FROM t").await, 0);
    s.finish().await;
}

async fn pg_new_view_lands_in_the_tab_schema(kind: DataSourceKind, v: &str) {
    let s = setup(kind, v).await;
    s.sql(&["CREATE SCHEMA s3"]).await;
    let in_s3 = |text: &str| ObjectEdit {
        schema: Some("s3".into()),
        ..s.object_edit(None, ObjectKind::View, text)
    };
    let not_there = |report: &DdlApplyReport, object: &str| {
        all_ran(report);
        assert_eq!(report.warnings.len(), 1, "{report:?}");
        assert_eq!(
            report.warnings[0].code,
            codes::DDL_OBJECT_NOT_WHERE_EXPECTED
        );
        assert_eq!(report.warnings[0].params["object"], object);
    };
    // Unqualified: it lands in the tab's schema, as the plan resolved it;
    // public.nv, first on the connection's path, is not replaced.
    s.sql(&["CREATE VIEW public.nv AS SELECT 0 AS x"]).await;
    let report = s
        .apply_edit(&in_s3("CREATE OR REPLACE VIEW nv AS SELECT 1 AS x"))
        .await
        .unwrap();
    all_ran(&report);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert_eq!(s.count("SELECT x FROM s3.nv").await, 1);
    assert_eq!(s.count("SELECT x FROM public.nv").await, 0);
    // A tab whose schema was dropped: refused, nothing replaced.
    let gone = ObjectEdit {
        schema: Some("gone".into()),
        ..in_s3("CREATE OR REPLACE VIEW nv AS SELECT 2 AS x")
    };
    let e = s.apply_edit(&gone).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_SCHEMA_MISSING, "{e:?}");
    assert_eq!(s.count("SELECT x FROM public.nv").await, 0);
    // A temporary view lives in the apply session's pg_temp only.
    let report = s
        .apply_edit(&in_s3("CREATE VIEW pg_temp.tv AS SELECT 1 AS x"))
        .await
        .unwrap();
    not_there(&report, "pg_temp.tv");
    // Where the edit named it: no warning.
    let report = s
        .apply_edit(&in_s3("CREATE VIEW s3.ok AS SELECT 1 AS x"))
        .await
        .unwrap();
    all_ran(&report);
    assert!(report.warnings.is_empty(), "{report:?}");
    s.finish().await;
}

/// One module per version, one test per function in it.
macro_rules! versions {
    ($kind:expr; $($m:ident = $v:literal),+; $tests:tt) => {
        $(versions!(@one $kind, $m, $v, $tests);)+
    };
    (@one $kind:expr, $m:ident, $v:literal, [$($test:ident),+ $(,)?]) => {
        mod $m {
            $(
                #[tokio::test(flavor = "multi_thread")]
                async fn $test() {
                    super::$test($kind, $v).await;
                }
            )+
        }
    };
}

versions!(
    nc_core::DataSourceKind::MySql; mysql_5_7 = "5.7", mysql_8_0 = "8.0"; [
        design_create_table_with_fk_roundtrip,
        design_rename_column_keeps_data,
        mysql_locking_alter_refused_then_runs_with_lock,
        mysql_lock_tables_reports_table_busy,
        design_concurrent_change_detected_and_draft_merged,
        mysql_partial_failure_reports_executed,
        mysql_swap_then_failure_is_not_reoffered,
        mysql_convert_keeps_a_column_collation_edit,
        mysql_auto_increment_with_primary_key_order,
        design_defaults_roundtrip_without_false_diff,
        unrelated_change_preserves_generated_and_partition,
        mysql_create_alter_drop_database,
        drop_and_rename_table,
        mysql_edit_routine_with_foreign_definer_stops_before_drop,
        mysql_create_and_edit_multi_statement_routine,
        mysql_edit_trigger_definer_not_allowed,
        mysql_edit_routine_recreates_without_leftover_probe,
        mysql_edit_view_uses_or_replace,
        mysql_failed_trigger_edit_restores_original,
        mysql_ansi_quotes_objects_keep_their_sql_mode,
    ]
);

versions!(
    nc_core::DataSourceKind::Postgres; pg_12 = "12", pg_16 = "16"; [
        design_create_table_with_fk_roundtrip,
        design_rename_column_keeps_data,
        pg_rewrite_blocked_by_default_then_runs_with_lock,
        pg_lock_timeout_reports_table_busy,
        design_concurrent_change_detected_and_draft_merged,
        pg_failed_concurrent_index_leaves_no_invalid_index,
        pg_failed_validate_leaves_no_constraint,
        design_defaults_roundtrip_without_false_diff,
        unrelated_change_preserves_generated_and_partition,
        pg_create_database_with_owner_and_encoding,
        pg_create_and_drop_schema_cascade,
        drop_and_rename_table,
        pg_edit_function_signature_change_drops_old_overload,
        pg_edit_rename_refused,
        pg_edit_trigger,
        pg_edit_view_resolves_names_in_its_schema,
        pg_new_view_lands_in_the_tab_schema,
    ]
);

versions!(
    nc_core::DataSourceKind::MySql; mysql_8_0_checks = "8.0"; [mysql_respelled_check_after_apply]
);

versions!(
    nc_core::DataSourceKind::MySql; mysql_5_7_case = "5.7"; [mysql_trigger_names_differing_in_case]
);
