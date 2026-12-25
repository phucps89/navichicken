//! Running scripts from the editor (spec §9, §10): split, safety gate,
//! buffered results, cancel / timeout, manual transactions, history.
//!
//! Every script goes through [`Engine::run_script`], which decides what may
//! reach the server before anything is sent:
//!
//! 1. The session's [`LexerMode`] and client charset are re-read from the
//!    server, and the script is split and classified with them, so a
//!    statement hidden behind a backslash or a double quote is seen exactly
//!    when the server sees it. Under a charset that is not ASCII-safe (GBK,
//!    SJIS, ..) nothing runs but a pure-ASCII charset change on its own
//!    (`run.unsafe_client_charset`). A statement that changes those settings
//!    (or may: `EXECUTE`, `DO`, `set_config`, `U&"..."`) must be the last one
//!    run (`run.lexer_mode_change_must_run_alone`). The settings are re-read
//!    after every statement but the last; a change made by something no rule
//!    sees (a function, a transaction end reverting `SET LOCAL`) stops the
//!    run before the next statement (`run.lexer_mode_changed`).
//! 2. Each statement is classified and judged by [`evaluate`] with the
//!    connection's environment and read-only flag. One blocked statement
//!    blocks the whole script; statements needing confirmation make the run
//!    return a single-use token bound to the session, script, run mode,
//!    lexer mode and statement spans. Nothing runs until both pass.
//! 3. Statements run one by one, each into its own [`ResultBuffer`], bounded
//!    by the connection's query timeout; the results stay in the
//!    [`ResultStore`] until released, and each statement is recorded in the
//!    (redacted) query history.
//!
//! A statement can return several result sets (a MySQL `CALL`, or a
//! `DELIMITER` block the server runs as several statements). Each one gets
//! its own [`StatementResultView`] (and `result_id`, and `editable_table`
//! check); [`RunEvent::StatementFinished`] carries all of a statement's
//! views at once, in server order (see [`StatementResults`]).
//!
//! Note for the Phase 3 "run SQL file" feature: the rule that a lexer-mode
//! change must run last is acceptable for the editor (the user runs the
//! statement on its own), but a file runner must not refuse dumps that set
//! `sql_mode` up front. It has to run the file statement by statement and
//! re-split the rest after each statement that changes the lexer mode (with
//! the mode re-read from the server), never send a pre-split tail.

use super::data::{Editability, editability};
use super::ddl::DdlItemInfo;
use super::sessions::{CANCEL_GRACE, EditorSession, OpenConnection, blocking, ends_session};
use super::{Engine, EngineCtx};
use crate::ipc::error::IpcError;
use base64::Engine as _;
use nc_core::sql::{
    DangerReason, FromTable, StatementKind, StatementSpan, changes_client_charset,
    changes_lexer_mode, changes_lexer_mode_midway, classify_with, client_charset_is_ascii_safe,
    may_change_database, single_table_select, split_with, statement_at, utf16_to_byte,
};
use nc_core::value_order;
use nc_core::{
    BufferedResult, ColumnMeta, ConfirmReason, ConnectionConfig, ConnectionId, Environment,
    ExecOptions, IpcValue, LexerMode, NcError, NcResult, QueryCanceller, ResultBuffer, ResultId,
    SafetyDecision, SchemaIntrospector, SessionId, SqlFlavor, TableRef, Value, codes, evaluate,
};
use nc_profile::{HistoryEntry, HistoryLanguage, HistoryRepo, ProfileSettingsRepo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::Type;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

/// Rows of a result sent with its first view.
pub const FIRST_PAGE_ROWS: usize = 500;
/// Most rows one `fetch_page` returns.
pub const MAX_PAGE_ROWS: u32 = 10_000;
/// Characters of a statement shown in a confirmation item.
pub const SQL_PREVIEW_CHARS: usize = 500;
/// Largest value `fetch_cell` returns (bytes of text or binary).
pub const MAX_FULL_CELL_BYTES: usize = 64 * 1024 * 1024;

/// Which statements of the editor's text to run. Offsets are UTF-16 code
/// units (CodeMirror's), converted to bytes here.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunMode {
    /// Every statement of the script.
    All,
    /// Only the selected text, split into statements.
    Selection { start_utf16: u32, end_utf16: u32 },
    /// The one statement under the cursor.
    AtCursor { offset_utf16: u32 },
}

/// Progress of a run, streamed to the editor.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunEvent {
    StatementStarted {
        index: u32,
    },
    /// Every view the statement produced: one per result set, plus an
    /// `Error` last if it failed (after any result sets it had sent).
    StatementFinished {
        index: u32,
        results: Vec<StatementResultView>,
    },
}

/// What one statement of a run produced, in server order.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct StatementResults {
    /// Index among the statements being run.
    pub index: u32,
    /// Never empty: a statement without result sets gets one `Affected` (or
    /// `Error`) view.
    pub results: Vec<StatementResultView>,
}

/// Why a statement needs confirming (IPC form of [`nc_core::ConfirmReason`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfirmReasonView {
    /// Any write or DDL on a Prod connection.
    ProdWrite,
    /// A dangerous statement (drop, truncate, delete/update without WHERE).
    Dangerous { reason: DangerReason },
}

/// One statement (or typed operation) the user must confirm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ConfirmItem {
    /// Index among the statements (or operation items) being run.
    pub statement_index: u32,
    /// The statement, at most [`SQL_PREVIEW_CHARS`] characters. For a Redis
    /// or MongoDB operation: its redis-cli or mongosh-like preview.
    // Named for SQL; kept for typed operations to spare the bindings churn.
    pub sql_preview: String,
    pub reason: ConfirmReasonView,
    /// The name the user must type back (Prod: dropping a database, a table
    /// or a Postgres schema), from [`DangerReason::confirm_name`].
    pub type_name: Option<String>,
    /// The labels of a DDL statement from a preview (`None` for SQL
    /// scripts, grid edits, Redis and MongoDB operations).
    pub ddl: Option<DdlItemInfo>,
}

/// One result of a statement: a result set, a row count, or the error.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StatementResultView {
    Rows {
        /// Pass to `fetch_page` / `fetch_cell` / `release_result`.
        result_id: ResultId,
        columns: Vec<ColumnMeta>,
        /// Each column's name in `editable_table` (same order as
        /// `columns`; aliases resolved), for editing the right columns.
        source_columns: Vec<Option<String>>,
        /// Up to [`FIRST_PAGE_ROWS`] rows.
        first_page: Vec<Vec<IpcValue>>,
        /// Rows held in the buffer.
        total_buffered: u64,
        /// More buffered rows than `first_page` holds.
        has_more: bool,
        /// The buffer's cap was hit: the server had more rows.
        truncated: bool,
        elapsed_ms: u64,
        /// Set when the statement is a plain query over this one table (no
        /// join, self-join, union or subquery in `FROM`; see
        /// [`single_table_select`]), every column comes from that very table
        /// (not a view over it), and its
        /// primary key (or a unique NOT NULL key) is among them by source
        /// column: the grid may edit rows. Never set for a `CALL`'s results.
        /// A Postgres table with inheritance children is only editable when
        /// read with `FROM ONLY`.
        editable_table: Option<TableRef>,
        /// The key (source column names) identifying rows when
        /// `editable_table` is set; empty otherwise.
        key_columns: Vec<String>,
        /// Why a result over one table is not editable (an error code:
        /// `edit.missing_key`, `edit.inherited_table`,
        /// `edit.keys_unavailable`); `None` when it is editable or not a
        /// single-table query.
        read_only_reason: Option<String>,
        /// The statement read the table with Postgres `FROM ONLY`: pass it
        /// to `preview_edits` / `apply_edits` (statements then use `ONLY`).
        from_only: bool,
    },
    Affected {
        rows: u64,
        last_insert_id: Option<u64>,
        elapsed_ms: u64,
    },
    Error {
        error: IpcError,
        elapsed_ms: u64,
    },
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunOutcome {
    /// A statement may not run on this connection; nothing was executed.
    Blocked { statement_index: u32, code: String },
    /// Confirm `items`, then run the same script again with `token`.
    /// Nothing was executed.
    NeedsConfirmation {
        token: String,
        items: Vec<ConfirmItem>,
    },
    Completed {
        /// One entry per statement that ran (or failed), in order.
        statements: Vec<StatementResults>,
        in_transaction: bool,
        /// E.g. `session.reopened_transaction_lost` when the session had to
        /// be reopened first.
        warnings: Vec<IpcError>,
    },
}

/// How a typed (Redis / MongoDB) operation that went through [`gated`]
/// ended.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GatedOutcome<T> {
    /// It ran; `value` is what it returned.
    Done { value: T },
    /// Confirm `items`, then send the same operation again with `token`.
    /// Nothing was executed.
    NeedsConfirmation {
        token: String,
        items: Vec<ConfirmItem>,
    },
    /// It may not run on this connection (`safety.read_only_blocked`);
    /// nothing was executed.
    Blocked { code: String },
}

/// A whole cell value, for viewing beyond the grid's preview.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum IpcFullValue {
    /// Text (and JSON, as text), in full.
    Text(String),
    /// Binary data, base64-encoded; `len` is the length in bytes.
    Bytes { base64: String, len: usize },
    /// Any other value, as the grid sends it.
    Value(IpcValue),
}

/// What the editor shows about its session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SessionStateView {
    pub in_transaction: bool,
    pub manual_tx: bool,
    pub database: Option<String>,
}

/// What a buffered result belongs to: it is released with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultOwner {
    /// An editor session (or a connection's data sessions, by their tag).
    Session(SessionId),
    /// An open connection (Redis / MongoDB results): released when the
    /// connection closes.
    Connection(ConnectionId),
}

struct StoredResult {
    owner: ResultOwner,
    result: Arc<BufferedResult>,
    /// The rows' display order after a [`Engine::sort_result`] (indexes
    /// into `result.rows`); `None`: as received.
    order: Option<Arc<Vec<usize>>>,
    /// Which order `order` is: 0 as received, bumped by every
    /// [`Engine::sort_result`].
    generation: u64,
}

/// A buffered result as currently shown: its rows in display order.
#[derive(Clone)]
pub struct ResultView {
    pub result: Arc<BufferedResult>,
    order: Option<Arc<Vec<usize>>>,
    generation: u64,
}

impl ResultView {
    /// Which display order this is (see [`SortedResult::generation`]).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.result.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.result.rows.is_empty()
    }

    /// Row `index` in display order.
    pub fn row(&self, index: usize) -> Option<&Vec<Value>> {
        match &self.order {
            Some(order) => order.get(index).and_then(|&i| self.result.rows.get(i)),
            None => self.result.rows.get(index),
        }
    }

    /// The rows in display order.
    pub fn rows(&self) -> impl Iterator<Item = &Vec<Value>> {
        (0..self.len()).filter_map(|i| self.row(i))
    }
}

/// One column to sort a buffered result by (`sort_result`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
pub struct ResultSort {
    /// Index of the column in the result.
    pub column: u32,
    pub desc: bool,
}

/// A buffered result after `sort_result`: its first page in the new order.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct SortedResult {
    /// Up to [`FIRST_PAGE_ROWS`] rows.
    pub first_page: Vec<Vec<IpcValue>>,
    pub total_buffered: u64,
    /// The buffer's cap was hit: only the rows held were sorted.
    pub truncated: bool,
    /// Which order of the result this is: a new result's rows are in order
    /// 0, and every sort makes a new one. `fetch_cell` and `copy_rows` take
    /// the order the grid shows and refuse (`run.result_reordered`) when the
    /// result has been sorted again since, so a row position never reads
    /// another row.
    pub generation: u64,
}

/// Buffered results by id, until released or their owner (session or
/// connection) closes.
#[derive(Default)]
pub struct ResultStore {
    results: Mutex<HashMap<ResultId, StoredResult>>,
}

impl ResultStore {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<ResultId, StoredResult>> {
        self.results.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn insert(&self, session_id: SessionId, result: BufferedResult) -> ResultId {
        self.insert_owned(ResultOwner::Session(session_id), result)
    }

    /// Stores a result owned by an open connection: released by
    /// [`Engine::close`] (or [`Self::release`]).
    pub(super) fn insert_for_connection(
        &self,
        conn_id: ConnectionId,
        result: BufferedResult,
    ) -> ResultId {
        self.insert_owned(ResultOwner::Connection(conn_id), result)
    }

    fn insert_owned(&self, owner: ResultOwner, result: BufferedResult) -> ResultId {
        let id = ResultId::new();
        self.map().insert(
            id,
            StoredResult {
                owner,
                result: Arc::new(result),
                order: None,
                generation: 0,
            },
        );
        id
    }

    pub(super) fn get(&self, id: ResultId) -> NcResult<ResultView> {
        self.map()
            .get(&id)
            .map(|r| ResultView {
                result: r.result.clone(),
                order: r.order.clone(),
                generation: r.generation,
            })
            .ok_or_else(|| NcError::new(codes::RUN_RESULT_NOT_FOUND).with_param("id", id))
    }

    /// The result and what owns it (`run.result_not_found` when released).
    pub(super) fn get_owned(&self, id: ResultId) -> NcResult<(ResultView, ResultOwner)> {
        self.map()
            .get(&id)
            .map(|r| {
                let view = ResultView {
                    result: r.result.clone(),
                    order: r.order.clone(),
                    generation: r.generation,
                };
                (view, r.owner)
            })
            .ok_or_else(|| NcError::new(codes::RUN_RESULT_NOT_FOUND).with_param("id", id))
    }

    /// The result in display order `generation`, the order the caller shows;
    /// `run.result_reordered` when it has been sorted again since.
    pub(super) fn get_at(&self, id: ResultId, generation: u64) -> NcResult<ResultView> {
        let view = self.get(id)?;
        if view.generation != generation {
            return Err(NcError::new(codes::RUN_RESULT_REORDERED));
        }
        Ok(view)
    }

    /// Sets the display order of a result (`None`: as received) and returns
    /// the result in that order: the order just set, even if another sort
    /// replaces it right after.
    fn set_order(&self, id: ResultId, order: Option<Vec<usize>>) -> NcResult<ResultView> {
        let mut map = self.map();
        let stored = map
            .get_mut(&id)
            .ok_or_else(|| NcError::new(codes::RUN_RESULT_NOT_FOUND).with_param("id", id))?;
        let order = order.map(Arc::new);
        stored.order = order.clone();
        stored.generation = stored.generation.wrapping_add(1);
        Ok(ResultView {
            result: stored.result.clone(),
            order,
            generation: stored.generation,
        })
    }

    /// Drops one result; releasing an unknown id does nothing.
    pub fn release(&self, id: ResultId) {
        self.map().remove(&id);
    }

    /// Drops every result of these sessions.
    pub fn release_sessions(&self, ids: &[SessionId]) {
        self.map()
            .retain(|_, r| !matches!(r.owner, ResultOwner::Session(s) if ids.contains(&s)));
    }

    /// Drops every result owned by this connection.
    pub fn release_connection(&self, id: ConnectionId) {
        self.map()
            .retain(|_, r| r.owner != ResultOwner::Connection(id));
    }

    pub fn clear(&self) {
        self.map().clear();
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.map().is_empty()
    }
}

impl Engine {
    /// Runs `script` (or the part `mode` picks) on an editor session; see
    /// the module docs. `confirm_token` is the token of the
    /// [`RunOutcome::NeedsConfirmation`] the user just confirmed.
    ///
    /// Errors (nothing executed): `run.no_statement`,
    /// `run.lexer_mode_change_must_run_alone`, a session that cannot be
    /// reopened, or a failed manual-transaction `BEGIN`. Errors of single
    /// statements come back as [`StatementResultView::Error`].
    pub async fn run_script(
        &self,
        ctx: &EngineCtx,
        session_id: SessionId,
        script: String,
        mode: RunMode,
        confirm_token: Option<String>,
        on_event: &mut (dyn FnMut(RunEvent) + Send),
    ) -> NcResult<RunOutcome> {
        let entry = self.entry(session_id)?;
        let mut session = entry.session.lock().await;
        // Whatever happens, a token is good for one run only.
        let issued = session.pending_confirm.take();
        let reopened = session.prepare_run().await?;
        session.pending_warnings.extend(reopened);
        let flavor = session.flavor();
        let lexer = session.refresh_lexer_mode().await?;
        let charset = session.client_charset();
        let spans = pick_statements(&script, flavor, lexer, &mode)?;
        // Under a charset like GBK or SJIS a multibyte character can end in
        // the byte of a backslash or a quote: refuse everything but a
        // pure-ASCII charset change run on its own (ASCII text reads the same
        // in every one of them).
        if let Some(cs) = &charset
            && !client_charset_is_ascii_safe(flavor, cs)
        {
            let fixing = spans.len() == 1
                && spans[0].text.is_ascii()
                && changes_client_charset(&spans[0].text, flavor, lexer);
            if !fixing {
                return Err(
                    NcError::new(codes::RUN_UNSAFE_CLIENT_CHARSET).with_param("charset", cs)
                );
            }
        }

        // A mode change must be the last statement the server runs: the last
        // span, and the last statement inside its span (MySQL `DELIMITER`
        // blocks reach the server as several statements).
        let last = spans.len() - 1;
        if let Some(i) = spans.iter().enumerate().position(|(i, s)| {
            (i < last && changes_lexer_mode(&s.text, flavor, lexer))
                || changes_lexer_mode_midway(&s.text, flavor, lexer)
        }) {
            return Err(lexer_mode_change_error(i, &spans[i]));
        }

        let config = session.config();
        let texts: Vec<&str> = spans.iter().map(|s| s.text.as_str()).collect();
        match safety_gate(&texts, flavor, lexer, config.environment, config.read_only) {
            Gate::Allow => {}
            Gate::Blocked {
                statement_index,
                code,
            } => {
                return Ok(RunOutcome::Blocked {
                    statement_index,
                    code: code.to_owned(),
                });
            }
            Gate::Confirm(items) => {
                let token = confirmation_token(
                    session_id,
                    &script,
                    &mode,
                    (lexer, charset.as_deref()),
                    &spans,
                );
                if !confirmed(confirm_token.as_deref(), issued.as_deref(), &token) {
                    session.pending_confirm = Some(token.clone());
                    return Ok(RunOutcome::NeedsConfirmation { token, items });
                }
            }
        }

        let continue_on_error = {
            let db = ctx.profile.db.clone();
            blocking(move || ProfileSettingsRepo::continue_on_error(&db)).await?
        };
        if session.manual_tx && !session.in_transaction() {
            session.begin().await?;
        }
        let query_timeout = query_timeout(session.config());
        let canceller: Arc<dyn QueryCanceller> = entry.canceller.clone();
        let introspector = session.sql_connection().ok().map(|c| c.introspector());
        let mut statements = Vec::with_capacity(spans.len());
        for (i, span) in spans.iter().enumerate() {
            let index = index_u32(i);
            on_event(RunEvent::StatementStarted { index });
            let executed_at = chrono::Utc::now();
            let started = Instant::now();
            let mut buffer = ResultBuffer::new(self.result_limits.0, self.result_limits.1);
            let res = execute_bounded(
                &mut session,
                &span.text,
                &mut buffer,
                query_timeout,
                canceller.as_ref(),
            )
            .await;
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let failure = res.err();
            let mut views = self
                .result_views(
                    session_id,
                    introspector
                        .clone()
                        .zip(single_table_select(&span.text, flavor, lexer))
                        .map(|(introspector, from)| EditCheck {
                            introspector,
                            from,
                            flavor,
                            current_db: session.database().map(str::to_owned),
                        })
                        .as_ref(),
                    buffer,
                    elapsed_ms,
                    failure.is_some(),
                )
                .await;
            if let Some(e) = &failure {
                views.push(StatementResultView::Error {
                    error: IpcError::from(e.clone()),
                    elapsed_ms,
                });
            }
            let place = (session.conn_id, session.database().map(str::to_owned));
            self.record_history(ctx, place, span, executed_at, elapsed_ms, &views)
                .await;
            if failure.is_none()
                && may_change_database(&span.text, flavor, lexer)
                && let Err(e) = session.refresh_database().await
            {
                // A lost connection marks the session dead; the next run reopens it.
                tracing::warn!(%session_id, code = %e.code, "could not re-read the current database");
            }
            on_event(RunEvent::StatementFinished {
                index,
                results: views.clone(),
            });
            statements.push(StatementResults {
                index,
                results: views,
            });
            if let Some(e) = failure
                && (!continue_on_error || ends_session(&e))
            {
                break;
            }
            let last = i + 1 == spans.len();
            if !last {
                // The rest was split for the settings read before the run.
                // A statement can change them in ways no rule can see (a
                // function calling set_config, a transaction end reverting a
                // SET LOCAL, a procedure): re-read them before going on.
                let now = session.refresh_lexer_mode().await;
                let same = now.as_ref().ok() == Some(&lexer) && session.client_charset() == charset;
                if !same {
                    let error = now.err().unwrap_or_else(|| {
                        NcError::new(codes::RUN_LEXER_MODE_CHANGED)
                            .with_param("statement_index", i + 1)
                    });
                    on_event(RunEvent::StatementStarted {
                        index: index_u32(i + 1),
                    });
                    let views = vec![StatementResultView::Error {
                        error: IpcError::from(error),
                        elapsed_ms: 0,
                    }];
                    on_event(RunEvent::StatementFinished {
                        index: index_u32(i + 1),
                        results: views.clone(),
                    });
                    statements.push(StatementResults {
                        index: index_u32(i + 1),
                        results: views,
                    });
                    break;
                }
            }
        }
        let warnings = std::mem::take(&mut session.pending_warnings)
            .into_iter()
            .map(IpcError::from)
            .collect();
        Ok(RunOutcome::Completed {
            statements,
            in_transaction: session.in_transaction(),
            warnings,
        })
    }

    /// The views of one statement's buffer: one `Rows` per result set, each
    /// stored in the [`ResultStore`] with its own `editable_table` check. A
    /// statement without result sets gets one `Affected` per row count it
    /// reported (at least one). The row counts that follow result sets (the
    /// OK packet ending a MySQL `CALL`) are not shown. After a failure
    /// (`partial`), only the result sets that arrived are kept.
    async fn result_views(
        &self,
        session_id: SessionId,
        check: Option<&EditCheck>,
        buffer: ResultBuffer,
        elapsed_ms: u64,
        partial: bool,
    ) -> Vec<StatementResultView> {
        let results = buffer.into_results();
        if results.iter().any(|r| !r.columns.is_empty()) {
            let mut views = Vec::new();
            for result in results.into_iter().filter(|r| !r.columns.is_empty()) {
                views.push(self.rows_view(session_id, check, result, elapsed_ms).await);
            }
            return views;
        }
        if partial {
            return Vec::new();
        }
        let affected = |r: &BufferedResult| StatementResultView::Affected {
            rows: r.affected.unwrap_or(0),
            last_insert_id: r.last_insert_id,
            elapsed_ms,
        };
        if results.is_empty() {
            return vec![affected(&BufferedResult::default())];
        }
        results.iter().map(affected).collect()
    }

    async fn rows_view(
        &self,
        session_id: SessionId,
        check: Option<&EditCheck>,
        result: BufferedResult,
        elapsed_ms: u64,
    ) -> StatementResultView {
        let (editable_table, key_columns, read_only_reason) = match check {
            Some(check) => editable_table(check, &result.columns).await,
            None => (None, Vec::new(), None),
        };
        let first_page = result
            .rows
            .iter()
            .take(FIRST_PAGE_ROWS)
            .map(|row| row.iter().map(Value::to_ipc).collect())
            .collect();
        let total = result.rows.len();
        let columns = result.columns.clone();
        let truncated = result.truncated;
        StatementResultView::Rows {
            source_columns: columns.iter().map(|c| c.source_column.clone()).collect(),
            columns,
            first_page,
            total_buffered: total as u64,
            has_more: total > FIRST_PAGE_ROWS,
            truncated,
            elapsed_ms,
            editable_table,
            key_columns,
            read_only_reason,
            from_only: check.is_some_and(|c| c.from.only),
            result_id: self.results.insert(session_id, result),
        }
    }

    /// One history entry per statement (redacted by [`HistoryRepo::record`],
    /// skipped when history is off). A failure to record is logged only.
    async fn record_history(
        &self,
        ctx: &EngineCtx,
        (connection_id, database): (ConnectionId, Option<String>),
        span: &StatementSpan,
        executed_at: chrono::DateTime<chrono::Utc>,
        duration_ms: u64,
        views: &[StatementResultView],
    ) {
        // Rows: buffered rows plus affected rows over every result.
        let ok = !views
            .iter()
            .any(|v| matches!(v, StatementResultView::Error { .. }));
        let rows = ok.then(|| {
            views
                .iter()
                .map(|v| match v {
                    StatementResultView::Rows { total_buffered, .. } => *total_buffered,
                    StatementResultView::Affected { rows, .. } => *rows,
                    StatementResultView::Error { .. } => 0,
                })
                .sum()
        });
        let entry = HistoryEntry {
            id: None,
            connection_id: Some(connection_id),
            database,
            sql: span.text.clone(),
            executed_at,
            duration_ms,
            ok,
            rows,
            language: HistoryLanguage::Sql,
        };
        let db = ctx.profile.db.clone();
        if let Err(e) = blocking(move || HistoryRepo::record(&db, entry)).await {
            tracing::warn!(code = %e.code, "cannot record query history");
        }
    }

    /// Up to `limit` (at most [`MAX_PAGE_ROWS`]) buffered rows from `offset`.
    pub fn fetch_page(
        &self,
        result_id: ResultId,
        offset: u64,
        limit: u32,
    ) -> NcResult<Vec<Vec<IpcValue>>> {
        let view = self.results.get(result_id)?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(view.len());
        let limit = limit.min(MAX_PAGE_ROWS) as usize;
        Ok(page_of(&view, start, limit))
    }

    /// Sorts a buffered result by `sorts` (none: back to the order the rows
    /// came in) and returns its first page; later `fetch_page` /
    /// `fetch_cell` / exports follow the new order. Values compare by type
    /// ([`nc_core::value_order`]): previews by their full values. Only the
    /// buffered rows are sorted (`truncated` says the server had more).
    pub async fn sort_result(
        &self,
        result_id: ResultId,
        sorts: Vec<ResultSort>,
    ) -> NcResult<SortedResult> {
        let view = self.results.get(result_id)?;
        let result = view.result.clone();
        let order = if sorts.is_empty() {
            None
        } else {
            let sorts: Vec<(usize, bool)> =
                sorts.iter().map(|s| (s.column as usize, s.desc)).collect();
            Some(blocking(move || Ok(value_order::sort_order(&result.rows, &sorts))).await?)
        };
        // The page of the order computed here: re-reading the store could
        // return the order of another sort that finished meanwhile.
        let view = self.results.set_order(result_id, order)?;
        Ok(SortedResult {
            first_page: page_of(&view, 0, FIRST_PAGE_ROWS),
            total_buffered: view.len() as u64,
            truncated: view.result.truncated,
            generation: view.generation,
        })
    }

    /// One cell in full (up to [`MAX_FULL_CELL_BYTES`], else
    /// `run.cell_too_large`). `row` is a position in display order
    /// `generation` (the order the grid shows): `run.result_reordered` when
    /// the result has been sorted again since.
    pub fn fetch_cell(
        &self,
        result_id: ResultId,
        row: u64,
        col: u32,
        generation: u64,
    ) -> NcResult<IpcFullValue> {
        let view = self.results.get_at(result_id, generation)?;
        let value = usize::try_from(row)
            .ok()
            .and_then(|r| view.row(r))
            .and_then(|r| r.get(col as usize))
            .ok_or_else(|| {
                NcError::new(codes::RUN_CELL_NOT_FOUND)
                    .with_param("row", row)
                    .with_param("col", col)
            })?;
        let too_large = |len: usize| NcError::new(codes::RUN_CELL_TOO_LARGE).with_param("len", len);
        Ok(match value {
            Value::Text(t) if t.len() > MAX_FULL_CELL_BYTES => return Err(too_large(t.len())),
            Value::Text(t) => IpcFullValue::Text(t.clone()),
            Value::Json(j) => {
                let text = j.to_string();
                if text.len() > MAX_FULL_CELL_BYTES {
                    return Err(too_large(text.len()));
                }
                IpcFullValue::Text(text)
            }
            Value::Bytes(b) if b.len() > MAX_FULL_CELL_BYTES => return Err(too_large(b.len())),
            Value::Bytes(b) => IpcFullValue::Bytes {
                base64: base64::engine::general_purpose::STANDARD.encode(b),
                len: b.len(),
            },
            other => IpcFullValue::Value(other.to_ipc()),
        })
    }

    pub fn release_result(&self, result_id: ResultId) {
        self.results.release(result_id);
    }

    /// Cancels the statement running on the session. Uses the canceller
    /// kept beside the session, never the session itself: the run holds it.
    pub async fn cancel_query(&self, session_id: SessionId) -> NcResult<()> {
        self.canceller(session_id)?.cancel().await
    }

    /// Turns manual transaction mode on or off. Turning it off while a
    /// transaction is open fails with `session.in_transaction`.
    pub async fn set_manual_transaction(&self, session_id: SessionId, on: bool) -> NcResult<()> {
        let session = self.editor_session(session_id)?;
        let mut session = session.lock().await;
        if !on && session.in_transaction() {
            return Err(NcError::new(codes::SESSION_IN_TRANSACTION));
        }
        session.manual_tx = on;
        Ok(())
    }

    pub async fn commit(&self, session_id: SessionId) -> NcResult<()> {
        let session = self.editor_session(session_id)?;
        let mut session = session.lock().await;
        session.commit().await
    }

    pub async fn rollback(&self, session_id: SessionId) -> NcResult<()> {
        let session = self.editor_session(session_id)?;
        let mut session = session.lock().await;
        session.rollback().await
    }

    pub async fn session_state(&self, session_id: SessionId) -> NcResult<SessionStateView> {
        let session = self.editor_session(session_id)?;
        let session = session.lock().await;
        Ok(SessionStateView {
            in_transaction: session.in_transaction(),
            manual_tx: session.manual_tx,
            database: session.database().map(str::to_owned),
        })
    }
}

/// `limit` rows of `view` from `start`, in display order.
fn page_of(view: &ResultView, start: usize, limit: usize) -> Vec<Vec<IpcValue>> {
    (start..view.len().min(start.saturating_add(limit)))
        .filter_map(|i| view.row(i))
        .map(|row| row.iter().map(Value::to_ipc).collect())
        .collect()
}

/// Characters of the offending statement quoted in
/// `run.lexer_mode_change_must_run_alone`.
const HINT_PREVIEW_CHARS: usize = 100;

/// `run.lexer_mode_change_must_run_alone` with what the UI needs to tell the
/// user which statement to run on its own: `statement_index` (0-based, among
/// the statements being run), `statement_preview` (its start, redacted) and
/// `hint = "run_statement_alone"`.
fn lexer_mode_change_error(i: usize, span: &StatementSpan) -> NcError {
    // Redact the whole statement first: a cut inside a quoted password
    // would hide it from the redaction patterns.
    let preview: String = nc_core::redact_sql(&span.text)
        .chars()
        .take(HINT_PREVIEW_CHARS)
        .collect();
    NcError::new(codes::RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE)
        .with_param("statement_index", i)
        .with_param("statement_preview", preview)
        .with_param("hint", "run_statement_alone")
}

fn index_u32(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(u32::MAX)
}

/// The statements `mode` picks, with byte spans into the whole `script`.
/// Never empty: no statement is `run.no_statement`.
fn pick_statements(
    script: &str,
    flavor: SqlFlavor,
    lexer: LexerMode,
    mode: &RunMode,
) -> NcResult<Vec<StatementSpan>> {
    let spans = match *mode {
        RunMode::All => split_with(script, flavor, lexer),
        RunMode::Selection {
            start_utf16,
            end_utf16,
        } => {
            let a = utf16_to_byte(script, start_utf16.min(end_utf16));
            let b = utf16_to_byte(script, start_utf16.max(end_utf16));
            split_with(&script[a..b], flavor, lexer)
                .into_iter()
                .map(|s| StatementSpan {
                    start: s.start + a,
                    end: s.end + a,
                    line_end: s.line_end + a,
                    text: s.text,
                })
                .collect()
        }
        RunMode::AtCursor { offset_utf16 } => {
            let spans = split_with(script, flavor, lexer);
            statement_at(&spans, utf16_to_byte(script, offset_utf16))
                .cloned()
                .into_iter()
                .collect()
        }
    };
    if spans.is_empty() {
        return Err(NcError::new(codes::RUN_NO_STATEMENT));
    }
    Ok(spans)
}

/// What the safety gate decided for the statements about to run.
pub(super) enum Gate {
    /// Every statement may run as is.
    Allow,
    /// One statement may not run on this connection: nothing runs.
    Blocked {
        statement_index: u32,
        code: &'static str,
    },
    /// These statements must be confirmed first (none is blocked).
    Confirm(Vec<ConfirmItem>),
}

/// The safety gate shared by every path that sends SQL statements
/// (scripts, grid edits): each statement is classified under `lexer` and
/// judged by [`gate_kinds`].
pub(super) fn safety_gate(
    statements: &[&str],
    flavor: SqlFlavor,
    lexer: LexerMode,
    env: Environment,
    read_only: bool,
) -> Gate {
    let items: Vec<(String, StatementKind)> = statements
        .iter()
        .map(|s| ((*s).to_owned(), classify_with(s, flavor, lexer)))
        .collect();
    gate_kinds(&items, env, read_only)
}

/// The safety gate over classified items (a preview and what it does): each
/// is judged by [`evaluate`] with the connection's environment and read-only
/// flag. One blocked item blocks them all; the others needing confirmation
/// become [`ConfirmItem`]s (previews cut to [`SQL_PREVIEW_CHARS`]).
///
/// The kinds must come from a classifier that succeeded: a caller whose
/// classifier fails returns that error instead of calling this (an
/// operation that cannot be classified is never a read).
pub(super) fn gate_kinds(
    items: &[(String, StatementKind)],
    env: Environment,
    read_only: bool,
) -> Gate {
    let decisions: Vec<SafetyDecision> = items
        .iter()
        .map(|(_, kind)| evaluate(kind, env, read_only))
        .collect();
    for (i, d) in decisions.iter().enumerate() {
        if let SafetyDecision::Block { code } = d {
            return Gate::Blocked {
                statement_index: index_u32(i),
                code,
            };
        }
    }
    let items: Vec<ConfirmItem> = decisions
        .iter()
        .zip(items)
        .enumerate()
        .filter_map(|(i, (d, (preview, _)))| confirm_item(i, d, preview))
        .collect();
    if items.is_empty() {
        Gate::Allow
    } else {
        Gate::Confirm(items)
    }
}

/// Whether the user confirmed `token`: it is the one they sent back and the
/// one handed out last (and taken by this very call, so it works once).
pub(super) fn confirmed(given: Option<&str>, issued: Option<&str>, token: &str) -> bool {
    given == Some(token) && issued == Some(token)
}

/// The token confirming a typed operation: SHA-256 (hex, via
/// [`TokenHasher`]) over `purpose`, the connection and the operation's JSON
/// form (`payload`), so it confirms that very operation and nothing else.
/// A payload that cannot be serialized (none of the operation types can
/// fail) gets a random token each time, so it can never be confirmed.
pub(super) fn op_token(conn_id: ConnectionId, purpose: &str, payload: &impl Serialize) -> String {
    let json = serde_json::to_vec(payload).unwrap_or_else(|_| {
        tracing::warn!(purpose, "operation payload cannot be serialized");
        uuid::Uuid::new_v4().as_bytes().to_vec()
    });
    let mut h = TokenHasher::new();
    h.field(purpose.as_bytes())
        .field(conn_id.to_string().as_bytes())
        .field(&json);
    h.finish()
}

/// Runs a typed (Redis / MongoDB) operation behind the safety gate: `items`
/// (each a preview and its classified kind, from a classifier that
/// succeeded: a classifier error is returned by the caller, never turned
/// into a read) are judged by [`gate_kinds`] with the connection's
/// environment and read-only flag, and `run` is awaited only when they pass.
///
/// Confirmation: `NeedsConfirmation` hands out a token bound to `purpose`,
/// the connection and `payload` ([`op_token`]) and keeps it as the
/// connection's one pending token (`OpenConnection::op_confirm`). A call
/// presenting a token takes the pending one out whether it matches or not
/// (single use); a token that does not confirm this very operation gets a
/// fresh `NeedsConfirmation`. A call that presents no token and needs no
/// confirmation leaves the pending token alone, so a read elsewhere does not
/// void a confirmation in progress.
///
/// Caller duties:
/// * `payload` must fully describe what `run` will do, since the token
///   confirms the payload and nothing else. A key-browser edit passes the
///   connection, the database and the whole [`nc_core::kv::KvOp`]; a
///   console line passes the console's session id, the database it runs in
///   (`KvConsole::db`, which follows a `SELECT` queued inside `MULTI`, so a
///   `FLUSHDB` after it names the right database), whether a `MULTI` is
///   open, and the exact arguments.
/// * `run` must not start anything before it is polled: build it lazily
///   (an `async` block), so a blocked or unconfirmed operation sends
///   nothing.
/// * A classifier error (`redis.command_refused`,
///   `redis.select_unverified`, ...) is returned as the caller's error;
///   it never becomes an item.
///
/// Errors: `run`'s, or `app.internal` when `items` is empty (a caller bug:
/// an operation always sends something, so nothing is let through
/// unjudged).
pub(super) async fn gated<T, F>(
    conn: &OpenConnection,
    purpose: &str,
    payload: &impl Serialize,
    items: Vec<(String, StatementKind)>,
    confirm_token: Option<String>,
    run: F,
) -> NcResult<GatedOutcome<T>>
where
    F: Future<Output = NcResult<T>>,
{
    if items.is_empty() {
        return Err(NcError::new(codes::APP_INTERNAL).with_detail("gated operation without items"));
    }
    let gate = gate_kinds(&items, conn.config.environment, conn.config.read_only);
    gated_with(conn, purpose, payload, gate, confirm_token, run).await
}

/// [`gated`] with the gate already decided (by [`gate_kinds`], or by
/// [`super::ddl::ddl_gate`] for DDL): the confirmation and token rules are
/// [`gated`]'s, and so are the caller duties.
pub(super) async fn gated_with<T, F>(
    conn: &OpenConnection,
    purpose: &str,
    payload: &impl Serialize,
    gate: Gate,
    confirm_token: Option<String>,
    run: F,
) -> NcResult<GatedOutcome<T>>
where
    F: Future<Output = NcResult<T>>,
{
    let issued = if confirm_token.is_some() {
        conn.take_op_confirm()
    } else {
        None
    };
    match gate {
        Gate::Allow => {}
        Gate::Blocked { code, .. } => {
            return Ok(GatedOutcome::Blocked {
                code: code.to_owned(),
            });
        }
        Gate::Confirm(items) => {
            let token = op_token(conn.config.id, purpose, payload);
            if !confirmed(confirm_token.as_deref(), issued.as_deref(), &token) {
                conn.set_op_confirm(token.clone());
                return Ok(GatedOutcome::NeedsConfirmation { token, items });
            }
        }
    }
    Ok(GatedOutcome::Done { value: run.await? })
}

/// The connection's query timeout (`None`: no limit).
pub(super) fn query_timeout(config: &ConnectionConfig) -> Option<Duration> {
    config
        .timeouts
        .query_secs
        .filter(|s| *s > 0)
        .map(|s| Duration::from_secs(u64::from(s)))
}

/// SHA-256 (hex) over length-prefixed fields, so no two inputs share an
/// encoding. Confirmation tokens are built with it.
pub(super) struct TokenHasher(Sha256);

impl TokenHasher {
    pub(super) fn new() -> Self {
        Self(Sha256::new())
    }

    pub(super) fn field(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.update((bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
        self
    }

    pub(super) fn finish(self) -> String {
        self.0
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

fn confirm_item(i: usize, decision: &SafetyDecision, text: &str) -> Option<ConfirmItem> {
    let (reason, type_name) = match decision {
        SafetyDecision::Confirm { reason } => (reason, None),
        SafetyDecision::ConfirmTypeName { reason, name } => (reason, Some(name.clone())),
        SafetyDecision::Allow | SafetyDecision::Block { .. } => return None,
    };
    Some(ConfirmItem {
        statement_index: index_u32(i),
        sql_preview: text.chars().take(SQL_PREVIEW_CHARS).collect(),
        reason: match reason {
            ConfirmReason::ProdWrite => ConfirmReasonView::ProdWrite,
            ConfirmReason::Dangerous(r) => ConfirmReasonView::Dangerous { reason: r.clone() },
        },
        type_name,
        ddl: None,
    })
}

/// SHA-256 (hex) over the session, the script, the run mode, the lexer mode
/// and client charset, and the exact statement spans: any change asks for confirmation again.
/// Each field is length-prefixed so no two inputs share an encoding.
fn confirmation_token(
    session_id: SessionId,
    script: &str,
    mode: &RunMode,
    (lexer, charset): (LexerMode, Option<&str>),
    spans: &[StatementSpan],
) -> String {
    let mut h = TokenHasher::new();
    h.field(session_id.to_string().as_bytes());
    h.field(script.as_bytes());
    let mode = match *mode {
        RunMode::All => "all".to_owned(),
        RunMode::Selection {
            start_utf16,
            end_utf16,
        } => format!("selection:{start_utf16}:{end_utf16}"),
        RunMode::AtCursor { offset_utf16 } => format!("at_cursor:{offset_utf16}"),
    };
    h.field(mode.as_bytes());
    h.field(charset.unwrap_or("").as_bytes());
    h.field(&[
        u8::from(lexer.backslash_escapes),
        u8::from(lexer.ansi_quotes),
    ]);
    for s in spans {
        h.field(format!("{}:{}", s.start, s.end).as_bytes());
    }
    h.finish()
}

/// Runs one statement, bounded by `timeout`: when it fires the statement is
/// cancelled and reported as `run.timeout` (or as what it really ended with,
/// if it finished meanwhile). A statement that does not stop within
/// [`CANCEL_GRACE`] is abandoned along with its server session.
async fn execute_bounded(
    session: &mut EditorSession,
    sql: &str,
    buffer: &mut ResultBuffer,
    timeout: Option<Duration>,
    canceller: &dyn QueryCanceller,
) -> NcResult<()> {
    let opts = ExecOptions::default();
    let res = bounded(session.execute(sql, &opts, buffer), timeout, canceller).await;
    res.unwrap_or_else(|abandoned| {
        session.abandon();
        Err(abandoned)
    })
}

/// Awaits `exec` (a statement running on some session), bounded by
/// `timeout`: when it fires the statement is cancelled through `canceller`
/// and reported as `run.timeout` (or as what it really ended with, if it
/// finished meanwhile). `Err` when it did not stop within [`CANCEL_GRACE`]:
/// the caller must give up on that session; the error is `run.timeout` with
/// `outcome_unknown`.
pub(super) async fn bounded(
    exec: impl std::future::Future<Output = NcResult<()>>,
    timeout: Option<Duration>,
    canceller: &dyn QueryCanceller,
) -> Result<NcResult<()>, NcError> {
    let Some(limit) = timeout else {
        return Ok(exec.await);
    };
    let timed_out = || NcError::new(codes::RUN_TIMEOUT).with_param("secs", limit.as_secs());
    tokio::pin!(exec);
    if let Ok(res) = tokio::time::timeout(limit, &mut exec).await {
        return Ok(res);
    }
    if let Err(e) = canceller.cancel().await {
        tracing::warn!(code = %e.code, "cannot cancel a statement that timed out");
    }
    match tokio::time::timeout(CANCEL_GRACE, &mut exec).await {
        Ok(Err(e)) if e.code == codes::QUERY_CANCELED => Ok(Err(timed_out())),
        Ok(res) => Ok(res),
        // It may have run to completion: the UI must say so (never re-run a
        // write blindly).
        Err(_) => Err(timed_out().with_param("outcome_unknown", true)),
    }
}

/// What deciding `editable_table` needs besides the result's columns: set
/// only for a statement that is a [`single_table_select`].
struct EditCheck {
    introspector: Arc<dyn SchemaIntrospector>,
    /// The table the statement's `FROM` names.
    from: FromTable,
    flavor: SqlFlavor,
    /// The session's database as last set (`None`: server default).
    current_db: Option<String>,
}

/// Whether `table` (a result's source table) is the table `from` names.
/// Names compare exactly (`from` is already folded the way the server
/// folds it). An unqualified MySQL name must also be in the session's
/// database when that is known; an unqualified Postgres name matches the
/// table in whatever schema it is (the search path is not known here).
fn from_matches(
    from: &FromTable,
    table: &TableRef,
    flavor: SqlFlavor,
    current_db: Option<&str>,
) -> bool {
    let Some((name, qualifiers)) = from.parts.split_last() else {
        return false;
    };
    if *name != table.name {
        return false;
    }
    let schema = table.schema.as_deref();
    match (flavor, qualifiers) {
        (SqlFlavor::MySql, []) => current_db.is_none_or(|db| db == table.database),
        (SqlFlavor::Postgres, []) => true,
        (SqlFlavor::MySql, [db]) => *db == table.database,
        (SqlFlavor::Postgres, [s]) => schema == Some(s.as_str()),
        (SqlFlavor::Postgres, [db, s]) => *db == table.database && schema == Some(s.as_str()),
        _ => false,
    }
}

/// The table the grid may edit, its key and why not: every column read from
/// the same table, which is the table the statement's `FROM` names (a view
/// reports its base table, see [`from_matches`]), and that table's primary
/// key (or a unique NOT NULL key) among the columns' source names (aliases
/// do not matter, look-alike display names do not count); see
/// [`editability`]. Read-only (`edit.keys_unavailable`) when the keys
/// cannot be read.
async fn editable_table(
    check: &EditCheck,
    columns: &[ColumnMeta],
) -> (Option<TableRef>, Vec<String>, Option<String>) {
    const NOT_EDITABLE: (Option<TableRef>, Vec<String>, Option<String>) = (None, Vec::new(), None);
    let Some(table) = columns.first().and_then(|c| c.source_table.clone()) else {
        return NOT_EDITABLE;
    };
    if !from_matches(
        &check.from,
        &table,
        check.flavor,
        check.current_db.as_deref(),
    ) {
        return NOT_EDITABLE;
    }
    let mut sources = Vec::with_capacity(columns.len());
    for c in columns {
        match (&c.source_table, c.source_column.as_deref()) {
            (Some(t), Some(source)) if *t == table => sources.push(source),
            _ => return NOT_EDITABLE,
        }
    }
    let (_, edit) = editability(
        check.introspector.as_ref(),
        &table,
        check.flavor,
        check.from.only,
        Some(&sources),
    )
    .await;
    match edit {
        Editability::Editable(key) => (Some(table), key, None),
        Editability::ReadOnly(reason) => (None, Vec::new(), Some(reason.to_owned())),
    }
}

#[cfg(test)]
pub(super) mod tests;
