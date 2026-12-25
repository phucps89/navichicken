//! Table data (spec §9, §9.1): paged reads of one table, grid edits and
//! result export.
//!
//! * Reads (`open_table_page`, `count_rows`) run on the connection's **data
//!   session** (one per database, opened on first use with the connection's
//!   read-only setting, kept in [`super::OpenConnection`]). Only one plain read
//!   statement may reach it: the built `SELECT` is split and classified
//!   under the session's current lexer mode first, so a `WHERE` typed by the
//!   user cannot smuggle a write in (`data.query_not_read`).
//! * Edits are planned with [`plan_edits`], then judged by the same safety
//!   gate as editor scripts ([`safety_gate`]: blocked on a read-only
//!   connection, confirmed with a single-use token on Prod), then applied in
//!   one transaction on a fresh session: any statement whose affected-row
//!   count differs from what its key promises rolls everything back
//!   (`edit.affected_rows_mismatch`).
//! * Export writes a buffered result in full (not the grid's previews) to a
//!   temporary file next to the target, then renames it over the target.

use super::Engine;
use super::run::{
    ConfirmItem, Gate, MAX_PAGE_ROWS, ResultView, TokenHasher, bounded, confirmed, query_timeout,
    safety_gate,
};
use super::sessions::{OpenConnection, blocking, ends_session};
use crate::ipc::error::IpcError;
use nc_core::sql::{StatementKind, classify_with, client_charset_is_ascii_safe, split_with};
use nc_core::{
    BufferedResult, ColumnFilter, ColumnMeta, ConnectionId, DataSourceKind, ExecOptions, IpcValue,
    LexerMode, NcError, NcResult, PageRequest, PlannedStatement, ResultBuffer, ResultId, RowEdit,
    SchemaIntrospector, SessionId, SessionOptions, SortSpec, SqlConnection, SqlDialect, SqlFlavor,
    SqlSession, TableKeys, TableRef, Value, build_count_select, build_paged_select, codes,
    plan_edits_only,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// One page of a table, from `open_table_page`.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct TablePage {
    /// The page's rows, held for `fetch_cell` / `release_result`.
    pub result_id: ResultId,
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<IpcValue>>,
    pub keys: TableKeys,
    /// The key the grid identifies rows by (the primary key, else a unique
    /// NOT NULL key); empty when the table cannot be edited.
    pub key_columns: Vec<String>,
    /// More rows follow this page.
    pub has_more: bool,
    /// Why the grid is read-only (an error code: `safety.read_only_blocked`,
    /// `edit.missing_key`, `edit.inherited_table`), `None` when editable.
    pub read_only_reason: Option<String>,
}

/// How applying grid edits ended.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApplyOutcome {
    /// Every statement ran and the transaction was committed.
    Applied { statements: u32 },
    /// Confirm `items`, then apply the same edits again with `token`.
    /// Nothing was executed.
    NeedsConfirmation {
        token: String,
        items: Vec<ConfirmItem>,
    },
    /// The edits may not run on this connection; nothing was executed.
    Blocked { code: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// RFC 4180, UTF-8 with a BOM, header row, NULL as an empty field.
    Csv,
    /// An array of objects, one per row, keyed by column name.
    Json,
}

/// What `export_result` wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct ExportSummary {
    pub rows: u64,
    /// E.g. `export.result_truncated` when the result had hit the buffer cap.
    pub warnings: Vec<IpcError>,
}

/// The data sessions of one open connection and its pending edit
/// confirmation.
pub struct DataState {
    /// One session per database (Postgres sessions cannot leave theirs).
    sessions: tokio::sync::Mutex<HashMap<Option<String>, Box<dyn SqlSession>>>,
    /// Tags the page results in the [`super::ResultStore`] (released with
    /// the connection) and identifies this opening of the connection in
    /// confirmation tokens.
    pub(super) tag: SessionId,
    /// The token handed out by the last `apply_edits` that needed one.
    edit_confirm: Mutex<Option<String>>,
}

impl Default for DataState {
    fn default() -> Self {
        Self {
            sessions: tokio::sync::Mutex::default(),
            tag: SessionId::new(),
            edit_confirm: Mutex::default(),
        }
    }
}

impl DataState {
    /// Closes the idle data session in `database`, if there is one (it would
    /// keep Postgres from dropping or copying that database). Waits for a
    /// read running on it.
    pub(super) async fn release(&self, database: &str) {
        self.sessions
            .lock()
            .await
            .remove(&Some(database.to_owned()));
    }

    fn take_confirm(&self) -> Option<String> {
        self.edit_confirm
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// Bound on each metadata lookup (table keys, inheritance) made for editing.
const METADATA_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether the grid may edit rows of a table, and by which key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Editability {
    /// Rows are identified by these columns (source names).
    Editable(Vec<String>),
    /// Read-only, and why (an error code).
    ReadOnly(&'static str),
}

/// The table's keys and whether its rows can be edited when the grid holds
/// the source columns `available` (`None`: every column). The key is the
/// primary key, else the first unique NOT NULL key, among `available`. A
/// Postgres table with inheritance children is read-only unless read with
/// `ONLY` (`only`): its rows include the children's. Metadata that cannot be
/// read leaves the table read-only (`edit.keys_unavailable`, logged).
pub(super) async fn editability(
    introspector: &dyn SchemaIntrospector,
    table: &TableRef,
    flavor: SqlFlavor,
    only: bool,
    available: Option<&[&str]>,
) -> (TableKeys, Editability) {
    let keys = match tokio::time::timeout(METADATA_TIMEOUT, introspector.table_keys(table)).await {
        Ok(Ok(keys)) => keys,
        Ok(Err(e)) => {
            tracing::warn!(code = %e.code, "cannot read table keys; read-only");
            return (
                TableKeys::default(),
                Editability::ReadOnly(codes::EDIT_KEYS_UNAVAILABLE),
            );
        }
        Err(_) => {
            tracing::warn!("reading table keys timed out; read-only");
            return (
                TableKeys::default(),
                Editability::ReadOnly(codes::EDIT_KEYS_UNAVAILABLE),
            );
        }
    };
    let covered = |key: &[String]| {
        !key.is_empty()
            && available.is_none_or(|cols| key.iter().all(|k| cols.contains(&k.as_str())))
    };
    let key = std::iter::once(&keys.primary)
        .chain(&keys.unique_not_null)
        .find(|k| covered(k))
        .cloned();
    let Some(key) = key else {
        return (keys, Editability::ReadOnly(codes::EDIT_MISSING_KEY));
    };
    if flavor == SqlFlavor::Postgres && !only {
        let check = introspector.has_inheritance_children(table);
        match tokio::time::timeout(METADATA_TIMEOUT, check).await {
            Ok(Ok(false)) => {}
            Ok(Ok(true)) => {
                return (keys, Editability::ReadOnly(codes::EDIT_INHERITED_TABLE));
            }
            Ok(Err(e)) => {
                tracing::warn!(code = %e.code, "cannot check table inheritance; read-only");
                return (keys, Editability::ReadOnly(codes::EDIT_KEYS_UNAVAILABLE));
            }
            Err(_) => {
                tracing::warn!("checking table inheritance timed out; read-only");
                return (keys, Editability::ReadOnly(codes::EDIT_KEYS_UNAVAILABLE));
            }
        }
    }
    (keys, Editability::Editable(key))
}

/// The database a session for `table` must use (`None`: server default).
pub(super) fn session_database(table: &TableRef) -> Option<String> {
    (!table.database.is_empty()).then(|| table.database.clone())
}

/// Ends `sort` with the table's primary key (or first unique NOT NULL key)
/// columns it does not already hold, so `OFFSET` paging has a total order:
/// rows that tie on the user's sort would otherwise come back in any order
/// and repeat or go missing between pages. A table without such a key keeps
/// the sort as given.
fn add_key_tie_breaker(sort: &mut Vec<SortSpec>, keys: &TableKeys) {
    let Some(key) = std::iter::once(&keys.primary)
        .chain(&keys.unique_not_null)
        .find(|k| !k.is_empty())
    else {
        return;
    };
    for column in key {
        if !sort.iter().any(|s| &s.column == column) {
            sort.push(SortSpec {
                column: column.clone(),
                desc: false,
            });
        }
    }
}

/// Every `UPDATE` / `DELETE` must name its row by exactly a key of the
/// table (its primary key or a unique NOT NULL key, as read from the
/// server): a key the grid made up could match many rows
/// (`edit.missing_key`).
fn check_edit_keys(keys: &TableKeys, edits: &[RowEdit]) -> NcResult<()> {
    let is_key = |given: &[(String, Value)]| {
        let names: HashSet<&str> = given.iter().map(|(c, _)| c.as_str()).collect();
        names.len() == given.len()
            && std::iter::once(&keys.primary)
                .chain(&keys.unique_not_null)
                .any(|k| {
                    !k.is_empty()
                        && k.len() == names.len()
                        && k.iter().all(|c| names.contains(c.as_str()))
                })
    };
    let ok = edits.iter().all(|e| match e {
        RowEdit::Update { key, .. } | RowEdit::Delete { key } => is_key(key),
        RowEdit::Insert { .. } => true,
    });
    if ok {
        Ok(())
    } else {
        Err(NcError::new(codes::EDIT_MISSING_KEY))
    }
}

/// The statements for `edits`, after the same checks that decide whether
/// the grid may edit the table at all ([`editability`]: a key, no
/// inheritance children unless `only`), refused with the same codes, and
/// a check that every row is named by a real key.
async fn plan_checked(
    sql_conn: &dyn SqlConnection,
    table: &TableRef,
    edits: &[RowEdit],
    only: bool,
) -> NcResult<Vec<PlannedStatement>> {
    let dialect = sql_conn.dialect();
    let introspector = sql_conn.introspector();
    let (keys, edit) =
        editability(introspector.as_ref(), table, dialect.flavor(), only, None).await;
    if let Editability::ReadOnly(code) = edit {
        return Err(NcError::new(code));
    }
    check_edit_keys(&keys, edits)?;
    plan_edits_only(dialect.as_ref(), table, edits, only)
}

/// Refuses a session whose client charset could hide a quote from the
/// splitter (as `run_script` does).
fn check_charset(session: &dyn SqlSession) -> NcResult<()> {
    match session.client_charset() {
        Some(cs) if !client_charset_is_ascii_safe(session.flavor(), &cs) => {
            Err(NcError::new(codes::RUN_UNSAFE_CLIENT_CHARSET).with_param("charset", cs))
        }
        _ => Ok(()),
    }
}

/// How one read on a data session ended.
enum ReadEnd {
    Done(BufferedResult),
    /// Failed; `drop` when the session is no longer usable.
    Failed {
        error: NcError,
        drop: bool,
    },
}

impl Engine {
    /// An open SQL connection (`session.connection_not_open`;
    /// `session.wrong_paradigm` with `expected = sql` on another kind).
    pub(super) fn sql_conn(&self, conn_id: ConnectionId) -> NcResult<Arc<OpenConnection>> {
        let conn = self.connection(conn_id).ok_or_else(|| {
            NcError::new(codes::SESSION_CONNECTION_NOT_OPEN).with_param("id", conn_id)
        })?;
        conn.sql()?;
        Ok(conn)
    }

    /// Runs `sql`, which must be one plain read, on the connection's data
    /// session for `database` (opened on first use, read-only as the
    /// connection). A session that was lost or could not be stopped is
    /// dropped (the next read opens a new one); nothing is re-run.
    async fn data_read(
        &self,
        conn: &OpenConnection,
        database: Option<String>,
        sql: &str,
    ) -> NcResult<BufferedResult> {
        let sql_conn = conn.sql()?;
        let mut sessions = conn.data.sessions.lock().await;
        let session = match sessions.entry(database.clone()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                // Only reads run here: read-only on the server too, whatever
                // the connection's setting, so nothing in a typed WHERE (a
                // function that writes) can change data.
                let opts = SessionOptions {
                    database: database.clone(),
                    read_only: true,
                };
                e.insert(sql_conn.open_session(opts).await?)
            }
        };
        let end = self
            .read_on(session.as_mut(), sql, query_timeout(&conn.config))
            .await;
        match end {
            ReadEnd::Done(result) => Ok(result),
            ReadEnd::Failed { error, drop } => {
                if drop {
                    sessions.remove(&database);
                }
                Err(error)
            }
        }
    }

    async fn read_on(
        &self,
        session: &mut dyn SqlSession,
        sql: &str,
        timeout: Option<Duration>,
    ) -> ReadEnd {
        let failed = |error: NcError| ReadEnd::Failed {
            drop: ends_session(&error),
            error,
        };
        let flavor = session.flavor();
        let lexer = match session.refresh_lexer_mode().await {
            Ok(lexer) => lexer,
            Err(e) => return failed(e),
        };
        if let Err(e) = check_charset(session) {
            return failed(e);
        }
        let single = split_with(sql, flavor, lexer).len() == 1;
        if !single || classify_with(sql, flavor, lexer) != StatementKind::Read {
            return failed(NcError::new(codes::DATA_QUERY_NOT_READ));
        }
        let mut buffer = ResultBuffer::new(self.result_limits.0, self.result_limits.1);
        let canceller = session.canceller();
        let opts = ExecOptions::default();
        match bounded(
            session.execute(sql, &opts, &mut buffer),
            timeout,
            canceller.as_ref(),
        )
        .await
        {
            Ok(Ok(())) => ReadEnd::Done(
                buffer
                    .into_results()
                    .into_iter()
                    .find(|r| !r.columns.is_empty())
                    .unwrap_or_default(),
            ),
            Ok(Err(e)) => failed(e),
            Err(abandoned) => ReadEnd::Failed {
                error: abandoned,
                drop: true,
            },
        }
    }

    /// One page of `table`: `req.limit` rows (at most [`MAX_PAGE_ROWS`])
    /// from `req.offset`, read as `limit + 1` rows to tell whether more
    /// follow. The primary (or unique) key columns always end the sort, so
    /// pages neither overlap nor skip rows that tie on the requested sort. The page is held for `fetch_cell` until
    /// released (or the connection closes).
    pub async fn open_table_page(
        &self,
        conn_id: ConnectionId,
        table: &TableRef,
        mut req: PageRequest,
    ) -> NcResult<TablePage> {
        let conn = self.sql_conn(conn_id)?;
        let sql_conn = conn.sql()?;
        let dialect = sql_conn.dialect();
        let introspector = sql_conn.introspector();
        let (keys, edit) =
            editability(introspector.as_ref(), table, dialect.flavor(), false, None).await;
        add_key_tie_breaker(&mut req.sort, &keys);
        let limit = req.limit.clamp(1, MAX_PAGE_ROWS);
        req.limit = limit + 1;
        let sql = build_paged_select(dialect.as_ref(), table, &req)?;
        let mut result = self.data_read(&conn, session_database(table), &sql).await?;
        // A page cut by the buffer's byte cap (huge cells) is short, not last.
        let has_more = result.truncated || result.rows.len() > limit as usize;
        result.rows.truncate(limit as usize);
        let unknown_source = result.columns.iter().any(|c| c.source_column.is_none());
        let (key_columns, read_only_reason) = match edit {
            _ if conn.config.read_only => (Vec::new(), Some(codes::SAFETY_READ_ONLY_BLOCKED)),
            Editability::ReadOnly(reason) => (Vec::new(), Some(reason)),
            // The grid writes columns by their table names: every column
            // must say which one it is.
            Editability::Editable(_) if unknown_source => {
                (Vec::new(), Some(codes::EDIT_SOURCE_COLUMN_UNKNOWN))
            }
            Editability::Editable(key) => (key, None),
        };
        Ok(TablePage {
            rows: result
                .rows
                .iter()
                .map(|r| r.iter().map(Value::to_ipc).collect())
                .collect(),
            columns: result.columns.clone(),
            keys,
            key_columns,
            has_more,
            read_only_reason: read_only_reason.map(str::to_owned),
            result_id: self.results.insert(conn.data.tag, result),
        })
    }

    /// The number of rows the filters select (run only when asked: a full
    /// count can be slow on big tables).
    pub async fn count_rows(
        &self,
        conn_id: ConnectionId,
        table: &TableRef,
        filters: &[ColumnFilter],
        raw_where: Option<&str>,
    ) -> NcResult<u64> {
        let conn = self.sql_conn(conn_id)?;
        let dialect = conn.sql()?.dialect();
        let sql = build_count_select(dialect.as_ref(), table, filters, raw_where)?;
        let result = self.data_read(&conn, session_database(table), &sql).await?;
        let count = result.rows.first().and_then(|r| r.first());
        match count {
            Some(Value::Int(n)) => u64::try_from(*n).ok(),
            Some(Value::UInt(n)) => Some(*n),
            Some(Value::Decimal(s) | Value::Text(s)) => s.parse().ok(),
            _ => None,
        }
        .ok_or_else(|| NcError::new(codes::APP_INTERNAL).with_detail("unexpected COUNT(*) value"))
    }

    /// The statements `apply_edits` would run for `edits`, in order.
    pub async fn preview_edits(
        &self,
        conn_id: ConnectionId,
        table: &TableRef,
        edits: &[RowEdit],
        only: bool,
    ) -> NcResult<Vec<String>> {
        let conn = self.sql_conn(conn_id)?;
        let sql_conn = conn.sql()?;
        let planned = plan_checked(sql_conn, table, edits, only).await?;
        Ok(planned.into_iter().map(|p| p.sql).collect())
    }

    /// Applies grid edits (see the module docs). `confirm_token` is the
    /// token of the [`ApplyOutcome::NeedsConfirmation`] the user just
    /// confirmed; any call takes the pending token, so it works once.
    ///
    /// `only`: the rows came from Postgres `FROM ONLY t` (statements then
    /// use `ONLY`; a table with inheritance children is refused without it).
    ///
    /// Errors: the table cannot be edited (`edit.missing_key`,
    /// `edit.inherited_table`, `edit.keys_unavailable`, as for the grid),
    /// `edit.no_changes`, a session that cannot be opened,
    /// `edit.affected_rows_mismatch` or a failed statement (both rolled
    /// back, with `statement`: its 1-based number), `run.timeout`.
    pub async fn apply_edits(
        &self,
        conn_id: ConnectionId,
        table: &TableRef,
        edits: &[RowEdit],
        only: bool,
        confirm_token: Option<String>,
    ) -> NcResult<ApplyOutcome> {
        let conn = self.sql_conn(conn_id)?;
        let issued = conn.data.take_confirm();
        let sql_conn = conn.sql()?;
        let planned = plan_checked(sql_conn, table, edits, only).await?;
        if planned.is_empty() {
            return Err(NcError::new(codes::EDIT_NO_CHANGES));
        }
        let config = &conn.config;
        let mut session = sql_conn
            .open_session(SessionOptions {
                database: session_database(table),
                read_only: config.read_only,
            })
            .await?;
        let flavor = session.flavor();
        let lexer = session.refresh_lexer_mode().await?;
        check_charset(session.as_ref())?;
        let texts: Vec<&str> = planned.iter().map(|p| p.sql.as_str()).collect();
        match safety_gate(&texts, flavor, lexer, config.environment, config.read_only) {
            Gate::Allow => {}
            Gate::Blocked { code, .. } => {
                return Ok(ApplyOutcome::Blocked {
                    code: code.to_owned(),
                });
            }
            Gate::Confirm(items) => {
                let token = edit_token(&conn, table, lexer, session.client_charset(), &texts);
                if !confirmed(confirm_token.as_deref(), issued.as_deref(), &token) {
                    *conn
                        .data
                        .edit_confirm
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(token.clone());
                    return Ok(ApplyOutcome::NeedsConfirmation { token, items });
                }
            }
        }

        let timeout = query_timeout(config);
        session.begin().await?;
        for (i, statement) in planned.iter().enumerate() {
            let number = i + 1;
            let mut buffer = ResultBuffer::new(self.result_limits.0, self.result_limits.1);
            let canceller = session.canceller();
            let opts = ExecOptions::default();
            let res = bounded(
                session.execute(&statement.sql, &opts, &mut buffer),
                timeout,
                canceller.as_ref(),
            )
            .await;
            let failure = match res {
                Ok(Ok(())) => {
                    let actual: u64 = buffer.results().iter().filter_map(|r| r.affected).sum();
                    match statement.expect_affected {
                        Some(expected) if expected != actual => Some(
                            NcError::new(codes::EDIT_AFFECTED_ROWS_MISMATCH)
                                .with_param("expected", expected)
                                .with_param("actual", actual),
                        ),
                        _ => None,
                    }
                }
                Ok(Err(e)) => Some(e),
                // The session is given up (dropped below), and its
                // uncommitted transaction with it.
                Err(abandoned) => return Err(abandoned.with_param("statement", number)),
            };
            if let Some(e) = failure {
                if let Err(r) = session.rollback().await {
                    tracing::warn!(code = %r.code, "rollback after a failed edit failed");
                }
                return Err(e.with_param("statement", number));
            }
        }
        let commit = session.commit();
        match timeout {
            None => commit.await?,
            Some(limit) => tokio::time::timeout(limit, commit).await.map_err(|_| {
                NcError::new(codes::RUN_TIMEOUT)
                    .with_param("secs", limit.as_secs())
                    .with_param("outcome_unknown", true)
            })??,
        }
        Ok(ApplyOutcome::Applied {
            statements: u32::try_from(planned.len()).unwrap_or(u32::MAX),
        })
    }

    /// Writes a buffered result in full to `path` (absolute, from the save
    /// dialog): to a temporary file beside it, renamed over it once complete.
    pub async fn export_result(
        &self,
        result_id: ResultId,
        format: ExportFormat,
        path: PathBuf,
    ) -> NcResult<ExportSummary> {
        let result = self.results.get(result_id)?;
        check_export_path(&path)?;
        // In the order the grid shows (after a `sort_result`).
        let view = blocking(move || write_export(&result, format, &path).map(|()| result)).await?;
        Ok(ExportSummary {
            rows: view.len() as u64,
            warnings: export_warnings(&view),
        })
    }
}

/// The token confirming these edit statements: bound to this opening of the
/// connection, the table, the lexer mode and charset they were judged
/// under, and every statement's text.
fn edit_token(
    conn: &OpenConnection,
    table: &TableRef,
    lexer: LexerMode,
    charset: Option<String>,
    statements: &[&str],
) -> String {
    let mut h = TokenHasher::new();
    h.field(b"apply_edits")
        .field(conn.config.id.to_string().as_bytes())
        .field(conn.data.tag.to_string().as_bytes())
        .field(table.database.as_bytes())
        .field(table.schema.as_deref().unwrap_or("").as_bytes())
        .field(table.name.as_bytes())
        .field(charset.as_deref().unwrap_or("").as_bytes())
        .field(&[
            u8::from(lexer.backslash_escapes),
            u8::from(lexer.ansi_quotes),
        ]);
    for s in statements {
        h.field(s.as_bytes());
    }
    h.finish()
}

fn io_error(e: &std::io::Error) -> NcError {
    NcError::new(codes::EXPORT_IO).with_detail(e.to_string())
}

/// Writes the export to a temporary file next to `path`, then renames it
/// over `path`; the temporary file is removed on failure.
fn write_export(result: &ResultView, format: ExportFormat, path: &Path) -> NcResult<()> {
    write_file_atomically(path, |out| match format {
        ExportFormat::Csv => write_csv(out, result),
        ExportFormat::Json => write_json(out, result),
    })
}

/// Checks an export target from the save dialog: an absolute path naming a
/// file (`export.invalid_path` otherwise).
pub(super) fn check_export_path(path: &Path) -> NcResult<()> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(NcError::new(codes::EXPORT_INVALID_PATH));
    }
    Ok(())
}

/// `export.result_truncated` (with the rows written) when the exported
/// result had hit the buffer cap.
pub(super) fn export_warnings(result: &ResultView) -> Vec<IpcError> {
    if result.result.truncated {
        vec![IpcError::from(
            NcError::new(codes::EXPORT_RESULT_TRUNCATED).with_param("rows", result.len()),
        )]
    } else {
        Vec::new()
    }
}

/// Writes a file with `write` into a temporary file next to `path`, then
/// renames it over `path`; the temporary file is removed on failure
/// (`export.io`).
pub(super) fn write_file_atomically(
    path: &Path,
    write: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>,
) -> NcResult<()> {
    let name = path
        .file_name()
        .ok_or_else(|| NcError::new(codes::EXPORT_INVALID_PATH))?
        .to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = (|| -> std::io::Result<()> {
        let file = std::fs::File::create(&tmp)?;
        let mut out = std::io::BufWriter::new(file);
        write(&mut out)?;
        let file = out.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    written.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_error(&e)
    })
}

/// One CSV field (RFC 4180): quoted when it holds a comma, a quote or a line
/// break, with inner quotes doubled.
fn csv_field(out: &mut impl Write, text: &str) -> std::io::Result<()> {
    if text.contains([',', '"', '\r', '\n']) {
        write!(out, "\"{}\"", text.replace('"', "\"\""))
    } else {
        out.write_all(text.as_bytes())
    }
}

pub(super) fn csv_record<'a>(
    out: &mut impl Write,
    fields: impl Iterator<Item = std::borrow::Cow<'a, str>>,
) -> std::io::Result<()> {
    for (i, field) in fields.enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        csv_field(out, &field)?;
    }
    out.write_all(b"\r\n")
}

/// UTF-8 BOM (so Excel reads Vietnamese right), a header, then one record
/// per row; NULL is an empty field, other values their display text.
fn write_csv(out: &mut impl Write, result: &ResultView) -> std::io::Result<()> {
    out.write_all("\u{FEFF}".as_bytes())?;
    csv_record(
        out,
        result.result.columns.iter().map(|c| c.name.as_str().into()),
    )?;
    for row in result.rows() {
        csv_record(
            out,
            row.iter().map(|v| match v {
                Value::Null => "".into(),
                v => v.to_display_string().into(),
            }),
        )?;
    }
    Ok(())
}

/// Object keys for the columns: a repeated name gets `_2`, `_3`, .. so no
/// value is lost.
fn json_keys<'a>(columns: impl IntoIterator<Item = &'a ColumnMeta>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    columns
        .into_iter()
        .map(|c| {
            let mut key = c.name.clone();
            let mut n = 1;
            while !seen.insert(key.clone()) {
                n += 1;
                key = format!("{}_{n}", c.name);
            }
            key
        })
        .collect()
}

/// Integers up to this size are exact as JSON numbers in JavaScript
/// (`Number.MAX_SAFE_INTEGER`, 2^53 − 1), as over IPC.
const JSON_SAFE_INT: u64 = nc_core::value::MAX_SAFE_INT as u64;

/// A value as JSON (file export and clipboard alike): booleans; integers as
/// numbers within ±(2^53 − 1), beyond that (and decimals) as strings, to keep
/// every digit; floats as numbers (`NaN`, `Infinity`, `-Infinity` as
/// strings); JSON columns embedded; arrays as arrays; dates and times as
/// ISO 8601 text, bytes as `0x…` hex, everything else as its display text.
fn json_value(v: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) if i.unsigned_abs() <= JSON_SAFE_INT => J::from(*i),
        Value::UInt(u) if *u <= JSON_SAFE_INT => J::from(*u),
        Value::Float(f) => serde_json::Number::from_f64(*f).map_or_else(
            || {
                J::String(
                    if f.is_nan() {
                        "NaN"
                    } else if *f > 0.0 {
                        "Infinity"
                    } else {
                        "-Infinity"
                    }
                    .to_owned(),
                )
            },
            J::Number,
        ),
        Value::Json(j) => j.clone(),
        Value::Array(items) => J::Array(items.iter().map(json_value).collect()),
        other => J::String(other.to_display_string()),
    }
}

/// A row as a JSON object with its keys in column order, serialised
/// directly (no `serde_json::Map` built per row).
struct JsonRow<'a> {
    keys: &'a [String],
    values: Vec<serde_json::Value>,
}

impl serde::Serialize for JsonRow<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.keys.len()))?;
        for (k, v) in self.keys.iter().zip(&self.values) {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

/// What `copy_rows` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
pub enum CopyFormat {
    /// Tab-separated, as spreadsheets paste it; optional header row.
    Tsv,
    /// RFC 4180 with a header row and CRLF line ends (no BOM).
    Csv,
    /// An array of objects keyed by column name, pretty-printed.
    Json,
    /// One `INSERT` per row, in the dialect of [`CopyTarget::kind`]
    /// (clipboard only, never run).
    Insert,
}

/// The table `CopyFormat::Insert` statements name, and their dialect.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Type)]
pub struct CopyTarget {
    pub kind: DataSourceKind,
    /// The table the rows come from; `None`: the placeholder
    /// [`INSERT_TABLE_PLACEHOLDER`] (to be replaced by the user).
    pub table: Option<TableRef>,
}

/// The table name of copied `INSERT` statements when the rows' table is unknown.
pub const INSERT_TABLE_PLACEHOLDER: &str = "table_name";

/// Rows of one buffered result to copy (indexes in display order).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Type)]
pub struct CopyPart {
    pub result_id: ResultId,
    pub rows: Vec<u64>,
    /// The display order `rows` are positions in: the one the grid shows
    /// (0, or `SortedResult::generation` of the last sort). A result sorted
    /// again since is refused with `run.result_reordered`.
    pub generation: u64,
}

/// The most text `copy_rows` returns (50 MB).
pub const MAX_COPY_BYTES: usize = 50 * 1024 * 1024;

impl Engine {
    /// The given rows of buffered results as text for the clipboard, from
    /// their full values (never the grid's previews), formatted like the
    /// file export. `columns` picks and orders columns by index (default:
    /// all, as in the first part's result); `header` adds a header row to
    /// TSV (CSV always has one); `target` names the table and dialect of
    /// `Insert` (required there). Over [`MAX_COPY_BYTES`]: `copy.too_large`.
    /// A part whose result was sorted again since the order it names:
    /// `run.result_reordered`, nothing copied.
    pub async fn copy_rows(
        &self,
        parts: Vec<CopyPart>,
        columns: Option<Vec<u32>>,
        format: CopyFormat,
        header: bool,
        target: Option<CopyTarget>,
    ) -> NcResult<String> {
        let parts = parts
            .into_iter()
            .map(|p| Ok((self.results.get_at(p.result_id, p.generation)?, p.rows)))
            .collect::<NcResult<Vec<_>>>()?;
        let options = CopyOptions {
            columns,
            format,
            header,
            target,
            cap: MAX_COPY_BYTES,
        };
        blocking(move || copy_text(&parts, &options)).await
    }
}

/// A buffer that refuses to grow past `cap` bytes.
struct CappedBuffer {
    buf: Vec<u8>,
    cap: usize,
    exceeded: bool,
}

impl Write for CappedBuffer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.buf.len() + data.len() > self.cap {
            self.exceeded = true;
            return Err(std::io::Error::other("copy too large"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One TSV field: quoted (inner quotes doubled) when it holds a tab, a
/// quote or a line break; NULL is empty.
fn tsv_field(v: &Value) -> std::borrow::Cow<'static, str> {
    let text = match v {
        Value::Null => return "".into(),
        v => v.to_display_string(),
    };
    if text.contains(['\t', '"', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\"")).into()
    } else {
        text.into()
    }
}

/// How [`copy_text`] formats.
struct CopyOptions {
    columns: Option<Vec<u32>>,
    format: CopyFormat,
    header: bool,
    target: Option<CopyTarget>,
    cap: usize,
}

/// The SQL dialect of a connection kind (stateless: literals read the same
/// under any `sql_mode` / `standard_conforming_strings`);
/// `session.wrong_paradigm` for kinds that do not speak SQL.
fn dialect_of(kind: DataSourceKind) -> NcResult<Box<dyn SqlDialect>> {
    match kind {
        DataSourceKind::MySql => Ok(Box::new(nc_driver_mysql::MySqlDialect)),
        DataSourceKind::Postgres => Ok(Box::new(nc_driver_postgres::PgDialect)),
        DataSourceKind::Redis | DataSourceKind::Mongo => {
            Err(NcError::new(codes::SESSION_WRONG_PARADIGM).with_param("expected", "sql"))
        }
    }
}

fn copy_text(parts: &[(ResultView, Vec<u64>)], options: &CopyOptions) -> NcResult<String> {
    let (format, header, cap) = (options.format, options.header, options.cap);
    let columns = options.columns.as_deref();
    let Some((first, _)) = parts.first() else {
        return Ok(String::new());
    };
    let insert = match (format, &options.target) {
        (CopyFormat::Insert, Some(target)) => Some((target, dialect_of(target.kind)?)),
        (CopyFormat::Insert, None) => {
            return Err(NcError::new(codes::APP_INTERNAL).with_detail("INSERT needs a target"));
        }
        _ => None,
    };
    let all = &first.result.columns;
    let picked: Vec<usize> = match columns {
        Some(cols) => cols
            .iter()
            .map(|&c| c as usize)
            .filter(|&c| c < all.len())
            .collect(),
        None => (0..all.len()).collect(),
    };
    let metas: Vec<&ColumnMeta> = picked.iter().map(|&c| &all[c]).collect();
    let rows = parts.iter().flat_map(|(view, rows)| {
        rows.iter()
            .filter_map(move |&r| usize::try_from(r).ok().and_then(|r| view.row(r)))
    });
    let null = Value::Null;
    let cell = |row: &'_ Vec<Value>, c: usize| -> Value { row.get(c).unwrap_or(&null).clone() };
    let mut out = CappedBuffer {
        buf: Vec::new(),
        cap,
        exceeded: false,
    };
    let written = (|| -> std::io::Result<()> {
        match format {
            CopyFormat::Tsv => {
                let mut lines = 0usize;
                let mut line = |out: &mut CappedBuffer, fields: Vec<std::borrow::Cow<'_, str>>| {
                    if lines > 0 {
                        out.write_all(b"\n")?;
                    }
                    lines += 1;
                    out.write_all(fields.join("\t").as_bytes())
                };
                if header {
                    let names = metas
                        .iter()
                        .map(|m| tsv_field(&Value::Text(m.name.clone())))
                        .collect();
                    line(&mut out, names)?;
                }
                for row in rows {
                    line(
                        &mut out,
                        picked.iter().map(|&c| tsv_field(&cell(row, c))).collect(),
                    )?;
                }
                Ok(())
            }
            CopyFormat::Csv => {
                csv_record(&mut out, metas.iter().map(|m| m.name.as_str().into()))?;
                for row in rows {
                    csv_record(
                        &mut out,
                        picked.iter().map(|&c| match cell(row, c) {
                            Value::Null => "".into(),
                            v => v.to_display_string().into(),
                        }),
                    )?;
                }
                Ok(())
            }
            CopyFormat::Insert => {
                let Some((target, dialect)) = &insert else {
                    return Ok(());
                };
                let table = target.table.as_ref().map_or_else(
                    || INSERT_TABLE_PLACEHOLDER.to_owned(),
                    |t| dialect.qualified(t),
                );
                // The table's own column names when it is known (aliases resolved).
                let names = metas
                    .iter()
                    .map(|m| match (&target.table, &m.source_column) {
                        (Some(_), Some(source)) => dialect.quote_ident(source),
                        _ => dialect.quote_ident(&m.name),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                for (i, row) in rows.enumerate() {
                    if i > 0 {
                        out.write_all(b"\n")?;
                    }
                    let values = picked
                        .iter()
                        .map(|&c| dialect.render_literal(&cell(row, c)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    write!(out, "INSERT INTO {table} ({names}) VALUES ({values});")?;
                }
                Ok(())
            }
            CopyFormat::Json => {
                use serde::Serializer as _;
                let keys = json_keys(metas.iter().copied());
                let objects = rows.map(|row| JsonRow {
                    keys: &keys,
                    values: picked.iter().map(|&c| json_value(&cell(row, c))).collect(),
                });
                let mut ser = serde_json::Serializer::with_formatter(
                    &mut out,
                    serde_json::ser::PrettyFormatter::with_indent(b"  "),
                );
                ser.collect_seq(objects).map_err(std::io::Error::other)
            }
        }
    })();
    if out.exceeded {
        return Err(NcError::new(codes::COPY_TOO_LARGE).with_param("mb", cap / (1024 * 1024)));
    }
    written.map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))?;
    String::from_utf8(out.buf)
        .map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))
}

fn write_json(out: &mut impl Write, result: &ResultView) -> std::io::Result<()> {
    let keys = json_keys(&result.result.columns);
    out.write_all(b"[")?;
    for (i, row) in result.rows().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"\n")?;
        let object = JsonRow {
            keys: &keys,
            values: row.iter().map(json_value).collect(),
        };
        serde_json::to_writer(&mut *out, &object)?;
    }
    out.write_all(b"\n]\n")
}

#[cfg(test)]
mod tests;
