//! The table designer's engine methods, against `FakeDriver`.

use super::*;
use crate::engine::run::tests::{H, config, harness_with};
use nc_core::ddl::Impact;
use nc_core::model::{Check, Column, Index, IndexPart, PrimaryKey, TableChange};
use nc_core::{ConnectionConfig, DataSourceKind, Environment};
use nc_testkit::FakeDriver;

fn tref(name: &str) -> TableRef {
    TableRef {
        database: "shop".into(),
        schema: None,
        name: name.into(),
    }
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

/// `shop.orders (id int PK, customer_id int, a varchar(50), b varchar(50))`.
fn orders(has_rows: Option<bool>) -> Table {
    let mut id = column("id", "int");
    id.nullable = false;
    Table {
        id: ElementId::new(),
        table: tref("orders"),
        columns: vec![
            id,
            column("customer_id", "int"),
            column("a", "varchar(50)"),
            column("b", "varchar(50)"),
        ],
        primary_key: Some(PrimaryKey {
            id: ElementId::new(),
            name: None,
            columns: vec!["id".into()],
            unsupported: vec![],
        }),
        indexes: vec![],
        foreign_keys: vec![],
        checks: vec![],
        options: TableOptions {
            engine: Some("InnoDB".into()),
            ..TableOptions::default()
        },
        referenced_by: vec![],
        has_rows,
        unsupported: vec![],
    }
}

/// The same table read again: every element gets a new id.
fn reread(t: &Table) -> Table {
    let mut t = t.clone();
    t.id = ElementId::new();
    for c in &mut t.columns {
        c.id = ElementId::new();
    }
    for i in &mut t.indexes {
        i.id = ElementId::new();
    }
    for c in &mut t.checks {
        c.id = ElementId::new();
    }
    if let Some(pk) = &mut t.primary_key {
        pk.id = ElementId::new();
    }
    t
}

/// A MySQL-like statement carrying out the changes `changes`.
fn stmt(sql: &str, changes: &[u32]) -> DdlStatement {
    let mut s = DdlStatement::new(sql, Impact::Instant, "k").non_transactional();
    s.changes = changes.to_vec();
    s
}

fn fake(model: Table) -> FakeDriver {
    FakeDriver::new()
        .with_server("MySQL", "8.0.36")
        .with_model(model)
}

async fn open(fake: FakeDriver, env: Environment) -> (H, ConnectionConfig) {
    let h = harness_with(fake, None);
    let cfg = config(DataSourceKind::MySql, env, false);
    h.open(&cfg).await;
    (h, cfg)
}

fn request(original: &Table, draft: Table, lock_mode: LockMode) -> DesignRequest {
    DesignRequest {
        table: original.table.clone(),
        original: Some(original.clone()),
        draft,
        convert_charset: None,
        lock_mode,
    }
}

/// `original` with columns `names` added at the end.
fn adding(original: &Table, names: &[&str]) -> Table {
    let mut draft = original.clone();
    draft.columns.extend(names.iter().map(|n| column(n, "int")));
    draft
}

async fn preview(h: &H, cfg: &ConnectionConfig, req: &DesignRequest) -> TablePreview {
    h.engine
        .preview_table_changes(&h.ctx, cfg.id, req.clone())
        .await
        .unwrap()
}

async fn apply(
    h: &H,
    cfg: &ConnectionConfig,
    req: &DesignRequest,
    fingerprint: &str,
    hash: &str,
    token: Option<String>,
) -> NcResult<GatedOutcome<DdlApplyReport>> {
    h.engine
        .apply_table_changes(
            &h.ctx,
            cfg.id,
            req.clone(),
            fingerprint.into(),
            hash.into(),
            token,
        )
        .await
}

fn done(out: GatedOutcome<DdlApplyReport>) -> DdlApplyReport {
    match out {
        GatedOutcome::Done { value } => value,
        other => panic!("{other:?}"),
    }
}

fn kinds(changes: &[SchemaChange]) -> Vec<&'static str> {
    changes
        .iter()
        .map(|c| match c {
            SchemaChange::AlterTable { change, .. } => match change {
                TableChange::AddColumn { .. } => "AddColumn",
                TableChange::RenameColumn { .. } => "RenameColumn",
                TableChange::AddIndex { .. } => "AddIndex",
                TableChange::AddCheck { .. } => "AddCheck",
                _ => "other",
            },
            _ => "other",
        })
        .collect()
}

#[tokio::test]
async fn preview_reports_issues_without_statements() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ALTER", &[0])]),
        Environment::Dev,
    )
    .await;
    let mut draft = adding(&original, &[""]);
    draft.columns[1].data_type = " int ".into();
    let p = preview(&h, &cfg, &request(&original, draft, LockMode::Safe)).await;
    assert_eq!(p.issues.len(), 1, "{:?}", p.issues);
    assert_eq!(p.issues[0].code, codes::DDL_NAME_REQUIRED);
    assert!(p.statements.is_empty());
    assert_eq!(p.summary, ChangeSummary::default());
    assert_eq!(p.server_fingerprint, Some(table_fingerprint(&original)));
}

#[tokio::test]
async fn preview_hash_changes_with_lock_mode() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ALTER", &[0])]),
        Environment::Dev,
    )
    .await;
    let draft = adding(&original, &["x"]);
    let safe = preview(&h, &cfg, &request(&original, draft.clone(), LockMode::Safe)).await;
    let locking = preview(
        &h,
        &cfg,
        &request(&original, draft.clone(), LockMode::AllowLocking),
    )
    .await;
    assert_eq!(safe.statements, locking.statements);
    assert_eq!(safe.summary.statements, 1);
    assert_ne!(safe.preview_hash, locking.preview_hash);
    // The same preview again hashes the same.
    let again = preview(&h, &cfg, &request(&original, draft, LockMode::Safe)).await;
    assert_eq!(again.preview_hash, safe.preview_hash);
}

#[tokio::test]
async fn apply_refuses_changed_fingerprint() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ALTER", &[0])]),
        Environment::Dev,
    )
    .await;
    let req = request(&original, adding(&original, &["x"]), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    // Someone else adds a column.
    h.fake.set_model(adding(&original, &["note"]));
    let fp = table_fingerprint(&original);
    let e = apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_FINGERPRINT_MISMATCH);
    assert_eq!(e.params["table"], "shop.orders");
    assert!(h.fake.executed().is_empty());
}

#[tokio::test]
async fn apply_refuses_stale_preview() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ALTER", &[0])]),
        Environment::Dev,
    )
    .await;
    let req = request(&original, adding(&original, &["x"]), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    let fp = table_fingerprint(&original);
    // The renderer now gives other statements than the preview showed.
    let _ = h
        .fake
        .clone()
        .with_rendered(vec![stmt("ALTER other", &[0])]);
    let e = apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_PREVIEW_STALE);
    // Another lock mode than the preview's is stale too.
    let p = preview(&h, &cfg, &req).await;
    let locking = DesignRequest {
        lock_mode: LockMode::AllowLocking,
        ..req.clone()
    };
    let e = apply(&h, &cfg, &locking, &fp, &p.preview_hash, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_PREVIEW_STALE);
    assert!(h.fake.executed().is_empty());
}

#[tokio::test]
async fn apply_new_table_refuses_existing_table() {
    let existing = orders(Some(false));
    let (h, cfg) = open(
        fake(existing.clone()).with_rendered(vec![stmt("CREATE", &[0])]),
        Environment::Dev,
    )
    .await;
    let design = h
        .engine
        .new_table_design(cfg.id, "shop".into(), None)
        .await
        .unwrap();
    assert_eq!(design.fingerprint, "");
    assert!(design.table.columns.is_empty());
    assert_eq!(design.table.options.engine.as_deref(), Some("InnoDB"));
    let mut draft = design.table.clone();
    draft.table.name = "orders".into();
    draft.columns = vec![column("id", "int")];
    let req = DesignRequest {
        table: design.table.table.clone(),
        original: None,
        draft,
        convert_charset: None,
        lock_mode: LockMode::Safe,
    };
    let p = preview(&h, &cfg, &req).await;
    assert_eq!(p.server_fingerprint, Some(table_fingerprint(&existing)));
    let e = apply(&h, &cfg, &req, "", &p.preview_hash, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_TABLE_EXISTS);
    assert_eq!(e.params["table"], "shop.orders");
    assert!(h.fake.executed().is_empty());

    // Under a free name it is created.
    let mut free = req.clone();
    free.draft.table.name = "invoices".into();
    let p = preview(&h, &cfg, &free).await;
    assert_eq!(p.server_fingerprint, None);
    let report = done(
        apply(&h, &cfg, &free, "", &p.preview_hash, None)
            .await
            .unwrap(),
    );
    assert_eq!(report.executed, 1);
    assert_eq!(kinds(report.applied.as_deref().unwrap()), ["other"]);
    assert_eq!(h.fake.executed(), ["CREATE"]);
}

#[tokio::test]
async fn reload_merges_and_keeps_rename() {
    let original = orders(Some(true));
    let (h, cfg) = open(fake(original.clone()), Environment::Dev).await;
    let mut draft = original.clone();
    draft.columns[1].name = "customer".into();
    // Someone else adds a column.
    h.fake.set_model(reread(&adding(&original, &["note"])));
    let reload = h
        .engine
        .reload_table_design(
            &h.ctx,
            cfg.id,
            &original.table,
            original.clone(),
            draft,
            None,
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty(), "{:?}", reload.conflicts);
    let names: Vec<&str> = reload
        .design
        .table
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["id", "customer_id", "a", "b", "note"]);
    assert_eq!(
        reload.design.fingerprint,
        table_fingerprint(&reload.design.table)
    );
    let diff = diff_table(Some(&reload.design.table), &reload.draft, None);
    assert_eq!(kinds(&diff.changes), ["RenameColumn"]);
    // A table that is gone.
    let e = h
        .engine
        .reload_table_design(
            &h.ctx,
            cfg.id,
            &tref("gone"),
            original.clone(),
            original,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::OBJECT_NOT_FOUND);
}

#[tokio::test]
async fn apply_partial_failure_returns_applied_changes() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![
            stmt("ADD x", &[0]),
            stmt("ADD y", &[1]),
            stmt("ADD z", &[2]),
        ]),
        Environment::Dev,
    )
    .await;
    h.fake.fail_statement(
        "ADD y",
        NcError::new(codes::DB_SERVER_ERROR).with_detail("no"),
    );
    let req = request(
        &original,
        adding(&original, &["x", "y", "z"]),
        LockMode::Safe,
    );
    let p = preview(&h, &cfg, &req).await;
    let fp = table_fingerprint(&original);
    let report = done(
        apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
            .await
            .unwrap(),
    );
    assert_eq!((report.executed, report.total), (1, 3));
    let applied = report.applied.unwrap();
    assert_eq!(kinds(&applied), ["AddColumn"]);
    let SchemaChange::AlterTable {
        change: TableChange::AddColumn { column, .. },
        ..
    } = &applied[0]
    else {
        panic!("{applied:?}")
    };
    assert_eq!(column.name, "x");
    assert_eq!(h.fake.executed(), ["ADD x", "ADD y"]);
}

#[tokio::test]
async fn reload_with_applied_log_does_not_reoffer_swap() {
    let original = orders(Some(true));
    // The swap of `a` and `b` (three renames through a temporary name)
    // runs as one statement; the index fails.
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("SWAP", &[0, 1, 2]), stmt("INDEX", &[3])]),
        Environment::Dev,
    )
    .await;
    h.fake.fail_statement(
        "INDEX",
        NcError::new(codes::DB_SERVER_ERROR).with_detail("duplicates"),
    );
    let mut draft = original.clone();
    draft.columns[2].name = "b".into();
    draft.columns[3].name = "a".into();
    draft.indexes.push(Index {
        id: ElementId::new(),
        name: "ux_a".into(),
        parts: vec![IndexPart {
            column: Some("a".into()),
            expression: None,
            length: None,
            descending: false,
        }],
        unique: true,
        method: None,
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    });
    let req = request(&original, draft.clone(), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    let fp = table_fingerprint(&original);
    let report = done(
        apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
            .await
            .unwrap(),
    );
    let applied = report.applied.unwrap();
    assert_eq!(
        kinds(&applied),
        ["RenameColumn", "RenameColumn", "RenameColumn"]
    );
    // The server now has the columns swapped (same definitions).
    let mut server = reread(&original);
    server.columns[2].name = "b".into();
    server.columns[3].name = "a".into();
    h.fake.set_model(server);
    let reload = h
        .engine
        .reload_table_design(
            &h.ctx,
            cfg.id,
            &tref("orders"),
            original,
            draft,
            Some(applied),
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty(), "{:?}", reload.conflicts);
    let diff = diff_table(Some(&reload.design.table), &reload.draft, None);
    assert_eq!(kinds(&diff.changes), ["AddIndex"]);
}

#[tokio::test]
async fn reload_after_full_apply_adopts_server() {
    let original = orders(Some(true));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("CHECK", &[0])]),
        Environment::Dev,
    )
    .await;
    let mut draft = original.clone();
    draft.checks.push(Check {
        id: ElementId::new(),
        name: "qty_positive".into(),
        expression: "customer_id > 0".into(),
        unsupported: vec![],
    });
    let req = request(&original, draft.clone(), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    let fp = table_fingerprint(&original);
    let report = done(
        apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
            .await
            .unwrap(),
    );
    let applied = report.applied.unwrap();
    assert_eq!(kinds(&applied), ["AddCheck"]);
    // The server prints the check in its own spelling.
    let mut server = reread(&draft);
    server.checks[0].expression = "(`customer_id` > 0)".into();
    h.fake.set_model(server.clone());
    let reload = h
        .engine
        .reload_table_design(
            &h.ctx,
            cfg.id,
            &tref("orders"),
            original,
            draft,
            Some(applied),
        )
        .await
        .unwrap();
    assert!(reload.conflicts.is_empty());
    assert_eq!(reload.draft, reload.design.table, "nothing pending");
    assert_eq!(reload.design.fingerprint, table_fingerprint(&server));
}

#[tokio::test]
async fn apply_on_prod_confirms_then_runs_once() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ADD x", &[0])]),
        Environment::Prod,
    )
    .await;
    let req = request(&original, adding(&original, &["x"]), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    let fp = table_fingerprint(&original);
    let out = apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
        .await
        .unwrap();
    let GatedOutcome::NeedsConfirmation { token, items } = out else {
        panic!("{out:?}")
    };
    assert_eq!(items.len(), 1);
    assert!(items[0].ddl.is_some());
    assert!(h.fake.executed().is_empty());
    let report = done(
        apply(&h, &cfg, &req, &fp, &p.preview_hash, Some(token.clone()))
            .await
            .unwrap(),
    );
    assert_eq!(report.executed, 1);
    assert_eq!(h.fake.executed(), ["ADD x"]);
    // The token was used up.
    let out = apply(&h, &cfg, &req, &fp, &p.preview_hash, Some(token))
        .await
        .unwrap();
    assert!(
        matches!(out, GatedOutcome::NeedsConfirmation { .. }),
        "{out:?}"
    );
    assert_eq!(h.fake.executed(), ["ADD x"], "ran once");
}

#[tokio::test]
async fn apply_repreviews_when_table_gained_rows() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone())
            .with_rendered(vec![stmt("ADD INDEX", &[0])])
            .with_rendered_when_rows(vec![stmt("ADD INDEX CONCURRENTLY", &[0])]),
        Environment::Dev,
    )
    .await;
    let req = request(&original, adding(&original, &["x"]), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    assert_eq!(p.statements[0].sql, "ADD INDEX");
    // Rows arrived: the fingerprint ignores them, the statements do not.
    let mut with_rows = original.clone();
    with_rows.has_rows = Some(true);
    h.fake.set_model(with_rows);
    let fp = table_fingerprint(&original);
    let e = apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_PREVIEW_STALE);
    assert!(h.fake.executed().is_empty());
    // Even when the client's original still says the table is empty.
    let p = preview(&h, &cfg, &req).await;
    assert_eq!(p.statements[0].sql, "ADD INDEX CONCURRENTLY");
}

#[tokio::test]
async fn apply_refuses_original_not_matching_fingerprint() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ADD x", &[0])]),
        Environment::Dev,
    )
    .await;
    let mut stale = original.clone();
    stale.columns[1].data_type = "bigint".into();
    let req = request(&stale, adding(&stale, &["x"]), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    let fp = table_fingerprint(&original);
    let e = apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_FINGERPRINT_MISMATCH);
    assert!(h.fake.executed().is_empty());
}

#[tokio::test]
async fn apply_unknown_outcome_keeps_applied_none() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ADD x", &[0]), stmt("ADD y", &[1])]),
        Environment::Dev,
    )
    .await;
    let req = request(&original, adding(&original, &["x", "y"]), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    let fp = table_fingerprint(&original);
    h.fake.drop_connection_after(1);
    let report = done(
        apply(&h, &cfg, &req, &fp, &p.preview_hash, None)
            .await
            .unwrap(),
    );
    assert_eq!(report.executed, 1);
    assert_eq!(
        report.failure.unwrap().error.code,
        codes::SESSION_CONNECTION_LOST
    );
    assert_eq!(report.applied, None);
}

#[tokio::test]
async fn load_normalize_and_errors() {
    let original = orders(Some(false));
    let (h, cfg) = open(
        fake(original.clone()).with_rendered(vec![stmt("ALTER", &[0])]),
        Environment::Dev,
    )
    .await;
    let design = h
        .engine
        .load_table_model(&h.ctx, cfg.id, &original.table)
        .await
        .unwrap();
    assert_eq!(design.table, original);
    assert_eq!(design.fingerprint, table_fingerprint(&original));
    assert!(design.capabilities.checks);
    let e = h
        .engine
        .load_table_model(&h.ctx, cfg.id, &tref("gone"))
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::OBJECT_NOT_FOUND);
    // Preview of a table that is gone.
    let mut gone = original.clone();
    gone.table = tref("gone");
    let req = request(&gone, gone.clone(), LockMode::Safe);
    let e = h
        .engine
        .preview_table_changes(&h.ctx, cfg.id, req)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::OBJECT_NOT_FOUND);
    // Nothing to apply.
    let req = request(&original, original.clone(), LockMode::Safe);
    let p = preview(&h, &cfg, &req).await;
    assert!(p.statements.is_empty() && p.issues.is_empty());
    let e = apply(&h, &cfg, &req, &design.fingerprint, &p.preview_hash, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_NO_CHANGES);
}

#[test]
fn normalized_fills_index_methods() {
    struct Dialect(SqlFlavor);
    impl SqlDialect for Dialect {
        fn flavor(&self) -> SqlFlavor {
            self.0
        }
        fn quote_ident(&self, s: &str) -> String {
            s.into()
        }
        fn render_literal(&self, _v: &nc_core::Value) -> String {
            String::new()
        }
        fn qualified(&self, t: &TableRef) -> String {
            t.name.clone()
        }
        fn normalize_type(&self, t: &str, _s: &ServerVersion) -> String {
            t.trim().to_uppercase()
        }
    }
    let server = ServerVersion {
        product: nc_core::ddl::SqlProduct::Postgres,
        major: 16,
        minor: 0,
        patch: 0,
    };
    let index = |method: Option<&str>| Index {
        id: ElementId::new(),
        name: "i".into(),
        parts: vec![],
        unique: false,
        method: method.map(str::to_owned),
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    };
    let mut t = orders(None);
    t.indexes = vec![index(None), index(Some("gin"))];
    let methods =
        |t: &Table| -> Vec<Option<String>> { t.indexes.iter().map(|i| i.method.clone()).collect() };
    let n = normalized(t.clone(), &Dialect(SqlFlavor::Postgres), &server);
    assert_eq!(n.columns[0].data_type, "INT");
    assert_eq!(methods(&n), [Some("btree".into()), Some("gin".into())]);
    let n = normalized(t.clone(), &Dialect(SqlFlavor::MySql), &server);
    assert_eq!(methods(&n)[0].as_deref(), Some("BTREE"));
    t.options.engine = Some("memory".into());
    let n = normalized(t, &Dialect(SqlFlavor::MySql), &server);
    assert_eq!(methods(&n)[0].as_deref(), Some("HASH"));
}
