//! Open connections and editor sessions.
//!
//! Lost connections (spec §8.4, Review Focus #5): when a driver reports
//! `session.connection_lost`, the editor session is marked dead and the
//! statement is never re-run. The next run opens a fresh session; if a
//! transaction was open when the old one died, that run gets the warning
//! `session.reopened_transaction_lost`. Metadata pools reconnect on their own
//! (the drivers' pools already do).

use super::connect::{
    self, CLOSE_GRACE, ConnectInput, Established, StepLog, TestReport, TestStepKind, db_timeout,
};
use super::data::DataState;
use super::host_keys::{AppHostKeyVerifier, HOST_KEY_PROMPT_TIMEOUT, HostKeyPrompts, PromptSink};
use super::mongo::MongoOps;
use super::redis::{ConsoleEntry, ConsoleStopper};
use super::run::ResultStore;
use super::{ConnectionState, ConnectionStatus, EngineCtx, StatusSink};
use crate::commands::connections::SecretsUpdate;
use crate::ipc::error::IpcError;
use async_trait::async_trait;
use nc_core::document::DocumentConnection;
use nc_core::kv::KeyValueConnection;
use nc_core::{
    Connection, ConnectionConfig, ConnectionId, DriverRegistry, ExecOptions, ExecSink, LexerMode,
    NcError, NcResult, Paradigm, QueryCanceller, ServerInfo, SessionId, SessionOptions,
    SqlConnection, SqlFlavor, SqlSession, codes,
};
use nc_profile::{ConnectionRepo, OpenProfile};
use nc_tunnel::{Tunnel, TunnelStatus};
use serde::Serialize;
use specta::Type;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How long closing (or a query timeout) waits for a running statement to
/// be cancelled.
pub(super) const CANCEL_GRACE: Duration = Duration::from_secs(2);

/// What the UI shows for an open connection (the status bar shows
/// `server.product` and `server.version`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ConnectionStatusView {
    pub conn_id: ConnectionId,
    pub server: ServerInfo,
    pub via_tunnel: bool,
    /// Non-fatal problems noticed while connecting (`Connection::warnings`),
    /// e.g. `tls.prefer_plaintext_fallback`.
    pub warnings: Vec<IpcError>,
}

/// A connection that is open, with its SSH tunnel when it has one.
pub struct OpenConnection {
    pub config: ConnectionConfig,
    pub conn: Box<dyn Connection>,
    tunnel: Mutex<Option<Tunnel>>,
    tunnel_status: Option<watch::Receiver<TunnelStatus>>,
    pub server: ServerInfo,
    pub warnings: Vec<NcError>,
    /// Data sessions and the pending edit confirmation (see [`super::data`]).
    pub(super) data: DataState,
    /// The token handed out by the last typed (Redis / MongoDB) operation
    /// that needed confirming: one pending token per connection (see
    /// [`super::run::gated`]).
    pub(super) op_confirm: Mutex<Option<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `session.wrong_paradigm`: the operation needs a connection of the
/// `expected` paradigm.
fn wrong_paradigm(expected: Paradigm) -> NcError {
    let name = match expected {
        Paradigm::Sql => "sql",
        Paradigm::KeyValue => "key_value",
        Paradigm::Document => "document",
    };
    NcError::new(codes::SESSION_WRONG_PARADIGM).with_param("expected", name)
}

impl OpenConnection {
    fn new(config: ConnectionConfig, est: Established, server: ServerInfo) -> Self {
        let warnings = est.conn.warnings();
        Self {
            config,
            tunnel_status: est.tunnel.as_ref().map(Tunnel::status),
            tunnel: Mutex::new(est.tunnel),
            conn: est.conn,
            server,
            warnings,
            data: DataState::default(),
            op_confirm: Mutex::default(),
        }
    }

    /// Takes the pending operation token out (it is good for one use).
    pub(super) fn take_op_confirm(&self) -> Option<String> {
        lock(&self.op_confirm).take()
    }

    /// Makes `token` the pending operation token, replacing any other.
    pub(super) fn set_op_confirm(&self, token: String) {
        *lock(&self.op_confirm) = Some(token);
    }

    pub fn via_tunnel(&self) -> bool {
        self.tunnel_status.is_some()
    }

    /// The SQL API (`session.wrong_paradigm`, `expected = sql`, on another
    /// kind of connection).
    pub fn sql(&self) -> NcResult<&dyn SqlConnection> {
        self.conn
            .as_sql()
            .ok_or_else(|| wrong_paradigm(Paradigm::Sql))
    }

    /// The key-value (Redis) API (`session.wrong_paradigm`, `expected =
    /// key_value`, on another kind of connection).
    pub fn kv(&self) -> NcResult<&dyn KeyValueConnection> {
        self.conn
            .as_key_value()
            .ok_or_else(|| wrong_paradigm(Paradigm::KeyValue))
    }

    /// The document (MongoDB) API (`session.wrong_paradigm`, `expected =
    /// document`, on another kind of connection).
    pub fn doc(&self) -> NcResult<&dyn DocumentConnection> {
        self.conn
            .as_document()
            .ok_or_else(|| wrong_paradigm(Paradigm::Document))
    }

    /// The tunnel gave up reconnecting: nothing can go through any more.
    pub fn is_down(&self) -> bool {
        self.tunnel_status
            .as_ref()
            .is_some_and(|rx| matches!(*rx.borrow(), TunnelStatus::Down(_)))
    }

    pub fn view(&self) -> ConnectionStatusView {
        ConnectionStatusView {
            conn_id: self.config.id,
            server: self.server.clone(),
            via_tunnel: self.via_tunnel(),
            warnings: self.warnings.iter().cloned().map(IpcError::from).collect(),
        }
    }

    /// Closes the connection, then the tunnel. Bounded: a server that does
    /// not answer is abandoned after [`CLOSE_GRACE`].
    async fn shutdown(&self) {
        let _ = tokio::time::timeout(CLOSE_GRACE, self.conn.close()).await;
        let tunnel = lock(&self.tunnel).take();
        if let Some(t) = tunnel {
            t.close().await;
        }
    }
}

/// The canceller of an editor session. It stays the same object when the
/// session is reopened after a lost connection, so a copy handed out
/// earlier keeps cancelling the current server-side session.
pub struct SessionCanceller {
    current: Mutex<Arc<dyn QueryCanceller>>,
}

impl SessionCanceller {
    fn new(inner: Arc<dyn QueryCanceller>) -> Self {
        Self {
            current: Mutex::new(inner),
        }
    }

    fn replace(&self, inner: Arc<dyn QueryCanceller>) {
        *lock(&self.current) = inner;
    }
}

#[async_trait]
impl QueryCanceller for SessionCanceller {
    async fn cancel(&self) -> NcResult<()> {
        let inner = lock(&self.current).clone();
        inner.cancel().await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Health {
    Alive,
    /// The connection was lost; `transaction_lost` when a transaction was open.
    Dead {
        transaction_lost: bool,
    },
}

/// One editor tab's server-side session (keeps the current database,
/// session variables and transaction).
pub struct EditorSession {
    pub id: SessionId,
    pub conn_id: ConnectionId,
    conn: Arc<OpenConnection>,
    session: Box<dyn SqlSession>,
    /// Cancels the statement running on this session; usable without
    /// locking the session.
    pub canceller: Arc<dyn QueryCanceller>,
    swap: Arc<SessionCanceller>,
    /// Manual transaction mode: a run opens a transaction first if none is open.
    pub manual_tx: bool,
    database: Option<String>,
    health: Health,
    /// The confirmation token handed out by the last run that needed one.
    /// Every run takes it, so it is good for the very next run only.
    pub(super) pending_confirm: Option<String>,
    /// Warnings (`session.reopened_transaction_lost`) not yet delivered with
    /// a completed run.
    pub(super) pending_warnings: Vec<NcError>,
}

/// Whether a driver error means the server-side session is gone: the
/// connection was lost, or a refused `LOAD DATA LOCAL INFILE` left it
/// mid-protocol. Either way the next run opens a new session.
pub(super) fn ends_session(e: &NcError) -> bool {
    e.code == codes::SESSION_CONNECTION_LOST || e.code == codes::RUN_LOCAL_INFILE_UNSUPPORTED
}

fn connection_lost(transaction_lost: bool) -> NcError {
    NcError::new(codes::SESSION_CONNECTION_LOST).with_param("transaction_lost", transaction_lost)
}

impl EditorSession {
    fn options(&self) -> SessionOptions {
        SessionOptions {
            database: self.database.clone(),
            read_only: self.conn.config.read_only,
        }
    }

    pub fn is_dead(&self) -> bool {
        self.health != Health::Alive
    }

    /// The database the session uses (as asked for, or as switched to by a
    /// `USE` it ran; `None` = server default).
    pub fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    pub fn read_only(&self) -> bool {
        self.conn.config.read_only
    }

    /// The saved settings of the session's connection (environment,
    /// read-only flag, timeouts).
    pub fn config(&self) -> &ConnectionConfig {
        &self.conn.config
    }

    pub(super) fn sql_connection(&self) -> NcResult<&dyn SqlConnection> {
        self.conn.sql()
    }

    pub fn flavor(&self) -> SqlFlavor {
        self.session.flavor()
    }

    /// Re-reads the server settings that decide how SQL is lexed.
    pub async fn refresh_lexer_mode(&mut self) -> NcResult<LexerMode> {
        self.ensure_alive()?;
        let had_tx = self.session.in_transaction();
        let res = self.session.refresh_lexer_mode().await;
        self.note(had_tx, res)
    }

    /// The client character set as last read by [`Self::refresh_lexer_mode`].
    pub fn client_charset(&self) -> Option<String> {
        self.session.client_charset()
    }

    /// Gives up on the server-side session after a statement could not be
    /// stopped: its state is unknown, so the next run opens a new one.
    pub(super) fn abandon(&mut self) {
        if self.health == Health::Alive {
            self.health = Health::Dead {
                transaction_lost: self.session.in_transaction(),
            };
            tracing::warn!(session_id = %self.id, conn_id = %self.conn_id, "editor session abandoned");
        }
    }

    pub fn in_transaction(&self) -> bool {
        !self.is_dead() && self.session.in_transaction()
    }

    /// Call before each run. A dead session is replaced by a new one (same
    /// database, same read-only setting); returns the warning
    /// `session.reopened_transaction_lost` when the old one died inside a
    /// transaction. Never re-runs anything.
    pub async fn prepare_run(&mut self) -> NcResult<Vec<NcError>> {
        let Health::Dead { transaction_lost } = self.health else {
            return Ok(Vec::new());
        };
        let sql = self.conn.sql()?;
        let session = sql.open_session(self.options()).await?;
        self.swap.replace(session.canceller());
        self.session = session;
        self.health = Health::Alive;
        tracing::info!(session_id = %self.id, conn_id = %self.conn_id, "editor session reopened");
        Ok(if transaction_lost {
            vec![NcError::new(codes::SESSION_REOPENED_TRANSACTION_LOST)]
        } else {
            Vec::new()
        })
    }

    fn ensure_alive(&self) -> NcResult<()> {
        match self.health {
            Health::Alive => Ok(()),
            Health::Dead { transaction_lost } => Err(connection_lost(transaction_lost)),
        }
    }

    /// Marks the session dead when `res` says the server-side session is
    /// gone ([`ends_session`]).
    fn note<T>(&mut self, had_transaction: bool, res: NcResult<T>) -> NcResult<T> {
        match res {
            Err(e) if ends_session(&e) => {
                self.health = Health::Dead {
                    transaction_lost: had_transaction,
                };
                tracing::warn!(session_id = %self.id, conn_id = %self.conn_id, "editor session lost");
                Err(e.with_param("transaction_lost", had_transaction))
            }
            other => other,
        }
    }

    /// Runs one statement. On a dead session it fails with
    /// `session.connection_lost` without reaching the server (call
    /// [`Self::prepare_run`] first to reopen it).
    pub async fn execute(
        &mut self,
        sql: &str,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
    ) -> NcResult<()> {
        self.ensure_alive()?;
        let had_tx = self.session.in_transaction();
        let res = self.session.execute(sql, opts, sink).await;
        self.note(had_tx, res)
    }

    pub async fn begin(&mut self) -> NcResult<()> {
        self.ensure_alive()?;
        let had_tx = self.session.in_transaction();
        let res = self.session.begin().await;
        self.note(had_tx, res)
    }

    pub async fn commit(&mut self) -> NcResult<()> {
        self.ensure_alive()?;
        let had_tx = self.session.in_transaction();
        let res = self.session.commit().await;
        self.note(had_tx, res)
    }

    pub async fn rollback(&mut self) -> NcResult<()> {
        self.ensure_alive()?;
        let had_tx = self.session.in_transaction();
        let res = self.session.rollback().await;
        self.note(had_tx, res)
    }

    /// Re-reads the current database from the server after a statement that
    /// may have switched it (`USE x` in a script), so a reopened session and
    /// the history use it. Keeps the known database when the driver reports
    /// none.
    pub async fn refresh_database(&mut self) -> NcResult<()> {
        self.ensure_alive()?;
        let had_tx = self.session.in_transaction();
        let res = self.session.current_database().await;
        if let Some(db) = self.note(had_tx, res)? {
            self.database = Some(db);
        }
        Ok(())
    }

    /// Switches the current database; a reopened session uses it too.
    pub async fn use_database(&mut self, db: &str) -> NcResult<()> {
        self.ensure_alive()?;
        let had_tx = self.session.in_transaction();
        let res = self.session.use_database(db).await;
        self.note(had_tx, res)?;
        self.database = Some(db.to_owned());
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct SessionEntry {
    id: SessionId,
    conn_id: ConnectionId,
    pub(super) session: Arc<tokio::sync::Mutex<EditorSession>>,
    pub(super) canceller: Arc<SessionCanceller>,
}

/// Open connections, editor sessions, Redis consoles and running MongoDB
/// operations of the open profile.
///
/// Locks are std mutexes held only for map updates, taken in the order
/// `connections` → `epoch` → `editor_sessions` → `consoles` →
/// `console_stoppers`; `mongo_ops` is only ever locked on its own. An
/// editor session (or console) itself is behind a tokio mutex, held while a
/// statement (or line) runs.
pub struct Engine {
    connections: Mutex<HashMap<ConnectionId, Arc<OpenConnection>>>,
    editor_sessions: Mutex<HashMap<SessionId, SessionEntry>>,
    /// Redis consoles (see [`super::redis`]), closed with their connection.
    pub(super) consoles: Mutex<HashMap<SessionId, ConsoleEntry>>,
    /// Each console's stopper, outside the console's mutex so stopping never
    /// waits for the line it stops.
    pub(super) console_stoppers: Mutex<HashMap<SessionId, Arc<dyn QueryCanceller>>>,
    /// The connection and canceller of each running MongoDB `find` /
    /// `aggregate`, by the op id the UI chose (see [`super::mongo`]);
    /// outside any connection lock, so cancelling never waits for the
    /// operation. An entry is removed by the operation itself when it ends.
    pub(super) mongo_ops: MongoOps,
    /// Cancelled (and replaced) by [`Engine::close_all`]: connection attempts
    /// started before it are abandoned.
    epoch: Mutex<CancellationToken>,
    prompts: Arc<HostKeyPrompts>,
    prompt_sink: Arc<dyn PromptSink>,
    status_sink: Arc<dyn StatusSink>,
    host_key_timeout: Duration,
    /// Buffered results of the runs, paged out to the grid.
    pub(super) results: ResultStore,
    /// Row and byte caps of each statement's result buffer.
    pub(super) result_limits: (usize, usize),
    /// How many times [`Engine::close_all`] ran (tests check profile switches call it).
    #[cfg(test)]
    pub(crate) close_all_calls: std::sync::atomic::AtomicUsize,
}

/// Completes when the background shutdown started by [`Engine::close_all`]
/// has closed and dropped the connections it took, and with them their
/// tunnels (whose host-key verifier holds a clone of the profile database).
pub struct ShutdownDone(Option<std::sync::mpsc::Receiver<()>>);

impl ShutdownDone {
    /// Blocks the calling thread until then, at most `limit`; returns whether
    /// the shutdown finished. Call it only off the async threads (the
    /// shutdown runs on them).
    pub fn wait(self, limit: Duration) -> bool {
        match self.0 {
            None => true,
            Some(rx) => !matches!(
                rx.recv_timeout(limit),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ),
        }
    }
}

/// Runs `f` in the background on the current tokio runtime (Tauri's outside one).
fn spawn_detached(f: impl Future<Output = ()> + Send + 'static) {
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => {
            rt.spawn(f);
        }
        Err(_) => {
            tauri::async_runtime::spawn(f);
        }
    }
}

/// Runs blocking profile-database work off the async threads.
pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> NcResult<T> + Send + 'static,
) -> NcResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))?
}

/// What closing takes out of the engine's maps: editor sessions, and Redis
/// consoles with their stoppers; `stoppers` also holds the cancellers of
/// running MongoDB operations (left in their map: each removes its own
/// entry when it ends).
struct Taken {
    sessions: Vec<SessionEntry>,
    consoles: Vec<ConsoleEntry>,
    stoppers: Vec<Arc<dyn QueryCanceller>>,
}

impl Taken {
    fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.consoles.is_empty() && self.stoppers.is_empty()
    }
}

/// Cancels the sessions' running statements and stops the consoles (their
/// running lines end), drops them, then closes the connections and reports
/// each as closed.
async fn shutdown(connections: Vec<Arc<OpenConnection>>, taken: Taken, sink: Arc<dyn StatusSink>) {
    let Taken {
        sessions,
        consoles,
        stoppers,
    } = taken;
    for s in &sessions {
        let _ = tokio::time::timeout(CANCEL_GRACE, s.canceller.cancel()).await;
    }
    for stopper in &stoppers {
        let _ = tokio::time::timeout(CANCEL_GRACE, stopper.cancel()).await;
    }
    drop((sessions, consoles, stoppers));
    for c in connections {
        c.shutdown().await;
        tracing::info!(conn_id = %c.config.id, "connection closed");
        sink.connection_status(ConnectionStatus {
            conn_id: c.config.id,
            status: ConnectionState::Closed,
        });
    }
}

impl Engine {
    pub fn new(prompt_sink: Arc<dyn PromptSink>, status_sink: Arc<dyn StatusSink>) -> Self {
        Self {
            connections: Mutex::default(),
            editor_sessions: Mutex::default(),
            consoles: Mutex::default(),
            console_stoppers: Mutex::default(),
            mongo_ops: Mutex::default(),
            epoch: Mutex::new(CancellationToken::new()),
            prompts: Arc::default(),
            prompt_sink,
            status_sink,
            host_key_timeout: HOST_KEY_PROMPT_TIMEOUT,
            results: ResultStore::default(),
            result_limits: (nc_core::DEFAULT_MAX_ROWS, nc_core::DEFAULT_MAX_BYTES),
            #[cfg(test)]
            close_all_calls: Default::default(),
        }
    }

    /// The context for operations on `profile`. Call it while `profile` is
    /// known to be the open one (under the `open_profile` lock): connections
    /// opened through it are abandoned if [`Engine::close_all`] runs later.
    pub fn context(
        &self,
        profile: Arc<OpenProfile>,
        registry: DriverRegistry,
        rds_ca: Arc<Vec<u8>>,
    ) -> EngineCtx {
        EngineCtx {
            profile,
            registry,
            rds_ca,
            epoch: lock(&self.epoch).clone(),
        }
    }

    /// Overrides how long a host key prompt waits (default 120 s).
    #[must_use]
    pub fn with_host_key_timeout(mut self, timeout: Duration) -> Self {
        self.host_key_timeout = timeout;
        self
    }

    /// Overrides the caps of each statement's result buffer (default
    /// 100,000 rows / 256 MB).
    #[must_use]
    pub fn with_result_limits(mut self, max_rows: usize, max_bytes: usize) -> Self {
        self.result_limits = (max_rows, max_bytes);
        self
    }

    /// Pending host key prompts (answered through [`Engine::answer_host_key`]).
    pub fn prompts(&self) -> &Arc<HostKeyPrompts> {
        &self.prompts
    }

    pub fn answer_host_key(&self, prompt_id: &str, trust: bool) -> NcResult<()> {
        self.prompts.answer(prompt_id, trust)
    }

    fn verifier(&self, ctx: &EngineCtx) -> Arc<AppHostKeyVerifier> {
        Arc::new(AppHostKeyVerifier::new(
            ctx.profile.db.clone(),
            self.prompts.clone(),
            self.prompt_sink.clone(),
            self.host_key_timeout,
        ))
    }

    /// Stores `result` as owned by connection `conn_id` (as a MongoDB read does), for tests outside the engine.
    #[cfg(test)]
    pub(crate) fn insert_connection_result_for_tests(
        &self,
        conn_id: ConnectionId,
        result: nc_core::BufferedResult,
    ) -> nc_core::ResultId {
        self.results.insert_for_connection(conn_id, result)
    }

    pub fn connection(&self, id: ConnectionId) -> Option<Arc<OpenConnection>> {
        lock(&self.connections).get(&id).cloned()
    }

    /// Opens a saved connection: reads its secrets, loads TLS material,
    /// starts the SSH tunnel (host key prompt if needed) and connects through
    /// it, all within the connect timeout (time spent answering a host key
    /// prompt excluded). Opening an open connection returns its status.
    pub async fn open(&self, ctx: &EngineCtx, id: ConnectionId) -> NcResult<ConnectionStatusView> {
        if let Some(c) = self.connection(id) {
            if !c.is_down() {
                return Ok(c.view());
            }
            self.close(id).await;
        }
        let epoch = ctx.epoch.clone();
        if epoch.is_cancelled() {
            return Err(NcError::new(codes::SESSION_CLOSED));
        }
        let db = ctx.profile.db.clone();
        let (config, secrets) = blocking(move || {
            let config = ConnectionRepo::get(&db, id)?.ok_or_else(|| {
                NcError::new(codes::CONFIG_CONNECTION_NOT_FOUND).with_param("id", id)
            })?;
            let secrets = connect::stored_secrets(&db, id)?;
            Ok((config, secrets))
        })
        .await?;
        let driver = ctx.registry.get(config.kind)?;
        let input = ConnectInput {
            config: config.clone(),
            secrets,
            driver,
            rds_ca: ctx.rds_ca.clone(),
            verifier: self.verifier(ctx),
        };
        let attempt = async {
            let est = connect::establish(input, &mut StepLog::default()).await?;
            let info = tokio::time::timeout(est.budget.remaining(), est.conn.server_info()).await;
            match info {
                Ok(Ok(server)) => Ok(OpenConnection::new(config.clone(), est, server)),
                Ok(Err(e)) => {
                    est.shutdown().await;
                    Err(e)
                }
                Err(_) => {
                    est.shutdown().await;
                    Err(db_timeout(&config))
                }
            }
        };
        let opened = tokio::select! {
            res = attempt => Arc::new(res?),
            () = epoch.cancelled() => return Err(NcError::new(codes::SESSION_CLOSED)),
        };

        enum Outcome {
            Inserted(Option<Arc<OpenConnection>>),
            AlreadyOpen(ConnectionStatusView),
            Abandoned,
        }
        let outcome = {
            let mut map = lock(&self.connections);
            if epoch.is_cancelled() {
                // The profile switched while connecting.
                Outcome::Abandoned
            } else if let Some(existing) = map.get(&id).filter(|c| !c.is_down()) {
                // A concurrent open of the same connection won.
                Outcome::AlreadyOpen(existing.view())
            } else {
                Outcome::Inserted(map.insert(id, opened.clone()))
            }
        };
        let (result, to_close) = match outcome {
            Outcome::Inserted(replaced) => {
                self.watch_tunnel(&opened);
                tracing::info!(conn_id = %id, via_tunnel = opened.via_tunnel(), "connection opened");
                (Ok(opened.view()), replaced)
            }
            Outcome::AlreadyOpen(view) => (Ok(view), Some(opened)),
            Outcome::Abandoned => (Err(NcError::new(codes::SESSION_CLOSED)), Some(opened)),
        };
        if let Some(c) = to_close {
            spawn_detached(async move { c.shutdown().await });
        }
        result
    }

    /// Reports the tunnel's state changes as `connection-status` events.
    fn watch_tunnel(&self, conn: &OpenConnection) {
        let Some(mut rx) = conn.tunnel_status.clone() else {
            return;
        };
        let conn_id = conn.config.id;
        let sink = self.status_sink.clone();
        spawn_detached(async move {
            // Ends when the tunnel stops (its sender is dropped).
            while rx.changed().await.is_ok() {
                let status = match rx.borrow_and_update().clone() {
                    TunnelStatus::Up => ConnectionState::Connected,
                    TunnelStatus::Reconnecting => ConnectionState::Reconnecting,
                    TunnelStatus::Down(e) => ConnectionState::Down {
                        error: IpcError::from(e),
                    },
                };
                sink.connection_status(ConnectionStatus { conn_id, status });
            }
        });
    }

    /// Removes a connection, its editor sessions and its consoles (with
    /// their stoppers) from the maps.
    fn take(&self, id: ConnectionId) -> (Option<Arc<OpenConnection>>, Taken) {
        let mut conns = lock(&self.connections);
        let conn = conns.remove(&id);
        let mut sessions = lock(&self.editor_sessions);
        let ids: Vec<SessionId> = sessions
            .iter()
            .filter(|(_, s)| s.conn_id == id)
            .map(|(sid, _)| *sid)
            .collect();
        let sessions = ids.iter().filter_map(|sid| sessions.remove(sid)).collect();
        let mut consoles = lock(&self.consoles);
        let mut stoppers = lock(&self.console_stoppers);
        let ids: Vec<SessionId> = consoles
            .iter()
            .filter(|(_, c)| c.conn_id == id)
            .map(|(sid, _)| *sid)
            .collect();
        let taken = Taken {
            sessions,
            consoles: ids.iter().filter_map(|sid| consoles.remove(sid)).collect(),
            stoppers: ids.iter().filter_map(|sid| stoppers.remove(sid)).collect(),
        };
        (conn, taken)
    }

    /// Adds a console opened on `conn`, unless that connection was closed
    /// (or reopened) meanwhile: then returns `false` and keeps nothing.
    pub(super) fn insert_console(
        &self,
        conn: &Arc<OpenConnection>,
        id: SessionId,
        entry: ConsoleEntry,
        stopper: Arc<ConsoleStopper>,
    ) -> bool {
        let conns = lock(&self.connections);
        let open = conns
            .get(&entry.conn_id)
            .is_some_and(|c| Arc::ptr_eq(c, conn));
        if open {
            lock(&self.consoles).insert(id, entry);
            lock(&self.console_stoppers).insert(id, stopper);
        }
        open
    }

    /// The cancellers of the running MongoDB operations of connection `id`
    /// (`None`: of every connection). Their entries stay until the
    /// operations end.
    fn mongo_op_cancellers(&self, id: Option<ConnectionId>) -> Vec<Arc<dyn QueryCanceller>> {
        lock(&self.mongo_ops)
            .values()
            .filter(|(conn_id, _)| id.is_none_or(|id| id == *conn_id))
            .map(|(_, canceller)| canceller.clone())
            .collect()
    }

    /// Removes a console and returns its stopper (`None` when not open).
    pub(super) fn remove_console(&self, id: SessionId) -> Option<Arc<dyn QueryCanceller>> {
        let mut consoles = lock(&self.consoles);
        consoles.remove(&id);
        lock(&self.console_stoppers).remove(&id)
    }

    /// Closes every editor session and console of the connection and stops
    /// its running MongoDB operations, then closes the connection and its
    /// tunnel, releasing the results they own. Closing a connection that is
    /// not open does nothing.
    pub async fn close(&self, id: ConnectionId) {
        let (conn, mut taken) = self.take(id);
        // Running MongoDB operations are stopped with the connection.
        taken.stoppers.extend(self.mongo_op_cancellers(Some(id)));
        let mut ids: Vec<SessionId> = taken.sessions.iter().map(|s| s.id).collect();
        // Table pages read through the connection's data sessions.
        ids.extend(conn.as_ref().map(|c| c.data.tag));
        self.results.release_sessions(&ids);
        self.results.release_connection(id);
        shutdown(conn.into_iter().collect(), taken, self.status_sink.clone()).await;
    }

    /// Closes every connection and session, and drops pending host key
    /// prompts (each counts as refused). All of them belong to the open
    /// profile, so this runs whenever that profile is switched or deleted.
    ///
    /// Called while the `AppState::open_profile` write lock is held: it never
    /// touches `open_profile` and does not wait for servers. Connection
    /// attempts in progress are abandoned, and the actual closing runs in the
    /// background; the returned [`ShutdownDone`] tells when it is over.
    pub fn close_all(&self) -> ShutdownDone {
        #[cfg(test)]
        self.close_all_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.prompts.clear();
        let (connections, mut taken) = {
            let mut conns = lock(&self.connections);
            let mut epoch = lock(&self.epoch);
            epoch.cancel();
            *epoch = CancellationToken::new();
            let connections: Vec<_> = conns.drain().map(|(_, c)| c).collect();
            let sessions = lock(&self.editor_sessions)
                .drain()
                .map(|(_, s)| s)
                .collect();
            let consoles = lock(&self.consoles).drain().map(|(_, c)| c).collect();
            let stoppers = lock(&self.console_stoppers)
                .drain()
                .map(|(_, s)| s)
                .collect();
            (
                connections,
                Taken {
                    sessions,
                    consoles,
                    stoppers,
                },
            )
        };
        taken.stoppers.extend(self.mongo_op_cancellers(None));
        self.results.clear();
        if connections.is_empty() && taken.is_empty() {
            return ShutdownDone(None);
        }
        let (done, rx) = std::sync::mpsc::channel();
        let sink = self.status_sink.clone();
        spawn_detached(async move {
            shutdown(connections, taken, sink).await;
            let _ = done.send(());
        });
        ShutdownDone(Some(rx))
    }

    /// Runs Test Connection on unsaved settings: each phase in order,
    /// stopping at the first that fails. Secrets come from `secrets`, `Keep`
    /// meaning the saved value. Nothing is written to the profile except a
    /// host key the user chose to trust.
    pub async fn test(
        &self,
        ctx: &EngineCtx,
        config: ConnectionConfig,
        secrets: SecretsUpdate,
    ) -> NcResult<TestReport> {
        let driver = ctx.registry.get(config.kind)?;
        driver.validate(&config)?;
        let db = ctx.profile.db.clone();
        let id = config.id;
        let secrets = blocking(move || connect::input_secrets(&db, id, secrets)).await?;
        let mut log = StepLog::default();
        let input = ConnectInput {
            config: config.clone(),
            secrets,
            driver,
            rds_ca: ctx.rds_ca.clone(),
            verifier: self.verifier(ctx),
        };
        let est = match connect::establish(input, &mut log).await {
            Ok(est) => est,
            Err(e) if log.is_empty() => return Err(e),
            Err(_) => return Ok(log.into_report(None)),
        };
        let started = tokio::time::Instant::now();
        // Ping and the server version share what is left of the connect timeout.
        let ping = match tokio::time::timeout(est.budget.remaining(), est.conn.ping()).await {
            Ok(res) => res,
            Err(_) => Err(db_timeout(&config)),
        };
        let server = match ping {
            Ok(_) => {
                log.ok(TestStepKind::Ping, started.elapsed(), Vec::new());
                tokio::time::timeout(est.budget.remaining(), est.conn.server_info())
                    .await
                    .ok()
                    .and_then(Result::ok)
            }
            Err(e) => {
                log.fail(TestStepKind::Ping, started.elapsed(), &e);
                None
            }
        };
        est.shutdown().await;
        Ok(log.into_report(server))
    }

    /// Opens an editor session on an open connection. `read_only` comes from
    /// the connection's settings.
    pub async fn open_editor_session(
        &self,
        conn_id: ConnectionId,
        database: Option<String>,
    ) -> NcResult<SessionId> {
        let not_open =
            || NcError::new(codes::SESSION_CONNECTION_NOT_OPEN).with_param("id", conn_id);
        let conn = self.connection(conn_id).ok_or_else(not_open)?;
        let sql = conn.sql()?;
        let session = sql
            .open_session(SessionOptions {
                database: database.clone(),
                read_only: conn.config.read_only,
            })
            .await?;
        let id = SessionId::new();
        let swap = Arc::new(SessionCanceller::new(session.canceller()));
        let editor = EditorSession {
            id,
            conn_id,
            conn: conn.clone(),
            session,
            canceller: swap.clone(),
            swap: swap.clone(),
            manual_tx: false,
            database,
            health: Health::Alive,
            pending_confirm: None,
            pending_warnings: Vec::new(),
        };
        let conns = lock(&self.connections);
        // Closed while the session was opening.
        if !conns.get(&conn_id).is_some_and(|c| Arc::ptr_eq(c, &conn)) {
            return Err(not_open());
        }
        lock(&self.editor_sessions).insert(
            id,
            SessionEntry {
                id,
                conn_id,
                session: Arc::new(tokio::sync::Mutex::new(editor)),
                canceller: swap,
            },
        );
        Ok(id)
    }

    /// Closes an editor session, cancelling its running statement. Closing a
    /// session that is not open does nothing.
    pub async fn close_editor_session(&self, id: SessionId) {
        let entry = lock(&self.editor_sessions).remove(&id);
        self.results.release_sessions(&[id]);
        if let Some(entry) = entry {
            let _ = tokio::time::timeout(CANCEL_GRACE, entry.canceller.cancel()).await;
        }
    }

    pub(super) fn entry(&self, id: SessionId) -> NcResult<SessionEntry> {
        lock(&self.editor_sessions)
            .get(&id)
            .cloned()
            .ok_or_else(|| NcError::new(codes::SESSION_NOT_FOUND).with_param("id", id))
    }

    /// The session, to lock for a run.
    pub fn editor_session(
        &self,
        id: SessionId,
    ) -> NcResult<Arc<tokio::sync::Mutex<EditorSession>>> {
        Ok(self.entry(id)?.session)
    }

    /// Cancels the session's running statement without locking the session.
    pub fn canceller(&self, id: SessionId) -> NcResult<Arc<dyn QueryCanceller>> {
        Ok(self.entry(id)?.canceller)
    }

    /// Runs one statement on an editor session (reopening it first if its
    /// connection was lost). Returns warnings such as
    /// `session.reopened_transaction_lost`.
    pub async fn execute(
        &self,
        id: SessionId,
        sql: &str,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
    ) -> NcResult<Vec<NcError>> {
        let session = self.editor_session(id)?;
        let mut session = session.lock().await;
        let warnings = session.prepare_run().await?;
        session.execute(sql, opts, sink).await?;
        Ok(warnings)
    }
}
