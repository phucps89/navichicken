//! `run_script` and the result commands, against `FakeDriver`. The harness
//! is shared with the table data tests (`engine::data`).

use super::*;
use crate::commands::profile::{self, NewProtectionInput};
use crate::commands::testutil::state;
use crate::engine::EngineCtx;
use crate::engine::host_keys::tests::FakeVerifierSink;
use crate::engine::{ConnectionStatus, StatusSink};
use crate::state::AppState;
use nc_core::document::{DocTarget, DocWrite};
use nc_core::kv::{KvBytes, KvOp, KvReply};
use nc_core::{
    AuthConfig, AuthMethod, ColumnInfo, ConnectionConfig, DataSourceKind, Endpoint, Environment,
    SecretKind, Timeouts, TlsConfig, Value, codes,
};
use nc_profile::{ConnectionRepo, HistoryRepo, ProfileSettingsRepo};
use nc_testkit::{FakeDocs, FakeDriver, FakeKv, TxEvent};
use secrecy::SecretString;
use std::time::Duration;

pub(crate) struct NoStatus;

impl StatusSink for NoStatus {
    fn connection_status(&self, _event: ConnectionStatus) {}
}

pub(crate) struct H {
    _dir: tempfile::TempDir,
    _st: AppState,
    pub(crate) fake: FakeDriver,
    pub(crate) engine: Engine,
    pub(crate) ctx: EngineCtx,
}

pub(crate) fn harness_with(fake: FakeDriver, limits: Option<(usize, usize)>) -> H {
    harness_on(fake, limits, |_| {})
}

/// [`harness_with`], with more drivers registered by `extra`.
fn harness_on(
    fake: FakeDriver,
    limits: Option<(usize, usize)>,
    extra: impl FnOnce(&mut nc_core::DriverRegistry),
) -> H {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
    profile::open(&st, meta.id, None).unwrap();
    let mut registry = nc_core::DriverRegistry::new();
    registry.register(Arc::new(fake.clone()));
    extra(&mut registry);
    let mut engine = Engine::new(Arc::new(FakeVerifierSink::default()), Arc::new(NoStatus));
    if let Some((rows, bytes)) = limits {
        engine = engine.with_result_limits(rows, bytes);
    }
    let ctx = engine.context(
        profile::current(&st).unwrap(),
        registry,
        Arc::new(Vec::new()),
    );
    H {
        _dir: dir,
        _st: st,
        fake,
        engine,
        ctx,
    }
}

pub(crate) fn harness() -> H {
    harness_with(
        FakeDriver::new().with_table(users(), user_cols(), user_rows()),
        None,
    )
}

pub(crate) fn users() -> TableRef {
    TableRef {
        database: "shop".into(),
        schema: None,
        name: "users".into(),
    }
}

pub(crate) fn col(name: &str, ordinal: u32, pk: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        db_type: "TEXT".into(),
        nullable: !pk,
        default: None,
        is_primary_key: pk,
        ordinal,
    }
}

pub(crate) fn user_cols() -> Vec<ColumnInfo> {
    vec![
        col("id", 1, true),
        col("name", 2, false),
        col("email", 3, false),
    ]
}

pub(crate) fn user_rows() -> Vec<Vec<Value>> {
    (1..=3)
        .map(|i| {
            vec![
                Value::Int(i),
                Value::Text(format!("user {i}")),
                Value::Text(format!("u{i}@example.com")),
            ]
        })
        .collect()
}

pub(crate) fn config(
    kind: DataSourceKind,
    environment: Environment,
    read_only: bool,
) -> ConnectionConfig {
    ConnectionConfig {
        id: nc_core::ConnectionId::new(),
        name: "fake".into(),
        kind,
        group_id: None,
        environment,
        read_only,
        endpoint: Endpoint::Tcp {
            host: "db.internal".into(),
            port: 3306,
        },
        auth: AuthConfig {
            username: Some("app".into()),
            method: AuthMethod::Password,
        },
        default_database: None,
        tls: TlsConfig::default(),
        ssh: None,
        timeouts: Timeouts::default(),
        options: Default::default(),
    }
}

impl H {
    /// Saves `cfg` and opens the connection.
    pub(crate) async fn open(&self, cfg: &ConnectionConfig) {
        ConnectionRepo::save_with_secrets(
            &self.ctx.profile.db,
            cfg,
            &[(
                SecretKind::DbPassword,
                Some(SecretString::from("pw".to_owned())),
            )],
        )
        .unwrap();
        self.engine.open(&self.ctx, cfg.id).await.unwrap();
    }

    pub(crate) async fn session_for(&self, cfg: &ConnectionConfig) -> SessionId {
        self.open(cfg).await;
        self.engine.open_editor_session(cfg.id, None).await.unwrap()
    }

    /// A session on a MySQL connection with these settings.
    pub(crate) async fn session(&self, environment: Environment, read_only: bool) -> SessionId {
        self.session_for(&config(DataSourceKind::MySql, environment, read_only))
            .await
    }

    async fn run_with(
        &self,
        sid: SessionId,
        script: &str,
        mode: RunMode,
        token: Option<String>,
    ) -> NcResult<(RunOutcome, Vec<RunEvent>)> {
        let mut events = Vec::new();
        let out = self
            .engine
            .run_script(&self.ctx, sid, script.to_owned(), mode, token, &mut |e| {
                events.push(e)
            })
            .await?;
        Ok((out, events))
    }

    pub(crate) async fn run(&self, sid: SessionId, script: &str) -> RunOutcome {
        self.run_with(sid, script, RunMode::All, None)
            .await
            .unwrap()
            .0
    }

    pub(crate) fn history(&self) -> Vec<nc_profile::HistoryEntry> {
        let mut h = HistoryRepo::search(&self.ctx.profile.db, "", 100, None).unwrap();
        h.reverse();
        h
    }
}

/// Every statement's views, in order.
pub(crate) fn completed_all(out: RunOutcome) -> Vec<StatementResults> {
    match out {
        RunOutcome::Completed { statements, .. } => {
            for (i, s) in statements.iter().enumerate() {
                assert_eq!(s.index as usize, i);
                assert!(!s.results.is_empty());
            }
            statements
        }
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// The one view of each statement (for statements with a single result).
pub(crate) fn completed(out: RunOutcome) -> Vec<StatementResultView> {
    completed_all(out)
        .into_iter()
        .map(|mut s| {
            assert_eq!(s.results.len(), 1, "statement {}: {:?}", s.index, s.results);
            s.results.remove(0)
        })
        .collect()
}

pub(crate) fn token_of(out: &RunOutcome) -> (String, Vec<ConfirmItem>) {
    match out {
        RunOutcome::NeedsConfirmation { token, items } => (token.clone(), items.clone()),
        other => panic!("expected NeedsConfirmation, got {other:?}"),
    }
}

fn error_code(view: &StatementResultView) -> Option<&str> {
    match view {
        StatementResultView::Error { error, .. } => Some(&error.code),
        _ => None,
    }
}

pub(crate) fn rows_view(
    view: &StatementResultView,
) -> (ResultId, &[Vec<IpcValue>], u64, bool, bool) {
    match view {
        StatementResultView::Rows {
            result_id,
            first_page,
            total_buffered,
            has_more,
            truncated,
            ..
        } => (
            *result_id,
            first_page,
            *total_buffered,
            *has_more,
            *truncated,
        ),
        other => panic!("expected Rows, got {other:?}"),
    }
}

fn editable(view: &StatementResultView) -> (Option<TableRef>, Vec<Option<String>>) {
    match view {
        StatementResultView::Rows {
            editable_table,
            source_columns,
            ..
        } => (editable_table.clone(), source_columns.clone()),
        other => panic!("expected Rows, got {other:?}"),
    }
}

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

const NO_BACKSLASH_ESCAPES: LexerMode = LexerMode {
    backslash_escapes: false,
    ansi_quotes: false,
};
const ANSI_QUOTES: LexerMode = LexerMode {
    backslash_escapes: true,
    ansi_quotes: true,
};
const PG_SCS_OFF: LexerMode = LexerMode {
    backslash_escapes: true,
    ansi_quotes: false,
};

// ------------------------------------------------------------ statement choice

#[tokio::test]
async fn run_all_executes_every_statement_in_order() {
    let h = harness();
    h.fake.write_result(2, Some(41));
    let sid = h.session(Environment::Dev, false).await;
    let script = "SELECT * FROM users;\nINSERT INTO t VALUES (1), (2);\n-- done\nSELECT 1";
    let (out, events) = h.run_with(sid, script, RunMode::All, None).await.unwrap();
    assert_eq!(
        h.fake.executed(),
        [
            "SELECT * FROM users",
            "INSERT INTO t VALUES (1), (2)",
            "SELECT 1"
        ]
    );
    let results = completed(out);
    assert_eq!(results.len(), 3);
    let (_, page, total, has_more, truncated) = rows_view(&results[0]);
    assert_eq!(page.len(), 3);
    assert_eq!((total, has_more, truncated), (3, false, false));
    assert!(matches!(
        results[1],
        StatementResultView::Affected {
            rows: 2,
            last_insert_id: Some(41),
            ..
        }
    ));
    let kinds: Vec<(u32, bool)> = events
        .iter()
        .map(|e| match e {
            RunEvent::StatementStarted { index } => (*index, false),
            RunEvent::StatementFinished {
                index,
                results: views,
            } => {
                assert_eq!(views, &[results[*index as usize].clone()]);
                (*index, true)
            }
        })
        .collect();
    assert_eq!(
        kinds,
        [
            (0, false),
            (0, true),
            (1, false),
            (1, true),
            (2, false),
            (2, true)
        ]
    );
    // The lexer mode is read from the server for every run, and again after
    // every statement but the last.
    assert_eq!(h.fake.lexer_mode_refreshes(), 3);
    h.run(sid, "SELECT 1").await;
    assert_eq!(h.fake.lexer_mode_refreshes(), 4);
}

#[tokio::test]
async fn run_at_cursor_uses_utf16_offset() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let first = "-- chú thích tiếng Việt 🐔🐔\nSELECT 'đơn hàng 🐔' AS a;";
    let script = format!("{first}\nSELECT 2, '🐔' AS b;\n");
    // Just after the second statement's `SELECT`, counted in UTF-16 units:
    // in bytes that offset lands inside the first statement.
    let cursor = utf16_len(first) + 1 + 3;
    assert!(
        (cursor as usize) < first.len(),
        "the test needs a misleading byte offset"
    );
    h.run_with(
        sid,
        &script,
        RunMode::AtCursor {
            offset_utf16: cursor,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(h.fake.executed(), ["SELECT 2, '🐔' AS b"]);
    // Inside the first statement's string.
    let in_first = utf16_len("-- chú thích tiếng Việt 🐔🐔\nSELECT 'đơn");
    h.run_with(
        sid,
        &script,
        RunMode::AtCursor {
            offset_utf16: in_first,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(h.fake.executed()[1], "SELECT 'đơn hàng 🐔' AS a");
    // Nothing to run.
    let err = h
        .run_with(
            sid,
            "  -- only a comment\n",
            RunMode::AtCursor { offset_utf16: 3 },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_NO_STATEMENT);
    let err = h.run_with(sid, "", RunMode::All, None).await.unwrap_err();
    assert_eq!(err.code, codes::RUN_NO_STATEMENT);
    assert_eq!(h.fake.executed().len(), 2);
}

#[tokio::test]
async fn run_selection_only_runs_selected_text() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let script = "SELECT 'Việt 🐔'; SELECT 2; SELECT 3; SELECT 4";
    let start = utf16_len("SELECT 'Việt 🐔'; ");
    let end = utf16_len("SELECT 'Việt 🐔'; SELECT 2; SELECT 3");
    let (out, _) = h
        .run_with(
            sid,
            script,
            RunMode::Selection {
                start_utf16: start,
                end_utf16: end,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(completed(out).len(), 2);
    assert_eq!(h.fake.executed(), ["SELECT 2", "SELECT 3"]);
    // A reversed selection is the same selection.
    h.run_with(
        sid,
        script,
        RunMode::Selection {
            start_utf16: end,
            end_utf16: start,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(h.fake.executed().len(), 4);
    // An empty selection runs nothing.
    let err = h
        .run_with(
            sid,
            script,
            RunMode::Selection {
                start_utf16: start,
                end_utf16: start,
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_NO_STATEMENT);
}

// ------------------------------------------------------------ safety gate

#[tokio::test]
async fn run_blocked_when_read_only_and_nothing_executed() {
    let h = harness();
    let sid = h.session(Environment::Dev, true).await;
    let out = h
        .run(sid, "SELECT 1; UPDATE t SET a = 1 WHERE id = 1; SELECT 2")
        .await;
    assert_eq!(
        out,
        RunOutcome::Blocked {
            statement_index: 1,
            code: codes::SAFETY_READ_ONLY_BLOCKED.into()
        }
    );
    assert!(h.fake.executed().is_empty(), "{:?}", h.fake.executed());
    // A confirmation token does not get a blocked script through.
    let out = h.run(sid, "DROP TABLE t").await;
    assert!(matches!(out, RunOutcome::Blocked { .. }));
    assert!(h.history().is_empty());
}

/// Ways to lift the server-side read-only guard are blocked client-side.
#[tokio::test]
async fn read_only_guard_cannot_be_lifted() {
    let h = harness_with(FakeDriver::new().with_kind(DataSourceKind::Postgres), None);
    let pg = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Dev, true))
        .await;
    for sql in [
        "SET default_transaction_read_only = off",
        "RESET ALL",
        "BEGIN READ WRITE",
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
        "SET SESSION TRANSACTION READ WRITE",
        "SELECT set_config('default_transaction_read_only','off',false)",
    ] {
        let out = h.run(pg, sql).await;
        assert!(
            matches!(out, RunOutcome::Blocked { statement_index: 0, ref code } if code == codes::SAFETY_READ_ONLY_BLOCKED),
            "{sql}: {out:?}"
        );
    }
    assert!(h.fake.executed().is_empty());
}

#[tokio::test]
async fn run_needs_confirmation_on_prod_write_then_runs_with_token() {
    let h = harness();
    let sid = h.session(Environment::Prod, false).await;
    let script = "SELECT 1; INSERT INTO t VALUES (1)";
    let (out, events) = h.run_with(sid, script, RunMode::All, None).await.unwrap();
    let (token, items) = token_of(&out);
    assert!(events.is_empty());
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        items,
        [ConfirmItem {
            statement_index: 1,
            sql_preview: "INSERT INTO t VALUES (1)".into(),
            reason: ConfirmReasonView::ProdWrite,
            type_name: None,
            ddl: None,
        }]
    );
    assert!(h.fake.executed().is_empty());
    let (out, _) = h
        .run_with(sid, script, RunMode::All, Some(token))
        .await
        .unwrap();
    assert_eq!(completed(out).len(), 2);
    assert_eq!(h.fake.executed(), ["SELECT 1", "INSERT INTO t VALUES (1)"]);

    // Dropping a table on Prod: the name must be typed back.
    let out = h.run(sid, "DROP TABLE `order`").await;
    let (_, items) = token_of(&out);
    assert_eq!(items[0].type_name.as_deref(), Some("order"));
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::DropTable {
                name: "order".into()
            }
        }
    );
    // A long statement is cut to 500 characters in the preview.
    let long = format!("INSERT INTO t VALUES ('{}')", "đ".repeat(600));
    let (_, items) = token_of(&h.run(sid, &long).await);
    assert_eq!(items[0].sql_preview.chars().count(), SQL_PREVIEW_CHARS);
}

#[tokio::test]
async fn dangerous_statement_needs_confirmation_on_dev() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let out = h.run(sid, "DELETE FROM t").await;
    let (token, items) = token_of(&out);
    assert_eq!(items[0].type_name, None, "typing the name is for Prod only");
    assert!(h.fake.executed().is_empty());
    let (out, _) = h
        .run_with(sid, "DELETE FROM t", RunMode::All, Some(token))
        .await
        .unwrap();
    completed(out);
    assert_eq!(h.fake.executed(), ["DELETE FROM t"]);
}

#[tokio::test]
async fn confirmation_token_single_use_and_bound_to_script() {
    let h = harness();
    let sid = h.session(Environment::Prod, false).await;
    let a = "INSERT INTO t VALUES (1)";
    let b = "INSERT INTO t VALUES (2)";
    let (t1, _) = token_of(&h.run(sid, a).await);
    // Another script: the token does not apply; a new one is issued.
    let (out, _) = h
        .run_with(sid, b, RunMode::All, Some(t1.clone()))
        .await
        .unwrap();
    let (tb, _) = token_of(&out);
    assert_ne!(tb, t1);
    // The first token was given up when that run issued another.
    let (out, _) = h
        .run_with(sid, a, RunMode::All, Some(t1.clone()))
        .await
        .unwrap();
    let (t2, _) = token_of(&out);
    assert!(h.fake.executed().is_empty());
    // Another run mode over the same text needs its own confirmation.
    let (out, _) = h
        .run_with(
            sid,
            a,
            RunMode::AtCursor { offset_utf16: 0 },
            Some(t2.clone()),
        )
        .await
        .unwrap();
    let (t3, _) = token_of(&out);
    assert_ne!(t3, t2);
    let (out, _) = h
        .run_with(
            sid,
            a,
            RunMode::AtCursor { offset_utf16: 0 },
            Some(t3.clone()),
        )
        .await
        .unwrap();
    completed(out);
    assert_eq!(h.fake.executed(), [a]);
    // Used once: the same token again asks again.
    let (out, _) = h
        .run_with(sid, a, RunMode::AtCursor { offset_utf16: 0 }, Some(t3))
        .await
        .unwrap();
    token_of(&out);
    assert_eq!(h.fake.executed(), [a]);
    // A token is bound to its session.
    let (t4, _) = token_of(&h.run(sid, a).await);
    let other = h.session(Environment::Prod, false).await;
    let (out, _) = h.run_with(other, a, RunMode::All, Some(t4)).await.unwrap();
    token_of(&out);
    assert_eq!(h.fake.executed(), [a]);
}

#[tokio::test]
async fn token_is_bound_to_the_lexer_mode() {
    let h = harness();
    let sid = h.session(Environment::Prod, false).await;
    let script = "INSERT INTO t VALUES ('\\'')";
    let (token, _) = token_of(&h.run(sid, script).await);
    // The server's sql_mode changed since: confirm again.
    h.fake.set_lexer_mode(NO_BACKSLASH_ESCAPES);
    let (out, _) = h
        .run_with(sid, script, RunMode::All, Some(token))
        .await
        .unwrap();
    token_of(&out);
    assert!(h.fake.executed().is_empty());
}

// ------------------------------------------------------------ lexer mode

#[tokio::test]
async fn hidden_statements_under_mysql_lexer_modes_are_gated() {
    for (mode, script) in [
        (NO_BACKSLASH_ESCAPES, "SELECT '\\'; DELETE FROM t; -- '"),
        (ANSI_QUOTES, "SELECT \"\\\"; DELETE FROM t; -- \""),
    ] {
        let h = harness();
        h.fake.set_lexer_mode(mode);
        // Dev: the hidden DELETE needs confirmation.
        let dev = h.session(Environment::Dev, false).await;
        let (_, items) = token_of(&h.run(dev, script).await);
        assert_eq!(items.len(), 1, "{script}");
        assert_eq!(items[0].statement_index, 1);
        assert_eq!(
            items[0].reason,
            ConfirmReasonView::Dangerous {
                reason: DangerReason::DeleteWithoutWhere { table: "t".into() }
            }
        );
        // Read-only: blocked.
        let ro = h.session(Environment::Dev, true).await;
        assert_eq!(
            h.run(ro, script).await,
            RunOutcome::Blocked {
                statement_index: 1,
                code: codes::SAFETY_READ_ONLY_BLOCKED.into()
            }
        );
        assert!(h.fake.executed().is_empty());
    }
}

#[tokio::test]
async fn hidden_statement_under_pg_scs_off_is_gated() {
    let h = harness_with(FakeDriver::new().with_kind(DataSourceKind::Postgres), None);
    h.fake.set_lexer_mode(PG_SCS_OFF);
    let sid = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Prod, false))
        .await;
    let script = "SELECT '\\''; DROP TABLE t; --'";
    let (_, items) = token_of(&h.run(sid, script).await);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].statement_index, 1);
    assert_eq!(items[0].type_name.as_deref(), Some("t"));
    let ro = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Dev, true))
        .await;
    assert!(matches!(
        h.run(ro, script).await,
        RunOutcome::Blocked {
            statement_index: 1,
            ..
        }
    ));
    assert!(h.fake.executed().is_empty());
}

#[tokio::test]
async fn lexer_mode_change_must_run_alone() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    for script in [
        "SET sql_mode = 'NO_BACKSLASH_ESCAPES'; SELECT '\\'; DELETE FROM t; -- '",
        "SELECT 1; SET SESSION sql_mode = ''; SELECT 2",
        "SET @@sql_mode = 'ANSI_QUOTES'; SELECT 1",
        "/*!40101 SET SQL_MODE='' */; SELECT 1",
        // One DELIMITER span the server runs as several statements: after the
        // SET it would read `'\'` as a whole string and run the DELETE.
        "DELIMITER $$\nSET sql_mode = 'NO_BACKSLASH_ESCAPES'; SELECT '\\'; DELETE FROM t; -- '$$",
        "/*!40101 SET sql_mode = ''; SELECT 1 */",
    ] {
        let err = h
            .run_with(sid, script, RunMode::All, None)
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            codes::RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE,
            "{script}"
        );
    }
    assert!(h.fake.executed().is_empty());
    // As the last (or only) statement it runs; the next run lexes with the new mode.
    h.fake.change_lexer_mode_on(
        "SET sql_mode = 'NO_BACKSLASH_ESCAPES'",
        NO_BACKSLASH_ESCAPES,
    );
    completed(
        h.run(sid, "SELECT 1; SET sql_mode = 'NO_BACKSLASH_ESCAPES'")
            .await,
    );
    // A client charset change is a lexer mode change too (fix round 1).
    let err = h
        .run_with(sid, "SET NAMES utf8mb4; SELECT 1", RunMode::All, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE);
    completed(h.run(sid, "SET NAMES utf8mb4").await);
    let (_, items) = token_of(&h.run(sid, "SELECT '\\'; DELETE FROM t; -- '").await);
    assert_eq!(items[0].statement_index, 1);
}

#[tokio::test]
async fn transaction_end_that_changes_lexer_mode_stops_the_run() {
    let h = harness_with(FakeDriver::new().with_kind(DataSourceKind::Postgres), None);
    let sid = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Dev, false))
        .await;
    // COMMIT ends a `SET LOCAL standard_conforming_strings = off`.
    h.fake.set_lexer_mode(PG_SCS_OFF);
    h.fake.change_lexer_mode_on(
        "COMMIT",
        LexerMode::for_flavor(nc_core::SqlFlavor::Postgres),
    );
    let results = completed(h.run(sid, "COMMIT; SELECT '\\''; SELECT 2").await);
    assert_eq!(h.fake.executed(), ["COMMIT"]);
    assert_eq!(results.len(), 2);
    assert_eq!(error_code(&results[1]), Some(codes::RUN_LEXER_MODE_CHANGED));
    // A transaction end that changes nothing does not stop the run.
    completed(h.run(sid, "COMMIT; SELECT 2").await);
    assert_eq!(h.fake.executed(), ["COMMIT", "COMMIT", "SELECT 2"]);
}

// ------------------------------------------------------------ execution

#[tokio::test]
async fn run_stops_on_error_unless_continue_on_error() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let script = "SELECT 1; SELECT 2; SELECT 3";
    h.fake
        .fail_next_execute(NcError::new(codes::DB_SERVER_ERROR).with_detail("boom"));
    let results = completed(h.run(sid, script).await);
    assert_eq!(results.len(), 1);
    assert_eq!(error_code(&results[0]), Some(codes::DB_SERVER_ERROR));
    assert_eq!(h.fake.executed(), ["SELECT 1"]);

    ProfileSettingsRepo::set_continue_on_error(&h.ctx.profile.db, true).unwrap();
    h.fake
        .fail_next_execute(NcError::new(codes::DB_SERVER_ERROR).with_detail("boom"));
    let results = completed(h.run(sid, script).await);
    assert_eq!(results.len(), 3);
    assert_eq!(error_code(&results[0]), Some(codes::DB_SERVER_ERROR));
    assert_eq!(error_code(&results[1]), None);
    assert_eq!(h.fake.executed().len(), 4);

    // A lost connection always stops the run, and nothing is re-run.
    h.fake.drop_connection_after(0);
    let results = completed(h.run(sid, script).await);
    assert_eq!(results.len(), 1);
    assert_eq!(
        error_code(&results[0]),
        Some(codes::SESSION_CONNECTION_LOST)
    );
    assert_eq!(h.fake.executed().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn run_timeout_cancels_and_reports() {
    let h = harness();
    let mut cfg = config(DataSourceKind::MySql, Environment::Dev, false);
    cfg.timeouts.query_secs = Some(5);
    let sid = h.session_for(&cfg).await;
    h.fake.slow_execute(Duration::from_secs(3600));
    let results = completed(h.run(sid, "SELECT SLEEP(3600); SELECT 2").await);
    assert_eq!(results.len(), 1, "stops after the timeout");
    match &results[0] {
        StatementResultView::Error { error, elapsed_ms } => {
            assert_eq!(error.code, codes::RUN_TIMEOUT);
            assert_eq!(error.params["secs"], "5");
            assert!((5000..6000).contains(elapsed_ms), "{elapsed_ms}");
        }
        other => panic!("{other:?}"),
    }
    // The session is still usable.
    h.fake.slow_execute(Duration::ZERO);
    completed(h.run(sid, "SELECT 2").await);
}

#[tokio::test]
async fn cancel_query_does_not_wait_for_the_running_session() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    h.fake.slow_execute(Duration::from_secs(30));
    let run = h.run(sid, "SELECT SLEEP(30); SELECT 2");
    let cancel = async {
        while h.fake.executed().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::timeout(Duration::from_secs(2), h.engine.cancel_query(sid))
            .await
            .expect("cancel_query must not wait for the session lock")
            .unwrap();
    };
    let (out, ()) = tokio::join!(run, cancel);
    let results = completed(out);
    assert_eq!(results.len(), 1);
    assert_eq!(error_code(&results[0]), Some(codes::QUERY_CANCELED));
    let err = h.engine.cancel_query(SessionId::new()).await.unwrap_err();
    assert_eq!(err.code, codes::SESSION_NOT_FOUND);
}

#[tokio::test]
async fn run_truncates_result_and_flags_truncated() {
    let big = TableRef {
        database: "shop".into(),
        schema: None,
        name: "big".into(),
    };
    let rows: Vec<Vec<Value>> = (0..1200).map(|i| vec![Value::Int(i)]).collect();
    let fake = FakeDriver::new().with_table(big, vec![col("n", 1, true)], rows);
    let h = harness_with(fake, Some((1000, usize::MAX)));
    let sid = h.session(Environment::Dev, false).await;
    let results = completed(h.run(sid, "SELECT * FROM big").await);
    let (id, page, total, has_more, truncated) = rows_view(&results[0]);
    assert_eq!(page.len(), FIRST_PAGE_ROWS);
    assert_eq!(page[0], [IpcValue::Int(0)]);
    assert_eq!((total, has_more, truncated), (1000, true, true));
    let next = h.engine.fetch_page(id, 500, 100).unwrap();
    assert_eq!(next.len(), 100);
    assert_eq!(next[0], [IpcValue::Int(500)]);
    assert_eq!(h.engine.fetch_page(id, 990, 100).unwrap().len(), 10);
    assert!(h.engine.fetch_page(id, 5000, 100).unwrap().is_empty());
    assert_eq!(
        h.engine.fetch_page(id, 0, u32::MAX).unwrap().len(),
        1000,
        "capped at MAX_PAGE_ROWS, here by the buffer"
    );
    // Under the cap: complete, nothing more to page.
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let (_, _, total, has_more, truncated) =
        rows_view(&completed(h.run(sid, "SELECT * FROM users").await)[0]);
    assert_eq!((total, has_more, truncated), (3, false, false));
}

#[tokio::test]
async fn editable_table_set_only_with_full_key() {
    let items = TableRef {
        database: "shop".into(),
        schema: None,
        name: "items".into(),
    };
    let fake = FakeDriver::new()
        .with_table(users(), user_cols(), user_rows())
        .with_table(
            items.clone(),
            vec![col("code", 1, false), col("label", 2, false)],
            vec![vec![Value::Text("a".into()), Value::Text("A".into())]],
        )
        .with_unique_key(&items, &["code"]);
    let h = harness_with(fake, None);
    let sid = h.session(Environment::Dev, false).await;
    let first = |script: &'static str| {
        let h = &h;
        async move { completed(h.run(sid, script).await).remove(0) }
    };
    let (table, sources) = editable(&first("SELECT * FROM users").await);
    assert_eq!(table, Some(users()));
    assert_eq!(
        sources,
        [Some("id".into()), Some("name".into()), Some("email".into())]
    );
    // Aliases are fine: the key is found by source column.
    let (table, sources) = editable(&first("SELECT id AS user_key, name AS n FROM users").await);
    assert_eq!(table, Some(users()));
    assert_eq!(sources, [Some("id".into()), Some("name".into())]);
    // No key column: read-only grid.
    assert_eq!(
        editable(&first("SELECT name, email FROM users").await).0,
        None
    );
    // An expression column: read-only grid.
    assert_eq!(
        editable(&first("SELECT id, 1 + 1 FROM users").await).0,
        None
    );
    // A name that only looks like the key does not count.
    assert_eq!(
        editable(&first("SELECT name AS id, email FROM users").await).0,
        None
    );
    // A unique NOT NULL key works like a primary key.
    assert_eq!(editable(&first("SELECT * FROM items").await).0, Some(items));
    assert_eq!(editable(&first("SELECT label FROM items").await).0, None);
}

#[tokio::test]
async fn history_recorded_per_statement_redacted() {
    let h = harness();
    let sid = h.session(Environment::Prod, false).await;
    let script = "SELECT * FROM users; CREATE USER bob IDENTIFIED BY 'hunter2'";
    let (token, _) = token_of(&h.run(sid, script).await);
    assert!(h.history().is_empty(), "nothing ran yet");
    let (out, _) = h
        .run_with(sid, script, RunMode::All, Some(token.clone()))
        .await
        .unwrap();
    completed(out);
    let history = h.history();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].sql, "SELECT * FROM users");
    assert!(history[0].ok);
    assert_eq!(history[0].rows, Some(3));
    assert!(history[1].sql.starts_with("CREATE USER bob IDENTIFIED BY"));
    assert!(!history[1].sql.contains("hunter2"), "{}", history[1].sql);
    for e in &history {
        assert!(!e.sql.contains(&token));
        assert_eq!(
            e.connection_id,
            Some(h.engine.editor_session(sid).unwrap().lock().await.conn_id)
        );
    }
    // A failed statement is recorded as failed.
    h.fake
        .fail_next_execute(NcError::new(codes::DB_SERVER_ERROR));
    let dev = h.session(Environment::Dev, false).await;
    h.run(dev, "SELECT 9").await;
    let last = h.history().pop().unwrap();
    assert_eq!(
        (last.sql.as_str(), last.ok, last.rows),
        ("SELECT 9", false, None)
    );
    // History switched off: nothing recorded.
    ProfileSettingsRepo::set_history_enabled(&h.ctx.profile.db, false).unwrap();
    h.run(dev, "SELECT 10").await;
    assert_eq!(h.history().len(), 3);
}

#[tokio::test]
async fn use_in_a_script_switches_the_session_database_for_history_and_reopen() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    completed_all(h.run(sid, "USE `other`; SELECT 1").await);
    let history = h.history();
    assert_eq!(history.len(), 2);
    assert_eq!(
        history[0].database, None,
        "USE itself ran before the switch"
    );
    assert_eq!(history[1].database.as_deref(), Some("other"));
    assert_eq!(
        h.engine
            .editor_session(sid)
            .unwrap()
            .lock()
            .await
            .database(),
        Some("other")
    );

    // After the connection is lost, the reopened session uses the database
    // the script switched to, not the one the tab was opened with.
    h.fake.drop_connection_after(0);
    h.run(sid, "SELECT 2").await;
    h.run(sid, "SELECT 3").await;
    let opened = h.fake.sessions_opened();
    assert_eq!(opened.len(), 2);
    assert_eq!(opened[0].database, None);
    assert_eq!(opened[1].database.as_deref(), Some("other"));
    assert_eq!(
        h.history().last().unwrap().database.as_deref(),
        Some("other")
    );
}

#[tokio::test]
async fn manual_tx_begins_and_commit_rollback() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let state = h.engine.session_state(sid).await.unwrap();
    assert_eq!(
        state,
        SessionStateView {
            in_transaction: false,
            manual_tx: false,
            database: None
        }
    );
    h.engine.set_manual_transaction(sid, true).await.unwrap();
    let out = h
        .run(sid, "INSERT INTO t VALUES (1); INSERT INTO t VALUES (2)")
        .await;
    assert!(matches!(
        out,
        RunOutcome::Completed {
            in_transaction: true,
            ..
        }
    ));
    assert_eq!(h.fake.transactions(), [TxEvent::Begin]);
    // Still in that transaction: the next run does not begin another.
    h.run(sid, "INSERT INTO t VALUES (3)").await;
    assert_eq!(h.fake.transactions(), [TxEvent::Begin]);
    let state = h.engine.session_state(sid).await.unwrap();
    assert!(state.in_transaction && state.manual_tx);
    // Leaving manual mode with a transaction open is refused.
    let err = h
        .engine
        .set_manual_transaction(sid, false)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::SESSION_IN_TRANSACTION);
    h.engine.commit(sid).await.unwrap();
    assert_eq!(h.fake.transactions(), [TxEvent::Begin, TxEvent::Commit]);
    assert!(!h.engine.session_state(sid).await.unwrap().in_transaction);
    h.run(sid, "INSERT INTO t VALUES (4)").await;
    h.engine.rollback(sid).await.unwrap();
    assert_eq!(
        h.fake.transactions(),
        [
            TxEvent::Begin,
            TxEvent::Commit,
            TxEvent::Begin,
            TxEvent::Rollback
        ]
    );
    h.engine.set_manual_transaction(sid, false).await.unwrap();
    h.run(sid, "INSERT INTO t VALUES (5)").await;
    assert_eq!(h.fake.transactions().len(), 4, "auto-commit again");
    assert!(!h.engine.session_state(sid).await.unwrap().manual_tx);
}

#[tokio::test]
async fn fetch_cell_returns_full_text_beyond_preview() {
    let blobs = TableRef {
        database: "shop".into(),
        schema: None,
        name: "blobs".into(),
    };
    let text = "đ🐔".repeat(20_000); // well over the 64 KB preview
    let bytes: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
    let fake = FakeDriver::new().with_table(
        blobs,
        vec![
            col("id", 1, true),
            col("body", 2, false),
            col("data", 3, false),
        ],
        vec![vec![
            Value::Int(1),
            Value::Text(text.clone()),
            Value::Bytes(bytes.clone()),
        ]],
    );
    let h = harness_with(fake, None);
    let sid = h.session(Environment::Dev, false).await;
    let results = completed(h.run(sid, "SELECT * FROM blobs").await);
    let (id, page, ..) = rows_view(&results[0]);
    assert!(matches!(page[0][1], IpcValue::TextPreview { len, .. } if len == text.len()));
    assert_eq!(
        h.engine.fetch_cell(id, 0, 1, 0).unwrap(),
        IpcFullValue::Text(text)
    );
    match h.engine.fetch_cell(id, 0, 2, 0).unwrap() {
        IpcFullValue::Bytes { base64, len } => {
            assert_eq!(len, bytes.len());
            assert_eq!(base64.len(), bytes.len().div_ceil(3) * 4);
            assert!(base64.starts_with("AAECAwQF"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        h.engine.fetch_cell(id, 0, 0, 0).unwrap(),
        IpcFullValue::Value(IpcValue::Int(1))
    );
    for (row, col) in [(1, 0), (0, 3)] {
        let err = h.engine.fetch_cell(id, row, col, 0).unwrap_err();
        assert_eq!(err.code, codes::RUN_CELL_NOT_FOUND);
    }
    h.engine.release_result(id);
    assert_eq!(
        h.engine.fetch_cell(id, 0, 1, 0).unwrap_err().code,
        codes::RUN_RESULT_NOT_FOUND
    );
    assert_eq!(
        h.engine.fetch_page(id, 0, 1).unwrap_err().code,
        codes::RUN_RESULT_NOT_FOUND
    );
}

#[tokio::test]
async fn fetch_cell_refuses_values_over_64_mb() {
    let huge = TableRef {
        database: "shop".into(),
        schema: None,
        name: "huge".into(),
    };
    let fake = FakeDriver::new().with_table(
        huge,
        vec![col("body", 1, false)],
        vec![vec![Value::Text("x".repeat(MAX_FULL_CELL_BYTES + 1))]],
    );
    let h = harness_with(fake, None);
    let sid = h.session(Environment::Dev, false).await;
    let (id, ..) = rows_view(&completed(h.run(sid, "SELECT * FROM huge").await)[0]);
    let err = h.engine.fetch_cell(id, 0, 0, 0).unwrap_err();
    assert_eq!(err.code, codes::RUN_CELL_TOO_LARGE);
    assert_eq!(err.params["len"], (MAX_FULL_CELL_BYTES + 1).to_string());
}

#[tokio::test]
async fn results_are_released_with_their_session() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let other = h.session(Environment::Dev, false).await;
    let (id, ..) = rows_view(&completed(h.run(sid, "SELECT * FROM users").await)[0]);
    let (kept, ..) = rows_view(&completed(h.run(other, "SELECT * FROM users").await)[0]);
    assert_eq!(h.engine.results.len(), 2);
    h.engine.close_editor_session(sid).await;
    assert_eq!(
        h.engine.fetch_page(id, 0, 1).unwrap_err().code,
        codes::RUN_RESULT_NOT_FOUND
    );
    assert_eq!(h.engine.fetch_page(kept, 0, 10).unwrap().len(), 3);
    h.engine.close_all();
    assert!(h.engine.results.is_empty());
}

#[tokio::test]
async fn reopened_session_warning_reaches_the_next_completed_run() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    h.engine.set_manual_transaction(sid, true).await.unwrap();
    h.run(sid, "INSERT INTO t VALUES (1)").await;
    h.fake.drop_connection_after(0);
    let results = completed(h.run(sid, "INSERT INTO t VALUES (2)").await);
    assert_eq!(
        error_code(&results[0]),
        Some(codes::SESSION_CONNECTION_LOST)
    );
    match h.run(sid, "SELECT 1").await {
        RunOutcome::Completed { warnings, .. } => {
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0].code, codes::SESSION_REOPENED_TRANSACTION_LOST);
        }
        other => panic!("{other:?}"),
    }
}

/// A MySQL `CALL` returning two result sets shows both, each with its own
/// result id and its own `editable_table` check.
#[tokio::test]
async fn multi_result_statement_shows_every_result_set() {
    let notes = TableRef {
        database: "shop".into(),
        schema: None,
        name: "notes".into(),
    };
    let fake = FakeDriver::new()
        .with_table(users(), user_cols(), user_rows())
        .with_table(
            notes.clone(),
            vec![col("body", 1, false)],
            vec![vec![Value::Text("a".into())], vec![Value::Text("b".into())]],
        );
    fake.multi_results_on("CALL report()", vec![users(), notes.clone()], None);
    fake.multi_results_on(
        "CALL broken()",
        vec![notes],
        Some(NcError::new(codes::DB_SERVER_ERROR).with_detail("boom")),
    );
    let h = harness_with(fake, None);
    let sid = h.session(Environment::Dev, false).await;
    let (out, events) = h
        .run_with(sid, "CALL report(); SELECT 1", RunMode::All, None)
        .await
        .unwrap();
    let statements = completed_all(out);
    assert_eq!(statements.len(), 2);
    let call = &statements[0].results;
    assert_eq!(call.len(), 2, "both result sets, no extra row-count view");
    let (first, page, total, ..) = rows_view(&call[0]);
    assert_eq!((page.len(), total), (3, 3));
    let (second, page, total, ..) = rows_view(&call[1]);
    assert_eq!((page.len(), total), (2, 2));
    assert_ne!(first, second);
    // The queries behind a CALL's results cannot be checked for a single
    // table reference (a self-join would look the same), so none is
    // editable even though the first result has the key.
    assert_eq!(editable(&call[0]).0, None);
    assert_eq!(editable(&call[1]).0, None);
    assert_eq!(h.engine.fetch_page(first, 0, 10).unwrap().len(), 3);
    assert_eq!(
        h.engine.fetch_page(second, 0, 10).unwrap()[1],
        [IpcValue::Text("b".into())]
    );
    // One event per statement, carrying all of its views.
    let finished: Vec<(u32, usize)> = events
        .iter()
        .filter_map(|e| match e {
            RunEvent::StatementFinished { index, results } => Some((*index, results.len())),
            RunEvent::StatementStarted { .. } => None,
        })
        .collect();
    assert_eq!(finished, [(0, 2), (1, 1)]);
    // History: one entry for the statement, counting rows of every set.
    let history = h.history();
    assert_eq!(history[0].sql, "CALL report()");
    assert_eq!(history[0].rows, Some(5));

    // A failure after some result sets: those sets, then the error.
    let statements = completed_all(h.run(sid, "CALL broken(); SELECT 2").await);
    assert_eq!(statements.len(), 1, "stops on the error");
    let views = &statements[0].results;
    assert_eq!(views.len(), 2);
    assert_eq!(rows_view(&views[0]).2, 2);
    assert_eq!(error_code(&views[1]), Some(codes::DB_SERVER_ERROR));
    let last = h.history().pop().unwrap();
    assert_eq!((last.ok, last.rows), (false, None));
}

/// The refusal says which statement to run on its own.
#[tokio::test]
async fn lexer_mode_change_error_says_which_statement() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let err = h
        .run_with(
            sid,
            "SELECT 1; SET sql_mode = 'ANSI_QUOTES'; SELECT 2",
            RunMode::All,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE);
    assert_eq!(err.params["statement_index"], "1");
    assert_eq!(
        err.params["statement_preview"],
        "SET sql_mode = 'ANSI_QUOTES'"
    );
    assert_eq!(err.params["hint"], "run_statement_alone");
    // The preview is cut and redacted.
    let long = format!(
        "SET sql_mode = '', PASSWORD = 'hunter2', @pad = '{}'; SELECT 1",
        "x".repeat(300)
    );
    let err = h
        .run_with(sid, &long, RunMode::All, None)
        .await
        .unwrap_err();
    let preview = &err.params["statement_preview"];
    assert!(!preview.contains("hunter2"), "{preview}");
    assert!(preview.chars().count() <= 100, "{preview}");
    // The cut lands inside a password: it must still not leak.
    let secret = "s3cr3t".repeat(30);
    let cut = format!("SET sql_mode = '', PASSWORD = '{secret}'; SELECT 1");
    let err = h.run_with(sid, &cut, RunMode::All, None).await.unwrap_err();
    let preview = &err.params["statement_preview"];
    assert!(!preview.contains("s3cr3t"), "{preview}");
    assert!(h.fake.executed().is_empty());
}

// ------------------------------------------------------------ fix round 1

/// Review finding 1 (MySQL): in GBK the byte after 丿's lead byte swallows
/// the backslash, so the server would run the hidden DELETE.
#[tokio::test]
async fn unsafe_client_charset_refuses_mysql_gbk() {
    let h = harness();
    h.fake.set_client_charset("utf8mb4");
    h.fake.change_client_charset_on("SET NAMES gbk", "gbk");
    h.fake
        .change_client_charset_on("SET NAMES utf8mb4", "utf8mb4");
    let sid = h.session(Environment::Prod, false).await;
    let attack = "SET NAMES gbk; SELECT '丿\\'; DELETE FROM t; -- '";
    let err = h
        .run_with(sid, attack, RunMode::All, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE);
    assert!(h.fake.executed().is_empty());
    // Run alone, the charset change goes through (a read: no prompt) ...
    completed(h.run(sid, "SET NAMES gbk").await);
    // ... and from then on nothing else runs until it is undone.
    for script in [
        "SELECT '丿\\'; DELETE FROM t; -- '",
        "SELECT 1",
        "SET /* 丿 */ NAMES utf8mb4",
    ] {
        let err = h
            .run_with(sid, script, RunMode::All, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::RUN_UNSAFE_CLIENT_CHARSET, "{script}");
        assert_eq!(err.params["charset"], "gbk");
    }
    assert_eq!(h.fake.executed(), ["SET NAMES gbk"]);
    // A pure-ASCII charset change, alone, is the way out.
    completed(h.run(sid, "SET NAMES utf8mb4").await);
    completed(h.run(sid, "SELECT 1").await);
    assert_eq!(
        h.fake.executed(),
        ["SET NAMES gbk", "SET NAMES utf8mb4", "SELECT 1"]
    );
}

/// Review finding 1 (Postgres): one statement, so prepare-first does not
/// help; the SJIS client encoding must be refused.
#[tokio::test]
async fn unsafe_client_charset_refuses_pg_sjis() {
    let h = harness_with(FakeDriver::new().with_kind(DataSourceKind::Postgres), None);
    h.fake.set_client_charset("UTF8");
    h.fake
        .change_client_charset_on("SET client_encoding = 'SJIS'", "SJIS");
    let sid = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Prod, false))
        .await;
    completed(h.run(sid, "SET client_encoding = 'SJIS'").await);
    let attack =
        "WITH x AS (SELECT E'ぁ\\'), d AS (DELETE FROM t RETURNING 1) SELECT 1 --')SELECT 1";
    let err = h
        .run_with(sid, attack, RunMode::All, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_UNSAFE_CLIENT_CHARSET);
    assert_eq!(err.params["charset"], "SJIS");
    assert_eq!(h.fake.executed(), ["SET client_encoding = 'SJIS'"]);
}

/// Review finding 2: settings changed by code the classifier cannot see.
#[tokio::test]
async fn dynamic_mode_changes_must_run_alone() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let prepared = "PREPARE s FROM 'SET SESSION sql_mode = ''NO_BACKSLASH_ESCAPES'''; EXECUTE s; SELECT '\\'; DELETE FROM t; -- '";
    let err = h
        .run_with(sid, prepared, RunMode::All, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE);
    assert_eq!(err.params["statement_index"], "1");

    let pg = harness_with(FakeDriver::new().with_kind(DataSourceKind::Postgres), None);
    let psid = pg
        .session_for(&config(DataSourceKind::Postgres, Environment::Dev, false))
        .await;
    for script in [
        "DO $$ BEGIN PERFORM set_config('standard_conforming_strings','off',false); END $$; SELECT '\\''; DROP TABLE t; --'",
        "SET U&\"standard\\005fconforming_strings\" = off; SELECT '\\''; DROP TABLE t; --'",
    ] {
        let err = pg
            .run_with(psid, script, RunMode::All, None)
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            codes::RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE,
            "{script}"
        );
    }
    assert!(h.fake.executed().is_empty());
    assert!(pg.fake.executed().is_empty());
}

/// Review finding 2: a function that changes a setting is invisible to the
/// static rule; the settings are re-read after every statement.
#[tokio::test]
async fn settings_changed_by_a_statement_stop_the_run() {
    let h = harness_with(FakeDriver::new().with_kind(DataSourceKind::Postgres), None);
    h.fake.change_lexer_mode_on("SELECT f()", PG_SCS_OFF);
    let sid = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Dev, false))
        .await;
    let (out, events) = h
        .run_with(
            sid,
            "SELECT f(); SELECT '\\''; DROP TABLE t; --'",
            RunMode::All,
            None,
        )
        .await
        .unwrap();
    assert_eq!(h.fake.executed(), ["SELECT f()"]);
    let results = completed(out);
    assert_eq!(results.len(), 2);
    assert_eq!(error_code(&results[1]), Some(codes::RUN_LEXER_MODE_CHANGED));
    // The synthetic result is announced like any statement.
    let kinds: Vec<String> = events
        .iter()
        .map(|e| match e {
            RunEvent::StatementStarted { index } => format!("start {index}"),
            RunEvent::StatementFinished { index, .. } => format!("end {index}"),
        })
        .collect();
    assert_eq!(kinds, ["start 0", "end 0", "start 1", "end 1"]);

    // A charset change made by a call stops the run as well.
    let m = harness();
    m.fake.set_client_charset("utf8mb4");
    m.fake.change_client_charset_on("CALL p()", "gbk");
    let msid = m.session(Environment::Dev, false).await;
    let results = completed(m.run(msid, "CALL p(); SELECT 1").await);
    assert_eq!(error_code(&results[1]), Some(codes::RUN_LEXER_MODE_CHANGED));
    assert_eq!(m.fake.executed(), ["CALL p()"]);
}

/// Review finding 3: a self-join reports one source table for every
/// column, but the key may come from the other reference.
#[tokio::test]
async fn self_join_is_not_editable() {
    let h = harness();
    let sid = h.session(Environment::Dev, false).await;
    let view = completed(
        h.run(
            sid,
            "SELECT a.id, b.email FROM users a JOIN users b ON b.id = a.id + 1",
        )
        .await,
    )
    .remove(0);
    let (table, sources) = editable(&view);
    assert_eq!(sources, [Some("id".into()), Some("email".into())]);
    assert_eq!(table, None);
    // The same columns from a single reference stay editable.
    let view = completed(h.run(sid, "SELECT a.id, a.email FROM users a").await).remove(0);
    assert_eq!(editable(&view).0, Some(users()));
}

/// Review item 4: a statement that could not be stopped may have finished.
#[tokio::test(start_paused = true)]
async fn timeout_that_cannot_stop_reports_outcome_unknown() {
    let h = harness();
    let mut cfg = config(DataSourceKind::MySql, Environment::Dev, false);
    cfg.timeouts.query_secs = Some(5);
    let sid = h.session_for(&cfg).await;
    h.fake.slow_execute(Duration::from_secs(3600));
    h.fake.ignore_cancel();
    let results = completed(h.run(sid, "UPDATE t SET a = 1 WHERE id = 1").await);
    match &results[0] {
        StatementResultView::Error { error, .. } => {
            assert_eq!(error.code, codes::RUN_TIMEOUT);
            assert_eq!(error.params["outcome_unknown"], "true");
        }
        other => panic!("{other:?}"),
    }
    // The session was given up: the next run opens a new one.
    h.fake.slow_execute(Duration::ZERO);
    let before = h.fake.sessions_opened().len();
    completed(h.run(sid, "SELECT 1").await);
    assert_eq!(h.fake.sessions_opened().len(), before + 1);

    // A statement that does stop is not "outcome unknown".
    let h = harness();
    let sid = h.session_for(&cfg).await;
    h.fake.slow_execute(Duration::from_secs(3600));
    let results = completed(h.run(sid, "SELECT 1").await);
    match &results[0] {
        StatementResultView::Error { error, .. } => {
            assert_eq!(error.code, codes::RUN_TIMEOUT);
            assert!(!error.params.contains_key("outcome_unknown"));
        }
        other => panic!("{other:?}"),
    }
}

/// Fix round 2: the result's source table must be the table `FROM` names.
/// A view over a self-join reports its base table for every column (as
/// MySQL's `org_table` does), so a view is never editable.
#[tokio::test]
async fn editable_requires_the_from_table() {
    let fake = FakeDriver::new()
        .with_table(users(), user_cols(), user_rows())
        .with_view("v", &users());
    let h = harness_with(fake, None);
    let sid = h.session(Environment::Dev, false).await;
    let first = |script: &'static str| {
        let h = &h;
        async move { completed(h.run(sid, script).await).remove(0) }
    };
    let (table, _) = editable(&first("SELECT * FROM v").await);
    assert_eq!(table, None, "columns report `users`, FROM names `v`");
    assert_eq!(
        editable(&first("SELECT * FROM users").await).0,
        Some(users())
    );
    assert_eq!(
        editable(&first("SELECT * FROM shop.users u").await).0,
        Some(users())
    );
    // MySQL names are compared as written (table names can be
    // case-sensitive on the server): not editable rather than guessed.
    assert_eq!(editable(&first("SELECT * FROM USERS").await).0, None);

    // Postgres folds unquoted names; a quoted name must match exactly.
    let public_users = TableRef {
        database: "shop".into(),
        schema: Some("public".into()),
        name: "users".into(),
    };
    let fake = FakeDriver::new()
        .with_kind(DataSourceKind::Postgres)
        .with_table(public_users.clone(), user_cols(), user_rows());
    let h = harness_with(fake, None);
    let sid = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Dev, false))
        .await;
    for (script, expected) in [
        ("SELECT * FROM USERS", Some(public_users.clone())),
        ("SELECT * FROM public.users", Some(public_users.clone())),
        (
            "SELECT * FROM shop.public.users",
            Some(public_users.clone()),
        ),
        ("SELECT * FROM \"USERS\"", None),
    ] {
        let view = completed(h.run(sid, script).await).remove(0);
        assert_eq!(editable(&view).0, expected, "{script}");
    }
}

#[test]
fn ipc_shapes() {
    assert_eq!(
        serde_json::to_value(RunMode::AtCursor { offset_utf16: 7 }).unwrap(),
        serde_json::json!({"kind": "at_cursor", "offset_utf16": 7})
    );
    let mode: RunMode = serde_json::from_value(
        serde_json::json!({"kind": "selection", "start_utf16": 1, "end_utf16": 4}),
    )
    .unwrap();
    assert_eq!(
        mode,
        RunMode::Selection {
            start_utf16: 1,
            end_utf16: 4
        }
    );
    assert_eq!(
        serde_json::to_value(ConfirmReasonView::ProdWrite).unwrap(),
        serde_json::json!({"kind": "prod_write"})
    );
    assert_eq!(
        serde_json::to_value(ConfirmReasonView::Dangerous {
            reason: DangerReason::Truncate { name: "t".into() }
        })
        .unwrap(),
        serde_json::json!({"kind": "dangerous", "reason": {"t": "truncate", "v": {"name": "t"}}})
    );
}

#[tokio::test]
async fn sort_result_sorts_every_buffered_row_and_pages_follow() {
    let big = TableRef {
        database: "shop".into(),
        schema: None,
        name: "big".into(),
    };
    // n descending by id: 0..1200 stored as n = 1199 - i; name has NULLs and mixed case.
    let rows: Vec<Vec<Value>> = (0..1200)
        .map(|i| {
            let name = match i % 4 {
                0 => Value::Null,
                1 => Value::Text("Bình".into()),
                2 => Value::Text("an".into()),
                _ => Value::Text("Đà".into()),
            };
            vec![Value::Int(i), Value::Int(1199 - i), name]
        })
        .collect();
    let fake = FakeDriver::new().with_table(
        big,
        vec![
            col("id", 1, true),
            col("n", 2, false),
            col("name", 3, false),
        ],
        rows,
    );
    let h = harness_with(fake, Some((1000, usize::MAX)));
    let sid = h.session(Environment::Dev, false).await;
    let results = completed(h.run(sid, "SELECT * FROM big").await);
    let (id, _, _, _, truncated) = rows_view(&results[0]);
    assert!(truncated);

    // Ascending by n: the smallest held value first, over all 1000 rows (not just the first page).
    let sorted = h
        .engine
        .sort_result(
            id,
            vec![ResultSort {
                column: 1,
                desc: false,
            }],
        )
        .await
        .unwrap();
    assert_eq!((sorted.total_buffered, sorted.truncated), (1000, true));
    assert_eq!(sorted.first_page.len(), FIRST_PAGE_ROWS);
    assert_eq!(sorted.first_page[0][1], IpcValue::Int(200));
    assert_eq!(
        h.engine.fetch_page(id, 999, 1).unwrap()[0][1],
        IpcValue::Int(1199)
    );
    // fetch_cell follows the display order too.
    assert_eq!(
        h.engine.fetch_cell(id, 0, 1, sorted.generation).unwrap(),
        IpcFullValue::Value(IpcValue::Int(200))
    );

    // Two columns: name (NULLs last), then id descending.
    let sorted = h
        .engine
        .sort_result(
            id,
            vec![
                ResultSort {
                    column: 2,
                    desc: false,
                },
                ResultSort {
                    column: 0,
                    desc: true,
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(sorted.first_page[0][2], IpcValue::Text("an".into()));
    assert_eq!(sorted.first_page[0][0], IpcValue::Int(998));
    let last = h.engine.fetch_page(id, 999, 1).unwrap();
    assert_eq!(last[0][2], IpcValue::Null);

    // No sort: back to the order the rows came in.
    let restored = h.engine.sort_result(id, vec![]).await.unwrap();
    assert_eq!(restored.first_page[0][0], IpcValue::Int(0));
    assert_eq!(restored.first_page[1][0], IpcValue::Int(1));

    let err = h
        .engine
        .sort_result(ResultId::new(), vec![])
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_RESULT_NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_sorts_each_return_the_page_of_their_own_order() {
    let t = TableRef {
        database: "shop".into(),
        schema: None,
        name: "t".into(),
    };
    // Column 0 ascending is column 1 descending: the two sorts disagree on every row.
    let rows: Vec<Vec<Value>> = (0..20)
        .map(|i| vec![Value::Int(i), Value::Int(19 - i)])
        .collect();
    let fake = FakeDriver::new().with_table(t, vec![col("a", 1, true), col("b", 2, false)], rows);
    let h = Arc::new(harness_with(fake, None));
    let sid = h.session(Environment::Dev, false).await;
    let results = completed(h.run(sid, "SELECT * FROM t").await);
    let (id, _, _, _, _) = rows_view(&results[0]);
    // Sorts by the two columns race each other: each response is the page
    // of the order it computed, never the other sort's.
    let tasks: Vec<_> = (0..4u32)
        .map(|n| {
            let h = h.clone();
            tokio::spawn(async move {
                let column = n % 2;
                for _ in 0..1500 {
                    let sorted = h
                        .engine
                        .sort_result(
                            id,
                            vec![ResultSort {
                                column,
                                desc: false,
                            }],
                        )
                        .await
                        .unwrap();
                    assert_eq!(
                        sorted.first_page[0][column as usize],
                        IpcValue::Int(0),
                        "sort by column {column}"
                    );
                }
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn copy_and_fetch_cell_refuse_an_order_the_result_no_longer_has() {
    let t = TableRef {
        database: "shop".into(),
        schema: None,
        name: "t".into(),
    };
    let rows: Vec<Vec<Value>> = (0..3)
        .map(|i| vec![Value::Int(i), Value::Int(2 - i)])
        .collect();
    let fake = FakeDriver::new().with_table(t, vec![col("a", 1, true), col("b", 2, false)], rows);
    let h = harness_with(fake, None);
    let sid = h.session(Environment::Dev, false).await;
    let results = completed(h.run(sid, "SELECT * FROM t").await);
    let (id, _, _, _, _) = rows_view(&results[0]);
    let copy = |generation: u64| {
        h.engine.copy_rows(
            vec![crate::engine::CopyPart {
                result_id: id,
                rows: vec![0],
                generation,
            }],
            None,
            crate::engine::CopyFormat::Tsv,
            false,
            None,
        )
    };
    // A new result is in order 0.
    assert_eq!(copy(0).await.unwrap(), "0\t2");

    // The grid still shows order 0 while a sort lands on the backend: row 0
    // of the new order is another row, so both are refused.
    let sorted = h
        .engine
        .sort_result(
            id,
            vec![ResultSort {
                column: 1,
                desc: false,
            }],
        )
        .await
        .unwrap();
    assert_eq!(sorted.generation, 1);
    assert_eq!(copy(0).await.unwrap_err().code, codes::RUN_RESULT_REORDERED);
    assert_eq!(
        h.engine.fetch_cell(id, 0, 0, 0).unwrap_err().code,
        codes::RUN_RESULT_REORDERED
    );
    // With the order the response named (what the grid shows after it), the new order.
    assert_eq!(copy(1).await.unwrap(), "2\t0");
    assert_eq!(
        h.engine.fetch_cell(id, 0, 0, 1).unwrap(),
        IpcFullValue::Value(IpcValue::Int(2))
    );
    // Every sort is a new order, also back to the order received.
    let restored = h.engine.sort_result(id, vec![]).await.unwrap();
    assert_eq!(restored.generation, 2);
    assert_eq!(copy(1).await.unwrap_err().code, codes::RUN_RESULT_REORDERED);
    assert_eq!(copy(2).await.unwrap(), "0\t2");
}

// ------------------------------------------------------------ typed operations

/// A harness that also knows Redis (`kv`) and MongoDB (`docs`) connections.
pub(crate) fn typed_harness(kv: &FakeKv, docs: &FakeDocs) -> H {
    typed_harness_with(kv, docs, None)
}

/// [`typed_harness`] with these result buffer caps (rows, bytes).
pub(crate) fn typed_harness_with(
    kv: &FakeKv,
    docs: &FakeDocs,
    limits: Option<(usize, usize)>,
) -> H {
    let (kv, docs) = (kv.clone(), docs.clone());
    harness_on(FakeDriver::new(), limits, move |r| {
        r.register(Arc::new(kv));
        r.register(Arc::new(docs));
    })
}

/// Opens a connection of `kind` with these settings.
pub(crate) async fn open_typed(
    h: &H,
    kind: DataSourceKind,
    environment: Environment,
    read_only: bool,
) -> Arc<OpenConnection> {
    let cfg = config(kind, environment, read_only);
    h.open(&cfg).await;
    h.engine.connection(cfg.id).unwrap()
}

fn set_string(key: &str, value: &str) -> KvOp {
    KvOp::SetString {
        key: KvBytes(key.as_bytes().to_vec()),
        value: KvBytes(value.as_bytes().to_vec()),
        keep_ttl: false,
    }
}

/// A key-browser edit of database 0 through the gate.
async fn gated_apply(
    conn: &OpenConnection,
    op: &KvOp,
    token: Option<String>,
) -> NcResult<GatedOutcome<KvReply>> {
    let items = vec![(op.preview(), op.kind())];
    gated(conn, "kv_apply", &(0u32, op), items, token, async {
        conn.kv()?.apply(0, op).await
    })
    .await
}

/// A console line in database 0, classified by the driver, through the gate.
async fn gated_console(
    conn: &OpenConnection,
    line: &str,
    token: Option<String>,
) -> NcResult<GatedOutcome<KvReply>> {
    let argv: Vec<Vec<u8>> = line
        .split_whitespace()
        .map(|a| a.as_bytes().to_vec())
        .collect();
    let kind = conn.kv()?.classify(0, &argv).await?;
    gated(
        conn,
        "kv_console",
        &(0u32, &argv),
        vec![(line.to_owned(), kind)],
        token,
        async {
            let mut console = conn.kv()?.open_console(0).await?;
            console.run(&argv).await
        },
    )
    .await
}

fn gated_token<T: std::fmt::Debug>(out: &GatedOutcome<T>) -> (String, Vec<ConfirmItem>) {
    match out {
        GatedOutcome::NeedsConfirmation { token, items } => (token.clone(), items.clone()),
        other => panic!("expected NeedsConfirmation, got {other:?}"),
    }
}

#[tokio::test]
async fn gated_prod_write_needs_token_then_runs_once() {
    let (kv, docs) = (FakeKv::new(), FakeDocs::new());
    let h = typed_harness(&kv, &docs);
    let conn = open_typed(&h, DataSourceKind::Redis, Environment::Prod, false).await;
    let op = set_string("k", "v");

    let out = gated_apply(&conn, &op, None).await.unwrap();
    let (token, items) = gated_token(&out);
    assert_eq!(token.len(), 64);
    assert_eq!(
        items,
        [ConfirmItem {
            statement_index: 0,
            sql_preview: op.preview(),
            reason: ConfirmReasonView::ProdWrite,
            type_name: None,
            ddl: None,
        }]
    );
    assert!(kv.ops().is_empty(), "nothing runs before confirmation");

    let out = gated_apply(&conn, &op, Some(token.clone())).await.unwrap();
    assert!(matches!(out, GatedOutcome::Done { .. }), "{out:?}");
    assert_eq!(kv.ops(), std::slice::from_ref(&op));

    // The token was used up: the same call needs confirming again.
    let out = gated_apply(&conn, &op, Some(token)).await.unwrap();
    gated_token(&out);
    assert_eq!(kv.ops().len(), 1, "the write ran once");

    // A read on Prod runs without confirmation.
    let out = gated_console(&conn, "GET k", None).await.unwrap();
    assert!(matches!(out, GatedOutcome::Done { .. }), "{out:?}");

    // An operation without items is never let through unjudged.
    let err = gated(&conn, "kv_apply", &op, vec![], None, async {
        conn.kv()?.apply(0, &op).await
    })
    .await
    .unwrap_err();
    assert_eq!(err.code, codes::APP_INTERNAL);
    assert_eq!(kv.ops().len(), 1);
}

#[tokio::test]
async fn flushall_on_prod_requires_type_name_connection_name() {
    let (kv, docs) = (FakeKv::new(), FakeDocs::new());
    let h = typed_harness(&kv, &docs);
    let cfg = ConnectionConfig {
        name: "orders-cache".into(),
        ..config(DataSourceKind::Redis, Environment::Prod, false)
    };
    h.open(&cfg).await;
    let conn = h.engine.connection(cfg.id).unwrap();

    let out = gated_console(&conn, "FLUSHALL", None).await.unwrap();
    let (token, items) = gated_token(&out);
    assert_eq!(items[0].type_name.as_deref(), Some("orders-cache"));
    assert_eq!(items[0].sql_preview, "FLUSHALL");
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::FlushAll {
                name: "orders-cache".into()
            }
        }
    );
    assert!(kv.console_lines().is_empty());

    let out = gated_console(&conn, "FLUSHALL", Some(token)).await.unwrap();
    assert!(matches!(out, GatedOutcome::Done { .. }), "{out:?}");
    assert_eq!(kv.console_lines(), [vec![b"FLUSHALL".to_vec()]]);
}

#[tokio::test]
async fn flushdb_confirms_in_dev_and_blocks_read_only() {
    let (kv, docs) = (FakeKv::new(), FakeDocs::new());
    let h = typed_harness(&kv, &docs);
    let dev = open_typed(&h, DataSourceKind::Redis, Environment::Dev, false).await;
    let out = gated_console(&dev, "flushdb", None).await.unwrap();
    let (_, items) = gated_token(&out);
    assert_eq!(
        items[0].type_name, None,
        "typing a name back is for FLUSHALL on Prod"
    );
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::FlushDb { db: 0 }
        }
    );
    // FLUSHALL off Prod: a plain confirmation.
    let out = gated_console(&dev, "FLUSHALL", None).await.unwrap();
    assert_eq!(gated_token(&out).1[0].type_name, None);

    let read_only = open_typed(&h, DataSourceKind::Redis, Environment::Dev, true).await;
    for line in ["FLUSHDB", "SET k v", "SOMEMODULE.CMD x"] {
        let out = gated_console(&read_only, line, None).await.unwrap();
        assert_eq!(
            out,
            GatedOutcome::Blocked {
                code: codes::SAFETY_READ_ONLY_BLOCKED.into()
            },
            "{line}"
        );
    }
    // Reads still run on a read-only connection.
    let out = gated_console(&read_only, "GET k", None).await.unwrap();
    assert!(matches!(out, GatedOutcome::Done { .. }), "{out:?}");
    assert_eq!(kv.console_lines(), [vec![b"GET".to_vec(), b"k".to_vec()]]);

    // A command the classifier refuses is an error, never a run.
    let err = gated_console(&dev, "SUBSCRIBE ch", None).await.unwrap_err();
    assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED);
    assert_eq!(kv.console_lines().len(), 1);
}

#[tokio::test]
async fn op_token_bound_to_payload_and_single_use() {
    let (kv, docs) = (FakeKv::new(), FakeDocs::new());
    let h = typed_harness(&kv, &docs);
    let conn = open_typed(&h, DataSourceKind::Mongo, Environment::Dev, false).await;
    let target = DocTarget {
        database: "shop".into(),
        collection: "orders".into(),
    };
    let delete = |id: &str| DocWrite::DeleteByIds {
        ids: vec![format!("{{\"$oid\": \"{id}\"}}")],
    };
    let write = |op: DocWrite, token: Option<String>| {
        let (conn, target) = (&conn, &target);
        async move {
            let items = vec![(op.preview(target), op.kind(target))];
            gated(conn, "doc_write", &(target, &op), items, token, async {
                conn.doc()?.write(target, &op).await
            })
            .await
            .unwrap()
        }
    };
    let a = delete("64b000000000000000000001");
    let b = delete("64b000000000000000000002");

    let (t_a, items) = gated_token(&write(a.clone(), None).await);
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::DeleteDocuments {
                collection: "orders".into(),
                count: 1
            }
        }
    );
    // The token of `a` does not confirm `b`: a new confirmation is asked.
    let (t_b, _) = gated_token(&write(b.clone(), Some(t_a.clone())).await);
    assert_ne!(t_a, t_b);
    // Presenting it used up the pending token: `a` needs confirming again.
    let (t_a2, _) = gated_token(&write(a.clone(), Some(t_a.clone())).await);
    assert!(docs.writes().is_empty());
    let out = write(a.clone(), Some(t_a2.clone())).await;
    assert!(matches!(out, GatedOutcome::Done { .. }), "{out:?}");
    assert_eq!(docs.writes(), [(target.clone(), a.clone())]);
    // Single use.
    gated_token(&write(a.clone(), Some(t_a2)).await);
    assert_eq!(docs.writes().len(), 1);

    // Bound to the purpose, the connection and the exact payload.
    let id = conn.config.id;
    assert_eq!(op_token(id, "doc_write", &a), op_token(id, "doc_write", &a));
    assert_ne!(op_token(id, "doc_write", &a), op_token(id, "kv_apply", &a));
    assert_ne!(op_token(id, "doc_write", &a), op_token(id, "doc_write", &b));
    assert_ne!(
        op_token(id, "doc_write", &a),
        op_token(ConnectionId::new(), "doc_write", &a)
    );
}

#[tokio::test]
async fn read_between_confirmation_and_confirm_keeps_token() {
    let (kv, docs) = (FakeKv::new(), FakeDocs::new());
    let h = typed_harness(&kv, &docs);
    let conn = open_typed(&h, DataSourceKind::Redis, Environment::Prod, false).await;
    let op = set_string("k", "v");
    let (token, _) = gated_token(&gated_apply(&conn, &op, None).await.unwrap());

    // Another tab reads meanwhile: allowed, and the pending token stays.
    let out = gated_console(&conn, "GET k", None).await.unwrap();
    assert!(matches!(out, GatedOutcome::Done { .. }), "{out:?}");
    // So does a call that fails before it reaches the gate.
    assert!(gated_console(&conn, "SUBSCRIBE ch", None).await.is_err());

    let out = gated_apply(&conn, &op, Some(token)).await.unwrap();
    assert!(matches!(out, GatedOutcome::Done { .. }), "{out:?}");
    assert_eq!(kv.ops(), [op]);
}

#[test]
fn gated_outcome_ipc_shape() {
    assert_eq!(
        serde_json::to_value(GatedOutcome::Done { value: 3 }).unwrap(),
        serde_json::json!({"kind": "done", "value": 3})
    );
    assert_eq!(
        serde_json::to_value(GatedOutcome::<u8>::Blocked {
            code: codes::SAFETY_READ_ONLY_BLOCKED.into()
        })
        .unwrap(),
        serde_json::json!({"kind": "blocked", "code": "safety.read_only_blocked"})
    );
    assert_eq!(
        serde_json::to_value(GatedOutcome::<u8>::NeedsConfirmation {
            token: "t".into(),
            items: vec![]
        })
        .unwrap(),
        serde_json::json!({"kind": "needs_confirmation", "token": "t", "items": []})
    );
}
