//! Applying previewed DDL (design §4, spec §10): the safety gate, the lock
//! policy and the statement executor. Nothing runs that the preview did not
//! show: the callers (table design, object edits) render the statements,
//! hash them against the preview, and hand the very same list here.
//!
//! * [`Engine::gated_ddl`]: statements that need the lock
//!   (`requires_lock`) are refused until the user picks "Run with lock"
//!   (`ddl.lock_required`, nothing runs, no token); then the safety gate of
//!   every other operation ([`ddl_gate`]): read-only connections block DDL,
//!   Prod confirms it, a drop or a `data_loss` statement confirms in every
//!   environment.
//! * [`Engine::execute_ddl`]: runs them in order on a dedicated session
//!   (never an editor's, where the user may have changed settings), after
//!   the dialect's `ddl_session_setup`. A Postgres run of transactional
//!   statements runs in one transaction; anything else runs alone. The
//!   first failure stops everything and the report says what ran. It is
//!   [`Engine::open_ddl_session`] then [`Engine::run_ddl`]: an object edit
//!   runs its probe and restore on that same session.

use super::run::{Gate, GatedOutcome, bounded, gate_kinds, gated_with, query_timeout};
use super::sessions::{OpenConnection, blocking};
use super::{Engine, EngineCtx};
use crate::ipc::error::IpcError;
use nc_core::ddl::{DdlFailure, DdlOptions, DdlStatement, Impact, LockMode, ServerVersion};
use nc_core::model::SchemaChange;
use nc_core::sql::{DangerReason, classify_with};
use nc_core::{
    Environment, ExecOptions, LexerMode, NcError, NcResult, ResultBuffer, SessionOptions,
    SqlDialect, SqlFlavor, SqlSession, StatementKind, Value, codes,
};
use nc_profile::ProfileSettingsRepo;
use serde::Serialize;
use specta::Type;
use std::collections::BTreeMap;
use std::future::Future;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

/// The labels of a previewed DDL statement, shown in its confirmation item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct DdlItemInfo {
    pub impact: Impact,
    pub data_loss: bool,
    /// Translated as `ddl.explain.<key>`.
    pub explain_key: String,
    pub params: BTreeMap<String, String>,
}

impl DdlItemInfo {
    fn of(s: &DdlStatement) -> Self {
        Self {
            impact: s.impact,
            data_loss: s.data_loss,
            explain_key: s.explain_key.clone(),
            params: s.params.clone(),
        }
    }
}

/// Statements that run together: a run of consecutive transactional
/// statements, or one statement that runs alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Indexes into the statements.
    pub range: Range<usize>,
    pub transactional: bool,
}

/// What an apply did.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct DdlApplyReport {
    /// Statements that ran and stay done, counted from the first: a
    /// rolled-back Postgres transaction counts as not run.
    pub executed: u32,
    pub total: u32,
    /// The statement that stopped the apply; `None` when all ran.
    pub failure: Option<DdlFailureView>,
    /// Problems that did not stop it (a failed cleanup).
    pub warnings: Vec<IpcError>,
    /// The diff changes whose statements all ran, in order (from
    /// `DdlStatement::changes`). [`Engine::execute_ddl`] leaves it empty
    /// for the caller to fill, or `None` when the outcome of a statement is
    /// unknown (the connection was lost, or the client timed out, while it
    /// ran): the caller then keeps `None`, and the reload takes the no-log
    /// merge path.
    pub applied: Option<Vec<SchemaChange>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct DdlFailureView {
    /// 0-based, among the statements.
    pub statement_index: u32,
    /// `ddl.algorithm_unsupported`, `ddl.table_busy`,
    /// `ddl.concurrent_index_failed`, or the error as the server gave it.
    pub error: IpcError,
    /// The server refused the online clause: offer "Run again with lock".
    pub retry_with_lock: bool,
    /// The object text to restore (object edits); `None` for tables.
    pub original_ddl: Option<String>,
}

/// The statements in run order, grouped: consecutive transactional
/// statements form one segment, each other statement is its own.
pub(super) fn segments(statements: &[DdlStatement]) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    for (i, s) in statements.iter().enumerate() {
        match out.last_mut() {
            Some(last) if last.transactional && s.transactional => last.range.end = i + 1,
            _ => out.push(Segment {
                range: i..i + 1,
                transactional: s.transactional,
            }),
        }
    }
    out
}

/// How many statements need the lock the user has not allowed (`None`
/// when none, or when the lock is allowed).
pub(super) fn lock_blocked(statements: &[DdlStatement], mode: LockMode) -> Option<u32> {
    let n = statements.iter().filter(|s| s.requires_lock).count();
    (mode == LockMode::Safe && n > 0).then(|| u32::try_from(n).unwrap_or(u32::MAX))
}

/// The safety gate over previewed statements: each `sql` is classified
/// under `lexer` (the mode the apply session runs under); a `data_loss`
/// statement the classifier does not already find dangerous becomes
/// `Dangerous(DataLoss { object })`, so it confirms in every environment.
/// Confirmation items carry the statements' labels ([`DdlItemInfo`]).
pub(super) fn ddl_gate(
    statements: &[DdlStatement],
    flavor: SqlFlavor,
    lexer: LexerMode,
    env: Environment,
    read_only: bool,
    object: &str,
) -> Gate {
    let items: Vec<(String, StatementKind)> = statements
        .iter()
        .map(|s| {
            let kind = match classify_with(&s.sql, flavor, lexer) {
                danger @ StatementKind::Dangerous(_) => danger,
                _ if s.data_loss => StatementKind::Dangerous(DangerReason::DataLoss {
                    object: object.to_owned(),
                }),
                // A rendered DDL statement is never a read, whatever the
                // classifier makes of it.
                StatementKind::Read => StatementKind::Ddl,
                kind => kind,
            };
            (s.sql.clone(), kind)
        })
        .collect();
    match gate_kinds(&items, env, read_only) {
        Gate::Confirm(mut items) => {
            for item in &mut items {
                item.ddl = statements
                    .get(item.statement_index as usize)
                    .map(DdlItemInfo::of);
            }
            Gate::Confirm(items)
        }
        other => other,
    }
}

impl Engine {
    /// Runs `run` (the apply of `statements`) behind the lock policy and the
    /// safety gate. Statements with `requires_lock` in [`LockMode::Safe`]:
    /// `Blocked { code: "ddl.lock_required" }`, nothing runs and no token is
    /// issued (the UI lists those statements from its preview). Otherwise
    /// [`ddl_gate`] and the token rules of [`super::run::gated`]; the token
    /// is bound to `payload`, every statement in full (SQL and labels), the
    /// lock mode and `lexer`. `object` names what a `data_loss` statement may lose data
    /// in (the qualified table).
    #[allow(clippy::too_many_arguments)]
    pub async fn gated_ddl<T, F>(
        &self,
        conn: &OpenConnection,
        purpose: &str,
        payload: &impl Serialize,
        statements: &[DdlStatement],
        lock_mode: LockMode,
        lexer: LexerMode,
        object: &str,
        confirm_token: Option<String>,
        run: F,
    ) -> NcResult<GatedOutcome<T>>
    where
        F: Future<Output = NcResult<T>>,
    {
        if statements.is_empty() {
            return Err(
                NcError::new(codes::APP_INTERNAL).with_detail("gated DDL without statements")
            );
        }
        if lock_blocked(statements, lock_mode).is_some() {
            return Ok(GatedOutcome::Blocked {
                code: codes::DDL_LOCK_REQUIRED.to_owned(),
            });
        }
        let flavor = conn.sql()?.dialect().flavor();
        let config = &conn.config;
        let gate = ddl_gate(
            statements,
            flavor,
            lexer,
            config.environment,
            config.read_only,
            object,
        );
        let lexer = (lexer.backslash_escapes, lexer.ansi_quotes);
        let payload = (payload, statements, lock_mode, lexer);
        gated_with(conn, purpose, &payload, gate, confirm_token, run).await
    }

    /// Runs `statements` in order (see the module docs) on a new session in
    /// `database`: [`Engine::open_ddl_session`], then [`Engine::run_ddl`].
    ///
    /// Errors (nothing ran): `ddl.lock_required` when a statement needs the
    /// lock and `opts.lock_mode` is `Safe` (the gate refuses it first; this
    /// is defence in depth), the session cannot be opened, or a setup
    /// statement failed.
    pub async fn execute_ddl(
        &self,
        conn: &OpenConnection,
        database: Option<&str>,
        statements: &[DdlStatement],
        opts: &DdlOptions,
    ) -> NcResult<DdlApplyReport> {
        if lock_blocked(statements, opts.lock_mode).is_some() {
            return Err(NcError::new(codes::DDL_LOCK_REQUIRED));
        }
        let mut session = self.open_ddl_session(conn, database, opts).await?;
        self.run_ddl(&mut session, statements, opts).await
    }

    /// A new session in `database` with the connection's read-only flag
    /// (never an editor's, where the user may have changed settings), after
    /// `ddl_session_setup(opts)`. Every call on it is bounded by the query
    /// timeout. Errors: the session cannot be opened, or a setup statement
    /// failed.
    pub async fn open_ddl_session(
        &self,
        conn: &OpenConnection,
        database: Option<&str>,
        opts: &DdlOptions,
    ) -> NcResult<DdlSession> {
        let sql = conn.sql()?;
        let dialect = sql.dialect();
        let session = sql
            .open_session(SessionOptions {
                database: database.map(str::to_owned),
                read_only: conn.config.read_only,
            })
            .await?;
        let mut session = DdlSession {
            apply: ApplySession {
                session,
                timeout: query_timeout(&conn.config),
                limits: self.result_limits,
                abandoned: false,
            },
            dialect,
            transaction_setup: Vec::new(),
        };
        for setup in session.dialect.ddl_session_setup(opts) {
            session.apply.run(&setup).await?;
        }
        Ok(session)
    }

    /// Runs `statements` in order (see the module docs) on `session`. Each
    /// statement is bounded by the query timeout; when it fires, the
    /// statement is cancelled on the server (`KILL QUERY` / Postgres
    /// cancel, as the editor's cancel does).
    ///
    /// The first failure stops the apply. A Postgres transaction is rolled
    /// back. A statement with `cleanup_on_failure` runs it (best effort; a
    /// failed cleanup is a warning) unless the server said the name exists
    /// (`42P07`, `42710`: the cleanup would drop the other object of that
    /// name). The error is mapped by the dialect's `ddl_failure`:
    /// `ddl.algorithm_unsupported {statement}` (offers the lock),
    /// `ddl.table_busy {statement, secs}`; a cleaned-up statement with
    /// `params.index` reports `ddl.concurrent_index_failed {index}`; any
    /// other keeps the server's error. `statement` is 1-based.
    ///
    /// A statement with `no_lock_timeout` runs with `SET lock_timeout = 0`
    /// (Postgres), restored before anything runs after it. A failed
    /// Postgres `COMMIT` is reported at the transaction's last statement.
    /// A statement that times out or loses its connection (or such a
    /// `COMMIT`) leaves `applied` `None`: its outcome is unknown.
    ///
    /// Errors (nothing ran): `ddl.lock_required`, as [`Engine::execute_ddl`].
    pub async fn run_ddl(
        &self,
        session: &mut DdlSession,
        statements: &[DdlStatement],
        opts: &DdlOptions,
    ) -> NcResult<DdlApplyReport> {
        if lock_blocked(statements, opts.lock_mode).is_some() {
            return Err(NcError::new(codes::DDL_LOCK_REQUIRED));
        }
        let transactional_ddl = session.transactional();
        let mut run = Executor {
            session,
            opts,
            statements,
            report: DdlApplyReport {
                executed: 0,
                total: u32::try_from(statements.len()).unwrap_or(u32::MAX),
                failure: None,
                warnings: Vec::new(),
                applied: Some(Vec::new()),
            },
        };
        for segment in segments(statements) {
            let ok = if segment.transactional && transactional_ddl {
                run.transaction(segment.range).await
            } else {
                // Without transactional DDL every statement runs alone.
                let mut ok = true;
                for i in segment.range {
                    ok = run.alone(i).await;
                    if !ok {
                        break;
                    }
                }
                ok
            };
            if !ok {
                break;
            }
        }
        Ok(run.report)
    }

    /// The options to render and run an apply on `conn`: its server, the
    /// profile's lock timeout and its query timeout (`None` when it has
    /// none).
    pub async fn ddl_options(
        &self,
        ctx: &EngineCtx,
        conn: &OpenConnection,
        lock_mode: LockMode,
    ) -> NcResult<DdlOptions> {
        let server = ServerVersion::parse(&conn.server)?;
        let db = ctx.profile.db.clone();
        let lock_timeout_secs =
            blocking(move || ProfileSettingsRepo::ddl_lock_timeout_secs(&db)).await?;
        Ok(DdlOptions {
            server,
            lock_mode,
            lock_timeout_secs,
            statement_timeout_secs: conn.config.timeouts.query_secs.filter(|s| *s > 0),
        })
    }
}

/// Set (Postgres) before a statement with `no_lock_timeout`.
const NO_LOCK_TIMEOUT: &str = "SET lock_timeout = 0";

/// SQLSTATEs saying a relation or constraint of that name already exists:
/// the name is someone else's, so the cleanup must not drop it.
const NAME_EXISTS: [&str; 2] = ["42P07", "42710"];

/// Whether a statement that failed with `e` may still have run (or still
/// be running): the client timed out, or the connection was lost.
pub(super) fn outcome_unknown(e: &NcError) -> bool {
    e.code == codes::RUN_TIMEOUT || e.code == codes::SESSION_CONNECTION_LOST
}

/// The apply's own session; every call is bounded by the query timeout.
struct ApplySession {
    session: Box<dyn SqlSession>,
    timeout: Option<Duration>,
    limits: (usize, usize),
    /// A statement did not stop when cancelled: nothing more may be sent.
    abandoned: bool,
}

impl ApplySession {
    async fn run(&mut self, sql: &str) -> NcResult<()> {
        self.query(sql).await.map(|_| ())
    }

    /// Runs `sql`; what it returned.
    async fn query(&mut self, sql: &str) -> NcResult<ResultBuffer> {
        let canceller = self.session.canceller();
        let mut buffer = ResultBuffer::new(self.limits.0, self.limits.1);
        let opts = ExecOptions::default();
        let res = bounded(
            self.session.execute(sql, &opts, &mut buffer),
            self.timeout,
            canceller.as_ref(),
        )
        .await;
        self.settle(res).map(|()| buffer)
    }

    async fn begin(&mut self) -> NcResult<()> {
        let canceller = self.session.canceller();
        let res = bounded(self.session.begin(), self.timeout, canceller.as_ref()).await;
        self.settle(res)
    }

    async fn commit(&mut self) -> NcResult<()> {
        let canceller = self.session.canceller();
        let res = bounded(self.session.commit(), self.timeout, canceller.as_ref()).await;
        self.settle(res)
    }

    async fn rollback(&mut self) -> NcResult<()> {
        let canceller = self.session.canceller();
        let res = bounded(self.session.rollback(), self.timeout, canceller.as_ref()).await;
        self.settle(res)
    }

    fn settle(&mut self, res: Result<NcResult<()>, NcError>) -> NcResult<()> {
        res.unwrap_or_else(|abandoned| {
            self.abandoned = true;
            Err(abandoned)
        })
    }
}

/// A dedicated apply session ([`Engine::open_ddl_session`]): its setup ran,
/// and every call on it is bounded by the query timeout.
pub struct DdlSession {
    apply: ApplySession,
    dialect: Arc<dyn SqlDialect>,
    /// Run right after each `BEGIN` of [`Engine::run_ddl`], so they hold for
    /// that transaction only (an object edit's Postgres `search_path`).
    pub(super) transaction_setup: Vec<String>,
}

impl DdlSession {
    /// Runs one statement outside [`Engine::run_ddl`] (an object edit's
    /// probe and restore).
    pub(super) async fn run(&mut self, sql: &str) -> NcResult<()> {
        self.apply.run(sql).await
    }

    /// The first row `sql` returned, each value as text (`NULL`: `None`);
    /// `None` when it returned no row.
    pub(super) async fn query_row(&mut self, sql: &str) -> NcResult<Option<Vec<Option<String>>>> {
        let buffer = self.apply.query(sql).await?;
        let row = buffer
            .into_results()
            .into_iter()
            .next()
            .and_then(|r| r.rows.into_iter().next());
        Ok(row.map(|row| {
            row.into_iter()
                .map(|v| match v {
                    Value::Text(s) => Some(s),
                    Value::Bytes(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                    Value::Null => None,
                    other => Some(other.to_display_string()),
                })
                .collect()
        }))
    }

    /// See [`nc_core::SqlSession::refresh_lexer_mode`].
    pub(super) async fn refresh_lexer_mode(&mut self) -> NcResult<LexerMode> {
        self.apply.session.refresh_lexer_mode().await
    }

    /// A statement did not stop when cancelled: nothing more may be sent.
    pub(super) fn abandoned(&self) -> bool {
        self.apply.abandoned
    }

    /// Transactional statements run in one transaction (Postgres).
    pub(super) fn transactional(&self) -> bool {
        self.apply.session.flavor() == SqlFlavor::Postgres
    }
}

/// One apply in progress: what runs, and what the report says so far.
struct Executor<'a> {
    session: &'a mut DdlSession,
    opts: &'a DdlOptions,
    statements: &'a [DdlStatement],
    report: DdlApplyReport,
}

impl Executor<'_> {
    /// Runs `range` in one transaction; `false` when it failed (rolled back).
    async fn transaction(&mut self, range: Range<usize>) -> bool {
        if let Err(e) = self.session.apply.begin().await {
            self.fail(range.start, e, false);
            return false;
        }
        for setup in self.session.transaction_setup.clone() {
            if let Err(e) = self.session.apply.run(&setup).await {
                self.rollback().await;
                // No statement of the range was sent.
                self.fail(range.start, e, false);
                return false;
            }
        }
        for i in range.clone() {
            if let Err(e) = self.session.apply.run(&self.statements[i].sql).await {
                self.rollback().await;
                let unknown = outcome_unknown(&e);
                let (error, retry) = self.mapped(i, e, false);
                self.fail_with(i, error, retry, unknown);
                return false;
            }
        }
        // A commit that fails is rolled back by the server; one that timed
        // out or lost its connection may have committed.
        if let Err(e) = self.session.apply.commit().await {
            let unknown = outcome_unknown(&e);
            self.fail(range.end - 1, e, unknown);
            return false;
        }
        self.report.executed += u32::try_from(range.len()).unwrap_or(u32::MAX);
        true
    }

    /// Rolls the transaction back after a failure, unless the session was
    /// abandoned.
    async fn rollback(&mut self) {
        if !self.session.apply.abandoned
            && let Err(r) = self.session.apply.rollback().await
        {
            tracing::warn!(code = %r.code, "rollback after a failed DDL statement failed");
        }
    }

    /// Runs statement `i` on its own; `false` when the apply must stop.
    async fn alone(&mut self, i: usize) -> bool {
        let statements = self.statements;
        let s = &statements[i];
        if s.no_lock_timeout
            && let Err(e) = self.session.apply.run(NO_LOCK_TIMEOUT).await
        {
            // The statement was not sent.
            self.fail(i, e, false);
            return false;
        }
        let res = self.session.apply.run(&s.sql).await;
        let cleanup = match &res {
            Err(e) if !self.session.apply.abandoned => {
                s.cleanup_on_failure.as_deref().filter(|_| !name_exists(e))
            }
            _ => None,
        };
        let more = i + 1 < statements.len();
        // Restored before anything else runs: a cleanup may block writers.
        let restored = if s.no_lock_timeout
            && !self.session.apply.abandoned
            && ((res.is_ok() && more) || cleanup.is_some())
        {
            // As the Postgres `ddl_session_setup` sets it.
            let restore = format!("SET lock_timeout = '{}s'", self.opts.lock_timeout_secs);
            self.session.apply.run(&restore).await
        } else {
            Ok(())
        };
        match res {
            Ok(()) => {
                self.report.executed += 1;
                if let Err(e) = restored {
                    // The next statement cannot run under the right timeout.
                    self.fail(i + 1, e, false);
                    return false;
                }
                true
            }
            Err(e) => {
                let mut cleaned = false;
                match (restored, cleanup) {
                    (Err(r), _) => self.report.warnings.push(IpcError::from(r)),
                    (Ok(()), Some(cleanup)) => match self.session.apply.run(cleanup).await {
                        Ok(()) => cleaned = true,
                        Err(c) => self.report.warnings.push(IpcError::from(c)),
                    },
                    (Ok(()), None) => {}
                }
                let unknown = outcome_unknown(&e);
                let (error, retry) = self.mapped(i, e, cleaned && !unknown);
                self.fail_with(i, error, retry, unknown);
                false
            }
        }
    }

    /// The error statement `i` failed with, as the UI shows it, and whether
    /// to offer "Run again with lock" (see [`Engine::execute_ddl`]).
    fn mapped(&self, i: usize, e: NcError, cleaned: bool) -> (NcError, bool) {
        let number = i + 1;
        let with_detail = |mut new: NcError| {
            new.detail = e.detail.clone();
            new
        };
        match self.session.dialect.ddl_failure(&e) {
            DdlFailure::AlgorithmUnsupported => (
                with_detail(
                    NcError::new(codes::DDL_ALGORITHM_UNSUPPORTED).with_param("statement", number),
                ),
                true,
            ),
            DdlFailure::LockTimeout => (
                with_detail(
                    NcError::new(codes::DDL_TABLE_BUSY)
                        .with_param("statement", number)
                        .with_param("secs", self.opts.lock_timeout_secs),
                ),
                false,
            ),
            DdlFailure::Other => match self.statements[i].params.get("index") {
                Some(index) if cleaned => (
                    with_detail(
                        NcError::new(codes::DDL_CONCURRENT_INDEX_FAILED).with_param("index", index),
                    ),
                    false,
                ),
                _ => (e, false),
            },
        }
    }

    fn fail(&mut self, i: usize, error: NcError, unknown: bool) {
        self.fail_with(i, error, false, unknown);
    }

    fn fail_with(&mut self, i: usize, error: NcError, retry_with_lock: bool, unknown: bool) {
        self.report.failure = Some(DdlFailureView {
            statement_index: u32::try_from(i).unwrap_or(u32::MAX),
            error: IpcError::from(error),
            retry_with_lock,
            original_ddl: None,
        });
        if unknown {
            self.report.applied = None;
        }
    }
}

/// The server refused a name as taken (`42P07`, `42710`).
fn name_exists(e: &NcError) -> bool {
    e.params
        .get("sqlstate")
        .is_some_and(|s| NAME_EXISTS.contains(&s.as_str()))
}

#[cfg(test)]
mod tests;
