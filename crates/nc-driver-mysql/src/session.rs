//! Editor sessions: one dedicated server connection each, streaming execution,
//! cancellation with `KILL QUERY`, and transaction / sql_mode tracking.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use mysql_async::consts::StatusFlags;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Pool, TextProtocol};
use nc_core::{
    ExecEvent, ExecOptions, ExecSink, LexerMode, NcError, NcResult, QueryCanceller, SessionOptions,
    SqlFlavor, SqlSession, Value, codes,
};

use crate::connect::{connect_error, pool_conn, server_error, timeout_error};
use crate::values::{column_meta, to_value};

const ER_UNKNOWN_THREAD: u16 = 1094;
const ER_QUERY_INTERRUPTED: u16 = 1317;
const ER_BAD_DB: u16 = 1049;
const ER_CANT_EXECUTE_IN_READ_ONLY_TRANSACTION: u16 = 1792;
/// Errors after which the server closes the connection.
const ER_SERVER_SHUTDOWN: u16 = 1053;
const ER_CONNECTION_KILLED: u16 = 1927;
const ER_SESSION_WAS_KILLED: u16 = 3169;
const ER_CLIENT_INTERACTION_TIMEOUT: u16 = 4031;
/// Upper bound for `is_alive`'s ping.
const ALIVE_TIMEOUT: Duration = Duration::from_secs(5);

/// A MySQL editor session. Obtain one with
/// [`MySqlConnection::open_mysql_session`](crate::MySqlConnection::open_mysql_session)
/// (or boxed through `SqlConnection::open_session`).
pub struct MySqlSession {
    /// `None` once the connection is lost; never reconnected.
    conn: Option<Conn>,
    in_tx: bool,
    no_backslash_escapes: bool,
    /// `sql_mode` has `ANSI_QUOTES` (`".."` is an identifier). No status
    /// flag reports it, so it is re-read by `refresh_lexer_mode`.
    ansi_quotes: bool,
    /// `@@character_set_client`, as last read.
    client_charset: Option<String>,
    canceller: Arc<MySqlCanceller>,
}

impl std::fmt::Debug for MySqlSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MySqlSession")
            .field("alive", &self.conn.is_some())
            .field("in_tx", &self.in_tx)
            .field("no_backslash_escapes", &self.no_backslash_escapes)
            .field("ansi_quotes", &self.ansi_quotes)
            .finish_non_exhaustive()
    }
}

/// What a statement run ended with (when it did not fail).
enum Outcome {
    /// Every result was read; `last_was_ok` is true when the last result was an
    /// OK packet (DML/DDL), i.e. the server confirmed the statement completed.
    Completed { last_was_ok: bool },
    /// The sink asked to stop; the rest was drained and discarded.
    Broke,
}

impl MySqlSession {
    pub(crate) async fn start(
        mut conn: Conn,
        opts: SessionOptions,
        pool: Pool,
        timeout: Duration,
    ) -> NcResult<Self> {
        if opts.read_only {
            conn.query_drop("SET SESSION TRANSACTION READ ONLY")
                .await
                .map_err(|e| connect_error(&e))?;
        }
        if let Some(db) = &opts.database {
            conn.query_drop(use_statement(db))
                .await
                .map_err(|e| connect_error(&e))?;
        }
        let settings: Option<(Option<String>, Option<String>)> = conn
            .query_first(LEXING_SETTINGS_QUERY)
            .await
            .map_err(|e| connect_error(&e))?;
        let (sql_mode, client_charset) = settings.unwrap_or_default();
        let canceller = Arc::new(MySqlCanceller {
            pool,
            connection_id: conn.id(),
            timeout,
            gate: tokio::sync::Mutex::new(()),
            run: Mutex::new(RunState::default()),
        });
        let mode = lexer_mode_of(sql_mode.as_deref().unwrap_or(""));
        Ok(Self {
            conn: Some(conn),
            in_tx: false,
            no_backslash_escapes: !mode.backslash_escapes,
            ansi_quotes: mode.ansi_quotes,
            client_charset,
            canceller,
        })
    }

    /// Whether the session's `sql_mode` contains `NO_BACKSLASH_ESCAPES`, i.e.
    /// a backslash inside a string literal is an ordinary character. Read when
    /// the session opens and kept current from the server status flags after
    /// every statement, so the app can pick the matching SQL lexer mode.
    pub fn no_backslash_escapes(&self) -> bool {
        self.no_backslash_escapes
    }

    fn conn(&mut self) -> NcResult<&mut Conn> {
        self.conn.as_mut().ok_or_else(lost)
    }

    /// Picks up transaction and sql_mode state from the last OK packet.
    fn refresh_status(&mut self) {
        let Some(flags) = self
            .conn
            .as_ref()
            .and_then(|c| c.last_ok_packet())
            .map(|ok| ok.status_flags())
        else {
            return;
        };
        self.in_tx = flags.contains(StatusFlags::SERVER_STATUS_IN_TRANS);
        self.no_backslash_escapes = flags.contains(StatusFlags::SERVER_STATUS_NO_BACKSLASH_ESCAPES);
    }

    /// Maps an execution error; a dead connection poisons the session.
    fn fail(&mut self, e: &mysql_async::Error) -> NcError {
        let disconnected = self.conn.as_ref().is_none_or(Conn::is_disconnected);
        if e.is_fatal() || disconnected || is_disconnect_error(e) {
            self.conn = None;
            self.in_tx = false;
            return broken_connection_error(e);
        }
        exec_error(e)
    }

    /// Runs one simple command (no result rows expected). It is not
    /// cancellable, but it waits until any in-flight `KILL QUERY` (meant for
    /// an earlier `execute`) has completed, so the KILL cannot hit it.
    async fn simple(&mut self, sql: &str) -> NcResult<()> {
        self.conn()?;
        self.canceller.wait_for_pending_kill().await;
        let res = self.conn()?.query_drop(sql).await;
        match res {
            Ok(()) => {
                self.refresh_status();
                Ok(())
            }
            Err(e) => Err(self.fail(&e)),
        }
    }
}

/// The session settings that decide how the server lexes a statement.
const LEXING_SETTINGS_QUERY: &str = "SELECT @@SESSION.sql_mode, @@SESSION.character_set_client";

fn lost() -> NcError {
    NcError::new(codes::SESSION_CONNECTION_LOST)
}

/// The error for a failure that left the connection unusable. A `LOAD DATA
/// LOCAL INFILE` the client cannot serve (no file handler: the app never
/// sends local files) also leaves the connection mid-protocol, but gets its
/// own code: the network is fine, the statement is what is unsupported.
fn broken_connection_error(e: &mysql_async::Error) -> NcError {
    match e {
        mysql_async::Error::Driver(mysql_async::DriverError::LocalInfile(_)) => {
            NcError::new(codes::RUN_LOCAL_INFILE_UNSUPPORTED).with_detail(e.to_string())
        }
        _ => lost().with_detail(e.to_string()),
    }
}

/// The lexer mode a `sql_mode` value implies. The server lists combination
/// modes expanded (`ANSI` shows `..,ANSI_QUOTES,..,ANSI`), but the
/// combinations that include `ANSI_QUOTES` count on their own too.
fn lexer_mode_of(sql_mode: &str) -> LexerMode {
    const QUOTING: &[&str] = &[
        "ANSI_QUOTES",
        "ANSI",
        "DB2",
        "MAXDB",
        "MSSQL",
        "ORACLE",
        "POSTGRESQL",
    ];
    let flags: Vec<String> = sql_mode
        .split(',')
        .map(|f| f.trim().to_ascii_uppercase())
        .collect();
    LexerMode {
        backslash_escapes: !flags.iter().any(|f| f == "NO_BACKSLASH_ESCAPES"),
        ansi_quotes: flags.iter().any(|f| QUOTING.contains(&f.as_str())),
    }
}

fn use_statement(db: &str) -> String {
    format!("USE `{}`", db.replace('`', "``"))
}

fn is_disconnect_error(e: &mysql_async::Error) -> bool {
    matches!(e, mysql_async::Error::Server(s) if matches!(
        s.code,
        ER_SERVER_SHUTDOWN | ER_CONNECTION_KILLED | ER_SESSION_WAS_KILLED | ER_CLIENT_INTERACTION_TIMEOUT
    ))
}

/// Maps a non-fatal execution error.
fn exec_error(e: &mysql_async::Error) -> NcError {
    match e {
        mysql_async::Error::Server(s) => {
            let code = match s.code {
                ER_QUERY_INTERRUPTED => codes::QUERY_CANCELED,
                ER_CANT_EXECUTE_IN_READ_ONLY_TRANSACTION => codes::READ_ONLY_TRANSACTION,
                ER_BAD_DB => codes::DB_UNKNOWN_DATABASE,
                _ => codes::DB_SERVER_ERROR,
            };
            server_error(code, s)
        }
        other => NcError::new(codes::DB_SERVER_ERROR).with_detail(other.to_string()),
    }
}

/// Streams every result of `sql` into `sink` (text protocol, multi-results).
async fn run_statement(
    conn: &mut Conn,
    sql: &str,
    opts: &ExecOptions,
    sink: &mut dyn ExecSink,
) -> Result<Outcome, mysql_async::Error> {
    let batch_size = opts.fetch_batch.max(1);
    let mut result = conn.query_iter(sql).await?;
    let mut last_was_ok = false;
    // `columns()` is `Some` while a result is pending: empty for an OK packet,
    // non-empty for a result set. `next()` reads the next row, or returns
    // `None` after moving on to the following result.
    while let Some(columns) = result.columns() {
        if columns.is_empty() {
            last_was_ok = true;
            let end = ExecEvent::ResultEnd {
                affected: Some(result.affected_rows()),
                last_insert_id: result.last_insert_id(),
            };
            if sink.on_event(end).is_break() {
                return drain(result).await;
            }
            result.next().await?;
            continue;
        }
        last_was_ok = false;
        let start = ExecEvent::ResultStart {
            columns: columns.iter().map(column_meta).collect(),
        };
        if sink.on_event(start).is_break() {
            return drain(result).await;
        }
        let mut batch: Vec<Vec<Value>> = Vec::with_capacity(batch_size);
        while let Some(row) = result.next().await? {
            batch.push(
                row.unwrap_raw()
                    .into_iter()
                    .zip(columns.iter())
                    .map(|(v, col)| v.map_or(Value::Null, |v| to_value(v, col)))
                    .collect(),
            );
            if batch.len() >= batch_size {
                let rows = std::mem::replace(&mut batch, Vec::with_capacity(batch_size));
                if sink.on_event(ExecEvent::Rows(rows)).is_break() {
                    return drain(result).await;
                }
            }
        }
        if !batch.is_empty() && sink.on_event(ExecEvent::Rows(batch)).is_break() {
            return drain(result).await;
        }
        let end = ExecEvent::ResultEnd {
            affected: None,
            last_insert_id: None,
        };
        if sink.on_event(end).is_break() {
            return drain(result).await;
        }
    }
    // No pending result: either finished, or a later result failed; `next()`
    // surfaces that error.
    result.next().await?;
    Ok(Outcome::Completed { last_was_ok })
}

/// Reads and discards the rest of the call. Server errors in the discarded
/// part are ignored; a broken connection is still reported.
async fn drain(
    result: mysql_async::QueryResult<'_, 'static, TextProtocol>,
) -> Result<Outcome, mysql_async::Error> {
    match result.drop_result().await {
        Ok(()) => Ok(Outcome::Broke),
        Err(e) if !e.is_fatal() => Ok(Outcome::Broke),
        Err(e) => Err(e),
    }
}

#[async_trait]
impl SqlSession for MySqlSession {
    async fn execute(
        &mut self,
        sql: &str,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
    ) -> NcResult<()> {
        self.conn()?;
        let run = self.canceller.begin_run().await;
        let res = run_statement(self.conn()?, sql, opts, sink).await;
        let cancel_requested = run.finish();
        self.refresh_status();
        match res {
            Ok(Outcome::Broke) => Ok(()),
            // KILL QUERY does not always surface as an error (an interrupted
            // `SLEEP()` just returns 1), so a cancelled row-returning statement
            // is reported as cancelled. A completed DML/DDL is reported as is.
            Ok(Outcome::Completed { last_was_ok }) if cancel_requested && !last_was_ok => {
                Err(NcError::new(codes::QUERY_CANCELED))
            }
            Ok(Outcome::Completed { .. }) => Ok(()),
            Err(e) => Err(self.fail(&e)),
        }
    }

    fn canceller(&self) -> Arc<dyn QueryCanceller> {
        self.canceller.clone()
    }

    async fn begin(&mut self) -> NcResult<()> {
        self.simple("START TRANSACTION").await
    }

    async fn commit(&mut self) -> NcResult<()> {
        self.simple("COMMIT").await
    }

    async fn rollback(&mut self) -> NcResult<()> {
        self.simple("ROLLBACK").await
    }

    fn in_transaction(&self) -> bool {
        self.in_tx
    }

    async fn use_database(&mut self, db: &str) -> NcResult<()> {
        self.simple(&use_statement(db)).await
    }

    fn flavor(&self) -> SqlFlavor {
        SqlFlavor::MySql
    }

    fn lexer_mode(&self) -> LexerMode {
        LexerMode {
            backslash_escapes: !self.no_backslash_escapes,
            ansi_quotes: self.ansi_quotes,
        }
    }

    async fn refresh_lexer_mode(&mut self) -> NcResult<LexerMode> {
        self.conn()?;
        self.canceller.wait_for_pending_kill().await;
        let res: Result<Option<(Option<String>, Option<String>)>, _> =
            self.conn()?.query_first(LEXING_SETTINGS_QUERY).await;
        match res {
            Ok(settings) => {
                let (sql_mode, client_charset) = settings.unwrap_or_default();
                let mode = lexer_mode_of(sql_mode.as_deref().unwrap_or(""));
                self.no_backslash_escapes = !mode.backslash_escapes;
                self.ansi_quotes = mode.ansi_quotes;
                self.client_charset = client_charset;
                Ok(mode)
            }
            Err(e) => Err(self.fail(&e)),
        }
    }

    fn client_charset(&self) -> Option<String> {
        self.client_charset.clone()
    }

    async fn current_database(&mut self) -> NcResult<Option<String>> {
        self.conn()?;
        self.canceller.wait_for_pending_kill().await;
        let res: Result<Option<Option<String>>, _> =
            self.conn()?.query_first("SELECT DATABASE()").await;
        res.map(Option::flatten).map_err(|e| self.fail(&e))
    }

    async fn is_alive(&mut self) -> bool {
        let Some(conn) = self.conn.as_mut() else {
            return false;
        };
        match tokio::time::timeout(ALIVE_TIMEOUT, conn.ping()).await {
            Ok(Ok(())) => true,
            Ok(Err(_)) | Err(_) => {
                self.conn = None;
                self.in_tx = false;
                false
            }
        }
    }
}

#[derive(Default)]
struct RunState {
    next_id: u64,
    running: Option<u64>,
    cancelled: Option<u64>,
}

/// Cancels the session's running statement with `KILL QUERY <id>`, sent over
/// the metadata pool.
///
/// `gate` serialises "a statement starts" against "a KILL is in flight": a new
/// statement cannot start until a pending KILL has completed, so a KILL meant
/// for one statement never hits the next one.
struct MySqlCanceller {
    pool: Pool,
    connection_id: u32,
    timeout: Duration,
    gate: tokio::sync::Mutex<()>,
    run: Mutex<RunState>,
}

impl MySqlCanceller {
    fn state(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns once no `KILL QUERY` is in flight.
    async fn wait_for_pending_kill(&self) {
        drop(self.gate.lock().await);
    }

    /// Sends `KILL QUERY` over the metadata pool. Both getting a pooled
    /// connection and the KILL itself are bounded by `timeout` (a stale pooled
    /// connection on a black-holed network would otherwise hang for minutes
    /// while `gate` is held).
    async fn send_kill(&self) -> NcResult<()> {
        let mut conn = pool_conn(&self.pool, self.timeout).await?;
        let kill = conn.query_drop(format!("KILL QUERY {}", self.connection_id));
        match tokio::time::timeout(self.timeout, kill).await {
            Ok(Ok(())) => Ok(()),
            // The session's connection is already gone: nothing to cancel.
            Ok(Err(mysql_async::Error::Server(s))) if s.code == ER_UNKNOWN_THREAD => Ok(()),
            Ok(Err(e)) => Err(exec_error(&e)),
            Err(_) => Err(timeout_error(self.timeout)),
        }
    }

    /// Marks a statement as running until the returned guard is finished or dropped.
    async fn begin_run(self: &Arc<Self>) -> RunGuard {
        let _gate = self.gate.lock().await;
        let mut st = self.state();
        st.next_id += 1;
        let id = st.next_id;
        st.running = Some(id);
        RunGuard {
            canceller: Arc::clone(self),
            id,
        }
    }
}

/// Clears the running marker even if `execute`'s future is dropped.
struct RunGuard {
    canceller: Arc<MySqlCanceller>,
    id: u64,
}

impl RunGuard {
    /// Ends the run; returns whether a cancel was requested during it.
    fn finish(self) -> bool {
        self.canceller.state().cancelled == Some(self.id)
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut st = self.canceller.state();
        if st.running == Some(self.id) {
            st.running = None;
        }
    }
}

#[async_trait]
impl QueryCanceller for MySqlCanceller {
    async fn cancel(&self) -> NcResult<()> {
        let _gate = self.gate.lock().await;
        let id = {
            let mut st = self.state();
            let Some(id) = st.running else {
                return Ok(());
            };
            st.cancelled = Some(id);
            id
        };
        let res = self.send_kill().await;
        if res.is_err() {
            // The statement was not stopped: do not report it as cancelled.
            let mut st = self.state();
            if st.cancelled == Some(id) {
                st.cancelled = None;
            }
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(code: u16) -> mysql_async::Error {
        mysql_async::Error::Server(mysql_async::ServerError {
            code,
            message: format!("message {code}"),
            state: "HY000".into(),
        })
    }

    #[test]
    fn exec_errors_map_to_codes() {
        assert_eq!(exec_error(&server(1317)).code, codes::QUERY_CANCELED);
        assert_eq!(exec_error(&server(1792)).code, codes::READ_ONLY_TRANSACTION);
        assert_eq!(exec_error(&server(1049)).code, codes::DB_UNKNOWN_DATABASE);
        let e = exec_error(&server(1146));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["server_code"], "1146");
        assert_eq!(e.params["sqlstate"], "HY000");
        assert_eq!(e.detail.as_deref(), Some("message 1146"));
    }

    #[test]
    fn local_infile_request_is_unsupported_not_connection_lost() {
        let infile = mysql_async::Error::Driver(mysql_async::DriverError::LocalInfile(
            mysql_async::LocalInfileError::NoHandler,
        ));
        assert!(infile.is_fatal(), "the session must still be dropped");
        let e = broken_connection_error(&infile);
        assert_eq!(e.code, codes::RUN_LOCAL_INFILE_UNSUPPORTED);
        assert!(e.detail.unwrap().contains("LOCAL INFILE"));

        let io = mysql_async::Error::Io(mysql_async::IoError::Io(std::io::Error::other("reset")));
        assert_eq!(
            broken_connection_error(&io).code,
            codes::SESSION_CONNECTION_LOST
        );
    }

    #[test]
    fn disconnect_errors_are_recognised() {
        for code in [1053, 1927, 3169, 4031] {
            assert!(is_disconnect_error(&server(code)), "{code}");
        }
        assert!(!is_disconnect_error(&server(1146)));
    }

    #[test]
    fn lexer_mode_follows_sql_mode() {
        let m = lexer_mode_of("");
        assert!(m.backslash_escapes && !m.ansi_quotes);
        let m = lexer_mode_of("STRICT_TRANS_TABLES,NO_BACKSLASH_ESCAPES");
        assert!(!m.backslash_escapes && !m.ansi_quotes);
        let m = lexer_mode_of("REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ANSI");
        assert!(m.backslash_escapes && m.ansi_quotes);
        assert!(lexer_mode_of("ansi_quotes").ansi_quotes);
        assert!(lexer_mode_of("ORACLE").ansi_quotes);
        assert!(!lexer_mode_of("NO_ANSI_QUOTES_LIKE").ansi_quotes);
    }

    #[test]
    fn use_statement_quotes_backticks() {
        assert_eq!(use_statement("a`b"), "USE `a``b`");
    }

    fn canceller() -> Arc<MySqlCanceller> {
        Arc::new(MySqlCanceller {
            pool: Pool::new(
                mysql_async::OptsBuilder::default()
                    .ip_or_hostname("127.0.0.1")
                    .tcp_port(1),
            ),
            connection_id: 7,
            timeout: Duration::from_secs(1),
            gate: tokio::sync::Mutex::new(()),
            run: Mutex::new(RunState::default()),
        })
    }

    #[tokio::test]
    async fn cancel_with_nothing_running_is_a_noop() {
        let c = canceller();
        // Would fail to reach 127.0.0.1:1 if it tried to send KILL.
        c.cancel().await.expect("no-op");
        let run = c.begin_run().await;
        assert!(!run.finish(), "an earlier cancel does not affect a new run");
    }

    #[tokio::test]
    async fn dropped_run_clears_running_marker() {
        let c = canceller();
        drop(c.begin_run().await);
        assert!(c.state().running.is_none());
        c.cancel().await.expect("nothing running after drop");
    }

    #[tokio::test]
    async fn failed_kill_does_not_mark_the_run_cancelled() {
        let c = canceller();
        let run = c.begin_run().await;
        // The KILL cannot be delivered (no server at 127.0.0.1:1).
        // Windows retries a refused TCP connect, which can outlast the 1 s
        // timeout, so the failure may surface as a timeout instead.
        let err = c.cancel().await.unwrap_err();
        assert!(
            [codes::DB_CONNECT_FAILED, codes::DB_TIMEOUT].contains(&err.code.as_str()),
            "{err:?}"
        );
        assert!(!run.finish(), "the statement was not stopped");
        assert!(c.state().cancelled.is_none());
    }

    #[tokio::test]
    async fn simple_commands_wait_for_an_in_flight_kill() {
        let c = canceller();
        let gate = c.gate.lock().await; // a KILL is in flight
        let waiter = tokio::spawn({
            let c = Arc::clone(&c);
            async move { c.wait_for_pending_kill().await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        drop(gate);
        waiter.await.unwrap();
    }
}
