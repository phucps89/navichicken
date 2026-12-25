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
