//! The DDL gate, lock policy and executor, against `FakeDriver`.

use super::*;
use crate::engine::run::tests::{H, config, harness_with};
use crate::engine::{ConfirmReasonView, GatedOutcome};
use nc_core::ddl::{DdlStatement, Impact, LockMode, SqlProduct};
use nc_core::sql::DangerReason;
use nc_core::{ConnectionConfig, DataSourceKind, Environment, NcError, codes};
use nc_profile::ProfileSettingsRepo;
use nc_testkit::{FAKE_ALGORITHM, FAKE_LOCK_TIMEOUT, FakeDriver, TxEvent};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn mysql_lexer() -> LexerMode {
    LexerMode::for_flavor(SqlFlavor::MySql)
}

/// A statement run on its own (MySQL-like).
fn alone(sql: &str) -> DdlStatement {
    DdlStatement::new(sql, Impact::Instant, "k").non_transactional()
}

/// A statement of the apply transaction (Postgres).
fn in_tx(sql: &str) -> DdlStatement {
    DdlStatement::new(sql, Impact::Instant, "k")
}

fn server_error(sqlstate: &str) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("sqlstate", sqlstate)
        .with_detail("server says no")
}

fn opts(lock_mode: LockMode) -> DdlOptions {
    DdlOptions {
        server: ServerVersion {
            product: SqlProduct::MySql,
            major: 8,
            minor: 0,
            patch: 36,
        },
        lock_mode,
        lock_timeout_secs: 5,
        statement_timeout_secs: None,
    }
}

fn mysql_fake() -> FakeDriver {
    FakeDriver::new().with_server("MySQL", "8.0.36")
}

fn pg_fake() -> FakeDriver {
    FakeDriver::new()
        .with_server("PostgreSQL", "16.4")
        .with_transactional_ddl(true)
}

/// Opens a connection with `cfg` on a harness over `fake`.
async fn open(fake: FakeDriver, cfg: &ConnectionConfig) -> (H, Arc<OpenConnection>) {
    let h = harness_with(fake, None);
    h.open(cfg).await;
    let conn = h.engine.connection(cfg.id).unwrap();
    (h, conn)
}

async fn open_mysql(fake: FakeDriver) -> (H, Arc<OpenConnection>) {
    open(
        fake,
        &config(DataSourceKind::MySql, Environment::Dev, false),
    )
    .await
}

async fn execute(h: &H, conn: &OpenConnection, statements: &[DdlStatement]) -> DdlApplyReport {
    h.engine
        .execute_ddl(conn, Some("shop"), statements, &opts(LockMode::Safe))
        .await
        .unwrap()
}

fn failure(report: &DdlApplyReport) -> &DdlFailureView {
    report.failure.as_ref().expect("a failure")
}

// ------------------------------------------------------------------ gate

#[test]
fn segments_split_around_non_transactional() {
    let statements = [in_tx("a"), in_tx("b"), alone("c"), in_tx("d")];
    let got: Vec<(std::ops::Range<usize>, bool)> = segments(&statements)
        .into_iter()
        .map(|s| (s.range, s.transactional))
        .collect();
    assert_eq!(got, [(0..2, true), (2..3, false), (3..4, true)]);
    // Two statements run alone are two segments.
    assert_eq!(segments(&[alone("a"), alone("b")]).len(), 2);
    assert!(segments(&[]).is_empty());
}

#[test]
fn ddl_gate_upgrades_data_loss_and_attaches_info() {
    let s = alone("ALTER TABLE t DROP COLUMN c")
        .data_loss()
        .param("column", "c");
    let gate = ddl_gate(
        std::slice::from_ref(&s),
        SqlFlavor::MySql,
        mysql_lexer(),
        Environment::Dev,
        false,
        "shop.t",
    );
    let Gate::Confirm(items) = gate else {
        panic!("a data-loss statement confirms in Dev")
    };
    let [item] = items.as_slice() else {
        panic!("{items:?}")
    };
    assert_eq!(
        item.reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::DataLoss {
                object: "shop.t".into()
            }
        }
    );
    assert_eq!(item.type_name, None);
    let info = item.ddl.as_ref().expect("a DDL item");
    assert!(info.data_loss);
    assert_eq!(info.impact, Impact::Instant);
    assert_eq!(info.explain_key, "k");
    assert_eq!(info.params["column"], "c");

    // Without data loss, Dev lets DDL through; Prod confirms it, with info.
    let plain = alone("ALTER TABLE t ADD COLUMN d int");
    let gate = |env| {
        ddl_gate(
            std::slice::from_ref(&plain),
            SqlFlavor::MySql,
            mysql_lexer(),
            env,
            false,
            "shop.t",
        )
    };
    assert!(matches!(gate(Environment::Dev), Gate::Allow));
    let Gate::Confirm(items) = gate(Environment::Prod) else {
        panic!("Prod confirms DDL")
    };
    assert_eq!(items[0].reason, ConfirmReasonView::ProdWrite);
    assert!(items[0].ddl.as_ref().is_some_and(|i| !i.data_loss));
}

#[test]
fn ddl_gate_drop_table_on_prod_types_name() {
    let s = alone("DROP TABLE orders").data_loss();
    let gate = ddl_gate(
        std::slice::from_ref(&s),
        SqlFlavor::MySql,
        mysql_lexer(),
        Environment::Prod,
        false,
        "shop.orders",
    );
    let Gate::Confirm(items) = gate else {
        panic!("DROP TABLE confirms")
    };
    assert_eq!(items[0].type_name.as_deref(), Some("orders"));
    // The classifier's own danger wins over the data-loss label.
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::DropTable {
                name: "orders".into()
            }
        }
    );
}

#[test]
fn lock_blocked_counts_statements_needing_the_lock() {
    let statements = [
        alone("a").requires_lock(),
        alone("b"),
        alone("c").requires_lock(),
    ];
    assert_eq!(lock_blocked(&statements, LockMode::Safe), Some(2));
    assert_eq!(lock_blocked(&statements, LockMode::AllowLocking), None);
    assert_eq!(lock_blocked(&[alone("b")], LockMode::Safe), None);
}

/// `gated_ddl` over `statements` whose `run` counts its calls.
async fn gated(
    h: &H,
    conn: &OpenConnection,
    statements: &[DdlStatement],
    lock_mode: LockMode,
    token: Option<String>,
    runs: &AtomicUsize,
) -> GatedOutcome<u32> {
    h.engine
        .gated_ddl(
            conn,
            "table_design",
            &"shop.t",
            statements,
            lock_mode,
            mysql_lexer(),
            "shop.t",
            token,
            async {
                runs.fetch_add(1, Ordering::SeqCst);
                Ok(7)
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn lock_required_blocks_before_confirmation() {
    let cfg = config(DataSourceKind::MySql, Environment::Prod, false);
    let (h, conn) = open(mysql_fake(), &cfg).await;
    let runs = AtomicUsize::new(0);
    let statements = [
        alone("ALTER TABLE t ADD COLUMN a int"),
        alone("ALTER TABLE t MODIFY b bigint").requires_lock(),
    ];
    let out = gated(&h, &conn, &statements, LockMode::Safe, None, &runs).await;
    assert_eq!(
        out,
        GatedOutcome::Blocked {
            code: codes::DDL_LOCK_REQUIRED.into()
        }
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert!(h.fake.executed().is_empty());
    assert_eq!(conn.take_op_confirm(), None, "no token pending");

    // "Run with lock": Prod confirms, then runs once with the token.
    let out = gated(&h, &conn, &statements, LockMode::AllowLocking, None, &runs).await;
    let GatedOutcome::NeedsConfirmation { token, items } = out else {
        panic!("{out:?}")
    };
    assert_eq!(items.len(), 2);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    // The token confirms these statements in this lock mode only.
    let out = gated(
        &h,
        &conn,
        &statements[..1],
        LockMode::AllowLocking,
        Some(token),
        &runs,
    )
    .await;
    let GatedOutcome::NeedsConfirmation { .. } = out else {
        panic!("{out:?}")
    };
    let out = gated(&h, &conn, &statements[..1], LockMode::Safe, None, &runs).await;
    let GatedOutcome::NeedsConfirmation { token, .. } = out else {
        panic!("{out:?}")
    };
    let out = gated(
        &h,
        &conn,
        &statements[..1],
        LockMode::AllowLocking,
        Some(token),
        &runs,
    )
    .await;
    let GatedOutcome::NeedsConfirmation { .. } = out else {
        panic!("a Safe token does not confirm a run with lock: {out:?}")
    };
    let out = gated(&h, &conn, &statements, LockMode::AllowLocking, None, &runs).await;
    let GatedOutcome::NeedsConfirmation { token, .. } = out else {
        panic!("{out:?}")
    };
    let out = gated(
        &h,
        &conn,
        &statements,
        LockMode::AllowLocking,
        Some(token),
        &runs,
    )
    .await;
    assert_eq!(out, GatedOutcome::Done { value: 7 });
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn read_only_blocks_ddl() {
    let cfg = config(DataSourceKind::MySql, Environment::Dev, true);
    let (h, conn) = open(mysql_fake(), &cfg).await;
    let runs = AtomicUsize::new(0);
    let statements = [alone("ALTER TABLE t ADD COLUMN a int")];
    let out = gated(&h, &conn, &statements, LockMode::Safe, None, &runs).await;
    assert_eq!(
        out,
        GatedOutcome::Blocked {
            code: codes::SAFETY_READ_ONLY_BLOCKED.into()
        }
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert!(h.fake.executed().is_empty());
}

// -------------------------------------------------------------- executor

#[tokio::test]
async fn mysql_like_stops_at_first_error_and_reports() {
    let (h, conn) = open_mysql(mysql_fake()).await;
    h.fake.fail_statement("B", server_error("HY000"));
    let report = execute(&h, &conn, &[alone("A"), alone("B"), alone("C")]).await;
    assert_eq!((report.executed, report.total), (1, 3));
    let f = failure(&report);
    assert_eq!(f.statement_index, 1);
    assert_eq!(f.error.code, codes::DB_SERVER_ERROR);
    assert!(!f.retry_with_lock);
    assert_eq!(f.original_ddl, None);
    assert_eq!(h.fake.executed(), ["A", "B"], "C never sent");
    assert!(h.fake.transactions().is_empty());
    // A known failure: Task 10 fills the applied log.
    assert_eq!(report.applied, Some(Vec::new()));
    // A dedicated session in the asked database, with the connection's
    // read-only flag.
    let sessions = h.fake.sessions_opened();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].database.as_deref(), Some("shop"));
    assert!(!sessions[0].read_only);
}

#[tokio::test]
async fn all_statements_run_in_order() {
    let (h, conn) = open_mysql(mysql_fake()).await;
    let report = execute(&h, &conn, &[alone("A"), alone("B")]).await;
    assert_eq!((report.executed, report.total), (2, 2));
    assert_eq!(report.failure, None);
    assert!(report.warnings.is_empty());
    assert_eq!(report.applied, Some(Vec::new()));
    assert_eq!(h.fake.executed(), ["A", "B"]);
}

#[tokio::test]
async fn transactional_segment_rolls_back() {
    let (h, conn) = open_mysql(pg_fake()).await;
    h.fake.fail_statement("B", server_error("23505"));
    let report = execute(&h, &conn, &[in_tx("A"), in_tx("B")]).await;
    assert_eq!((report.executed, report.total), (0, 2));
    assert_eq!(failure(&report).statement_index, 1);
    assert_eq!(h.fake.transactions(), [TxEvent::Begin, TxEvent::Rollback]);
    assert_eq!(report.applied, Some(Vec::new()));
}

#[tokio::test]
async fn transactional_then_concurrent_statements() {
    let (h, conn) = open_mysql(pg_fake()).await;
    let statements = [in_tx("A"), in_tx("B"), alone("C")];
    let report = execute(&h, &conn, &statements).await;
    assert_eq!((report.executed, report.failure.is_none()), (3, true));
    assert_eq!(h.fake.executed(), ["A", "B", "C"]);
    assert_eq!(h.fake.transactions(), [TxEvent::Begin, TxEvent::Commit]);

    // A failure after the committed transaction keeps it counted.
    let (h, conn) = open_mysql(pg_fake()).await;
    h.fake.fail_statement("C", server_error("XX000"));
    let report = execute(&h, &conn, &statements).await;
    assert_eq!(report.executed, 2);
    assert_eq!(failure(&report).statement_index, 2);
    assert_eq!(h.fake.transactions(), [TxEvent::Begin, TxEvent::Commit]);
}

#[tokio::test]
async fn transactional_statements_run_alone_without_transactional_ddl() {
    let (h, conn) = open_mysql(mysql_fake()).await;
    let report = execute(&h, &conn, &[in_tx("A"), in_tx("B")]).await;
    assert_eq!(report.executed, 2);
    assert!(h.fake.transactions().is_empty());
}

#[tokio::test]
async fn algorithm_refusal_offers_retry_with_lock() {
    let (h, conn) = open_mysql(mysql_fake()).await;
    h.fake.fail_statement(
        "B",
        NcError::new(FAKE_ALGORITHM).with_detail("ALGORITHM=INSTANT is not supported"),
    );
    let report = execute(&h, &conn, &[alone("A"), alone("B")]).await;
    let f = failure(&report);
    assert_eq!(f.error.code, codes::DDL_ALGORITHM_UNSUPPORTED);
    assert_eq!(f.error.params["statement"], "2");
    assert_eq!(
        f.error.detail.as_deref(),
        Some("ALGORITHM=INSTANT is not supported")
    );
    assert!(f.retry_with_lock);
    assert_eq!(report.executed, 1);
}

#[tokio::test]
async fn lock_timeout_maps_to_table_busy() {
    let (h, conn) = open_mysql(mysql_fake()).await;
    h.fake.fail_statement("A", NcError::new(FAKE_LOCK_TIMEOUT));
    let report = execute(&h, &conn, &[alone("A")]).await;
    let f = failure(&report);
    assert_eq!(f.error.code, codes::DDL_TABLE_BUSY);
    assert_eq!(f.error.params["secs"], "5");
    assert_eq!(f.error.params["statement"], "1");
    assert!(!f.retry_with_lock);
    assert_eq!(report.executed, 0);
}

#[tokio::test]
async fn failed_statement_runs_its_cleanup() {
    let (h, conn) = open_mysql(pg_fake()).await;
    let create = alone("CREATE INDEX CONCURRENTLY ix ON t (a)")
        .param("index", "ix")
        .cleanup("DROP INDEX CONCURRENTLY IF EXISTS ix");
    h.fake.fail_statement(&create.sql, server_error("23505"));
    let report = execute(&h, &conn, &[create.clone(), alone("never")]).await;
    assert_eq!(
        h.fake.executed(),
        [create.sql.as_str(), "DROP INDEX CONCURRENTLY IF EXISTS ix"]
    );
    let f = failure(&report);
    assert_eq!(f.error.code, codes::DDL_CONCURRENT_INDEX_FAILED);
    assert_eq!(f.error.params["index"], "ix");
    assert_eq!(f.error.detail.as_deref(), Some("server says no"));
    assert!(report.warnings.is_empty());

    // A cleanup that fails too is reported as a warning, and the server
    // error stays (the invalid index may still be there).
    let (h, conn) = open_mysql(pg_fake()).await;
    h.fake.fail_statement(&create.sql, server_error("23505"));
    h.fake.fail_statement(
        "DROP INDEX CONCURRENTLY IF EXISTS ix",
        server_error("55P03"),
    );
    let report = execute(&h, &conn, std::slice::from_ref(&create)).await;
    let f = failure(&report);
    assert_eq!(f.error.code, codes::DB_SERVER_ERROR);
    assert_eq!(f.error.params["sqlstate"], "23505");
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(report.warnings[0].params["sqlstate"], "55P03");
}

#[tokio::test]
async fn failed_cleanup_statement_without_index_keeps_server_error() {
    let (h, conn) = open_mysql(pg_fake()).await;
    let validate = alone("ALTER TABLE t VALIDATE CONSTRAINT fk")
        .cleanup("ALTER TABLE t DROP CONSTRAINT IF EXISTS fk");
    h.fake.fail_statement(&validate.sql, server_error("23503"));
    let report = execute(&h, &conn, std::slice::from_ref(&validate)).await;
    assert_eq!(
        h.fake.executed(),
        [
            validate.sql.as_str(),
            "ALTER TABLE t DROP CONSTRAINT IF EXISTS fk"
        ]
    );
    let f = failure(&report);
    assert_eq!(f.error.code, codes::DB_SERVER_ERROR);
    assert_eq!(f.error.params["sqlstate"], "23503");
}

#[tokio::test]
async fn cleanup_skipped_when_the_name_exists() {
    for sqlstate in ["42P07", "42710"] {
        let (h, conn) = open_mysql(pg_fake()).await;
        let create = alone("CREATE INDEX CONCURRENTLY ix ON t (a)")
            .param("index", "ix")
            .cleanup("DROP INDEX CONCURRENTLY IF EXISTS ix");
        h.fake.fail_statement(&create.sql, server_error(sqlstate));
        let report = execute(&h, &conn, std::slice::from_ref(&create)).await;
        // The other object of that name is left alone.
        assert_eq!(h.fake.executed(), [create.sql.as_str()], "{sqlstate}");
        let f = failure(&report);
        assert_eq!(f.error.code, codes::DB_SERVER_ERROR, "{sqlstate}");
        assert_eq!(f.error.params["sqlstate"], sqlstate);
    }
}

#[tokio::test]
async fn unblocking_statements_run_without_lock_timeout() {
    let (h, conn) = open_mysql(pg_fake()).await;
    let validate = alone("ALTER TABLE t VALIDATE CONSTRAINT fk")
        .no_lock_timeout()
        .cleanup("ALTER TABLE t DROP CONSTRAINT IF EXISTS fk");
    let create = alone("CREATE INDEX CONCURRENTLY ix ON t (a)")
        .no_lock_timeout()
        .param("index", "ix")
        .cleanup("DROP INDEX CONCURRENTLY IF EXISTS ix");
    let statements = [in_tx("A"), validate.clone(), create.clone()];
    let report = execute(&h, &conn, &statements).await;
    assert_eq!(report.executed, 3);
    // Restored after each one that has statements after it.
    assert_eq!(
        h.fake.executed(),
        [
            "A",
            "SET lock_timeout = 0",
            validate.sql.as_str(),
            "SET lock_timeout = '5s'",
            "SET lock_timeout = 0",
            create.sql.as_str(),
        ]
    );

    // A failure restores the lock timeout before the cleanup, which may
    // block writers.
    let (h, conn) = open_mysql(pg_fake()).await;
    h.fake.fail_statement(&validate.sql, server_error("23503"));
    let report = execute(&h, &conn, std::slice::from_ref(&validate)).await;
    assert_eq!(
        h.fake.executed(),
        [
            "SET lock_timeout = 0",
            validate.sql.as_str(),
            "SET lock_timeout = '5s'",
            "ALTER TABLE t DROP CONSTRAINT IF EXISTS fk",
        ]
    );
    assert_eq!(failure(&report).statement_index, 0);

    // A failed restore stops before the next statement, which never runs.
    let (h, conn) = open_mysql(pg_fake()).await;
    h.fake
        .fail_statement("SET lock_timeout = '5s'", server_error("XX000"));
    let report = execute(&h, &conn, &[validate.clone(), alone("B")]).await;
    assert_eq!(report.executed, 1);
    assert_eq!(failure(&report).statement_index, 1);
    assert!(!h.fake.executed().contains(&"B".to_owned()));
}

#[tokio::test]
async fn setup_statements_run_first() {
    let fake = mysql_fake().with_ddl_setup(vec!["SET fake_lock_timeout = 5".into()]);
    let (h, conn) = open_mysql(fake).await;
    let report = execute(&h, &conn, &[alone("A")]).await;
    assert_eq!(report.executed, 1);
    assert_eq!(h.fake.executed(), ["SET fake_lock_timeout = 5", "A"]);

    // A setup failure is an error: no statement runs.
    let fake = mysql_fake().with_ddl_setup(vec!["SET fake_lock_timeout = 5".into()]);
    let (h, conn) = open_mysql(fake).await;
    h.fake
        .fail_statement("SET fake_lock_timeout = 5", server_error("HY000"));
    let e = h
        .engine
        .execute_ddl(&conn, None, &[alone("A")], &opts(LockMode::Safe))
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DB_SERVER_ERROR);
    assert_eq!(h.fake.executed(), ["SET fake_lock_timeout = 5"]);
}

/// A connection whose query timeout is 1 s.
async fn open_with_timeout(fake: FakeDriver) -> (H, Arc<OpenConnection>) {
    let mut cfg = config(DataSourceKind::MySql, Environment::Dev, false);
    cfg.timeouts.query_secs = Some(1);
    open(fake, &cfg).await
}

#[tokio::test(start_paused = true)]
async fn timed_out_statement_is_cancelled_and_outcome_unknown() {
    let (h, conn) = open_with_timeout(mysql_fake()).await;
    h.fake.slow_execute(Duration::from_secs(60));
    let report = execute(&h, &conn, &[alone("A"), alone("B")]).await;
    let f = failure(&report);
    // Cancelled on the server within the grace period, but whether the
    // ALTER finished first is unknown.
    assert_eq!(f.error.code, codes::RUN_TIMEOUT);
    assert_eq!(f.statement_index, 0);
    assert_eq!(report.executed, 0);
    assert_eq!(report.applied, None);
    assert_eq!(h.fake.executed(), ["A"]);
}

#[tokio::test(start_paused = true)]
async fn statement_that_cannot_be_stopped_is_abandoned() {
    let (h, conn) = open_with_timeout(pg_fake()).await;
    h.fake.slow_execute(Duration::from_secs(60)).ignore_cancel();
    let create = alone("CREATE INDEX CONCURRENTLY ix ON t (a)")
        .param("index", "ix")
        .cleanup("DROP INDEX CONCURRENTLY IF EXISTS ix");
    let report = execute(&h, &conn, &[create.clone(), alone("B")]).await;
    let f = failure(&report);
    assert_eq!(f.error.code, codes::RUN_TIMEOUT);
    assert_eq!(f.error.params["outcome_unknown"], "true");
    assert_eq!(report.applied, None);
    // The session is given up: no cleanup, nothing after.
    assert_eq!(h.fake.executed(), [create.sql.as_str()]);
}

#[tokio::test]
async fn lost_connection_makes_outcome_unknown() {
    let (h, conn) = open_mysql(mysql_fake()).await;
    h.fake.drop_connection_after(1);
    let report = execute(&h, &conn, &[alone("A"), alone("B"), alone("C")]).await;
    assert_eq!(report.executed, 1);
    let f = failure(&report);
    assert_eq!(f.statement_index, 1);
    assert_eq!(f.error.code, codes::SESSION_CONNECTION_LOST);
    assert_eq!(report.applied, None);
    assert_eq!(h.fake.executed(), ["A"]);
}

#[tokio::test]
async fn ddl_options_read_server_and_settings() {
    let fake = FakeDriver::new().with_server("PostgreSQL", "16.4");
    let mut cfg = config(DataSourceKind::MySql, Environment::Dev, false);
    cfg.timeouts.query_secs = Some(30);
    let (h, conn) = open(fake, &cfg).await;
    let o = h
        .engine
        .ddl_options(&h.ctx, &conn, LockMode::AllowLocking)
        .await
        .unwrap();
    assert_eq!(o.server.product, SqlProduct::Postgres);
    assert_eq!((o.server.major, o.server.minor), (16, 4));
    assert_eq!(o.lock_mode, LockMode::AllowLocking);
    assert_eq!(o.lock_timeout_secs, 5);
    assert_eq!(o.statement_timeout_secs, Some(30));

    ProfileSettingsRepo::set_ddl_lock_timeout_secs(&h.ctx.profile.db, 42).unwrap();
    let o = h
        .engine
        .ddl_options(&h.ctx, &conn, LockMode::Safe)
        .await
        .unwrap();
    assert_eq!(o.lock_timeout_secs, 42);

    // The fake's default server cannot be read.
    let (h, conn) = open_mysql(FakeDriver::new()).await;
    let e = h
        .engine
        .ddl_options(&h.ctx, &conn, LockMode::Safe)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DB_SERVER_ERROR);
}

#[test]
fn apply_report_ipc_shape() {
    let report = DdlApplyReport {
        executed: 1,
        total: 2,
        failure: Some(DdlFailureView {
            statement_index: 1,
            error: IpcError::from(NcError::new(codes::DDL_TABLE_BUSY).with_param("secs", 5)),
            retry_with_lock: false,
            original_ddl: None,
        }),
        warnings: Vec::new(),
        applied: None,
    };
    assert_eq!(
        serde_json::to_value(&report).unwrap(),
        serde_json::json!({
            "executed": 1, "total": 2,
            "failure": {
                "statement_index": 1,
                "error": {"code": "ddl.table_busy", "params": {"secs": "5"}, "detail": null},
                "retry_with_lock": false, "original_ddl": null
            },
            "warnings": [], "applied": null
        })
    );
}

// ------------------------------------------- token and execution bound

#[tokio::test]
async fn token_binds_every_statement_label() {
    let cfg = config(DataSourceKind::MySql, Environment::Prod, false);
    let (h, conn) = open(mysql_fake(), &cfg).await;
    let runs = AtomicUsize::new(0);
    let shown = [alone("ALTER TABLE t ADD COLUMN a int")];
    let out = gated(&h, &conn, &shown, LockMode::Safe, None, &runs).await;
    let GatedOutcome::NeedsConfirmation { token, .. } = out else {
        panic!("{out:?}")
    };
    // Same SQL, other labels: the token does not confirm it.
    let mut other = shown.clone();
    other[0].changes = vec![1];
    let out = gated(&h, &conn, &other, LockMode::Safe, Some(token), &runs).await;
    assert!(
        matches!(out, GatedOutcome::NeedsConfirmation { .. }),
        "{out:?}"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn execute_refuses_lock_statements_in_safe_mode() {
    let (h, conn) = open_mysql(mysql_fake()).await;
    let statements = [alone("A"), alone("B").requires_lock()];
    let e = h
        .engine
        .execute_ddl(&conn, Some("shop"), &statements, &opts(LockMode::Safe))
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_LOCK_REQUIRED);
    assert!(h.fake.executed().is_empty());
    assert!(h.fake.sessions_opened().is_empty(), "no session opened");
    let report = h
        .engine
        .execute_ddl(
            &conn,
            Some("shop"),
            &statements,
            &opts(LockMode::AllowLocking),
        )
        .await
        .unwrap();
    assert_eq!(report.executed, 2);
}
