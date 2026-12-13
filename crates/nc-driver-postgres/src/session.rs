//! Editor sessions: one dedicated server connection each, streaming execution,
//! cancellation through the server's cancel-request protocol, and transaction
//! tracking.
//!
//! `execute` prepares the statement first (this parses it but runs nothing)
//! to learn its column types, then runs it over the simple query protocol and
//! parses each text cell by type ([`crate::values`]). When the server refuses
//! to prepare it (utility statements, `$1` parameters, ..) it still runs, with
//! every column as text. A text holding several statements is refused there
//! (`run.multiple_statements`): the simple protocol would run them all. After
//! a syntax error (`42601`, also the server's answer to several commands in
//! one prepare), or inside a transaction block (where the failed prepare has
//! already aborted the transaction), the prepare's error is reported as is and
//! nothing runs.

use std::collections::HashMap;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use nc_core::sql::lexer::{TokenKind, tokenize};
use nc_core::{
    ColumnMeta, ExecEvent, ExecOptions, ExecSink, LexerMode, NcError, NcResult, QueryCanceller,
    SessionOptions, SqlFlavor, SqlSession, TableRef, Value, codes,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::types::{Oid, Type};
use tokio_postgres::{CancelToken, Client, SimpleQueryMessage, SimpleQueryStream};

use crate::connect::{Dial, Target, connect_error, db_error, error_text, open_client, setup_query};
use crate::values::{column_meta, parse_typed};

/// Upper bound for `is_alive`'s round trip.
const ALIVE_TIMEOUT: Duration = Duration::from_secs(5);
const QUERY_CANCELED: &str = "57014";
const READ_ONLY_SQL_TRANSACTION: &str = "25006";
const INVALID_CATALOG_NAME: &str = "3D000";
const SYNTAX_ERROR: &str = "42601";
const IN_FAILED_SQL_TRANSACTION: &str = "25P02";

/// A PostgreSQL editor session. Obtain one with
/// [`PgConnection::open_pg_session`](crate::PgConnection::open_pg_session)
/// (or boxed through `SqlConnection::open_session`).
///
/// Result columns read straight from a table carry it as
/// [`ColumnMeta::source_table`](nc_core::ColumnMeta) (with the current
/// database), their name in it as `source_column` (also under an alias), and
/// `is_primary_key` when the column is part of that table's primary key. `nullable` stays unknown: a result column can be NULL even
/// when the table column is NOT NULL (outer joins).
pub struct PgSession {
    /// `None` once the connection is lost; never reconnected.
    client: Option<Client>,
    in_tx: bool,
    read_only: bool,
    /// The database the session is connected to.
    database: String,
    /// Tables seen in results, by OID (see [`resolve_relations`]). An entry
    /// is only trusted while nothing can rename its table, so the cache lives
    /// at most for one explicit transaction:
    /// * outside a transaction it is dropped before every statement: another
    ///   session (or a function this one calls) may have renamed or swapped
    ///   the table since, and a stale name would send grid edits to the wrong
    ///   table;
    /// * inside one, the locks taken while preparing each statement (held
    ///   until COMMIT / ROLLBACK) block other sessions' renames, so entries
    ///   are kept, except after this session's own DDL or a savepoint
    ///   rollback (see [`keeps_relation_cache`]);
    /// * BEGIN, COMMIT, ROLLBACK and `use_database` drop it.
    relations: HashMap<Oid, Relation>,
    /// `standard_conforming_strings` as last read by `refresh_lexer_mode`
    /// (`on`, the server default, until then).
    standard_conforming_strings: bool,
    /// `client_encoding` as last read by `refresh_lexer_mode`.
    client_encoding: Option<String>,
    target: Target,
    canceller: Arc<PgCanceller>,
}

impl std::fmt::Debug for PgSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgSession")
            .field("alive", &self.client.is_some())
            .field("in_tx", &self.in_tx)
            .field("read_only", &self.read_only)
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

/// A table (or view) that result columns come from.
#[derive(Debug, Clone)]
struct Relation {
    schema: String,
    name: String,
    /// Column numbers (`attnum`) of the primary key.
    primary_key: Vec<i16>,
    /// Column names by number (`attnum`).
    columns: HashMap<i16, String>,
}

/// A column of the prepared statement: its type and, when it is read
/// straight from a table, the table's OID and the column's number.
struct PreparedColumn {
    ty: Type,
    origin: Option<(Oid, i16)>,
}

impl PreparedColumn {
    fn new(c: &tokio_postgres::Column) -> Self {
        Self {
            ty: c.type_().clone(),
            origin: c.table_oid().zip(c.column_id()),
        }
    }
}

/// Schema, name, primary key and every column (numbers and names, in the
/// same order) of the relations `$1`.
const RELATIONS_SQL: &str = "SELECT c.oid, n.nspname, c.relname, \
            COALESCE(pk.conkey, '{}'::pg_catalog.int2[]), \
            ARRAY(SELECT a.attnum FROM pg_catalog.pg_attribute a \
                  WHERE a.attrelid = c.oid AND NOT a.attisdropped ORDER BY a.attnum), \
            ARRAY(SELECT a.attname::text FROM pg_catalog.pg_attribute a \
                  WHERE a.attrelid = c.oid AND NOT a.attisdropped ORDER BY a.attnum) \
     FROM pg_catalog.pg_class c \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     LEFT JOIN pg_catalog.pg_constraint pk ON pk.conrelid = c.oid AND pk.contype = 'p' \
     WHERE c.oid = ANY ($1)";

/// Looks up (once per session, see [`PgSession::relations`]) the tables of
/// `columns` that are not cached yet, with all their column names (so a
/// later query on the same table needs no lookup). One query, on the
/// session's own connection, inside its transaction, so it sees the tables
/// the session itself created.
async fn resolve_relations(
    client: &Client,
    columns: &[PreparedColumn],
    cache: &mut HashMap<Oid, Relation>,
) -> Result<(), tokio_postgres::Error> {
    let mut missing: Vec<Oid> = columns
        .iter()
        .filter_map(|c| c.origin.map(|(oid, _)| oid))
        .filter(|oid| !cache.contains_key(oid))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    if missing.is_empty() {
        return Ok(());
    }
    for row in client.query(RELATIONS_SQL, &[&missing]).await? {
        match relation_of(&row) {
            Ok((oid, relation)) => {
                cache.insert(oid, relation);
            }
            // A catalog value that does not decode says nothing about the
            // connection (it must not end the session as lost). It only costs
            // that table's source info: its columns are not editable.
            Err(e) => tracing::warn!(error = %e, "relation lookup row did not decode"),
        }
    }
    Ok(())
}

/// One row of [`RELATIONS_SQL`].
fn relation_of(row: &tokio_postgres::Row) -> Result<(Oid, Relation), tokio_postgres::Error> {
    let numbers: Vec<i16> = row.try_get(4)?;
    let names: Vec<String> = row.try_get(5)?;
    Ok((
        row.try_get(0)?,
        Relation {
            schema: row.try_get(1)?,
            name: row.try_get(2)?,
            primary_key: row.try_get(3)?,
            columns: numbers.into_iter().zip(names).collect(),
        },
    ))
}

/// Column description for the grid, with its source table and the column's
/// name there (which an alias in the query does not change) when known.
fn result_column(
    name: &str,
    col: Option<&PreparedColumn>,
    relations: &HashMap<Oid, Relation>,
    database: &str,
) -> ColumnMeta {
    let mut meta = column_meta(name, col.map(|c| &c.ty));
    let origin = col.and_then(|c| c.origin);
    if let Some((rel, attnum)) = origin.and_then(|(oid, att)| Some((relations.get(&oid)?, att))) {
        meta.source_table = Some(TableRef {
            database: database.to_owned(),
            schema: Some(rel.schema.clone()),
            name: rel.name.clone(),
        });
        meta.source_column = rel.columns.get(&attnum).cloned();
        meta.is_primary_key = rel.primary_key.contains(&attnum);
    }
    meta
}

/// Inside a transaction: whether the table cache may outlive `sql` (plain
/// queries, DML, savepoints). DDL, transaction ends, BEGIN and anything
/// unrecognised drop it. Outside a transaction the cache never outlives a
/// statement (see [`PgSession::relations`]).
fn keeps_relation_cache(sql: &str) -> bool {
    leading_words(sql, 1).first().is_some_and(|w| {
        matches!(
            w.as_str(),
            "select"
                | "with"
                | "values"
                | "table"
                | "insert"
                | "update"
                | "delete"
                | "explain"
                | "show"
                | "savepoint"
                | "release"
        )
    })
}

/// Opens a server connection for a session and makes it read-only if asked.
async fn open_session_client(
    target: &Target,
    database: Option<&str>,
    read_only: bool,
) -> NcResult<Client> {
    let client = open_client(target, database).await?;
    if read_only {
        setup_query(
            &client,
            "SET default_transaction_read_only = on",
            target.timeout,
        )
        .await?;
    }
    Ok(client)
}

impl PgSession {
    /// `default_db`: the connection's database, used when `opts` names none.
    pub(crate) async fn start(
        target: Target,
        opts: SessionOptions,
        default_db: String,
    ) -> NcResult<Self> {
        let client = open_session_client(&target, opts.database.as_deref(), opts.read_only).await?;
        let canceller = Arc::new(PgCanceller {
            token: Mutex::new(client.cancel_token()),
            dial: target.dial.clone(),
            tls: target.tls.clone(),
            timeout: target.timeout,
            runs: Arc::new(RunTracker::default()),
        });
        Ok(Self {
            client: Some(client),
            in_tx: false,
            read_only: opts.read_only,
            database: opts.database.unwrap_or(default_db),
            relations: HashMap::new(),
            standard_conforming_strings: true,
            client_encoding: None,
            target,
            canceller,
        })
    }

    fn client(&self) -> NcResult<&Client> {
        self.client.as_ref().ok_or_else(lost)
    }

    /// Maps an execution error; a dead connection poisons the session.
    fn fail(&mut self, e: &tokio_postgres::Error) -> NcError {
        let closed = self.client.as_ref().is_none_or(Client::is_closed);
        match e.as_db_error() {
            Some(db) if !closed && !is_fatal(db.severity()) => {
                db_error(exec_code(db.code().code()), db)
            }
            _ => {
                self.client = None;
                self.in_tx = false;
                lost().with_detail(error_text(e))
            }
        }
    }

    /// Runs one transaction-control command. It is not cancellable, but it
    /// waits until any in-flight cancel request (meant for an earlier
    /// `execute`) has been processed, so that request cannot hit it.
    async fn simple(&mut self, sql: &str) -> NcResult<()> {
        self.client()?;
        self.canceller.runs.wait_for_pending_cancel().await;
        let res = self.client()?.batch_execute(sql).await;
        res.map_err(|e| self.fail(&e))
    }
}

fn lost() -> NcError {
    NcError::new(codes::SESSION_CONNECTION_LOST)
}

/// `FATAL` / `PANIC`: the server ends the connection after sending it.
fn is_fatal(severity: &str) -> bool {
    matches!(severity, "FATAL" | "PANIC")
}

/// Code for a server error while running a statement, by SQLSTATE.
fn exec_code(sqlstate: &str) -> &'static str {
    match sqlstate {
        QUERY_CANCELED => codes::QUERY_CANCELED,
        READ_ONLY_SQL_TRANSACTION => codes::READ_ONLY_TRANSACTION,
        INVALID_CATALOG_NAME => codes::DB_UNKNOWN_DATABASE,
        _ => codes::DB_SERVER_ERROR,
    }
}

/// How a statement changes the session's transaction state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxEffect {
    /// `BEGIN`, `START TRANSACTION`: open after success.
    Start,
    /// `COMMIT`, `END`, `ROLLBACK`, `ABORT`, `PREPARE TRANSACTION`: closed
    /// afterwards, even when it fails (a failed `COMMIT` rolls back).
    End,
    /// `COMMIT AND CHAIN` / `ROLLBACK AND CHAIN`: a new transaction starts
    /// after success; on failure (outside a transaction) none is open.
    Chain,
}

/// Lower-case leading words of `sql` (keywords only; strings, comments and
/// quoted identifiers end the scan).
fn leading_words(sql: &str, max: usize) -> Vec<String> {
    tokenize(sql, SqlFlavor::Postgres)
        .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
        .take_while(|t| t.kind == TokenKind::Word)
        .take(max)
        .map(|t| t.text(sql).to_ascii_lowercase())
        .collect()
}

/// Transaction effect of a statement typed in the editor. The server's own
/// transaction status is not exposed by `tokio-postgres`, so the session
/// tracks it from the statement's leading keywords.
fn tx_effect(sql: &str) -> Option<TxEffect> {
    let words = leading_words(sql, 8);
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["begin", ..] | ["start", "transaction", ..] => Some(TxEffect::Start),
        ["prepare", "transaction", ..] => Some(TxEffect::End),
        ["commit" | "rollback", "prepared", ..] => None,
        ["commit" | "end" | "rollback" | "abort", rest @ ..] => {
            if rest.contains(&"to") {
                // ROLLBACK [WORK|TRANSACTION] TO [SAVEPOINT] x
                None
            } else if rest.windows(2).any(|p| p == ["and", "chain"]) {
                Some(TxEffect::Chain)
            } else {
                Some(TxEffect::End)
            }
        }
        _ => None,
    }
}

/// `COPY .. FROM STDIN` / `COPY .. TO STDOUT`: the server would wait for (or
/// send) a client data stream the simple-query API cannot handle.
fn is_copy_stdio(sql: &str) -> bool {
    let words: Vec<String> = tokenize(sql, SqlFlavor::Postgres)
        .filter(|t| t.kind == TokenKind::Word)
        .map(|t| t.text(sql).to_ascii_lowercase())
        .collect();
    words.first().is_some_and(|w| w == "copy")
        && words.windows(2).any(|p| {
            matches!(
                (p[0].as_str(), p[1].as_str()),
                ("from", "stdin") | ("to", "stdout")
            )
        })
}

/// Why a statement run failed.
enum RunError {
    Pg(tokio_postgres::Error),
    Nc(NcError),
}

/// Where a statement runs: the session's connection and what it knows about
/// the database.
struct RunContext<'a> {
    client: &'a Client,
    mode: LexerMode,
    in_tx: bool,
    database: &'a str,
    relations: &'a mut HashMap<Oid, Relation>,
}

/// Streams the results of one statement into `sink`.
async fn run_statement(
    ctx: RunContext<'_>,
    sql: &str,
    opts: &ExecOptions,
    sink: &mut dyn ExecSink,
    run: &RunGuard,
) -> Result<(), RunError> {
    let RunContext {
        client,
        mode,
        in_tx,
        database,
        relations,
    } = ctx;
    // Column types and origins: preparing parses and analyses the statement,
    // runs nothing.
    let types: Option<Vec<PreparedColumn>> = match client.prepare(sql).await {
        Ok(stmt) => Some(stmt.columns().iter().map(PreparedColumn::new).collect()),
        Err(e) if e.as_db_error().is_none() => return Err(RunError::Pg(e)),
        Err(e)
            if run.cancel_requested() || e.code().is_some_and(|c| c.code() == QUERY_CANCELED) =>
        {
            return Err(RunError::Pg(e));
        }
        Err(e) => {
            // The simple protocol would run every statement in the text.
            if nc_core::sql::split_with(sql, SqlFlavor::Postgres, mode).len() > 1 {
                return Err(RunError::Nc(NcError::new(codes::RUN_MULTIPLE_STATEMENTS)));
            }
            // Never run the text again when:
            // * the server reported a syntax error (42601): that is also how it
            //   refuses several commands in one prepare, so the text may hold
            //   statements our splitter did not see;
            // * inside a transaction block: the failed prepare has already
            //   aborted the transaction, and running the text again would only
            //   report "current transaction is aborted" instead of the real
            //   error, which is the one the server gave for the prepare.
            if in_tx || e.code().is_some_and(|c| c.code() == SYNTAX_ERROR) {
                return Err(RunError::Pg(e));
            }
            None
        }
    };
    if let Some(cols) = &types {
        resolve_relations(client, cols, relations)
            .await
            .map_err(RunError::Pg)?;
    }
    // A cancel that arrived while preparing hit nothing on the server (it was
    // idle between the two requests); honour it instead of starting the run.
    if run.cancel_requested() {
        return Err(RunError::Nc(NcError::new(codes::QUERY_CANCELED)));
    }
    let stream = client.simple_query_raw(sql).await.map_err(RunError::Pg)?;
    let mut stream = pin!(stream);
    let batch_size = opts.fetch_batch.max(1);
    let mut batch: Vec<Vec<Value>> = Vec::new();
    let mut in_result = false;
    while let Some(msg) = stream.next().await {
        let event = match msg.map_err(RunError::Pg)? {
            SimpleQueryMessage::RowDescription(cols) => {
                in_result = true;
                ExecEvent::ResultStart {
                    columns: cols
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            result_column(c.name(), prepared(&types, i), relations, database)
                        })
                        .collect(),
                }
            }
            SimpleQueryMessage::Row(row) => {
                let values = (0..row.len())
                    .map(|i| {
                        let text = row.try_get(i).ok().flatten();
                        match prepared(&types, i) {
                            Some(c) => parse_typed(&c.ty, text),
                            None => text.map_or(Value::Null, |t| Value::Text(t.to_owned())),
                        }
                    })
                    .collect();
                batch.push(values);
                if batch.len() < batch_size {
                    continue;
                }
                ExecEvent::Rows(std::mem::replace(
                    &mut batch,
                    Vec::with_capacity(batch_size),
                ))
            }
            SimpleQueryMessage::CommandComplete(n) => {
                if !batch.is_empty()
                    && sink
                        .on_event(ExecEvent::Rows(std::mem::take(&mut batch)))
                        .is_break()
                {
                    return drain(stream).await;
                }
                // Row counts are reported for writes only (like MySQL), not
                // for the rows a query returned.
                let affected = (!in_result).then_some(n);
                in_result = false;
                ExecEvent::ResultEnd {
                    affected,
                    last_insert_id: None,
                }
            }
            _ => continue,
        };
        if sink.on_event(event).is_break() {
            return drain(stream).await;
        }
    }
    Ok(())
}

fn prepared(types: &Option<Vec<PreparedColumn>>, i: usize) -> Option<&PreparedColumn> {
    types.as_ref().and_then(|t| t.get(i))
}

/// Reads and discards the rest of the call. Server errors in the discarded
/// part are ignored; a broken connection is still reported.
async fn drain(mut stream: Pin<&mut SimpleQueryStream>) -> Result<(), RunError> {
    while let Some(msg) = stream.next().await {
        match msg {
            Ok(_) => {}
            Err(e) if e.as_db_error().is_some() => {}
            Err(e) => return Err(RunError::Pg(e)),
        }
    }
    Ok(())
}

#[async_trait]
impl SqlSession for PgSession {
    async fn execute(
        &mut self,
        sql: &str,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
    ) -> NcResult<()> {
        self.client()?;
        if is_copy_stdio(sql) {
            return Err(NcError::new(codes::RUN_COPY_STDIO_UNSUPPORTED));
        }
        if !self.in_tx {
            // Nothing held the tables still since the last statement.
            self.relations.clear();
        }
        let run = self.canceller.runs.begin().await;
        let ctx = RunContext {
            client: self.client.as_ref().ok_or_else(lost)?,
            mode: self.lexer_mode(),
            in_tx: self.in_tx,
            database: &self.database,
            relations: &mut self.relations,
        };
        let res = run_statement(ctx, sql, opts, sink, &run).await;
        drop(run);
        if !keeps_relation_cache(sql) {
            self.relations.clear();
        }
        let effect = tx_effect(sql);
        match res {
            Ok(()) => {
                match effect {
                    Some(TxEffect::Start | TxEffect::Chain) => self.in_tx = true,
                    Some(TxEffect::End) => self.in_tx = false,
                    None => {}
                }
                Ok(())
            }
            Err(e) => {
                if matches!(effect, Some(TxEffect::End | TxEffect::Chain)) {
                    self.in_tx = false;
                }
                Err(match e {
                    RunError::Pg(e) => self.fail(&e),
                    RunError::Nc(e) => e,
                })
            }
        }
    }

    fn canceller(&self) -> Arc<dyn QueryCanceller> {
        self.canceller.clone()
    }

    async fn begin(&mut self) -> NcResult<()> {
        self.relations.clear();
        self.simple("BEGIN").await?;
        self.in_tx = true;
        Ok(())
    }

    async fn commit(&mut self) -> NcResult<()> {
        // A failed COMMIT ends the transaction as well (it rolls back).
        let res = self.simple("COMMIT").await;
        self.in_tx = false;
        self.relations.clear();
        res
    }

    async fn rollback(&mut self) -> NcResult<()> {
        let res = self.simple("ROLLBACK").await;
        self.in_tx = false;
        // A rolled-back rename is undone: forget what was seen inside.
        self.relations.clear();
        res
    }

    fn in_transaction(&self) -> bool {
        self.in_tx
    }

    /// Postgres has no `USE`: the session reopens its server connection on
    /// `db` (keeping read-only mode). Refused while a transaction is open
    /// (`session.in_transaction`); on failure the current connection is kept.
    async fn use_database(&mut self, db: &str) -> NcResult<()> {
        self.client()?;
        if self.in_tx {
            return Err(NcError::new(codes::SESSION_IN_TRANSACTION));
        }
        let client = open_session_client(&self.target, Some(db), self.read_only).await?;
        // No statement runs while `&mut self` is borrowed here, but a cancel
        // for the old backend may still be in flight: let it finish first.
        self.canceller.runs.wait_for_pending_cancel().await;
        *self
            .canceller
            .token
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = client.cancel_token();
        self.client = Some(client);
        self.database = db.to_owned();
        self.relations.clear();
        Ok(())
    }

    fn flavor(&self) -> SqlFlavor {
        SqlFlavor::Postgres
    }

    fn lexer_mode(&self) -> LexerMode {
        LexerMode {
            backslash_escapes: !self.standard_conforming_strings,
            ansi_quotes: false,
        }
    }

    async fn refresh_lexer_mode(&mut self) -> NcResult<LexerMode> {
        self.client()?;
        self.canceller.runs.wait_for_pending_cancel().await;
        let res = self
            .client()?
            .simple_query(
                "SELECT current_setting('standard_conforming_strings'), \
                 current_setting('client_encoding')",
            )
            .await;
        let messages = match res {
            Ok(m) => m,
            // An aborted transaction refuses everything but its end (the
            // editor must still be able to run ROLLBACK). No setting can
            // change in that state, so the last value read still holds.
            Err(e)
                if e.code()
                    .is_some_and(|c| c.code() == IN_FAILED_SQL_TRANSACTION) =>
            {
                return Ok(self.lexer_mode());
            }
            Err(e) => return Err(self.fail(&e)),
        };
        let row = messages.iter().find_map(|m| match m {
            SimpleQueryMessage::Row(r) => {
                Some((r.get(0).map(str::to_owned), r.get(1).map(str::to_owned)))
            }
            _ => None,
        });
        let (scs, encoding) = row.unwrap_or_default();
        // Anything but a clear `off` keeps the server default (`on`).
        self.standard_conforming_strings = !scs.is_some_and(|v| v.eq_ignore_ascii_case("off"));
        self.client_encoding = encoding;
        Ok(self.lexer_mode())
    }

    fn client_charset(&self) -> Option<String> {
        self.client_encoding.clone()
    }

    async fn is_alive(&mut self) -> bool {
        let Some(client) = self.client.as_ref() else {
            return false;
        };
        match tokio::time::timeout(ALIVE_TIMEOUT, client.check_connection()).await {
            Ok(Ok(())) => true,
            Ok(Err(_)) | Err(_) => {
                self.client = None;
                self.in_tx = false;
                false
            }
        }
    }
}

// ------------------------------------------------------------ cancellation

#[derive(Default)]
struct RunState {
    next_id: u64,
    running: Option<u64>,
    cancelled: Option<u64>,
}

/// Which statement is running, and whether a cancel was requested for it.
///
/// `gate` serialises "a statement starts" against "a cancel request is in
/// flight": a new statement (or transaction command) cannot start until a
/// pending cancel request has been processed by the server, so a cancel
/// meant for one statement never hits the next one.
#[derive(Default)]
struct RunTracker {
    gate: tokio::sync::Mutex<()>,
    state: Mutex<RunState>,
}

impl RunTracker {
    fn state(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns once no cancel request is in flight.
    async fn wait_for_pending_cancel(&self) {
        drop(self.gate.lock().await);
    }

    /// Marks a statement as running until the returned guard is dropped.
    async fn begin(self: &Arc<Self>) -> RunGuard {
        let _gate = self.gate.lock().await;
        let mut st = self.state();
        st.next_id += 1;
        let id = st.next_id;
        st.running = Some(id);
        RunGuard {
            runs: Arc::clone(self),
            id,
        }
    }

    /// If a statement is running, marks it cancelled and calls `send` while
    /// holding the gate. A failed `send` leaves the statement unmarked.
    async fn cancel_with<F>(&self, send: F) -> NcResult<()>
    where
        F: std::future::Future<Output = NcResult<()>>,
    {
        let _gate = self.gate.lock().await;
        let id = {
            let mut st = self.state();
            let Some(id) = st.running else {
                return Ok(());
            };
            st.cancelled = Some(id);
            id
        };
        let res = send.await;
        if res.is_err() {
            let mut st = self.state();
            if st.cancelled == Some(id) {
                st.cancelled = None;
            }
        }
        res
    }
}

/// Clears the running marker even if `execute`'s future is dropped.
struct RunGuard {
    runs: Arc<RunTracker>,
    id: u64,
}

impl RunGuard {
    fn cancel_requested(&self) -> bool {
        self.runs.state().cancelled == Some(self.id)
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut st = self.runs.state();
        if st.running == Some(self.id) {
            st.running = None;
        }
    }
}

/// Cancels the session's running statement with a Postgres cancel request,
/// sent over a new connection to the same address and through the same TLS
/// connector as the session (so it also works through a tunnel).
struct PgCanceller {
    /// Replaced when `use_database` reopens the session.
    token: Mutex<CancelToken>,
    dial: Dial,
    tls: tokio_postgres_rustls::MakeRustlsConnect,
    timeout: Duration,
    runs: Arc<RunTracker>,
}

impl PgCanceller {
    /// Sends the cancel request and waits until the server has closed the
    /// request's connection, which it does only after signalling the backend.
    /// Everything (connect, TLS, request, close) is bounded by `timeout`.
    async fn send_cancel(&self) -> NcResult<()> {
        let token = self
            .token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let send = async {
            match &self.dial {
                Dial::Tcp {
                    addr,
                    port,
                    tls_name,
                } => {
                    let stream = tokio::net::TcpStream::connect((addr.as_str(), *port))
                        .await
                        .map_err(|e| {
                            NcError::new(codes::DB_CONNECT_FAILED).with_detail(e.to_string())
                        })?;
                    let _ = stream.set_nodelay(true);
                    let mut tls = self.tls.clone();
                    let connect = <_ as MakeTlsConnect<EofOnShutdown<tokio::net::TcpStream>>>::make_tls_connect(
                        &mut tls, tls_name,
                    )
                    .map_err(|e| match e {})?;
                    token
                        .cancel_query_raw(EofOnShutdown::new(stream), connect)
                        .await
                        .map_err(|e| connect_error(&e))
                }
                #[cfg(unix)]
                Dial::Unix { dir, port } => {
                    let path = dir.join(format!(".s.PGSQL.{port}"));
                    let stream = tokio::net::UnixStream::connect(path).await.map_err(|e| {
                        NcError::new(codes::DB_CONNECT_FAILED).with_detail(e.to_string())
                    })?;
                    token
                        .cancel_query_raw(EofOnShutdown::new(stream), tokio_postgres::NoTls)
                        .await
                        .map_err(|e| connect_error(&e))
                }
                #[cfg(not(unix))]
                Dial::Unix { .. } => Err(NcError::new(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED)),
            }
        };
        match tokio::time::timeout(self.timeout, send).await {
            Ok(res) => res,
            Err(_) => Err(crate::connect::timeout_error(self.timeout)),
        }
    }
}

#[async_trait]
impl QueryCanceller for PgCanceller {
    async fn cancel(&self) -> NcResult<()> {
        self.runs.cancel_with(self.send_cancel()).await
    }
}

/// A stream whose `shutdown` closes the write side and then waits for the
/// peer to close (end of file), discarding anything it still sends.
///
/// `tokio-postgres` returns from a cancel request as soon as the request is
/// written. The server signals the backend and only then closes the
/// connection, so waiting for that close guarantees the signal was sent
/// before the next statement may start.
struct EofOnShutdown<S> {
    inner: S,
    write_closed: bool,
}

impl<S> EofOnShutdown<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            write_closed: false,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for EofOnShutdown<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for EofOnShutdown<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if !self.write_closed {
            ready!(Pin::new(&mut self.inner).poll_shutdown(cx))?;
            self.write_closed = true;
        }
        let mut buf = [0u8; 512];
        loop {
            let mut rb = ReadBuf::new(&mut buf);
            match ready!(Pin::new(&mut self.inner).poll_read(cx, &mut rb)) {
                Ok(()) if rb.filled().is_empty() => return Poll::Ready(Ok(())),
                Ok(()) => {}
                // A reset also means the server is done with the request.
                Err(_) => return Poll::Ready(Ok(())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn exec_errors_map_to_codes() {
        assert_eq!(exec_code("57014"), codes::QUERY_CANCELED);
        assert_eq!(exec_code("25006"), codes::READ_ONLY_TRANSACTION);
        assert_eq!(exec_code("3D000"), codes::DB_UNKNOWN_DATABASE);
        assert_eq!(exec_code("42P01"), codes::DB_SERVER_ERROR);
        assert!(is_fatal("FATAL") && is_fatal("PANIC"));
        assert!(!is_fatal("ERROR"));
    }

    #[test]
    fn tx_effect_reads_leading_keywords() {
        use TxEffect::*;
        for (sql, want) in [
            ("BEGIN", Some(Start)),
            ("  begin work", Some(Start)),
            (
                "/* c */ -- x\n BEGIN ISOLATION LEVEL SERIALIZABLE",
                Some(Start),
            ),
            ("START TRANSACTION READ ONLY", Some(Start)),
            ("COMMIT", Some(End)),
            ("end", Some(End)),
            ("ROLLBACK WORK", Some(End)),
            ("abort", Some(End)),
            ("PREPARE TRANSACTION 'x'", Some(End)),
            ("COMMIT AND CHAIN", Some(Chain)),
            ("ROLLBACK TRANSACTION AND CHAIN", Some(Chain)),
            ("COMMIT AND NO CHAIN", Some(End)),
            ("ROLLBACK TO SAVEPOINT a", None),
            ("ROLLBACK WORK TO a", None),
            ("COMMIT PREPARED 'x'", None),
            ("ROLLBACK PREPARED 'x'", None),
            ("SAVEPOINT a", None),
            ("SELECT 'BEGIN'", None),
            ("start_x()", None),
            ("DO $$ BEGIN END $$", None),
            ("", None),
        ] {
            assert_eq!(tx_effect(sql), want, "{sql}");
        }
    }

    #[test]
    fn copy_stdio_is_detected() {
        assert!(is_copy_stdio("COPY t FROM STDIN"));
        assert!(is_copy_stdio("copy t (a, b) from stdin with (format csv)"));
        assert!(is_copy_stdio("COPY (SELECT 1) TO STDOUT"));
        assert!(!is_copy_stdio("COPY t TO '/tmp/out.csv'"));
        assert!(!is_copy_stdio("COPY t FROM '/tmp/stdin'"));
        assert!(!is_copy_stdio("SELECT stdin FROM t"));
    }

    #[test]
    fn relation_cache_survives_only_queries_and_dml() {
        for sql in [
            "SELECT * FROM t",
            " /* c */ with x AS (SELECT 1) SELECT * FROM x",
            "INSERT INTO t VALUES (1)",
            "update t SET a = 1",
            "DELETE FROM t",
            "TABLE t",
            "VALUES (1)",
            "EXPLAIN SELECT 1",
            "SAVEPOINT a",
        ] {
            assert!(keeps_relation_cache(sql), "{sql}");
        }
        for sql in [
            "ALTER TABLE t RENAME TO u",
            "DROP TABLE t",
            "CREATE TABLE t (a int)",
            "ROLLBACK",
            "BEGIN",
            "START TRANSACTION",
            "ROLLBACK TO SAVEPOINT a",
            "COMMIT",
            "CALL p()",
            "DO $$ BEGIN END $$",
            "",
        ] {
            assert!(!keeps_relation_cache(sql), "{sql}");
        }
    }

    #[test]
    fn result_column_reports_source_table_and_primary_key() {
        let relations = HashMap::from([(
            42,
            Relation {
                schema: "my schema".into(),
                name: "order".into(),
                primary_key: vec![1, 3],
                columns: HashMap::from([(1, "id".to_owned()), (2, "v".to_owned())]),
            },
        )]);
        let col = |origin| PreparedColumn {
            ty: Type::INT4,
            origin,
        };
        // Aliased in the query: the table's column name is kept.
        let id = result_column("x", Some(&col(Some((42, 1)))), &relations, "shop");
        assert_eq!(id.name, "x");
        assert_eq!(id.source_column.as_deref(), Some("id"));
        assert_eq!(
            id.source_table,
            Some(TableRef {
                database: "shop".into(),
                schema: Some("my schema".into()),
                name: "order".into()
            })
        );
        assert!(id.is_primary_key);
        assert_eq!(id.db_type, "int4");
        let other = result_column("v", Some(&col(Some((42, 2)))), &relations, "shop");
        assert!(other.source_table.is_some() && !other.is_primary_key);
        assert_eq!(other.source_column.as_deref(), Some("v"));
        // An expression, an unknown table, an unprepared statement.
        for c in [Some(col(None)), Some(col(Some((7, 1)))), None] {
            let m = result_column("x", c.as_ref(), &relations, "shop");
            assert_eq!(m.source_table, None);
            assert_eq!(m.source_column, None);
            assert!(!m.is_primary_key);
        }
    }

    #[tokio::test]
    async fn cancel_with_nothing_running_is_a_noop() {
        let runs = Arc::new(RunTracker::default());
        runs.cancel_with(async { panic!("nothing to send") })
            .await
            .expect("no-op");
        let run = runs.begin().await;
        assert!(
            !run.cancel_requested(),
            "an earlier cancel does not affect a new run"
        );
    }

    #[tokio::test]
    async fn cancel_marks_only_the_running_statement() {
        let runs = Arc::new(RunTracker::default());
        let run = runs.begin().await;
        runs.cancel_with(async { Ok(()) }).await.unwrap();
        assert!(run.cancel_requested());
        drop(run);
        let next = runs.begin().await;
        assert!(!next.cancel_requested());
        drop(next);
        assert!(runs.state().running.is_none());
    }

    #[tokio::test]
    async fn failed_cancel_does_not_mark_the_run_cancelled() {
        let runs = Arc::new(RunTracker::default());
        let run = runs.begin().await;
        let err = runs
            .cancel_with(async { Err(NcError::new(codes::DB_CONNECT_FAILED)) })
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::DB_CONNECT_FAILED);
        assert!(!run.cancel_requested());
    }

    #[tokio::test]
    async fn statements_wait_for_an_in_flight_cancel() {
        let runs = Arc::new(RunTracker::default());
        let gate = runs.gate.lock().await; // a cancel request is in flight
        let waiter = tokio::spawn({
            let runs = Arc::clone(&runs);
            async move { runs.begin().await.id }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        drop(gate);
        waiter.await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_waits_until_the_peer_closes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            s.read_to_end(&mut buf).await.unwrap(); // until the client's FIN
            s.write_all(b"bye").await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            buf
        });
        let mut s = EofOnShutdown::new(tokio::net::TcpStream::connect(addr).await.unwrap());
        s.write_all(b"cancel").await.unwrap();
        let started = std::time::Instant::now();
        s.shutdown().await.unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(server.await.unwrap(), b"cancel");
    }
}
