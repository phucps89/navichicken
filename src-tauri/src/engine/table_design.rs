//! The table designer (design §5, spec §10): load a table, start a new one,
//! preview the changes of a draft, apply them, and carry the draft over to
//! the table read again.
//!
//! Preview and apply plan the same way ([`plan`]): the draft is normalized
//! ([`normalized`]), the table and the tables its foreign keys reference
//! are loaded fresh, the draft is validated (`validate_table`, then the
//! dialect's `validate_design`), diffed against the client's original
//! (with `has_rows` from the fresh table, F04), and the whole diff is
//! rendered once. Apply re-plans after its fingerprint checks and runs only
//! when the statements hash to the previewed ones (`ddl.preview_stale`):
//! nothing runs that the preview did not show.

use super::data::session_database;
use super::ddl::DdlApplyReport;
use super::run::{GatedOutcome, TokenHasher};
use super::sessions::OpenConnection;
use super::{Engine, EngineCtx};
use nc_core::ddl::{
    ChangeSummary, CharsetChoice, DdlOptions, DdlStatement, DesignCapabilities, LockMode,
    ServerVersion,
};
use nc_core::model::{
    ElementId, MergeConflict, ModelScope, SchemaChange, SchemaDiff, Table, TableOptions,
    ValidationIssue, table_fingerprint,
};
use nc_core::{ConnectionId, LexerMode, NcError, NcResult, SqlDialect, SqlFlavor, TableRef, codes};
use nc_diff::{diff_table, merge_draft, validate_table};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashSet;

/// A table as the designer opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TableDesign {
    pub table: Table,
    /// `table_fingerprint` of `table`; empty for a new table.
    pub fingerprint: String,
    pub server: ServerVersion,
    pub capabilities: DesignCapabilities,
}

/// A draft to preview or apply.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Type)]
pub struct DesignRequest {
    pub table: TableRef,
    /// The table as the designer loaded it; `None` for a new table, which
    /// is created as `draft.table` (the tab's `table` has no name yet).
    pub original: Option<Table>,
    pub draft: Table,
    pub convert_charset: Option<CharsetChoice>,
    pub lock_mode: LockMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TablePreview {
    /// Empty when there are issues.
    pub statements: Vec<DdlStatement>,
    pub issues: Vec<ValidationIssue>,
    pub summary: ChangeSummary,
    /// The fingerprint of the table on the server now; `None` when it does
    /// not exist.
    pub server_fingerprint: Option<String>,
    /// Binds the apply to these statements, lock mode and table.
    pub preview_hash: String,
}

/// The designer after a reload: the table read again and the draft
/// replayed on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TableDesignReload {
    pub design: TableDesign,
    pub draft: Table,
    pub conflicts: Vec<MergeConflict>,
}

impl Engine {
    /// `table` as the server has it (`db.object_not_found` when missing).
    pub async fn load_table_model(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        table: &TableRef,
    ) -> NcResult<TableDesign> {
        let conn = self.sql_conn(conn_id)?;
        let opts = self.ddl_options(ctx, &conn, LockMode::Safe).await?;
        let (fresh, _) = load(&conn, table, &[], opts.lock_timeout_secs).await?;
        Ok(design(fresh.ok_or_else(not_found)?, opts.server))
    }

    /// An empty table in `database` (and `schema`): no columns, the
    /// database's default charset and collation, `InnoDB` on MySQL, and an
    /// empty fingerprint.
    pub async fn new_table_design(
        &self,
        conn_id: ConnectionId,
        database: String,
        schema: Option<String>,
    ) -> NcResult<TableDesign> {
        let conn = self.sql_conn(conn_id)?;
        let server = ServerVersion::parse(&conn.server)?;
        let sql = conn.sql()?;
        let scope = ModelScope {
            database: database.clone(),
            schema: schema.clone(),
            tables: Some(Vec::new()),
            lock_timeout_secs: None,
        };
        let defaults = sql.introspector().load_model(&scope).await?.defaults;
        let mysql = sql.dialect().flavor() == SqlFlavor::MySql;
        let table = Table {
            id: ElementId::new(),
            table: TableRef {
                database,
                schema,
                name: String::new(),
            },
            columns: Vec::new(),
            primary_key: None,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            options: TableOptions {
                engine: mysql.then(|| "InnoDB".to_owned()),
                charset: defaults.charset,
                collation: defaults.collation,
                ..TableOptions::default()
            },
            referenced_by: Vec::new(),
            has_rows: None,
            unsupported: Vec::new(),
        };
        Ok(TableDesign {
            table,
            fingerprint: String::new(),
            capabilities: DesignCapabilities::for_server(&server),
            server,
        })
    }

    /// What applying `request` would run (see the module docs). An
    /// existing table that is gone gives `db.object_not_found`.
    pub async fn preview_table_changes(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        request: DesignRequest,
    ) -> NcResult<TablePreview> {
        let conn = self.sql_conn(conn_id)?;
        let opts = self.ddl_options(ctx, &conn, request.lock_mode).await?;
        let (fresh, planned) = plan(&conn, &opts, &request).await?;
        if request.original.is_some() && fresh.is_none() {
            return Err(not_found());
        }
        let statements = planned.render(&conn, &opts)?;
        Ok(TablePreview {
            summary: ChangeSummary::of(&statements),
            preview_hash: preview_hash(&statements, request.lock_mode, target(&request)),
            server_fingerprint: fresh.as_ref().map(table_fingerprint),
            statements,
            issues: planned.issues,
        })
    }

    /// Applies `request` through the lock policy and the safety gate. In
    /// order: a new table (`expected_fingerprint` empty) that exists gives
    /// `ddl.table_exists`; a server table or a client original whose
    /// fingerprint is not `expected_fingerprint` gives
    /// `ddl.fingerprint_mismatch` (F28); issues give `ddl.validation_failed
    /// {count}`; an empty diff (or one that renders nothing) `ddl.no_changes`;
    /// statements that do not hash to `expected_hash` (the preview's
    /// `preview_hash`) `ddl.preview_stale`. Nothing runs in these cases. A
    /// client original of `None` stands for a new table: its fingerprint is
    /// empty.
    ///
    /// `report.applied` lists the diff changes all of whose statements ran
    /// (a change no statement names counts as applied), or stays `None`
    /// when a statement's outcome is unknown.
    pub async fn apply_table_changes(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        request: DesignRequest,
        expected_fingerprint: String,
        expected_hash: String,
        confirm_token: Option<String>,
    ) -> NcResult<GatedOutcome<DdlApplyReport>> {
        let conn = self.sql_conn(conn_id)?;
        let opts = self.ddl_options(ctx, &conn, request.lock_mode).await?;
        let target = target(&request);
        let name = display_name(target);
        let (fresh, planned) = plan(&conn, &opts, &request).await?;
        if expected_fingerprint.is_empty() && fresh.is_some() {
            return Err(NcError::new(codes::DDL_TABLE_EXISTS).with_param("table", &name));
        }
        let server_fp = fresh.as_ref().map(table_fingerprint).unwrap_or_default();
        let original_fp = request
            .original
            .as_ref()
            .map(table_fingerprint)
            .unwrap_or_default();
        if server_fp != expected_fingerprint || original_fp != expected_fingerprint {
            return Err(NcError::new(codes::DDL_FINGERPRINT_MISMATCH).with_param("table", &name));
        }
        if !planned.issues.is_empty() {
            return Err(NcError::new(codes::DDL_VALIDATION_FAILED)
                .with_param("count", planned.issues.len()));
        }
        if planned.diff.is_empty() {
            return Err(NcError::new(codes::DDL_NO_CHANGES));
        }
        let statements = planned.render(&conn, &opts)?;
        if statements.is_empty() {
            return Err(NcError::new(codes::DDL_NO_CHANGES));
        }
        if preview_hash(&statements, request.lock_mode, target) != expected_hash {
            return Err(NcError::new(codes::DDL_PREVIEW_STALE));
        }
        let diff = planned.diff;
        let lexer = LexerMode::for_flavor(conn.sql()?.dialect().flavor());
        let database = session_database(target);
        // The gate and the executor get the very same statements and lock
        // mode (`opts.lock_mode` is `request.lock_mode`).
        self.gated_ddl(
            &conn,
            "table_design",
            target,
            &statements,
            opts.lock_mode,
            lexer,
            &name,
            confirm_token,
            async {
                let mut report = self
                    .execute_ddl(&conn, database.as_deref(), &statements, &opts)
                    .await?;
                if let Some(applied) = &mut report.applied {
                    *applied = applied_changes(&diff, &statements, report.executed);
                }
                Ok(report)
            },
        )
        .await
    }

    /// Reads `table` again and carries `draft` (edited from `original`)
    /// over to it with `merge_draft`; `applied` is the last apply's log
    /// (`None`: unknown, the no-log merge path). `db.object_not_found` when
    /// the table is gone.
    pub async fn reload_table_design(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        table: &TableRef,
        original: Table,
        draft: Table,
        applied: Option<Vec<SchemaChange>>,
    ) -> NcResult<TableDesignReload> {
        let conn = self.sql_conn(conn_id)?;
        let opts = self.ddl_options(ctx, &conn, LockMode::Safe).await?;
        let server = opts.server;
        let draft = normalized(draft, conn.sql()?.dialect().as_ref(), &server);
        let (fresh, _) = load(&conn, table, &[], opts.lock_timeout_secs).await?;
        let fresh = fresh.ok_or_else(not_found)?;
        let mut merged = merge_draft(&original, &draft, &fresh, applied.as_deref());
        // Every change of the draft ran: the server's table is the design,
        // with nothing pending, however the server respelled a check or an
        // expression (MySQL 8.0 reads `qty > 0` back as ``(`qty` > 0)``).
        // A partial apply goes through `merge_draft`: a check the log says
        // ran is replayed, and the draft takes the server's text for it.
        // shortcut: without a log (`None`, outcome unknown) a check that ran
        // respelled no longer matches the draft's, so it comes back as
        // pending with a `NameTakenOnServer` conflict; upgrade when nc-diff
        // compares expressions in the server's spelling.
        if applied.is_some_and(|a| all_ran(&original, &draft, &a)) {
            merged.draft = merged.original.clone();
            merged.conflicts.clear();
        }
        Ok(TableDesignReload {
            design: design(merged.original, server),
            draft: merged.draft,
            conflicts: merged.conflicts,
        })
    }
}

fn not_found() -> NcError {
    NcError::new(codes::OBJECT_NOT_FOUND)
}

fn design(table: Table, server: ServerVersion) -> TableDesign {
    TableDesign {
        fingerprint: table_fingerprint(&table),
        capabilities: DesignCapabilities::for_server(&server),
        table,
        server,
    }
}

/// The table a request checks and changes: `draft.table` for a new one.
fn target(request: &DesignRequest) -> &TableRef {
    match request.original {
        None => &request.draft.table,
        Some(_) => &request.table,
    }
}

/// `schema.name` (Postgres) or `database.name` (MySQL), for messages.
fn display_name(t: &TableRef) -> String {
    format!("{}.{}", t.schema.as_deref().unwrap_or(&t.database), t.name)
}

/// Over every statement in full, the lock mode and the table.
fn preview_hash(statements: &[DdlStatement], lock_mode: LockMode, table: &TableRef) -> String {
    let json = serde_json::to_vec(&(statements, lock_mode, table))
        .expect("statements, lock mode and table serialize to JSON");
    let mut h = TokenHasher::new();
    h.field(&json);
    h.finish()
}

/// The draft with every type as the server spells it (`normalize_type`) and
/// every index without a method given the engine's default (MySQL: `HASH`
/// on MEMORY, else `BTREE`; Postgres: `btree`), as `load_model` reports
/// them, so equal tables diff empty.
///
/// shortcut: a Postgres type typed with a schema (`public.mood`) stays as
/// typed while the server prints it without a schema on the search path, so
/// it shows as a type change that renders `ALTER COLUMN .. TYPE public.mood`,
/// labelled `Rewrite` and needing the lock (blocked in Safe, or a needless
/// rewrite); upgrade by asking the server
/// (`format_type('public.mood'::regtype, NULL)`) when users hit it.
fn normalized(mut draft: Table, dialect: &dyn SqlDialect, server: &ServerVersion) -> Table {
    for c in &mut draft.columns {
        c.data_type = dialect.normalize_type(&c.data_type, server);
    }
    let memory = draft
        .options
        .engine
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case("MEMORY"));
    let method = match dialect.flavor() {
        SqlFlavor::Postgres => "btree",
        SqlFlavor::MySql if memory => "HASH",
        SqlFlavor::MySql => "BTREE",
    };
    for i in &mut draft.indexes {
        i.method.get_or_insert_with(|| method.to_owned());
    }
    draft
}

/// `table` as the server has it now (`None` when it does not exist) and the
/// tables of `refs` other than it, one `load_model` per database and schema,
/// each read waiting at most `lock_timeout_secs` for a table lock (a busy
/// table: `has_rows` `None`, or `ddl.table_busy`).
async fn load(
    conn: &OpenConnection,
    table: &TableRef,
    refs: &[&TableRef],
    lock_timeout_secs: u32,
) -> NcResult<(Option<Table>, Vec<Table>)> {
    let mut scopes: Vec<ModelScope> = Vec::new();
    for r in std::iter::once(table).chain(refs.iter().copied().filter(|r| *r != table)) {
        let i = match scopes
            .iter()
            .position(|s| s.database == r.database && s.schema == r.schema)
        {
            Some(i) => i,
            None => {
                scopes.push(ModelScope {
                    database: r.database.clone(),
                    schema: r.schema.clone(),
                    tables: Some(Vec::new()),
                    lock_timeout_secs: Some(lock_timeout_secs),
                });
                scopes.len() - 1
            }
        };
        let names = scopes[i].tables.get_or_insert_with(Vec::new);
        if !names.contains(&r.name) {
            names.push(r.name.clone());
        }
    }
    let introspector = conn.sql()?.introspector();
    let (mut fresh, mut referenced) = (None, Vec::new());
    for (i, scope) in scopes.iter().enumerate() {
        for t in introspector.load_model(scope).await?.tables {
            if i == 0 && t.table.name == table.name {
                fresh = Some(t);
            } else {
                referenced.push(t);
            }
        }
    }
    Ok((fresh, referenced))
}

struct Planned {
    issues: Vec<ValidationIssue>,
    diff: SchemaDiff,
}

impl Planned {
    /// The whole diff rendered once; none when there are issues.
    fn render(&self, conn: &OpenConnection, opts: &DdlOptions) -> NcResult<Vec<DdlStatement>> {
        if !self.issues.is_empty() {
            return Ok(Vec::new());
        }
        conn.sql()?.dialect().render_changes(&self.diff, opts)
    }
}

/// Loads the target table and the tables the draft's foreign keys
/// reference, then validates and diffs the normalized draft against the
/// client's original (see the module docs).
async fn plan(
    conn: &OpenConnection,
    opts: &DdlOptions,
    request: &DesignRequest,
) -> NcResult<(Option<Table>, Planned)> {
    let dialect = conn.sql()?.dialect();
    let draft = normalized(request.draft.clone(), dialect.as_ref(), &opts.server);
    let refs: Vec<&TableRef> = draft.foreign_keys.iter().map(|fk| &fk.ref_table).collect();
    let (fresh, referenced) = load(conn, target(request), &refs, opts.lock_timeout_secs).await?;
    // F04: rows as the server has them now, never as the designer saw them.
    let original = request.original.clone().map(|mut o| {
        o.has_rows = fresh.as_ref().and_then(|f| f.has_rows);
        o
    });
    let mut issues = validate_table(&draft, original.as_ref(), &referenced, dialect.flavor());
    let diff = diff_table(original.as_ref(), &draft, request.convert_charset.as_ref());
    issues.extend(dialect.validate_design(&draft, &diff, &opts.server));
    Ok((fresh, Planned { issues, diff }))
}

/// The changes of `diff` whose statements are all among the first
/// `executed`, in diff order. A change no statement names (a no-op) counts
/// as applied.
fn applied_changes(
    diff: &SchemaDiff,
    statements: &[DdlStatement],
    executed: u32,
) -> Vec<SchemaChange> {
    let pending: HashSet<u32> = statements
        .iter()
        .skip(executed as usize)
        .flat_map(|s| s.changes.iter().copied())
        .collect();
    diff.changes
        .iter()
        .enumerate()
        .filter(|(i, _)| u32::try_from(*i).is_ok_and(|i| !pending.contains(&i)))
        .map(|(_, c)| c.clone())
        .collect()
}

/// Whether `applied` holds every change of the draft (`has_rows` aside: the
/// apply took it from the table it loaded).
fn all_ran(original: &Table, draft: &Table, applied: &[SchemaChange]) -> bool {
    let without_rows = |c: &SchemaChange| {
        let mut c = c.clone();
        if let SchemaChange::AlterTable { has_rows, .. } = &mut c {
            *has_rows = None;
        }
        c
    };
    let applied: Vec<SchemaChange> = applied.iter().map(without_rows).collect();
    diff_table(Some(original), draft, None)
        .changes
        .iter()
        .all(|c| applied.contains(&without_rows(c)))
}

#[cfg(test)]
mod tests;
