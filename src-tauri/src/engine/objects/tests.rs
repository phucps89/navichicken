//! Database, schema and object operations, against `FakeDriver`.

use super::*;
use crate::engine::run::tests::{H, config, harness_with, user_cols, user_rows, users};
use nc_core::NcError;
use nc_core::ddl::{CharsetInfo, DdlStatement, Impact, explain};
use nc_core::{
    DataSourceKind, Environment, ObjectKind, ObjectRef, SessionOptions, TableRef, codes,
};
use nc_testkit::FakeDriver;

fn mysql_options() -> DatabaseOptions {
    DatabaseOptions::MySql {
        charsets: vec![CharsetInfo {
            name: "utf8mb4".into(),
            default_collation: "utf8mb4_0900_ai_ci".into(),
            collations: vec!["utf8mb4_0900_ai_ci".into(), "utf8mb4_unicode_ci".into()],
        }],
        default_charset: "utf8mb4".into(),
        default_collation: "utf8mb4_0900_ai_ci".into(),
    }
}

/// A MySQL fake whose renderer returns `sql` (with `data_loss`).
fn mysql(sql: &str, data_loss: bool) -> FakeDriver {
    FakeDriver::new()
        .with_server("MySQL", "8.0.36")
        .with_database_options(mysql_options())
        .with_rendered(vec![statement(sql, data_loss)])
}

fn pg(sql: &str, data_loss: bool) -> FakeDriver {
    FakeDriver::new()
        .with_kind(DataSourceKind::Postgres)
        .with_server("PostgreSQL", "16.4")
        .with_rendered(vec![statement(sql, data_loss)])
}

fn statement(sql: &str, data_loss: bool) -> DdlStatement {
    let s =
        DdlStatement::new(sql, Impact::Instant, explain::MYSQL_DROP_DATABASE).non_transactional();
    if data_loss { s.data_loss() } else { s }
}

async fn open(fake: FakeDriver, env: Environment, read_only: bool) -> (H, ConnectionId) {
    let kind = fake_kind(&fake);
    let h = harness_with(fake, None);
    let cfg = config(kind, env, read_only);
    h.open(&cfg).await;
    (h, cfg.id)
}

fn fake_kind(fake: &FakeDriver) -> DataSourceKind {
    use nc_core::Driver;
    fake.info().kind
}

async fn apply(
    h: &H,
    conn_id: ConnectionId,
    op: &ObjectOp,
    token: Option<String>,
) -> NcResult<GatedOutcome<DdlApplyReport>> {
    h.engine
        .apply_object_op(&h.ctx, conn_id, op.clone(), token)
        .await
}

fn create_database(charset: Option<&str>) -> ObjectOp {
    ObjectOp::CreateDatabase {
        name: "shop".into(),
        charset: charset.map(str::to_owned),
        collation: None,
        owner: None,
        encoding: None,
        locale: None,
        template: None,
    }
}

fn drop_database(name: &str) -> ObjectOp {
    ObjectOp::DropDatabase { name: name.into() }
}

fn drop_object(kind: ObjectKind, name: &str) -> ObjectOp {
    ObjectOp::DropObject {
        object: ObjectRef {
            kind,
            database: "shop".into(),
            schema: None,
            name: name.into(),
            parent: None,
            signature: None,
        },
    }
}

/// The confirmation items and token of `out`.
fn needs_confirmation(
    out: GatedOutcome<DdlApplyReport>,
) -> (String, Vec<crate::engine::ConfirmItem>) {
    match out {
        GatedOutcome::NeedsConfirmation { token, items } => (token, items),
        other => panic!("{other:?}"),
    }
}

fn done(out: GatedOutcome<DdlApplyReport>) -> DdlApplyReport {
    match out {
        GatedOutcome::Done { value } => value,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn drop_database_on_prod_needs_typed_name() {
    let (h, id) = open(
        mysql("DROP DATABASE `shop`", true),
        Environment::Prod,
        false,
    )
    .await;
    let op = drop_database("shop");
    let (token, items) = needs_confirmation(apply(&h, id, &op, None).await.unwrap());
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].type_name.as_deref(), Some("shop"));
    assert!(items[0].ddl.as_ref().is_some_and(|d| d.data_loss));
    assert!(h.fake.executed().is_empty());
    // The app's own connections are released only once confirmed.
    assert!(h.fake.released().is_empty());

    let report = done(apply(&h, id, &op, Some(token)).await.unwrap());
    assert_eq!(h.fake.released(), std::slice::from_ref(&op));
    assert_eq!((report.executed, report.total), (1, 1));
    assert!(
        h.fake
            .executed()
            .contains(&"DROP DATABASE `shop`".to_owned())
    );
    // On a session of its own, in no database.
    assert_eq!(
        h.fake.sessions_opened().last(),
        Some(&SessionOptions {
            database: None,
            read_only: false
        })
    );
}

#[tokio::test]
async fn drop_schema_on_prod_needs_typed_name() {
    let (h, id) = open(
        pg("DROP SCHEMA \"s\" CASCADE", true),
        Environment::Prod,
        false,
    )
    .await;
    let op = ObjectOp::DropSchema {
        database: "shop".into(),
        name: "s".into(),
        cascade: true,
    };
    let (token, items) = needs_confirmation(apply(&h, id, &op, None).await.unwrap());
    assert_eq!(items[0].type_name.as_deref(), Some("s"));
    assert!(h.fake.executed().is_empty());
    done(apply(&h, id, &op, Some(token)).await.unwrap());
    assert!(
        h.fake
            .executed()
            .contains(&"DROP SCHEMA \"s\" CASCADE".to_owned())
    );
    // In the schema's database.
    let session = h.fake.sessions_opened().last().cloned().unwrap();
    assert_eq!(session.database.as_deref(), Some("shop"));
}

#[tokio::test]
async fn drop_view_confirms_in_dev() {
    let (h, id) = open(
        mysql("DROP VIEW `shop`.`v`", false),
        Environment::Dev,
        false,
    )
    .await;
    let op = drop_object(ObjectKind::View, "v");
    let (token, items) = needs_confirmation(apply(&h, id, &op, None).await.unwrap());
    // A plain confirmation: only databases, schemas and tables are typed.
    assert_eq!(items[0].type_name, None);
    assert!(h.fake.executed().is_empty());
    done(apply(&h, id, &op, Some(token)).await.unwrap());
    assert_eq!(
        h.fake.executed().last().map(String::as_str),
        Some("DROP VIEW `shop`.`v`")
    );
}

#[tokio::test]
async fn create_database_blocked_read_only() {
    let (h, id) = open(
        mysql("CREATE DATABASE `shop`", false),
        Environment::Dev,
        true,
    )
    .await;
    let out = apply(&h, id, &create_database(Some("utf8mb4")), None)
        .await
        .unwrap();
    assert_eq!(
        out,
        GatedOutcome::Blocked {
            code: codes::SAFETY_READ_ONLY_BLOCKED.into()
        }
    );
    assert!(h.fake.executed().is_empty());
    assert!(h.fake.sessions_opened().is_empty());
}

#[tokio::test]
async fn create_database_runs_in_dev_without_confirmation() {
    let (h, id) = open(
        mysql("CREATE DATABASE `shop`", false),
        Environment::Dev,
        false,
    )
    .await;
    let report = done(
        apply(&h, id, &create_database(Some("utf8mb4")), None)
            .await
            .unwrap(),
    );
    assert_eq!(report.failure, None);
    assert!(
        h.fake
            .executed()
            .contains(&"CREATE DATABASE `shop`".to_owned())
    );
}

#[tokio::test]
async fn drop_table_on_prod_types_qualified_name() {
    let (h, id) = open(
        mysql("DROP TABLE `shop`.`orders`", true),
        Environment::Prod,
        false,
    )
    .await;
    let op = drop_object(ObjectKind::Table, "orders");
    let (_, items) = needs_confirmation(apply(&h, id, &op, None).await.unwrap());
    assert_eq!(items[0].sql_preview, "DROP TABLE `shop`.`orders`");
    // The exact text the confirm dialog asks for.
    assert_eq!(items[0].type_name.as_deref(), Some("shop.orders"));
    assert!(h.fake.executed().is_empty());
}

#[tokio::test]
async fn option_the_server_does_not_offer_is_refused_before_rendering() {
    let (h, id) = open(
        mysql("CREATE DATABASE `shop`", false),
        Environment::Dev,
        false,
    )
    .await;
    let evil = "utf8mb4'; DROP DATABASE x; -- `Việt`";
    let e = apply(&h, id, &create_database(Some(evil)), None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_OPTION_NOT_OFFERED);
    assert_eq!(
        (e.params["option"].as_str(), e.params["value"].as_str()),
        ("charset", evil)
    );
    let alter = ObjectOp::AlterDatabase {
        name: "shop".into(),
        charset: "utf8mb4".into(),
        collation: Some("latin1_bin".into()),
    };
    let e = apply(&h, id, &alter, None).await.unwrap_err();
    assert_eq!(e.params["option"], "collation");
    assert!(h.fake.executed().is_empty());
    assert!(h.fake.sessions_opened().is_empty());
}

#[tokio::test]
async fn confirmation_cannot_be_replayed_on_another_target() {
    let (h, id) = open(mysql("DROP DATABASE `x`", true), Environment::Dev, false).await;
    // The same statements, so only the target tells the two apart.
    let (token, _) = needs_confirmation(apply(&h, id, &drop_database("a"), None).await.unwrap());
    let (_, items) = needs_confirmation(
        apply(&h, id, &drop_database("b"), Some(token.clone()))
            .await
            .unwrap(),
    );
    assert_eq!(items.len(), 1);
    // The token was used up by that attempt.
    needs_confirmation(
        apply(&h, id, &drop_database("a"), Some(token))
            .await
            .unwrap(),
    );
    assert!(h.fake.executed().is_empty());
    // A fresh confirmation of "a" runs "a" once.
    let (token, _) = needs_confirmation(apply(&h, id, &drop_database("a"), None).await.unwrap());
    done(
        apply(&h, id, &drop_database("a"), Some(token))
            .await
            .unwrap(),
    );
    assert_eq!(h.fake.executed(), ["DROP DATABASE `x`"]);
}

#[tokio::test]
async fn database_options_come_from_the_introspector() {
    let (h, id) = open(mysql("x", false), Environment::Dev, false).await;
    assert_eq!(
        h.engine.database_options(id).await.unwrap(),
        mysql_options()
    );
    let (h, id) = open(pg("x", false), Environment::Dev, false).await;
    let e = h.engine.database_options(id).await.unwrap_err();
    assert_eq!(e.code, codes::DB_NOT_IMPLEMENTED);
}

#[tokio::test]
async fn database_in_use_has_its_own_code() {
    let (h, id) = open(pg("DROP DATABASE \"shop\"", true), Environment::Dev, false).await;
    let in_use = |detail: &str| {
        NcError::new(codes::DB_SERVER_ERROR)
            .with_param("sqlstate", "55006")
            .with_detail(detail)
    };
    let detail = "database \"shop\" is being accessed by other users";
    h.fake
        .fail_statement("DROP DATABASE \"shop\"", in_use(detail));
    let op = drop_database("shop");
    let (token, _) = needs_confirmation(apply(&h, id, &op, None).await.unwrap());
    let report = done(apply(&h, id, &op, Some(token)).await.unwrap());
    let error = &report.failure.as_ref().expect("refused").error;
    assert_eq!(error.code, codes::DDL_DATABASE_IN_USE);
    assert_eq!(error.params["database"], "shop");
    assert_eq!(error.detail.as_deref(), Some(detail));
    assert_eq!(report.executed, 0);

    // The same SQLSTATE from another operation keeps the server's code.
    let view = drop_object(ObjectKind::View, "v");
    let (token, _) = needs_confirmation(apply(&h, id, &view, None).await.unwrap());
    let report = done(apply(&h, id, &view, Some(token)).await.unwrap());
    assert_eq!(
        report.failure.expect("refused").error.code,
        codes::DB_SERVER_ERROR
    );
}

#[tokio::test]
async fn dropping_a_database_releases_its_data_session_once_confirmed() {
    let other = TableRef {
        database: "other".into(),
        ..users()
    };
    let fake = mysql("DROP DATABASE `shop`", true)
        .with_table(users(), user_cols(), user_rows())
        .with_table(other.clone(), user_cols(), user_rows());
    let (h, id) = open(fake, Environment::Dev, false).await;
    let page = || nc_core::PageRequest {
        offset: 0,
        limit: 10,
        sort: Vec::new(),
        filters: Vec::new(),
        raw_where: None,
    };
    let opened = || h.fake.sessions_opened().len();
    for t in [users(), other.clone()] {
        h.engine.open_table_page(id, &t, page()).await.unwrap();
    }
    let before = opened();
    // Kept: reading again opens no session.
    h.engine
        .open_table_page(id, &users(), page())
        .await
        .unwrap();
    assert_eq!(opened(), before);

    let op = drop_database("shop");
    let (token, _) = needs_confirmation(apply(&h, id, &op, None).await.unwrap());
    // Not confirmed yet: still kept.
    h.engine
        .open_table_page(id, &users(), page())
        .await
        .unwrap();
    assert_eq!(opened(), before);
    done(apply(&h, id, &op, Some(token)).await.unwrap());
    let after_drop = opened();
    assert_eq!(after_drop, before + 1, "the DDL session");
    // `shop`'s data session was closed: the next read opens a new one;
    // `other`'s is kept.
    h.engine.open_table_page(id, &other, page()).await.unwrap();
    assert_eq!(opened(), after_drop);
    h.engine
        .open_table_page(id, &users(), page())
        .await
        .unwrap();
    assert_eq!(opened(), after_drop + 1);
}

// Object edits: preview and apply of view, routine and trigger DDL.

use nc_core::ddl::{ObjectPlan, ObjectStep};
use nc_core::{LexerMode, SqlFlavor};

const PROBE: &str = "p__nc_probe_0123abcd";
const PROBE_CREATE: &str = "CREATE PROCEDURE `shop`.`p__nc_probe_0123abcd`() SELECT 2";
const PROBE_DROP: &str = "DROP PROCEDURE `shop`.`p__nc_probe_0123abcd`";
const DROP: &str = "DROP PROCEDURE `shop`.`p`";
const CREATE: &str = "CREATE PROCEDURE `shop`.`p`() SELECT 2";
const ORIGINAL: &str = "CREATE DEFINER=`root`@`%` PROCEDURE `p`() SELECT 1";

fn object(kind: ObjectKind, database: &str, schema: Option<&str>, name: &str) -> ObjectRef {
    ObjectRef {
        kind,
        database: database.into(),
        schema: schema.map(str::to_owned),
        name: name.into(),
        parent: None,
        signature: None,
    }
}

fn procedure() -> ObjectRef {
    object(ObjectKind::Procedure, "shop", None, "p")
}

fn run_step(sql: &str, recreates: bool) -> ObjectStep {
    ObjectStep::Run {
        statement: DdlStatement::new(sql, Impact::Instant, explain::MYSQL_ROUTINE_RECREATE)
            .non_transactional(),
        recreates,
    }
}

/// A MySQL routine edit: probe, then DROP + CREATE.
fn routine_plan(probe_create: &str) -> ObjectPlan {
    ObjectPlan::new(
        vec![
            ObjectStep::Probe {
                create: probe_create.into(),
                drop: PROBE_DROP.into(),
                object: PROBE.into(),
            },
            run_step(DROP, true),
            run_step(CREATE, true),
        ],
        procedure(),
    )
}

fn edit_of(original: Option<ObjectRef>, database: &str, text: &str) -> ObjectEdit {
    ObjectEdit {
        kind: original.as_ref().map_or(ObjectKind::View, |o| o.kind),
        original,
        database: database.into(),
        schema: None,
        text: text.into(),
        original_fingerprint: None,
    }
}

fn routine_edit() -> ObjectEdit {
    edit_of(Some(procedure()), "shop", "CREATE PROCEDURE p() SELECT 2")
}

const SHOW_PROCEDURE: &str = "SHOW CREATE PROCEDURE `shop`.`p`";
const SHOW_TRIGGER: &str = "SHOW CREATE TRIGGER `shop`.`trg`";

/// The server's `SHOW CREATE` row for an object stored under `mode` with
/// `text` (what the apply session reads), and the same text for
/// `object_ddl` (what a tab opens).
fn server_has(h: &H, object: &ObjectRef, show: &str, mode: &str, text: &str) {
    use nc_core::Value::Text;
    h.fake.with_rows_on(
        show,
        &["Name", "sql_mode", "Create"],
        vec![vec![
            Text(object.name.clone()),
            Text(mode.into()),
            Text(text.into()),
        ]],
    );
    h.fake.with_object_ddl(object.clone(), text);
}

/// The statements sent, without the `sql_mode` reads and switches.
fn ddl_sent(h: &H) -> Vec<String> {
    h.fake
        .executed()
        .into_iter()
        .filter(|s| !s.starts_with("SHOW CREATE") && !s.starts_with("SET "))
        .collect()
}

const MODE_SET: &str = "SET @nc_sql_mode = @@SESSION.sql_mode, SESSION sql_mode = 'ANSI_QUOTES'";
const MODE_BACK: &str = "SET SESSION sql_mode = @nc_sql_mode";

/// A MySQL connection in Dev whose `plan_object_apply` returns `plan`, and
/// whose procedure `p` is [`ORIGINAL`], stored under `ANSI_QUOTES`.
async fn mysql_edit(plan: NcResult<ObjectPlan>) -> (H, ConnectionId) {
    let fake = FakeDriver::new().with_server("MySQL", "8.0.36");
    let (h, id) = open(fake, Environment::Dev, false).await;
    server_has(&h, &procedure(), SHOW_PROCEDURE, "ANSI_QUOTES", ORIGINAL);
    h.fake.with_object_plan(plan);
    (h, id)
}

async fn apply_edit(
    h: &H,
    conn_id: ConnectionId,
    edit: &ObjectEdit,
    token: Option<String>,
) -> NcResult<GatedOutcome<DdlApplyReport>> {
    h.engine
        .apply_object_ddl(&h.ctx, conn_id, edit.clone(), token)
        .await
}

/// Applies `edit`, confirming once when the gate asks.
async fn apply_confirmed(
    h: &H,
    conn_id: ConnectionId,
    edit: &ObjectEdit,
) -> NcResult<DdlApplyReport> {
    let out = match apply_edit(h, conn_id, edit, None).await? {
        GatedOutcome::NeedsConfirmation { token, .. } => {
            apply_edit(h, conn_id, edit, Some(token)).await?
        }
        other => other,
    };
    Ok(done(out))
}

fn server_error(detail: &str) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("server_code", "1064")
        .with_detail(detail)
}

#[tokio::test]
async fn definer_refused_before_any_statement() {
    let trigger = ObjectRef {
        parent: Some("orders".into()),
        ..object(ObjectKind::Trigger, "shop", None, "trg")
    };
    let plan = ObjectPlan::new(
        vec![
            ObjectStep::RequireDefiner {
                definer: "`root`@`%`".into(),
            },
            run_step("DROP TRIGGER `shop`.`trg`", true),
            run_step("CREATE DEFINER=`root`@`%` TRIGGER `shop`.`trg` ..", true),
        ],
        trigger.clone(),
    );
    let (h, id) = mysql_edit(Ok(plan)).await;
    server_has(
        &h,
        &trigger,
        SHOW_TRIGGER,
        "",
        "CREATE DEFINER=`root`@`%` TRIGGER `trg` ..",
    );
    h.fake.deny_definer("`root`@`%`");
    let edit = edit_of(
        Some(trigger),
        "shop",
        "CREATE DEFINER=`root`@`%` TRIGGER trg ..",
    );
    let e = apply_confirmed(&h, id, &edit).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_DEFINER_NOT_ALLOWED);
    assert_eq!(e.params["definer"], "`root`@`%`");
    assert!(ddl_sent(&h).is_empty(), "{:?}", h.fake.executed());
}

#[tokio::test]
async fn probe_failure_leaves_object_untouched() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake
        .fail_statement(PROBE_CREATE, server_error("Access denied; you need SUPER"));
    let e = apply_confirmed(&h, id, &routine_edit()).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_PROBE_FAILED);
    assert_eq!(e.params["object"], PROBE);
    assert_eq!(e.detail.as_deref(), Some("Access denied; you need SUPER"));
    // Only the trial ran: the real routine was never dropped.
    assert_eq!(ddl_sent(&h), [PROBE_CREATE]);
}

#[tokio::test]
async fn probe_drop_failing_twice_is_a_warning() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake.fail_statement(PROBE_DROP, server_error("lock wait"));
    let report = apply_confirmed(&h, id, &routine_edit()).await.unwrap();
    assert_eq!(report.failure, None);
    assert_eq!(
        ddl_sent(&h),
        [PROBE_CREATE, PROBE_DROP, PROBE_DROP, DROP, CREATE]
    );
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(report.warnings[0].detail.as_deref(), Some("lock wait"));
}

#[tokio::test]
async fn recreate_failure_returns_original_ddl() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake
        .fail_statement(CREATE, server_error("syntax error near SELECT"));
    let report = apply_confirmed(&h, id, &routine_edit()).await.unwrap();
    let failure = report.failure.as_ref().expect("CREATE failed");
    assert_eq!(failure.statement_index, 1);
    assert_eq!(failure.error.code, codes::DDL_RECREATE_FAILED);
    assert_eq!(failure.error.params["restored"], "true");
    assert_eq!(failure.error.params["reason"], "restored");
    assert_eq!(failure.error.params["object"], "shop.p");
    assert_eq!(failure.error.params["statement"], "2");
    assert_eq!(
        failure.error.detail.as_deref(),
        Some("syntax error near SELECT")
    );
    assert_eq!(failure.original_ddl.as_deref(), Some(ORIGINAL));
    assert_eq!(report.executed, 1);
    // The original definition ran again on the apply session, right after.
    assert_eq!(
        ddl_sent(&h),
        [PROBE_CREATE, PROBE_DROP, DROP, CREATE, ORIGINAL]
    );
    // One session per call: the one asking for confirmation, then the
    // apply's, which ran everything above.
    assert_eq!(h.fake.sessions_opened().len(), 2);
}

#[tokio::test]
async fn failed_restore_still_returns_original_ddl() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake
        .fail_statement(CREATE, server_error("syntax error near SELECT"));
    h.fake
        .fail_statement(ORIGINAL, server_error("Access denied; you need SUPER"));
    let report = apply_confirmed(&h, id, &routine_edit()).await.unwrap();
    let failure = report.failure.expect("CREATE failed");
    assert_eq!(failure.error.code, codes::DDL_RECREATE_FAILED);
    assert_eq!(failure.error.params["restored"], "false");
    assert!(!failure.error.params.contains_key("reason"));
    let detail = failure.error.detail.unwrap();
    assert!(detail.contains("syntax error near SELECT"), "{detail}");
    assert!(detail.contains("Access denied; you need SUPER"), "{detail}");
    assert_eq!(failure.original_ddl.as_deref(), Some(ORIGINAL));
}

#[tokio::test]
async fn drop_of_unknown_outcome_is_not_restored() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake
        .fail_statement(DROP, NcError::new(codes::SESSION_CONNECTION_LOST));
    let report = apply_confirmed(&h, id, &routine_edit()).await.unwrap();
    assert_eq!(report.applied, None);
    let failure = report.failure.expect("DROP lost");
    assert_eq!(failure.statement_index, 0);
    assert_eq!(failure.error.code, codes::DDL_RECREATE_FAILED);
    assert_eq!(failure.error.params["reason"], "drop_outcome_unknown");
    assert_eq!(failure.error.params["restored"], "false");
    assert_eq!(failure.original_ddl.as_deref(), Some(ORIGINAL));
    assert_eq!(ddl_sent(&h), [PROBE_CREATE, PROBE_DROP, DROP]);
}

#[tokio::test]
async fn object_apply_confirms_drop_in_dev() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    let out = apply_edit(&h, id, &routine_edit(), None).await.unwrap();
    let (_, items) = needs_confirmation(out);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].statement_index, 0);
    match &items[0].reason {
        crate::engine::ConfirmReasonView::Dangerous {
            reason: nc_core::sql::DangerReason::DropOther { kind, .. },
        } => assert_eq!(kind, "procedure"),
        other => panic!("{other:?}"),
    }
    assert!(ddl_sent(&h).is_empty());
}

#[tokio::test]
async fn preview_returns_identity_and_probe_name() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    let ansi = LexerMode {
        ansi_quotes: true,
        ..LexerMode::for_flavor(SqlFlavor::MySql)
    };
    h.fake.set_lexer_mode(ansi);
    // The edit's tab names another database: the original's is used.
    let edit = ObjectEdit {
        database: "other".into(),
        text: "CREATE PROCEDURE p() SELECT 2; GRANT EXECUTE ON PROCEDURE p TO u".into(),
        ..routine_edit()
    };
    let preview = h
        .engine
        .preview_object_ddl(&h.ctx, id, edit.clone())
        .await
        .unwrap();
    let plan = routine_plan(PROBE_CREATE);
    assert_eq!(preview.identity, plan.identity);
    assert_eq!(preview.probe.as_deref(), Some(PROBE));
    assert!(PROBE.starts_with("p__nc_probe_") && PROBE.len() == "p__nc_probe_".len() + 8);
    assert!(preview.recreates);
    assert_eq!(preview.definer_check, None);
    let sql: Vec<&str> = preview.statements.iter().map(|s| s.sql.as_str()).collect();
    assert_eq!(sql, [DROP, CREATE]);
    // Split with the apply session's refreshed lexer mode, in the
    // original's database; nothing ran.
    assert_eq!(
        h.fake.planned(),
        vec![(
            vec![
                "CREATE PROCEDURE p() SELECT 2".to_owned(),
                "GRANT EXECUTE ON PROCEDURE p TO u".to_owned()
            ],
            ansi
        )]
    );
    assert_eq!(
        h.fake.sessions_opened()[0].database.as_deref(),
        Some("shop")
    );
    assert!(ddl_sent(&h).is_empty());
}

#[tokio::test]
async fn probe_sql_is_in_gate_payload() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    let (token, _) = needs_confirmation(apply_edit(&h, id, &routine_edit(), None).await.unwrap());
    // Only the probe SQL changed: the confirmation does not carry over.
    h.fake.with_object_plan(Ok(routine_plan(
        "CREATE PROCEDURE `shop`.`p__nc_probe_0123abcd`() SELECT 3",
    )));
    needs_confirmation(
        apply_edit(&h, id, &routine_edit(), Some(token))
            .await
            .unwrap(),
    );
    assert!(ddl_sent(&h).is_empty());

    // Nor does it to another target with the same statements.
    h.fake.with_object_plan(Ok(routine_plan(PROBE_CREATE)));
    let (token, _) = needs_confirmation(apply_edit(&h, id, &routine_edit(), None).await.unwrap());
    let shop2 = object(ObjectKind::Procedure, "shop2", None, "p");
    server_has(
        &h,
        &shop2,
        "SHOW CREATE PROCEDURE `shop2`.`p`",
        "ANSI_QUOTES",
        ORIGINAL,
    );
    let elsewhere = ObjectEdit {
        original: Some(shop2),
        database: "shop2".into(),
        ..routine_edit()
    };
    needs_confirmation(apply_edit(&h, id, &elsewhere, Some(token)).await.unwrap());
    assert!(ddl_sent(&h).is_empty());
}

#[tokio::test]
async fn new_object_not_found_where_expected_is_a_warning() {
    let view = object(ObjectKind::View, "shop", None, "v");
    let plan = ObjectPlan::new(
        vec![ObjectStep::Run {
            statement: DdlStatement::new(
                "CREATE VIEW v AS SELECT 1",
                Impact::Instant,
                explain::MYSQL_CREATE_OBJECT,
            )
            .non_transactional(),
            recreates: false,
        }],
        view.clone(),
    );
    let (h, id) = mysql_edit(Ok(plan)).await;
    let edit = edit_of(None, "shop", "CREATE VIEW v AS SELECT 1");
    let report = apply_confirmed(&h, id, &edit).await.unwrap();
    assert_eq!(report.failure, None);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert_eq!(
        report.warnings[0].code,
        codes::DDL_OBJECT_NOT_WHERE_EXPECTED
    );
    assert_eq!(report.warnings[0].params["object"], "shop.v");
    // New mode: the session opens in the edit's database.
    assert_eq!(
        h.fake.sessions_opened()[0].database.as_deref(),
        Some("shop")
    );

    // Where the edit named it: no warning.
    h.fake.with_object_ddl(view, "CREATE VIEW v AS SELECT 1");
    let report = apply_confirmed(&h, id, &edit).await.unwrap();
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[tokio::test]
async fn pg_begin_atomic_body_has_its_own_message() {
    let (h, id) = open(
        FakeDriver::new()
            .with_kind(DataSourceKind::Postgres)
            .with_server("PostgreSQL", "16.4"),
        Environment::Dev,
        false,
    )
    .await;
    h.fake
        .with_object_plan(Err(NcError::new(codes::DDL_OBJECT_BODY_UNBALANCED)));
    let function = object(ObjectKind::Function, "app", Some("s"), "f");
    let edit = |text: &str| ObjectEdit {
        schema: Some("s".into()),
        ..edit_of(Some(function.clone()), "app", text)
    };
    let atomic = edit(
        "CREATE FUNCTION s.f() RETURNS int LANGUAGE sql\n-- body\nbegin /* c */ Atomic SELECT 1; END",
    );
    let e = h
        .engine
        .preview_object_ddl(&h.ctx, id, atomic.clone())
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_BEGIN_ATOMIC_UNSUPPORTED);
    let e = apply_edit(&h, id, &atomic, None).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_BEGIN_ATOMIC_UNSUPPORTED);
    // Words in a string or a dollar-quoted body are not a BEGIN ATOMIC body.
    for text in [
        "CREATE FUNCTION s.f() RETURNS text LANGUAGE sql AS $$ SELECT 'BEGIN ATOMIC'; $$; END",
        "CREATE VIEW v AS SELECT 'begin atomic' AS x; END",
    ] {
        let e = h
            .engine
            .preview_object_ddl(&h.ctx, id, edit(text))
            .await
            .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{text}");
    }
    assert!(h.fake.executed().is_empty());
}

#[tokio::test]
async fn pg_edit_resolves_names_in_the_original_schema() {
    let (h, id) = open(
        FakeDriver::new()
            .with_kind(DataSourceKind::Postgres)
            .with_server("PostgreSQL", "16.4"),
        Environment::Dev,
        false,
    )
    .await;
    let view = object(ObjectKind::View, "app", Some("s\"2"), "v");
    let replace = "CREATE OR REPLACE VIEW \"s\"\"2\".\"v\" AS SELECT a FROM t";
    h.fake.with_object_plan(Ok(ObjectPlan::new(
        vec![ObjectStep::Run {
            statement: DdlStatement::new(replace, Impact::Instant, explain::PG_REPLACE_OBJECT),
            recreates: false,
        }],
        view.clone(),
    )));
    let edit = ObjectEdit {
        schema: Some("s\"2".into()),
        ..edit_of(
            Some(view.clone()),
            "app",
            "CREATE VIEW v AS SELECT a FROM t",
        )
    };
    let report = apply_confirmed(&h, id, &edit).await.unwrap();
    assert_eq!(report.failure, None);
    // For the apply transaction only: the original's schema first, then the
    // connection's path.
    assert_eq!(
        h.fake.executed(),
        [
            "SELECT pg_catalog.set_config('search_path', pg_catalog.concat_ws(', ', '\"s\"\"2\"', \
             NULLIF(pg_catalog.current_setting('search_path'), '')), true)",
            replace,
        ]
    );
    assert_eq!(
        h.fake.transactions(),
        [nc_testkit::TxEvent::Begin, nc_testkit::TxEvent::Commit]
    );

    // New mode: the tab's schema first, where the plan resolved the names.
    let new = ObjectEdit {
        schema: Some("s3".into()),
        ..edit_of(None, "app", "CREATE OR REPLACE VIEW nv AS SELECT 1")
    };
    let schema_exists = "SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = 's3'";
    h.fake.with_rows_on(
        schema_exists,
        &["?column?"],
        vec![vec![nc_core::Value::Int(1)]],
    );
    let before = h.fake.executed().len();
    h.fake.with_object_ddl(view.clone(), "CREATE VIEW ..");
    apply_confirmed(&h, id, &new).await.unwrap();
    assert_eq!(
        h.fake.executed()[before..],
        [
            schema_exists,
            "SELECT pg_catalog.set_config('search_path', pg_catalog.concat_ws(', ', '\"s3\"', \
             NULLIF(pg_catalog.current_setting('search_path'), '')), true)",
            replace,
        ]
    );
}

#[tokio::test]
async fn trigger_recreate_refused_when_the_original_could_not_be_restored() {
    let trigger = ObjectRef {
        parent: Some("orders".into()),
        ..object(ObjectKind::Trigger, "shop", None, "trg")
    };
    let drop = "DROP TRIGGER `shop`.`trg`";
    let create = "CREATE TRIGGER `shop`.`trg` BEFORE INSERT ON orders FOR EACH ROW SET NEW.a = 2";
    // Taking ownership: the new text has no DEFINER (the current user).
    let plan = ObjectPlan::new(
        vec![
            ObjectStep::RequireDefiner {
                definer: "CURRENT_USER".into(),
            },
            run_step(drop, true),
            run_step(create, true),
        ],
        trigger.clone(),
    );
    let (h, id) = mysql_edit(Ok(plan)).await;
    server_has(
        &h,
        &trigger,
        SHOW_TRIGGER,
        "",
        "CREATE DEFINER=`root`@`%` TRIGGER `trg` BEFORE INSERT ON `orders` FOR EACH ROW SET NEW.a = 1",
    );
    let header = |definer: &str| nc_core::ddl::ObjectHeader {
        kind: ObjectKind::Trigger,
        schema: None,
        name: "trg".into(),
        signature: None,
        definer: Some(definer.into()),
        or_replace: false,
        name_span: (0, 0),
        table: Some("orders".into()),
        table_span: None,
    };
    h.fake.with_object_header(header("`root`@`%`"));
    h.fake.deny_definer("`root`@`%`");
    let edit = edit_of(Some(trigger), "shop", create);
    let e = apply_confirmed(&h, id, &edit).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_RESTORE_NOT_POSSIBLE);
    assert_eq!(e.params["definer"], "`root`@`%`");
    assert!(ddl_sent(&h).is_empty(), "{:?}", h.fake.executed());

    // An original the user could create again: it runs.
    h.fake.with_object_header(header("`app`@`%`"));
    let report = apply_confirmed(&h, id, &edit).await.unwrap();
    assert_eq!(report.failure, None);
    assert_eq!(ddl_sent(&h), [drop, create]);
}

#[tokio::test]
async fn mysql_routine_edit_runs_under_its_stored_sql_mode() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    let ansi = LexerMode {
        ansi_quotes: true,
        ..LexerMode::for_flavor(SqlFlavor::MySql)
    };
    // The server switches the session's lexer mode with the sql_mode.
    h.fake.change_lexer_mode_on(MODE_SET, ansi);
    h.fake
        .fail_statement(CREATE, server_error("syntax error near SELECT"));
    let report = apply_confirmed(&h, id, &routine_edit()).await.unwrap();
    assert_eq!(
        report.failure.as_ref().unwrap().error.params["reason"],
        "restored"
    );
    // The stored mode is read and set before anything is sent; the probe,
    // the DROP, the CREATE and the restore run under it; then it is put back.
    let executed = h.fake.executed();
    assert_eq!(
        executed[executed.len() - 9..],
        [
            SHOW_PROCEDURE,
            MODE_SET,
            PROBE_CREATE,
            PROBE_DROP,
            SHOW_PROCEDURE,
            DROP,
            CREATE,
            ORIGINAL,
            MODE_BACK
        ]
    );
    // The text was split and planned in the mode it will be parsed in.
    assert!(h.fake.planned().iter().all(|(_, mode)| *mode == ansi));
}

#[tokio::test]
async fn mysql_view_edit_keeps_the_session_sql_mode() {
    let view = object(ObjectKind::View, "shop", None, "v");
    let replace = "CREATE OR REPLACE VIEW `shop`.`v` AS SELECT 1";
    let (h, id) = mysql_edit(Ok(ObjectPlan::new(
        vec![ObjectStep::Run {
            statement: DdlStatement::new(replace, Impact::Instant, explain::MYSQL_REPLACE_VIEW)
                .non_transactional(),
            recreates: false,
        }],
        view.clone(),
    )))
    .await;
    let edit = edit_of(Some(view), "shop", "CREATE VIEW v AS SELECT 1");
    all_done(&apply_confirmed(&h, id, &edit).await.unwrap());
    // MySQL keeps no sql_mode for views.
    assert_eq!(h.fake.executed(), [replace]);
}

fn all_done(report: &DdlApplyReport) {
    assert_eq!(report.failure, None, "{report:?}");
    assert_eq!(report.executed, report.total);
}

#[tokio::test]
async fn edit_of_an_object_changed_on_the_server_is_refused() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    let source = h.engine.object_edit_source(id, &procedure()).await.unwrap();
    assert_eq!(source.text, ORIGINAL);
    assert_eq!(
        source.fingerprint,
        nc_core::ddl::object_fingerprint(ORIGINAL)
    );
    let edit = ObjectEdit {
        original_fingerprint: Some(source.fingerprint.clone()),
        ..routine_edit()
    };
    let (token, _) = needs_confirmation(apply_edit(&h, id, &edit, None).await.unwrap());

    // Someone changes the routine before the user confirms.
    server_has(
        &h,
        &procedure(),
        SHOW_PROCEDURE,
        "ANSI_QUOTES",
        "CREATE PROCEDURE `p`() SELECT 9",
    );
    let opened = h.fake.sessions_opened().len();
    let sent = h.fake.executed().len();
    for e in [
        apply_edit(&h, id, &edit, Some(token)).await.unwrap_err(),
        h.engine
            .preview_object_ddl(&h.ctx, id, edit.clone())
            .await
            .unwrap_err(),
    ] {
        assert_eq!(e.code, codes::DDL_OBJECT_CHANGED_ON_SERVER);
        assert_eq!(e.params["object"], "shop.p");
    }
    // Refused right after the definition was read: nothing else was sent.
    assert!(h.fake.sessions_opened().len() > opened);
    assert!(
        h.fake.executed()[sent..]
            .iter()
            .all(|s| s == SHOW_PROCEDURE),
        "{:?}",
        &h.fake.executed()[sent..]
    );

    // The current fingerprint, or none (an old draft), applies.
    for fingerprint in [
        Some(nc_core::ddl::object_fingerprint(
            "CREATE PROCEDURE `p`() SELECT 9",
        )),
        None,
    ] {
        let edit = ObjectEdit {
            original_fingerprint: fingerprint,
            ..routine_edit()
        };
        all_done(&apply_confirmed(&h, id, &edit).await.unwrap());
    }
}

#[tokio::test]
async fn create_of_unknown_outcome_is_not_restored() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake
        .fail_statement(CREATE, NcError::new(codes::SESSION_CONNECTION_LOST));
    let report = apply_confirmed(&h, id, &routine_edit()).await.unwrap();
    assert_eq!(report.applied, None);
    let failure = report.failure.expect("CREATE lost");
    assert_eq!(failure.statement_index, 1);
    assert_eq!(failure.error.code, codes::DDL_RECREATE_FAILED);
    assert_eq!(failure.error.params["reason"], "create_outcome_unknown");
    assert_eq!(failure.error.params["restored"], "false");
    assert_eq!(failure.original_ddl.as_deref(), Some(ORIGINAL));
    assert_eq!(ddl_sent(&h), [PROBE_CREATE, PROBE_DROP, DROP, CREATE]);
}

#[tokio::test]
async fn probe_of_unknown_outcome_names_the_possible_leftover() {
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake
        .fail_statement(PROBE_CREATE, NcError::new(codes::SESSION_CONNECTION_LOST));
    // The one drop after it removes any leftover: a plain failure.
    let e = apply_confirmed(&h, id, &routine_edit()).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_PROBE_FAILED);
    assert!(!e.params.contains_key("reason"), "{e:?}");
    assert_eq!(ddl_sent(&h), [PROBE_CREATE, PROBE_DROP]);
    // The drop fails too: the copy may be left, and the error names it.
    h.fake.fail_statement(PROBE_DROP, server_error("lock wait"));
    let e = apply_confirmed(&h, id, &routine_edit()).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_PROBE_FAILED);
    assert_eq!(e.params["reason"], "outcome_unknown");
    assert_eq!(e.params["object"], PROBE);
    assert_eq!(
        ddl_sent(&h),
        [PROBE_CREATE, PROBE_DROP, PROBE_CREATE, PROBE_DROP]
    );
}

#[tokio::test]
async fn pg_new_object_in_a_schema_that_no_longer_exists_is_refused() {
    let (h, id) = open(
        FakeDriver::new()
            .with_kind(DataSourceKind::Postgres)
            .with_server("PostgreSQL", "16.4"),
        Environment::Dev,
        false,
    )
    .await;
    let create = "CREATE OR REPLACE VIEW nv AS SELECT 1";
    h.fake.with_object_plan(Ok(ObjectPlan::new(
        vec![ObjectStep::Run {
            statement: DdlStatement::new(create, Impact::Instant, explain::PG_CREATE_OBJECT),
            recreates: false,
        }],
        object(ObjectKind::View, "app", Some("s3"), "nv"),
    )));
    let edit = ObjectEdit {
        schema: Some("s3".into()),
        ..edit_of(None, "app", create)
    };
    for e in [
        apply_edit(&h, id, &edit, None).await.unwrap_err(),
        h.engine
            .preview_object_ddl(&h.ctx, id, edit.clone())
            .await
            .unwrap_err(),
    ] {
        assert_eq!(e.code, codes::DDL_SCHEMA_MISSING);
        assert_eq!(e.params["schema"], "s3");
    }
    assert!(!h.fake.executed().iter().any(|s| s == create));
}

#[tokio::test]
async fn hidden_routine_body_is_refused_before_the_drop() {
    use nc_core::Value::{Null, Text};
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    // The user sees the routine and its sql_mode, not its body.
    h.fake.with_rows_on(
        SHOW_PROCEDURE,
        &["Procedure", "sql_mode", "Create Procedure"],
        vec![vec![Text("p".into()), Text("ANSI_QUOTES".into()), Null]],
    );
    let hidden = |e: NcError| {
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["reason"], "ddl_hidden");
    };
    // The probe decides first.
    h.fake
        .fail_statement(PROBE_CREATE, server_error("Access denied; you need SUPER"));
    let e = apply_confirmed(&h, id, &routine_edit()).await.unwrap_err();
    assert_eq!(e.code, codes::DDL_PROBE_FAILED);
    // The probe passes: the original could not be restored, so no DROP.
    let (h, id) = mysql_edit(Ok(routine_plan(PROBE_CREATE))).await;
    h.fake.with_rows_on(
        SHOW_PROCEDURE,
        &["Procedure", "sql_mode", "Create Procedure"],
        vec![vec![Text("p".into()), Text("ANSI_QUOTES".into()), Null]],
    );
    hidden(apply_confirmed(&h, id, &routine_edit()).await.unwrap_err());
    assert_eq!(ddl_sent(&h), [PROBE_CREATE, PROBE_DROP]);
    // A fingerprint cannot be checked against a hidden body.
    let edit = ObjectEdit {
        original_fingerprint: Some(nc_core::ddl::object_fingerprint(ORIGINAL)),
        ..routine_edit()
    };
    hidden(
        h.engine
            .preview_object_ddl(&h.ctx, id, edit)
            .await
            .unwrap_err(),
    );
}
