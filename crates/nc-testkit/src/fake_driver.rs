//! In-memory SQL driver used as a test double for everything above the driver traits.
//!
//! Behaviour:
//! - `SELECT`-like statements (`select`, `with`, `show`, ...) whose `FROM` names a
//!   configured table stream that table's rows in `fetch_batch` batches; other reads
//!   return one empty result. Unqualified names resolve in the session's current
//!   database (set by `SessionOptions::database` or `use_database`) when it has one.
//!   A `SELECT a, b AS x FROM t` select list picks (and renames) table columns;
//!   any other item is an expression column (no source table, `NULL` values).
//! - `BEGIN`/`START TRANSACTION`/`COMMIT`/`ROLLBACK` text updates the transaction state;
//!   `USE db` switches the session's current database (MySQL sessions report it
//!   from `current_database`).
//! - A read ending in `LIMIT n [OFFSET m]` streams only those rows; a
//!   `SELECT COUNT(*) FROM t` returns the table's row count.
//! - Every other statement is a write that reports `affected = Some(0)` (see
//!   [`FakeDriver::write_result`], and [`FakeDriver::queue_affected`] for
//!   per-write counts); on a read-only session it fails with
//!   `db.read_only_transaction`.
//! - [`FakeDriver::with_inheritance_children`] makes the introspector report
//!   a table as having inheritance children.
//! - Sessions report the lexer mode set with [`FakeDriver::set_lexer_mode`]
//!   (the flavor's default otherwise); running a statement registered with
//!   [`FakeDriver::change_lexer_mode_on`] changes it.
//! - A statement registered with [`FakeDriver::multi_results_on`] returns
//!   several result sets, like a MySQL `CALL`.
//! - Sessions report the client charset set with
//!   [`FakeDriver::set_client_charset`] (none otherwise); a statement
//!   registered with [`FakeDriver::change_client_charset_on`] changes it.
//! - With [`FakeDriver::ignore_cancel`], slow executes cannot be cancelled.
//! - [`FakeDriver::fail_next_metadata`] makes the next introspector call fail.
//! - A session whose connection was dropped fails every call with
//!   `session.connection_lost` and is no longer in a transaction.
//! - DDL hooks: [`FakeDriver::with_model`] / [`FakeDriver::set_model`]
//!   (what `load_model` returns), [`FakeDriver::with_rendered`] and
//!   [`FakeDriver::with_rendered_when_rows`] (what `render_changes`
//!   returns), [`FakeDriver::with_ddl_setup`],
//!   [`FakeDriver::with_transactional_ddl`], [`FakeDriver::fail_statement`]
//!   and [`FakeDriver::with_server`]; `ddl_failure` maps the codes
//!   [`FAKE_ALGORITHM`] and [`FAKE_LOCK_TIMEOUT`].
//! - Object edit hooks: [`FakeDriver::with_object_plan`] (what
//!   `plan_object_apply` returns; its inputs are kept,
//!   [`FakeDriver::planned`]), [`FakeDriver::deny_definer`]
//!   (`definer_allowed`), [`FakeDriver::with_object_ddl`] (`object_ddl`
//!   of a view, routine or trigger) and [`FakeDriver::with_object_header`]
//!   (`object_header`); [`FakeDriver::with_rows_on`] scripts the rows of one
//!   exact statement (a `SHOW CREATE ..`).
//! - `connect` can be made to fail once ([`FakeDriver::fail_next_connect`]) or
//!   to take a while ([`FakeDriver::slow_connect`]); every attempt's
//!   [`ConnectParams`] is recorded.
//!
//! All handles cloned from one `FakeDriver` share state, so a test can keep a
//! handle to inject failures and inspect what ran after giving the driver away.

use async_trait::async_trait;
use nc_core::ddl::{
    DatabaseOptions, DdlFailure, DdlOptions, DdlStatement, ObjectEdit, ObjectHeader, ObjectOp,
    ObjectPlan, ServerVersion,
};
use nc_core::model::{ModelScope, SchemaChange, SchemaDiff, SchemaModel, Table};
use nc_core::{
    Capabilities, ColumnInfo, ColumnMeta, CompletionTable, ConnectParams, Connection,
    ConnectionConfig, DataSourceKind, Driver, DriverInfo, ExecEvent, ExecOptions, ExecSink,
    LexerMode, NcError, NcResult, ObjectKind, ObjectRef, ObjectScope, Paradigm, QueryCanceller,
    SchemaIntrospector, ServerInfo, SessionOptions, SqlConnection, SqlDialect, SqlFlavor,
    SqlSession, TableKeys, TableRef, Value, codes,
};
use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

/// An error code the fake dialect's `ddl_failure` reads as
/// [`DdlFailure::AlgorithmUnsupported`].
pub const FAKE_ALGORITHM: &str = "fake.algorithm";
/// An error code the fake dialect's `ddl_failure` reads as
/// [`DdlFailure::LockTimeout`].
pub const FAKE_LOCK_TIMEOUT: &str = "fake.lock_timeout";

/// A transaction state change seen by the fake, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxEvent {
    Begin,
    Commit,
    Rollback,
}

#[derive(Debug, Clone)]
struct FakeTable {
    table: TableRef,
    columns: Vec<ColumnInfo>,
    rows: Vec<Vec<Value>>,
    unique_not_null: Vec<Vec<String>>,
    /// Columns read from it do not report their source column.
    unknown_sources: bool,
}

#[derive(Debug, Default)]
struct State {
    tables: Vec<FakeTable>,
    executed: Vec<String>,
    transactions: Vec<TxEvent>,
    sessions_opened: Vec<SessionOptions>,
    fail_next: Option<NcError>,
    slow: Option<Duration>,
    /// Executes left before the next execute drops the session's connection.
    drop_after: Option<usize>,
    connects: Vec<ConnectParams>,
    fail_next_connect: Option<NcError>,
    slow_connect: Option<Duration>,
    connect_warnings: Vec<NcError>,
    closed_connections: usize,
    slow_ping: Option<Duration>,
    /// `affected` and `last_insert_id` reported by writes.
    write_result: (u64, Option<u64>),
    lexer_mode: Option<LexerMode>,
    lexer_mode_changes: Vec<(String, LexerMode)>,
    lexer_mode_refreshes: usize,
    multi_results: Vec<(String, Vec<TableRef>, Option<NcError>)>,
    client_charset: Option<String>,
    views: Vec<(String, TableRef)>,
    charset_changes: Vec<(String, String)>,
    ignore_cancel: bool,
    fail_next_metadata: Option<NcError>,
    /// `affected` of the next writes, in order (then `write_result`).
    affected_queue: std::collections::VecDeque<u64>,
    inherited: Vec<TableRef>,
    /// What `load_model` returns (the tables its scope names).
    models: Vec<Table>,
    /// What `render_changes` returns for a non-empty diff.
    rendered: Vec<DdlStatement>,
    /// What it returns instead when a change's table may have rows.
    rendered_when_rows: Option<Vec<DdlStatement>>,
    ddl_setup: Vec<String>,
    /// Sessions and dialects speak Postgres (transactional DDL).
    transactional_ddl: bool,
    /// Executing exactly this SQL fails with this error (the SQL is recorded).
    failing: Vec<(String, NcError)>,
    /// `server_info`'s product and version.
    server: Option<ServerInfo>,
    /// What `database_options` returns (`db.not_implemented` when `None`).
    database_options: Option<DatabaseOptions>,
    /// The operations `release_for_object_op` was called with.
    released: Vec<ObjectOp>,
    /// What `plan_object_apply` returns (`db.not_implemented` when `None`).
    object_plan: Option<NcResult<ObjectPlan>>,
    /// The statements and lexer mode `plan_object_apply` was called with.
    planned: Vec<(Vec<String>, LexerMode)>,
    /// Definers `definer_allowed` refuses.
    denied_definers: Vec<String>,
    /// What `object_ddl` returns for these objects.
    object_ddls: Vec<(ObjectRef, String)>,
    /// What `object_header` returns (`db.not_implemented` when `None`).
    object_header: Option<ObjectHeader>,
    /// Rows returned by executing exactly this SQL: column names, rows.
    rows_on: Vec<(String, Vec<String>, Vec<Vec<Value>>)>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn connection_lost() -> NcError {
    NcError::new(codes::SESSION_CONNECTION_LOST)
}

fn flavor_of(kind: DataSourceKind) -> SqlFlavor {
    match kind {
        DataSourceKind::MySql => SqlFlavor::MySql,
        DataSourceKind::Postgres => SqlFlavor::Postgres,
        // The SQL fake is never built with these (see `FakeKv` / `FakeDocs`).
        DataSourceKind::Redis | DataSourceKind::Mongo => SqlFlavor::MySql,
    }
}

fn info_for(kind: DataSourceKind) -> DriverInfo {
    DriverInfo {
        kind,
        display_name: "Fake",
        default_port: match kind {
            DataSourceKind::MySql => 3306,
            DataSourceKind::Postgres => 5432,
            DataSourceKind::Redis => 6379,
            DataSourceKind::Mongo => 27017,
        },
        paradigm: Paradigm::Sql,
        capabilities: Capabilities::QUERY
            | Capabilities::BROWSE
            | Capabilities::EDIT_DATA
            | Capabilities::TRANSACTIONS
            | Capabilities::CANCEL_QUERY,
    }
}

/// Configurable in-memory SQL driver. Defaults to the MySQL kind and flavor.
#[derive(Debug, Clone)]
pub struct FakeDriver {
    info: DriverInfo,
    state: Shared,
}

impl Default for FakeDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDriver {
    pub fn new() -> Self {
        Self {
            info: info_for(DataSourceKind::MySql),
            state: Shared::default(),
        }
    }

    /// Reports `kind` (and uses its SQL flavor for the dialect).
    #[must_use]
    pub fn with_kind(mut self, kind: DataSourceKind) -> Self {
        self.info = info_for(kind);
        self
    }

    /// Adds a table that reads, introspection and completion will see.
    #[must_use]
    pub fn with_table(
        self,
        table: TableRef,
        columns: Vec<ColumnInfo>,
        rows: Vec<Vec<Value>>,
    ) -> Self {
        lock(&self.state).tables.push(FakeTable {
            table,
            columns,
            rows,
            unique_not_null: Vec::new(),
            unknown_sources: false,
        });
        self
    }

    /// Declares a unique key whose columns are all NOT NULL on a table added
    /// with [`Self::with_table`] (reported by `table_keys`).
    #[must_use]
    pub fn with_unique_key(self, table: &TableRef, columns: &[&str]) -> Self {
        if let Some(t) = lock(&self.state)
            .tables
            .iter_mut()
            .find(|t| &t.table == table)
        {
            t.unique_not_null
                .push(columns.iter().map(|c| (*c).to_owned()).collect());
        }
        self
    }

    /// Writes report `affected` rows and `last_insert_id` (default 0 / none).
    pub fn write_result(&self, affected: u64, last_insert_id: Option<u64>) -> &Self {
        lock(&self.state).write_result = (affected, last_insert_id);
        self
    }

    /// Reads of `table` report columns without a source column (as a driver
    /// that cannot tell would).
    #[must_use]
    pub fn with_unknown_source_columns(self, table: &TableRef) -> Self {
        if let Some(t) = lock(&self.state)
            .tables
            .iter_mut()
            .find(|t| &t.table == table)
        {
            t.unknown_sources = true;
        }
        self
    }

    /// The next writes report these `affected` counts, one each, in order;
    /// later writes fall back to [`Self::write_result`].
    pub fn queue_affected(&self, counts: &[u64]) -> &Self {
        lock(&self.state).affected_queue.extend(counts);
        self
    }

    /// The introspector reports `table` as having inheritance children.
    #[must_use]
    pub fn with_inheritance_children(self, table: &TableRef) -> Self {
        lock(&self.state).inherited.push(table.clone());
        self
    }

    /// Every session reports `mode` from now on (until a statement
    /// registered with [`Self::change_lexer_mode_on`] runs).
    pub fn set_lexer_mode(&self, mode: LexerMode) -> &Self {
        lock(&self.state).lexer_mode = Some(mode);
        self
    }

    /// Running exactly `sql` makes sessions report `mode`, as a server-side
    /// `SET sql_mode` (or a `COMMIT` ending a `SET LOCAL`) would.
    pub fn change_lexer_mode_on(&self, sql: &str, mode: LexerMode) -> &Self {
        lock(&self.state)
            .lexer_mode_changes
            .push((sql.to_owned(), mode));
        self
    }

    /// How many times `refresh_lexer_mode` was called, across all sessions.
    pub fn lexer_mode_refreshes(&self) -> usize {
        lock(&self.state).lexer_mode_refreshes
    }

    /// Running exactly `sql` returns one result set per table in `tables`
    /// (all columns, all rows), then a row count, as a MySQL `CALL` of a
    /// procedure with several `SELECT`s does. With `fail_after`, the
    /// statement fails with that error once the result sets were sent.
    /// A view named `name` over `base` (a table added with
    /// [`Self::with_table`]): `SELECT .. FROM name` returns the base table's
    /// rows, its columns reporting `base` as their source table.
    #[must_use]
    pub fn with_view(self, name: &str, base: &TableRef) -> Self {
        lock(&self.state)
            .views
            .push((name.to_owned(), base.clone()));
        self
    }

    /// Sessions report `charset` as their client character set.
    pub fn set_client_charset(&self, charset: &str) -> &Self {
        lock(&self.state).client_charset = Some(charset.to_owned());
        self
    }

    /// Running exactly `sql` makes sessions report `charset`, as a
    /// server-side `SET NAMES` would.
    pub fn change_client_charset_on(&self, sql: &str, charset: &str) -> &Self {
        lock(&self.state)
            .charset_changes
            .push((sql.to_owned(), charset.to_owned()));
        self
    }

    /// Slow executes ([`Self::slow_execute`]) no longer stop when cancelled,
    /// like a statement the server cannot interrupt.
    pub fn ignore_cancel(&self) -> &Self {
        lock(&self.state).ignore_cancel = true;
        self
    }

    pub fn multi_results_on(
        &self,
        sql: &str,
        tables: Vec<TableRef>,
        fail_after: Option<NcError>,
    ) -> &Self {
        lock(&self.state)
            .multi_results
            .push((sql.to_owned(), tables, fail_after));
        self
    }

    /// The next execute on any session fails with `err` (the SQL is still recorded).
    pub fn fail_next_execute(&self, err: NcError) -> &Self {
        lock(&self.state).fail_next = Some(err);
        self
    }

    /// The next introspector call (any method) fails with `err`.
    pub fn fail_next_metadata(&self, err: NcError) -> &Self {
        lock(&self.state).fail_next_metadata = Some(err);
        self
    }

    /// Every execute waits `delay` before answering; cancelling ends the wait with
    /// `db.query_canceled`.
    pub fn slow_execute(&self, delay: Duration) -> &Self {
        lock(&self.state).slow = Some(delay);
        self
    }

    /// After `n_executes` more executes, the next execute finds its connection gone:
    /// it fails with `session.connection_lost` without running, and that session stays
    /// dead. Fires once; new sessions work normally.
    pub fn drop_connection_after(&self, n_executes: usize) -> &Self {
        lock(&self.state).drop_after = Some(n_executes);
        self
    }

    /// The next `connect` fails with `err` (after any [`Self::slow_connect`] delay).
    pub fn fail_next_connect(&self, err: NcError) -> &Self {
        lock(&self.state).fail_next_connect = Some(err);
        self
    }

    /// Every `connect` waits `delay` (on the tokio clock) before answering.
    pub fn slow_connect(&self, delay: Duration) -> &Self {
        lock(&self.state).slow_connect = Some(delay);
        self
    }

    /// Every `Connection::ping` waits `delay` (on the tokio clock) before answering.
    pub fn slow_ping(&self, delay: Duration) -> &Self {
        lock(&self.state).slow_ping = Some(delay);
        self
    }

    /// Connections opened from now on report `warnings` from `Connection::warnings`.
    pub fn connect_warnings(&self, warnings: Vec<NcError>) -> &Self {
        lock(&self.state).connect_warnings = warnings;
        self
    }

    /// Parameters of every `connect` call, failed ones included, in order.
    pub fn connect_params(&self) -> Vec<ConnectParams> {
        lock(&self.state).connects.clone()
    }

    /// How many times `Connection::close` was called.
    pub fn closed_connections(&self) -> usize {
        lock(&self.state).closed_connections
    }

    /// Every SQL text sent to the server, in order, across all sessions.
    pub fn executed(&self) -> Vec<String> {
        lock(&self.state).executed.clone()
    }

    /// Every transaction state change, in order, across all sessions.
    pub fn transactions(&self) -> Vec<TxEvent> {
        lock(&self.state).transactions.clone()
    }

    /// Options of every session opened, in order.
    pub fn sessions_opened(&self) -> Vec<SessionOptions> {
        lock(&self.state).sessions_opened.clone()
    }

    /// `load_model` returns `table` when its scope names it.
    #[must_use]
    pub fn with_model(self, table: Table) -> Self {
        self.set_model(table);
        self
    }

    /// Replaces the model of the same table (or adds it), as a change made
    /// on the server by someone else would.
    pub fn set_model(&self, table: Table) -> &Self {
        let mut st = lock(&self.state);
        st.models.retain(|t| t.table != table.table);
        st.models.push(table);
        self
    }

    /// `render_changes` returns `statements` for any non-empty diff, and
    /// `render_object_op` for any operation (`db.not_implemented` while
    /// none are set).
    #[must_use]
    pub fn with_rendered(self, statements: Vec<DdlStatement>) -> Self {
        lock(&self.state).rendered = statements;
        self
    }

    /// `render_changes` returns `statements` instead of the
    /// [`FakeDriver::with_rendered`] ones when an `AlterTable` change's
    /// `has_rows` is not `Some(false)` (its table may have rows).
    #[must_use]
    pub fn with_rendered_when_rows(self, statements: Vec<DdlStatement>) -> Self {
        lock(&self.state).rendered_when_rows = Some(statements);
        self
    }

    /// `ddl_session_setup` returns `statements` (default: none).
    #[must_use]
    pub fn with_ddl_setup(self, statements: Vec<String>) -> Self {
        lock(&self.state).ddl_setup = statements;
        self
    }

    /// When `on`, connections opened from now on speak the Postgres flavor
    /// (DDL runs in transactions), whatever the kind.
    #[must_use]
    pub fn with_transactional_ddl(self, on: bool) -> Self {
        lock(&self.state).transactional_ddl = on;
        self
    }

    /// Every execute of exactly `sql` fails with `err` (the SQL is recorded).
    pub fn fail_statement(&self, sql: &str, err: NcError) -> &Self {
        lock(&self.state).failing.push((sql.to_owned(), err));
        self
    }

    /// `server_info` reports `product` and `version` (default `Fake` /
    /// `1.0.0`, which `ServerVersion::parse` refuses).
    #[must_use]
    pub fn with_server(self, product: &str, version: &str) -> Self {
        lock(&self.state).server = Some(ServerInfo {
            product: product.to_owned(),
            version: version.to_owned(),
        });
        self
    }

    /// The operations `release_for_object_op` was called with, in order.
    pub fn released(&self) -> Vec<ObjectOp> {
        lock(&self.state).released.clone()
    }

    /// `database_options` returns `options`.
    #[must_use]
    pub fn with_database_options(self, options: DatabaseOptions) -> Self {
        lock(&self.state).database_options = Some(options);
        self
    }

    /// `plan_object_apply` returns `plan` for any edit.
    pub fn with_object_plan(&self, plan: NcResult<ObjectPlan>) -> &Self {
        lock(&self.state).object_plan = Some(plan);
        self
    }

    /// The statements and lexer mode of every `plan_object_apply` call, in
    /// order.
    pub fn planned(&self) -> Vec<(Vec<String>, LexerMode)> {
        lock(&self.state).planned.clone()
    }

    /// `definer_allowed(definer)` returns `false` (`true` for any other).
    pub fn deny_definer(&self, definer: &str) -> &Self {
        lock(&self.state).denied_definers.push(definer.to_owned());
        self
    }

    /// Executing exactly `sql` returns `rows` under `columns`, replacing an
    /// earlier script for it (as a change on the server would).
    pub fn with_rows_on(&self, sql: &str, columns: &[&str], rows: Vec<Vec<Value>>) -> &Self {
        let mut st = lock(&self.state);
        st.rows_on.retain(|(s, ..)| s != sql);
        st.rows_on.push((
            sql.to_owned(),
            columns.iter().map(|c| (*c).to_owned()).collect(),
            rows,
        ));
        self
    }

    /// `object_header` returns `header` for any text.
    pub fn with_object_header(&self, header: ObjectHeader) -> &Self {
        lock(&self.state).object_header = Some(header);
        self
    }

    /// `object_ddl(object)` returns `text` (the object exists), replacing
    /// an earlier text, as a change on the server would.
    pub fn with_object_ddl(&self, object: ObjectRef, text: &str) -> &Self {
        let mut st = lock(&self.state);
        st.object_ddls.retain(|(o, _)| *o != object);
        st.object_ddls.push((object, text.to_owned()));
        self
    }
}

#[async_trait]
impl Driver for FakeDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn validate(&self, _cfg: &ConnectionConfig) -> NcResult<()> {
        Ok(())
    }

    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>> {
        let delay = {
            let mut st = lock(&self.state);
            st.connects.push(params);
            st.slow_connect
        };
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let mut st = lock(&self.state);
        if let Some(e) = st.fail_next_connect.take() {
            return Err(e);
        }
        let flavor = if st.transactional_ddl {
            SqlFlavor::Postgres
        } else {
            flavor_of(self.info.kind)
        };
        Ok(Box::new(FakeConnection {
            flavor,
            state: Arc::clone(&self.state),
            warnings: st.connect_warnings.clone(),
        }))
    }
}

struct FakeConnection {
    flavor: SqlFlavor,
    state: Shared,
    warnings: Vec<NcError>,
}

#[async_trait]
impl Connection for FakeConnection {
    async fn ping(&self) -> NcResult<Duration> {
        let delay = lock(&self.state).slow_ping;
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        Ok(delay.unwrap_or(Duration::ZERO))
    }

    async fn server_info(&self) -> NcResult<ServerInfo> {
        Ok(lock(&self.state).server.clone().unwrap_or(ServerInfo {
            product: "Fake".into(),
            version: "1.0.0".into(),
        }))
    }

    async fn close(&self) {
        lock(&self.state).closed_connections += 1;
    }

    fn warnings(&self) -> Vec<NcError> {
        self.warnings.clone()
    }

    fn as_sql(&self) -> Option<&dyn SqlConnection> {
        Some(self)
    }
}

#[async_trait]
impl SqlConnection for FakeConnection {
    fn dialect(&self) -> Arc<dyn SqlDialect> {
        Arc::new(FakeDialect {
            flavor: self.flavor,
            state: Arc::clone(&self.state),
        })
    }

    fn introspector(&self) -> Arc<dyn SchemaIntrospector> {
        Arc::new(FakeIntrospector {
            dialect: FakeDialect {
                flavor: self.flavor,
                state: Arc::clone(&self.state),
            },
            state: Arc::clone(&self.state),
        })
    }

    fn release_for_object_op(&self, op: &ObjectOp) {
        lock(&self.state).released.push(op.clone());
    }

    async fn open_session(&self, opts: SessionOptions) -> NcResult<Box<dyn SqlSession>> {
        lock(&self.state).sessions_opened.push(opts.clone());
        Ok(Box::new(FakeSession {
            state: Arc::clone(&self.state),
            flavor: self.flavor,
            database: opts.database,
            read_only: opts.read_only,
            in_tx: false,
            alive: true,
            cancel: Arc::new(Notify::new()),
        }))
    }
}

struct FakeCanceller {
    cancel: Arc<Notify>,
}

#[async_trait]
impl QueryCanceller for FakeCanceller {
    async fn cancel(&self) -> NcResult<()> {
        // Like `KILL QUERY`: only affects a statement that is running now.
        self.cancel.notify_waiters();
        Ok(())
    }
}

struct FakeSession {
    state: Shared,
    flavor: SqlFlavor,
    database: Option<String>,
    read_only: bool,
    in_tx: bool,
    alive: bool,
    cancel: Arc<Notify>,
}

/// What a statement does, judged from its first keyword.
enum Stmt {
    Begin,
    Commit,
    Rollback,
    Read,
    Write,
    /// `USE db`, with the name unquoted.
    Use(String),
}

fn classify(sql: &str) -> Stmt {
    let first = sql
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches(';')
        .to_ascii_lowercase();
    match first.as_str() {
        "begin" | "start" => Stmt::Begin,
        "commit" | "end" => Stmt::Commit,
        "rollback" => Stmt::Rollback,
        "use" => Stmt::Use(
            sql.split_whitespace()
                .nth(1)
                .unwrap_or("")
                .trim_end_matches(';')
                .trim_matches(['`', '"'])
                .to_owned(),
        ),
        "select" | "with" | "show" | "values" | "table" | "explain" | "describe" | "desc" => {
            Stmt::Read
        }
        _ => Stmt::Write,
    }
}

/// The table named right after `FROM`, matched case-insensitively; a qualifier
/// must equal the table's schema or database.
/// The base table of the view named right after `FROM` (unqualified,
/// case-insensitive): reading the view reads that table, and its columns
/// report the base table, as MySQL's `org_table` does.
fn find_view<'a>(
    tables: &'a [FakeTable],
    views: &[(String, TableRef)],
    sql: &str,
) -> Option<&'a FakeTable> {
    let mut tokens = sql
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')'))
        .filter(|t| !t.is_empty());
    tokens.find(|t| t.eq_ignore_ascii_case("from"))?;
    // Postgres `FROM ONLY t` reads `t`.
    let target = tokens
        .find(|t| !t.eq_ignore_ascii_case("only"))?
        .replace(['`', '"'], "");
    let (_, base) = views
        .iter()
        .find(|(v, _)| v.eq_ignore_ascii_case(&target))?;
    tables.iter().find(|t| &t.table == base)
}

fn find_table<'a>(
    tables: &'a [FakeTable],
    current_db: Option<&str>,
    sql: &str,
) -> Option<&'a FakeTable> {
    let mut tokens = sql
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')'))
        .filter(|t| !t.is_empty());
    tokens.find(|t| t.eq_ignore_ascii_case("from"))?;
    // Postgres `FROM ONLY t` reads `t`.
    let target = tokens
        .find(|t| !t.eq_ignore_ascii_case("only"))?
        .replace(['`', '"'], "");
    let mut parts: Vec<&str> = target.split('.').collect();
    let name = parts.pop()?;
    let qualifier = parts.pop();
    tables.iter().find(|t| {
        let in_scope = match qualifier {
            Some(q) => {
                t.table.database.eq_ignore_ascii_case(q)
                    || t.table
                        .schema
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(q))
            }
            // Unqualified names resolve in the session's current database, if any.
            None => current_db.is_none_or(|db| t.table.database.eq_ignore_ascii_case(db)),
        };
        in_scope && t.table.name.eq_ignore_ascii_case(name)
    })
}

/// One item of a `SELECT` list: a table column (by index) under a display
/// name, or an expression.
enum Item {
    Column { index: usize, name: String },
    Expr(String),
}

/// The select list of `sql` resolved against `table`; `None` for `*` (or
/// when there is no select list to read).
fn projection(table: &FakeTable, sql: &str) -> Option<Vec<Item>> {
    let lower = sql.to_ascii_lowercase();
    let start = lower.find("select")? + "select".len();
    let end = lower.find(" from ")?;
    let list = sql.get(start..end)?.trim();
    if list == "*" {
        return None;
    }
    let items = list
        .split(',')
        .map(|item| {
            let words: Vec<&str> = item.split_whitespace().collect();
            let (col, alias) = match words.as_slice() {
                [c] => (*c, *c),
                [c, a] if !a.eq_ignore_ascii_case("as") => (*c, *a),
                [c, as_kw, a] if as_kw.eq_ignore_ascii_case("as") => (*c, *a),
                _ => return Item::Expr(item.trim().to_owned()),
            };
            match table.columns.iter().position(|c| {
                // `a.id`: the qualifier (table or alias) is not checked.
                let bare = col.rsplit('.').next().unwrap_or(col);
                c.name.eq_ignore_ascii_case(bare)
            }) {
                Some(index) => Item::Column {
                    index,
                    name: alias.to_owned(),
                },
                None => Item::Expr(item.trim().to_owned()),
            }
        })
        .collect();
    Some(items)
}

fn column_meta(table: &FakeTable, items: Option<&[Item]>) -> Vec<ColumnMeta> {
    let meta = |c: &ColumnInfo, name: &str| ColumnMeta {
        name: name.to_owned(),
        db_type: c.db_type.clone(),
        nullable: Some(c.nullable),
        is_primary_key: c.is_primary_key,
        source_table: Some(table.table.clone()),
        source_column: (!table.unknown_sources).then(|| c.name.clone()),
    };
    match items {
        None => table.columns.iter().map(|c| meta(c, &c.name)).collect(),
        Some(items) => items
            .iter()
            .map(|item| match item {
                Item::Column { index, name } => meta(&table.columns[*index], name),
                Item::Expr(text) => ColumnMeta {
                    name: text.clone(),
                    db_type: "TEXT".into(),
                    nullable: Some(true),
                    is_primary_key: false,
                    source_table: None,
                    source_column: None,
                },
            })
            .collect(),
    }
}

fn project_row(row: &[Value], items: Option<&[Item]>) -> Vec<Value> {
    match items {
        None => row.to_vec(),
        Some(items) => items
            .iter()
            .map(|item| match item {
                Item::Column { index, .. } => row.get(*index).cloned().unwrap_or(Value::Null),
                Item::Expr(_) => Value::Null,
            })
            .collect(),
    }
}

impl FakeSession {
    /// Checks connection health and injected faults, recording the SQL when it
    /// reaches the server. Returns the configured delay.
    fn ensure_alive(&self) -> NcResult<()> {
        if self.alive {
            Ok(())
        } else {
            Err(connection_lost())
        }
    }

    fn admit(&mut self, sql: &str) -> NcResult<Option<Duration>> {
        self.ensure_alive()?;
        let mut st = lock(&self.state);
        if let Some((_, cs)) = st.charset_changes.iter().find(|(s, _)| s == sql) {
            st.client_charset = Some(cs.clone());
        }
        if let Some((_, mode)) = st.lexer_mode_changes.iter().find(|(s, _)| s == sql) {
            st.lexer_mode = Some(*mode);
        }
        if st.drop_after == Some(0) {
            st.drop_after = None;
            // The server-side session is gone, and any open transaction with it.
            self.alive = false;
            self.in_tx = false;
            return Err(connection_lost());
        }
        st.executed.push(sql.to_owned());
        if let Some(n) = st.drop_after.as_mut() {
            *n -= 1;
        }
        if let Some(e) = st.fail_next.take() {
            return Err(e);
        }
        if let Some((_, e)) = st.failing.iter().find(|(s, _)| s == sql) {
            return Err(e.clone());
        }
        Ok(st.slow)
    }

    fn set_tx(&mut self, ev: TxEvent) {
        self.in_tx = ev == TxEvent::Begin;
        lock(&self.state).transactions.push(ev);
    }

    fn run(&mut self, sql: &str, opts: &ExecOptions, sink: &mut dyn ExecSink) -> NcResult<()> {
        let (affected, last_insert_id) = {
            let mut st = lock(&self.state);
            let (affected, id) = st.write_result;
            match classify(sql) {
                Stmt::Write if !self.read_only => {
                    (st.affected_queue.pop_front().unwrap_or(affected), id)
                }
                _ => (affected, id),
            }
        };
        let done = ExecEvent::ResultEnd {
            affected: Some(affected),
            last_insert_id,
        };
        let scripted = lock(&self.state)
            .rows_on
            .iter()
            .find(|(s, ..)| s == sql)
            .map(|(_, columns, rows)| (columns.clone(), rows.clone()));
        if let Some((columns, rows)) = scripted {
            let columns = columns
                .into_iter()
                .map(|name| ColumnMeta {
                    name,
                    db_type: "TEXT".into(),
                    nullable: Some(true),
                    is_primary_key: false,
                    source_table: None,
                    source_column: None,
                })
                .collect();
            let _ = sink.on_event(ExecEvent::ResultStart { columns });
            let _ = sink.on_event(ExecEvent::Rows(rows));
            let _ = sink.on_event(ExecEvent::ResultEnd {
                affected: None,
                last_insert_id: None,
            });
            return Ok(());
        }
        let multi = lock(&self.state)
            .multi_results
            .iter()
            .find(|(s, ..)| s == sql)
            .map(|(_, tables, err)| (tables.clone(), err.clone()));
        if let Some((tables, err)) = multi {
            let all = lock(&self.state).tables.clone();
            for name in &tables {
                let table = all.iter().find(|t| &t.table == name);
                stream_rows(table, sql, opts, sink)?;
            }
            if let Some(e) = err {
                return Err(e);
            }
            // The OK packet that ends a MySQL CALL.
            let _ = sink.on_event(done);
            return Ok(());
        }
        match classify(sql) {
            Stmt::Begin => self.set_tx(TxEvent::Begin),
            Stmt::Commit => self.set_tx(TxEvent::Commit),
            Stmt::Rollback => self.set_tx(TxEvent::Rollback),
            Stmt::Use(db) => self.database = Some(db),
            Stmt::Write if self.read_only => {
                return Err(NcError::new(codes::READ_ONLY_TRANSACTION));
            }
            Stmt::Write => {}
            Stmt::Read => {
                let st = lock(&self.state);
                let table = find_table(&st.tables, self.database.as_deref(), sql)
                    .or_else(|| find_view(&st.tables, &st.views, sql))
                    .cloned();
                drop(st);
                return stream_rows(table.as_ref(), sql, opts, sink);
            }
        }
        let _ = sink.on_event(done);
        Ok(())
    }
}

/// `LIMIT n [OFFSET m]` at the end of `sql`, as (offset, limit).
fn limit_offset(sql: &str) -> Option<(usize, usize)> {
    let words: Vec<String> = sql
        .trim_end_matches([';', ' '])
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    match words.as_slice() {
        [.., l, n, o, m] if l == "limit" && o == "offset" => {
            Some((m.parse().ok()?, n.parse().ok()?))
        }
        [.., l, n] if l == "limit" => Some((0, n.parse().ok()?)),
        _ => None,
    }
}

/// `SELECT COUNT(*) FROM <table> ..`: one row holding the table's row count.
fn count_rows(table: &FakeTable, sql: &str, sink: &mut dyn ExecSink) -> Option<NcResult<()>> {
    let lower = sql.to_ascii_lowercase();
    if !lower.trim_start().starts_with("select count(*) from") {
        return None;
    }
    let columns = vec![ColumnMeta {
        name: "COUNT(*)".into(),
        db_type: "BIGINT".into(),
        nullable: Some(false),
        is_primary_key: false,
        source_table: None,
        source_column: None,
    }];
    let n = i64::try_from(table.rows.len()).unwrap_or(i64::MAX);
    let _ = sink.on_event(ExecEvent::ResultStart { columns });
    let _ = sink.on_event(ExecEvent::Rows(vec![vec![Value::Int(n)]]));
    let _ = sink.on_event(ExecEvent::ResultEnd {
        affected: None,
        last_insert_id: None,
    });
    Some(Ok(()))
}

fn stream_rows(
    table: Option<&FakeTable>,
    sql: &str,
    opts: &ExecOptions,
    sink: &mut dyn ExecSink,
) -> NcResult<()> {
    if let Some(done) = table.and_then(|t| count_rows(t, sql, sink)) {
        return done;
    }
    let items = table.and_then(|t| projection(t, sql));
    let items = items.as_deref();
    let (columns, rows) = table.map_or((Vec::new(), &[][..]), |t| {
        (column_meta(t, items), &t.rows[..])
    });
    let rows = match limit_offset(sql) {
        Some((offset, limit)) => {
            let start = offset.min(rows.len());
            &rows[start..(start + limit).min(rows.len())]
        }
        None => rows,
    };
    if sink.on_event(ExecEvent::ResultStart { columns }).is_break() {
        return Ok(());
    }
    for batch in rows.chunks(opts.fetch_batch.max(1)) {
        let batch = batch.iter().map(|r| project_row(r, items)).collect();
        if let ControlFlow::Break(()) = sink.on_event(ExecEvent::Rows(batch)) {
            return Ok(());
        }
    }
    let _ = sink.on_event(ExecEvent::ResultEnd {
        affected: None,
        last_insert_id: None,
    });
    Ok(())
}

#[async_trait]
impl SqlSession for FakeSession {
    async fn execute(
        &mut self,
        sql: &str,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
    ) -> NcResult<()> {
        // Register for cancellation before anything can yield.
        let cancel = Arc::clone(&self.cancel);
        let cancelled = cancel.notified();
        if let Some(delay) = self.admit(sql)? {
            if lock(&self.state).ignore_cancel {
                tokio::time::sleep(delay).await;
                return self.run(sql, opts, sink);
            }
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = cancelled => return Err(NcError::new(codes::QUERY_CANCELED)),
            }
        }
        self.run(sql, opts, sink)
    }

    fn canceller(&self) -> Arc<dyn QueryCanceller> {
        Arc::new(FakeCanceller {
            cancel: Arc::clone(&self.cancel),
        })
    }

    async fn begin(&mut self) -> NcResult<()> {
        self.ensure_alive()?;
        self.set_tx(TxEvent::Begin);
        Ok(())
    }

    async fn commit(&mut self) -> NcResult<()> {
        self.ensure_alive()?;
        self.set_tx(TxEvent::Commit);
        Ok(())
    }

    async fn rollback(&mut self) -> NcResult<()> {
        self.ensure_alive()?;
        self.set_tx(TxEvent::Rollback);
        Ok(())
    }

    fn in_transaction(&self) -> bool {
        self.in_tx
    }

    async fn use_database(&mut self, db: &str) -> NcResult<()> {
        self.ensure_alive()?;
        self.database = Some(db.to_owned());
        Ok(())
    }

    async fn is_alive(&mut self) -> bool {
        self.alive
    }

    fn flavor(&self) -> SqlFlavor {
        self.flavor
    }

    fn lexer_mode(&self) -> LexerMode {
        lock(&self.state)
            .lexer_mode
            .unwrap_or_else(|| LexerMode::for_flavor(self.flavor))
    }

    fn client_charset(&self) -> Option<String> {
        lock(&self.state).client_charset.clone()
    }

    async fn refresh_lexer_mode(&mut self) -> NcResult<LexerMode> {
        self.ensure_alive()?;
        lock(&self.state).lexer_mode_refreshes += 1;
        Ok(self.lexer_mode())
    }

    async fn current_database(&mut self) -> NcResult<Option<String>> {
        self.ensure_alive()?;
        Ok(match self.flavor {
            SqlFlavor::MySql => self.database.clone(),
            SqlFlavor::Postgres => None,
        })
    }
}

#[derive(Debug, Clone)]
struct FakeDialect {
    flavor: SqlFlavor,
    state: Shared,
}

impl SqlDialect for FakeDialect {
    fn flavor(&self) -> SqlFlavor {
        self.flavor
    }

    fn quote_ident(&self, s: &str) -> String {
        let q = match self.flavor {
            SqlFlavor::MySql => '`',
            SqlFlavor::Postgres => '"',
        };
        let escaped = s.replace(q, &format!("{q}{q}"));
        format!("{q}{escaped}{q}")
    }

    fn render_literal(&self, v: &Value) -> String {
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => match self.flavor {
                SqlFlavor::MySql => u8::from(*b).to_string(),
                SqlFlavor::Postgres => b.to_string().to_ascii_uppercase(),
            },
            Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_) => {
                v.to_display_string()
            }
            Value::Bytes(_) => {
                let hex = v.to_display_string();
                format!("X'{}'", hex.trim_start_matches("0x"))
            }
            other => format!("'{}'", other.to_display_string().replace('\'', "''")),
        }
    }

    fn qualified(&self, t: &TableRef) -> String {
        let owner = match self.flavor {
            SqlFlavor::MySql => Some(t.database.as_str()),
            SqlFlavor::Postgres => t.schema.as_deref(),
        };
        match owner {
            Some(o) => format!("{}.{}", self.quote_ident(o), self.quote_ident(&t.name)),
            None => self.quote_ident(&t.name),
        }
    }

    fn render_changes(&self, diff: &SchemaDiff, _opts: &DdlOptions) -> NcResult<Vec<DdlStatement>> {
        if diff.is_empty() {
            return Ok(Vec::new());
        }
        let st = lock(&self.state);
        let rows = diff.changes.iter().any(
            |c| matches!(c, SchemaChange::AlterTable { has_rows, .. } if *has_rows != Some(false)),
        );
        Ok(match &st.rendered_when_rows {
            Some(when_rows) if rows => when_rows.clone(),
            _ => st.rendered.clone(),
        })
    }

    fn render_object_op(
        &self,
        _op: &ObjectOp,
        _server: &ServerVersion,
    ) -> NcResult<Vec<DdlStatement>> {
        let st = lock(&self.state);
        if st.rendered.is_empty() {
            return Err(
                NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "render_object_op")
            );
        }
        Ok(st.rendered.clone())
    }

    fn object_header(&self, _stmt: &str) -> NcResult<ObjectHeader> {
        lock(&self.state).object_header.clone().ok_or_else(|| {
            NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "object_header")
        })
    }

    fn plan_object_apply(
        &self,
        _edit: &ObjectEdit,
        statements: &[String],
        _server: &ServerVersion,
        mode: LexerMode,
    ) -> NcResult<ObjectPlan> {
        let mut st = lock(&self.state);
        st.planned.push((statements.to_vec(), mode));
        st.object_plan.clone().unwrap_or_else(|| {
            Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "plan_object_apply"))
        })
    }

    fn ddl_session_setup(&self, _opts: &DdlOptions) -> Vec<String> {
        lock(&self.state).ddl_setup.clone()
    }

    fn ddl_failure(&self, e: &NcError) -> DdlFailure {
        match e.code.as_str() {
            FAKE_ALGORITHM => DdlFailure::AlgorithmUnsupported,
            FAKE_LOCK_TIMEOUT => DdlFailure::LockTimeout,
            _ => DdlFailure::Other,
        }
    }
}

struct FakeIntrospector {
    dialect: FakeDialect,
    state: Shared,
}

impl FakeIntrospector {
    fn tables(&self) -> Vec<FakeTable> {
        lock(&self.state).tables.clone()
    }

    /// The failure injected with [`FakeDriver::fail_next_metadata`], once.
    fn injected_failure(&self) -> NcResult<()> {
        lock(&self.state)
            .fail_next_metadata
            .take()
            .map_or(Ok(()), Err)
    }

    fn table(&self, t: &TableRef) -> NcResult<FakeTable> {
        self.tables()
            .into_iter()
            .find(|f| &f.table == t)
            .ok_or_else(|| NcError::new(codes::OBJECT_NOT_FOUND).with_param("name", &t.name))
    }
}

#[async_trait]
impl SchemaIntrospector for FakeIntrospector {
    async fn list_databases(&self) -> NcResult<Vec<String>> {
        self.injected_failure()?;
        let dbs: BTreeSet<String> = self
            .tables()
            .into_iter()
            .map(|t| t.table.database)
            .collect();
        Ok(dbs.into_iter().collect())
    }

    async fn list_schemas(&self, db: &str) -> NcResult<Vec<String>> {
        self.injected_failure()?;
        let schemas: BTreeSet<String> = self
            .tables()
            .into_iter()
            .filter(|t| t.table.database == db)
            .filter_map(|t| t.table.schema)
            .collect();
        Ok(schemas.into_iter().collect())
    }

    async fn list_objects(&self, scope: &ObjectScope) -> NcResult<Vec<ObjectRef>> {
        self.injected_failure()?;
        let object = |kind, schema: Option<String>, name: String| ObjectRef {
            kind,
            database: scope.database.clone(),
            schema,
            name,
            parent: None,
            signature: None,
        };
        Ok(match scope.kind {
            ObjectKind::Database => self
                .list_databases()
                .await?
                .into_iter()
                .map(|db| ObjectRef {
                    database: db.clone(),
                    ..object(ObjectKind::Database, None, db)
                })
                .collect(),
            ObjectKind::Schema => self
                .list_schemas(&scope.database)
                .await?
                .into_iter()
                .map(|s| object(ObjectKind::Schema, Some(s.clone()), s))
                .collect(),
            ObjectKind::Table => self
                .tables()
                .into_iter()
                .filter(|t| t.table.database == scope.database && t.table.schema == scope.schema)
                .map(|t| object(ObjectKind::Table, t.table.schema, t.table.name))
                .collect(),
            _ => Vec::new(),
        })
    }

    async fn list_columns(&self, table: &TableRef) -> NcResult<Vec<ColumnInfo>> {
        self.injected_failure()?;
        Ok(self.table(table)?.columns)
    }

    async fn table_keys(&self, table: &TableRef) -> NcResult<TableKeys> {
        self.injected_failure()?;
        let table = self.table(table)?;
        let mut pk: Vec<ColumnInfo> = table
            .columns
            .into_iter()
            .filter(|c| c.is_primary_key)
            .collect();
        pk.sort_by_key(|c| c.ordinal);
        Ok(TableKeys {
            primary: pk.into_iter().map(|c| c.name).collect(),
            unique_not_null: table.unique_not_null,
        })
    }

    async fn has_inheritance_children(&self, table: &TableRef) -> NcResult<bool> {
        self.injected_failure()?;
        Ok(lock(&self.state).inherited.contains(table))
    }

    async fn object_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        self.injected_failure()?;
        let scripted = lock(&self.state)
            .object_ddls
            .iter()
            .find(|(o, _)| o == obj)
            .map(|(_, text)| text.clone());
        if let Some(text) = scripted {
            return Ok(text);
        }
        let t = TableRef {
            database: obj.database.clone(),
            schema: obj.schema.clone(),
            name: obj.name.clone(),
        };
        if obj.kind != ObjectKind::Table {
            return Err(NcError::new(codes::OBJECT_NOT_FOUND).with_param("name", &obj.name));
        }
        let table = self.table(&t)?;
        let cols: Vec<String> = table
            .columns
            .iter()
            .map(|c| {
                let null = if c.nullable { "" } else { " NOT NULL" };
                format!(
                    "  {} {}{null}",
                    self.dialect.quote_ident(&c.name),
                    c.db_type
                )
            })
            .collect();
        Ok(format!(
            "CREATE TABLE {} (\n{}\n)",
            self.dialect.qualified(&t),
            cols.join(",\n")
        ))
    }

    async fn definer_allowed(&self, definer: &str) -> NcResult<bool> {
        self.injected_failure()?;
        Ok(!lock(&self.state)
            .denied_definers
            .iter()
            .any(|d| d == definer))
    }

    async fn database_options(&self) -> NcResult<DatabaseOptions> {
        self.injected_failure()?;
        lock(&self.state).database_options.clone().ok_or_else(|| {
            NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "database_options")
        })
    }

    async fn load_model(&self, scope: &ModelScope) -> NcResult<SchemaModel> {
        self.injected_failure()?;
        let tables = lock(&self.state)
            .models
            .iter()
            .filter(|t| {
                t.table.database == scope.database
                    && t.table.schema == scope.schema
                    && scope
                        .tables
                        .as_ref()
                        .is_none_or(|names| names.contains(&t.table.name))
            })
            .cloned()
            .collect();
        Ok(SchemaModel {
            tables,
            ..SchemaModel::default()
        })
    }

    async fn completion_schema(
        &self,
        db: &str,
        schema: Option<&str>,
    ) -> NcResult<Vec<CompletionTable>> {
        self.injected_failure()?;
        Ok(self
            .tables()
            .into_iter()
            .filter(|t| {
                t.table.database == db
                    && schema.is_none_or(|s| t.table.schema.as_deref() == Some(s))
            })
            .map(|t| CompletionTable {
                schema: t.table.schema,
                name: t.table.name,
                columns: t.columns.into_iter().map(|c| c.name).collect(),
            })
            .collect())
    }
}
