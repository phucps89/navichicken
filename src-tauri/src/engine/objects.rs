//! Database, schema and object operations (design §5, spec §10): create,
//! alter and drop a database, create and drop a schema, drop a table, view,
//! routine or trigger, rename a table. Also the object editor's preview and
//! apply of view, routine and trigger DDL (design §6,
//! [`Engine::apply_object_ddl`]).
//!
//! [`Engine::apply_object_op`] checks the option values of a database
//! operation against the server's [`DatabaseOptions`] (they come from the
//! UI), renders the operation with the dialect's `render_object_op`, and
//! runs the statements through [`Engine::gated_ddl`] and
//! [`Engine::execute_ddl`]: every drop confirms, Prod `DROP DATABASE` /
//! `DROP SCHEMA` / `DROP TABLE` need the name typed back, and a read-only
//! connection blocks them all. The confirmation token is bound to the
//! operation (its target), the statements and the lock mode.
//!
//! The driver may refuse an operation for what only the live server can
//! tell (`check_object_op`, before rendering), and closes the app's own idle
//! connections that would stop it (`release_for_object_op`, once confirmed,
//! right before it runs); the engine closes its own idle data session in
//! that database too. Other sessions are left alone: Postgres then
//! refuses with SQLSTATE 55006, reported as `ddl.database_in_use`.

use super::ddl::{DdlApplyReport, DdlSession, outcome_unknown};
use super::run::GatedOutcome;
use super::sessions::OpenConnection;
use super::{Engine, EngineCtx};
use crate::ipc::error::IpcError;
use nc_core::ddl::{
    DatabaseOptions, DdlOptions, DdlStatement, LockMode, ObjectEdit, ObjectOp, ObjectPlan,
    ObjectStep, object_fingerprint,
};
use nc_core::sql::lexer::{TokenKind, tokenize_with};
use nc_core::sql::split_object_statements;
use nc_core::{
    ConnectionId, LexerMode, NcError, NcResult, ObjectKind, ObjectRef, SqlDialect, SqlFlavor,
    Value, codes,
};
use serde::Serialize;
use specta::Type;

/// What applying an object edit would do ([`Engine::preview_object_ddl`]).
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct ObjectPreview {
    /// The statements the apply runs, in order (the plan's `Run` steps).
    pub statements: Vec<DdlStatement>,
    /// A statement drops and recreates the object (privileges granted on
    /// it may be lost).
    pub recreates: bool,
    /// The temporary trial object created and dropped before the real one
    /// is touched (MySQL routines: `<name>__nc_probe_<8 hex>`).
    pub probe: Option<String>,
    /// The `DEFINER` the connection's user must be allowed to set.
    pub definer_check: Option<String>,
    /// The object the edit leaves in place (`ObjectPlan::identity`): a
    /// "new" tab switches to editing it.
    pub identity: ObjectRef,
}

impl Engine {
    /// What the server offers for a new database (the values
    /// [`Engine::apply_object_op`] accepts).
    pub async fn database_options(&self, conn_id: ConnectionId) -> NcResult<DatabaseOptions> {
        let conn = self.sql_conn(conn_id)?;
        conn.sql()?.introspector().database_options().await
    }

    /// Applies `op` through the safety gate (see the module docs). A
    /// database operation whose option the server does not offer gives
    /// `ddl.option_not_offered`; the renderer's errors (`ddl.system_object`,
    /// `db.not_implemented`) come back as they are. Nothing runs in these
    /// cases.
    ///
    /// Database operations run on a session in no database (Postgres: the
    /// connection's default database), the others in the database they
    /// name.
    pub async fn apply_object_op(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        op: ObjectOp,
        confirm_token: Option<String>,
    ) -> NcResult<GatedOutcome<DdlApplyReport>> {
        let conn = self.sql_conn(conn_id)?;
        let opts = self.ddl_options(ctx, &conn, LockMode::Safe).await?;
        let sql = conn.sql()?;
        sql.check_object_op(&op).await?;
        if matches!(
            op,
            ObjectOp::CreateDatabase { .. } | ObjectOp::AlterDatabase { .. }
        ) {
            sql.introspector().database_options().await?.check(&op)?;
        }
        let dialect = sql.dialect();
        let statements = dialect.render_object_op(&op, &opts.server)?;
        let (database, object) = target(&op);
        let lexer = LexerMode::for_flavor(dialect.flavor());
        // The token binds `op` (its target), the statements and the lock mode.
        self.gated_ddl(
            &conn,
            "object_op",
            &op,
            &statements,
            opts.lock_mode,
            lexer,
            &object,
            confirm_token,
            async {
                // Confirmed: close the app's own idle connections in the way:
                // the driver's (Postgres metadata pools) and the engine's
                // data session. Editor sessions are the user's: left alone.
                sql.release_for_object_op(&op);
                if let Some(db) = held_database(&op) {
                    conn.data.release(db).await;
                }
                let mut report = self
                    .execute_ddl(&conn, database.as_deref(), &statements, &opts)
                    .await?;
                if let Some(failure) = &mut report.failure {
                    in_use(&op, &mut failure.error);
                }
                Ok(report)
            },
        )
        .await
    }
}

/// An object's definition as an editor tab opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ObjectSource {
    /// `object_ddl`'s text.
    pub text: String,
    /// Its [`nc_core::ddl::object_fingerprint`], for
    /// `ObjectEdit::original_fingerprint`.
    pub fingerprint: String,
}

impl Engine {
    /// `object`'s definition and its fingerprint, for an editor tab.
    pub async fn object_edit_source(
        &self,
        conn_id: ConnectionId,
        object: &ObjectRef,
    ) -> NcResult<ObjectSource> {
        let conn = self.sql_conn(conn_id)?;
        let text = conn.sql()?.introspector().object_ddl(object).await?;
        Ok(ObjectSource {
            fingerprint: object_fingerprint(&text),
            text,
        })
    }

    /// What applying `edit` would run (see [`Engine::apply_object_ddl`]):
    /// the same plan, read on a session like the apply's. Nothing runs.
    pub async fn preview_object_ddl(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        edit: ObjectEdit,
    ) -> NcResult<ObjectPreview> {
        let conn = self.sql_conn(conn_id)?;
        let planned = self.plan_object_edit(ctx, &conn, &edit).await?;
        let plan = &planned.plan;
        Ok(ObjectPreview {
            statements: run_statements(plan),
            recreates: plan.recreates,
            probe: probe_of(plan).map(|(_, _, object)| object.to_owned()),
            definer_check: plan.steps.iter().find_map(|s| match s {
                ObjectStep::RequireDefiner { definer } => Some(definer.clone()),
                _ => None,
            }),
            identity: plan.identity.clone(),
        })
    }

    /// Applies `edit` (design §6). The text is split with
    /// `split_object_statements` in the apply session's lexer mode and
    /// planned by the dialect's `plan_object_apply`; its `Run` statements go
    /// through [`Engine::gated_ddl`] (purpose `object_ddl`; the token binds
    /// the edit and its target, every statement, the probe's SQL and the
    /// identity). Once allowed, on that one session, before anything is
    /// sent: each `RequireDefiner` the user may not set gives
    /// `ddl.definer_not_allowed {definer}`; the probe's `create` then
    /// `drop` run (a failing `create`: `ddl.probe_failed {object}`, the
    /// server's message as `detail`; a `drop` failing twice is a warning);
    /// a plan that recreates reads the original's DDL (`object_ddl`); when it
    /// runs without a transaction and without a probe (MySQL triggers), an
    /// original `DEFINER` the user may not set gives
    /// `ddl.restore_not_possible {definer}` (a failed `CREATE` could not be
    /// undone). Then [`Engine::run_ddl`].
    ///
    /// Names resolve where the object is: MySQL runs in the original's
    /// database (new: the edit's); Postgres puts the original's schema
    /// (new: the tab's) first on the `search_path` for its transaction. A
    /// MySQL routine or trigger edit runs under the `sql_mode` the original
    /// was stored with (read from `information_schema`, set before the
    /// text is split, put back after the apply); views keep none, so they
    /// run under the session's.
    ///
    /// An edit whose `original_fingerprint` no longer matches the server's
    /// `object_ddl` gives `ddl.object_changed_on_server {object}` before a
    /// session is opened (checked again when a recreate reads the original
    /// after the confirmation).
    ///
    /// A `CREATE` that failed after its `DROP` ran (MySQL, or any `DROP`
    /// run outside a transaction) gives `ddl.recreate_failed` with the
    /// original DDL in `original_ddl`: the app runs that DDL again right
    /// away (`restored`), except when the `DROP`'s own outcome is unknown
    /// (`reason = drop_outcome_unknown`) or the `CREATE`'s
    /// (`create_outcome_unknown`). A trial `CREATE` of unknown outcome is
    /// followed by one `drop`; if that fails too, `ddl.probe_failed` carries
    /// `reason = outcome_unknown` (the copy may be left). A new object the
    /// server does not
    /// have where the plan's identity says gives the warning
    /// `ddl.object_not_where_expected`.
    pub async fn apply_object_ddl(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        edit: ObjectEdit,
        confirm_token: Option<String>,
    ) -> NcResult<GatedOutcome<DdlApplyReport>> {
        let conn = self.sql_conn(conn_id)?;
        let PlannedEdit {
            mut session,
            plan,
            opts,
            lexer,
            stored,
        } = self.plan_object_edit(ctx, &conn, &edit).await?;
        let statements = run_statements(&plan);
        let object = display_name(&plan.identity);
        let probe = probe_of(&plan).map(|(create, drop, _)| (create, drop));
        let payload = (&edit, probe, &plan.identity);
        self.gated_ddl(
            &conn,
            "object_ddl",
            &payload,
            &statements,
            opts.lock_mode,
            lexer,
            &object,
            confirm_token,
            async {
                let mut report = self
                    .run_object_edit(
                        &conn,
                        &mut session,
                        &edit,
                        &plan,
                        &statements,
                        &opts,
                        stored.as_ref(),
                    )
                    .await?;
                if stored.is_some() && !session.abandoned() {
                    // Before anything else could run on the session.
                    if let Err(e) = session.run("SET SESSION sql_mode = @nc_sql_mode").await {
                        report.warnings.push(IpcError::from(e));
                    }
                }
                Ok(report)
            },
        )
        .await
    }

    /// Opens the apply session for `edit` and plans it there.
    async fn plan_object_edit(
        &self,
        ctx: &EngineCtx,
        conn: &OpenConnection,
        edit: &ObjectEdit,
    ) -> NcResult<PlannedEdit> {
        let opts = self.ddl_options(ctx, conn, LockMode::Safe).await?;
        let sql = conn.sql()?;
        let dialect = sql.dialect();
        let flavor = dialect.flavor();
        // A MySQL routine's or trigger's definition and stored sql_mode are
        // read together on the apply session, by its exact name.
        let show = edit
            .original
            .as_ref()
            .filter(|_| flavor == SqlFlavor::MySql)
            .and_then(|o| show_create_query(&*dialect, o));
        if let (Some(original), Some(_), None) = (&edit.original, &edit.original_fingerprint, &show)
        {
            check_unchanged(
                edit,
                original,
                &sql.introspector().object_ddl(original).await?,
            )?;
        }
        // Unqualified names in the text resolve in the session's database.
        let database = edit
            .original
            .as_ref()
            .map_or(edit.database.as_str(), |o| o.database.as_str());
        let mut session = self
            .open_ddl_session(conn, Some(database).filter(|d| !d.is_empty()), &opts)
            .await?;
        // A MySQL routine or trigger keeps the sql_mode it was created under:
        // its text is split, probed, recreated and restored under that mode.
        let mut stored = None;
        if let (Some(original), Some(show)) = (&edit.original, show) {
            let (mode, text) = stored_definition(&mut session, &show, original).await?;
            if edit.original_fingerprint.is_some() {
                check_unchanged(edit, original, &text.ok_or_else(hidden)?)?;
            }
            let literal = dialect.render_literal(&Value::Text(mode.clone()));
            session
                .run(&format!(
                    "SET @nc_sql_mode = @@SESSION.sql_mode, SESSION sql_mode = {literal}"
                ))
                .await?;
            stored = Some(StoredDefinition { show, mode });
        }
        // Postgres skips a missing schema on the search_path: a new object's
        // unqualified names would resolve in the next one.
        if flavor == SqlFlavor::Postgres
            && edit.original.is_none()
            && let Some(schema) = edit.schema.as_deref()
        {
            let exists = format!(
                "SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = {}",
                dialect.render_literal(&Value::Text(schema.to_owned()))
            );
            if session.query_row(&exists).await?.is_none() {
                return Err(NcError::new(codes::DDL_SCHEMA_MISSING).with_param("schema", schema));
            }
        }
        let lexer = session.refresh_lexer_mode().await?;
        let statements: Vec<String> = split_object_statements(&edit.text, flavor, lexer)
            .into_iter()
            .map(|s| s.text)
            .collect();
        let plan = dialect
            .plan_object_apply(edit, &statements, &opts.server, lexer)
            .map_err(|e| {
                if e.code == codes::DDL_OBJECT_BODY_UNBALANCED
                    && flavor == SqlFlavor::Postgres
                    && begin_atomic(&edit.text, lexer)
                {
                    NcError::new(codes::DDL_BEGIN_ATOMIC_UNSUPPORTED)
                } else {
                    e
                }
            })?;
        Ok(PlannedEdit {
            session,
            plan,
            opts,
            lexer,
            stored,
        })
    }

    /// Runs a confirmed object edit (see [`Engine::apply_object_ddl`]).
    #[allow(clippy::too_many_arguments)]
    async fn run_object_edit(
        &self,
        conn: &OpenConnection,
        session: &mut DdlSession,
        edit: &ObjectEdit,
        plan: &ObjectPlan,
        statements: &[DdlStatement],
        opts: &DdlOptions,
        stored: Option<&StoredDefinition>,
    ) -> NcResult<DdlApplyReport> {
        let sql = conn.sql()?;
        let introspector = sql.introspector();
        for step in &plan.steps {
            if let ObjectStep::RequireDefiner { definer } = step
                && !introspector.definer_allowed(definer).await?
            {
                return Err(
                    NcError::new(codes::DDL_DEFINER_NOT_ALLOWED).with_param("definer", definer)
                );
            }
        }
        let mut warnings = Vec::new();
        if let Some((create, drop, object)) = probe_of(plan) {
            if let Err(e) = session.run(create).await {
                let mut error = NcError::new(codes::DDL_PROBE_FAILED).with_param("object", object);
                // The copy may exist: one drop, so it is not left behind (and
                // a retry of the same text is not refused by it).
                if outcome_unknown(&e) && (session.abandoned() || session.run(drop).await.is_err())
                {
                    error = error.with_param("reason", "outcome_unknown");
                }
                return Err(error.with_detail(e.detail.unwrap_or(e.code)));
            }
            let mut dropped = session.run(drop).await;
            if dropped.is_err() && !session.abandoned() {
                dropped = session.run(drop).await;
            }
            if let Err(e) = dropped {
                if session.abandoned() {
                    // Nothing more may be sent; the real object is untouched.
                    return Err(e);
                }
                warnings.push(IpcError::from(e));
            }
        }
        // Read before anything is dropped: what a failed recreate restores.
        let original_ddl = match (&edit.original, plan.recreates) {
            (Some(original), true) => {
                let ddl = match stored {
                    // The same exact-name read; its mode must still be the
                    // one the session runs under.
                    Some(stored) => {
                        let (mode, text) =
                            stored_definition(session, &stored.show, original).await?;
                        if mode != stored.mode {
                            return Err(NcError::new(codes::DDL_OBJECT_CHANGED_ON_SERVER)
                                .with_param("object", display_name(original)));
                        }
                        text.ok_or_else(hidden)?
                    }
                    None => introspector.object_ddl(original).await?,
                };
                // Confirmed later than the plan was made: checked again.
                check_unchanged(edit, original, &ddl)?;
                Some(ddl)
            }
            _ => None,
        };
        // Without a transaction or a trial copy (MySQL triggers), a DROP may
        // only start when a failed CREATE could be undone: the user must be
        // allowed to create the original again under its DEFINER.
        if let Some(original_ddl) = &original_ddl
            && !session.transactional()
            && probe_of(plan).is_none()
            && let Some(definer) = sql.dialect().object_header(original_ddl)?.definer
            && !introspector.definer_allowed(&definer).await?
        {
            return Err(
                NcError::new(codes::DDL_RESTORE_NOT_POSSIBLE).with_param("definer", definer)
            );
        }
        // Postgres resolves names as the plan did: the original's schema
        // (new: the tab's) first, then the connection's path.
        let schema = edit
            .original
            .as_ref()
            .map_or(edit.schema.as_deref(), |o| o.schema.as_deref());
        if session.transactional()
            && let Some(schema) = schema
        {
            let dialect = sql.dialect();
            let first = dialect.render_literal(&Value::Text(dialect.quote_ident(schema)));
            session.transaction_setup = vec![format!(
                "SELECT pg_catalog.set_config('search_path', pg_catalog.concat_ws(', ', {first}, \
                 NULLIF(pg_catalog.current_setting('search_path'), '')), true)"
            )];
        }
        let mut report = self.run_ddl(session, statements, opts).await?;
        report.warnings.splice(0..0, warnings);
        let object = display_name(&plan.identity);
        if let Some(original_ddl) = original_ddl {
            restore_if_dropped(
                session,
                plan,
                statements,
                &mut report,
                original_ddl,
                &object,
            )
            .await;
        }
        if edit.original.is_none()
            && report.failure.is_none()
            && let Err(e) = introspector.object_ddl(&plan.identity).await
        {
            let mut warning =
                NcError::new(codes::DDL_OBJECT_NOT_WHERE_EXPECTED).with_param("object", &object);
            warning.detail = e.detail;
            report.warnings.push(IpcError::from(warning));
        }
        Ok(report)
    }
}

/// An object edit planned on the session it will run on.
struct PlannedEdit {
    session: DdlSession,
    plan: ObjectPlan,
    opts: DdlOptions,
    lexer: LexerMode,
    /// MySQL routines and triggers: the session runs under the original's
    /// stored sql_mode (the previous one is in `@nc_sql_mode`).
    stored: Option<StoredDefinition>,
}

/// How a MySQL routine or trigger is stored: the `SHOW CREATE` that reads
/// it by its exact name, and the sql_mode it read.
struct StoredDefinition {
    show: String,
    mode: String,
}

/// `ddl.object_changed_on_server` when `ddl`, the original's current text,
/// is not the one the tab opened (`ObjectEdit::original_fingerprint`).
fn check_unchanged(edit: &ObjectEdit, original: &ObjectRef, ddl: &str) -> NcResult<()> {
    match &edit.original_fingerprint {
        Some(expected) if *expected != object_fingerprint(ddl) => {
            Err(NcError::new(codes::DDL_OBJECT_CHANGED_ON_SERVER)
                .with_param("object", display_name(original)))
        }
        _ => Ok(()),
    }
}

/// MySQL: the `SHOW CREATE` of a routine or trigger by its exact, quoted
/// name (`None` for views, which store no sql_mode).
fn show_create_query(dialect: &dyn SqlDialect, original: &ObjectRef) -> Option<String> {
    let kind = match original.kind {
        ObjectKind::Procedure => "PROCEDURE",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Trigger => "TRIGGER",
        _ => return None,
    };
    let name = dialect.qualified(&nc_core::TableRef {
        database: original.database.clone(),
        schema: None,
        name: original.name.clone(),
    });
    Some(format!("SHOW CREATE {kind} {name}"))
}

/// The stored sql_mode and definition text (columns 2 and 3 of `show`).
/// The text is `None` when the server hides it from this user: then the
/// probe (routines) decides, and a recreate refuses with [`hidden`] before
/// its DROP, since it could not restore the original.
async fn stored_definition(
    session: &mut DdlSession,
    show: &str,
    original: &ObjectRef,
) -> NcResult<(String, Option<String>)> {
    let row = session.query_row(show).await?;
    match row.as_deref() {
        Some([_, Some(mode), text, ..]) => Ok((mode.clone(), text.clone())),
        Some([_, None, ..]) => Err(hidden()),
        _ => Err(NcError::new(codes::OBJECT_NOT_FOUND).with_param("name", &original.name)),
    }
}

/// The server shows the object without its definition to this user.
fn hidden() -> NcError {
    NcError::new(codes::DB_SERVER_ERROR).with_param("reason", "ddl_hidden")
}

/// The plan's `Run` statements, in order.
fn run_statements(plan: &ObjectPlan) -> Vec<DdlStatement> {
    plan.steps
        .iter()
        .filter_map(|s| match s {
            ObjectStep::Run { statement, .. } => Some(statement.clone()),
            _ => None,
        })
        .collect()
}

/// The plan's probe: `create`, `drop` and the temporary object's name.
fn probe_of(plan: &ObjectPlan) -> Option<(&str, &str, &str)> {
    plan.steps.iter().find_map(|s| match s {
        ObjectStep::Probe {
            create,
            drop,
            object,
        } => Some((create.as_str(), drop.as_str(), object.as_str())),
        _ => None,
    })
}

/// `schema.name` (MySQL `database.name`).
fn display_name(o: &ObjectRef) -> String {
    format!("{}.{}", o.schema.as_deref().unwrap_or(&o.database), o.name)
}

/// After a failed apply of a plan that recreates the object: when the
/// statement that failed is the `CREATE` and its `DROP` ran, the original
/// DDL runs again on the same session; the failure becomes
/// `ddl.recreate_failed` with `original_ddl`. A `DROP` of unknown outcome
/// (run alone, then timed out or lost) is reported without a restore.
async fn restore_if_dropped(
    session: &mut DdlSession,
    plan: &ObjectPlan,
    statements: &[DdlStatement],
    report: &mut DdlApplyReport,
    original_ddl: String,
    object: &str,
) {
    let recreating: Vec<usize> = plan
        .steps
        .iter()
        .filter_map(|s| match s {
            ObjectStep::Run { recreates, .. } => Some(*recreates),
            _ => None,
        })
        .enumerate()
        .filter_map(|(i, r)| r.then_some(i))
        .collect();
    let (Some(failure), Some(&drop)) = (report.failure.as_mut(), recreating.first()) else {
        return;
    };
    let at = failure.statement_index as usize;
    let dropped = drop < at
        && u32::try_from(drop).is_ok_and(|d| d < report.executed)
        && recreating.contains(&at);
    let in_transaction = statements[drop].transactional && session.transactional();
    let drop_unknown = at == drop && report.applied.is_none() && !in_transaction;
    if !dropped && !drop_unknown {
        return;
    }
    let mut error = NcError::new(codes::DDL_RECREATE_FAILED)
        .with_param("object", object)
        .with_param("statement", at + 1);
    let mut details: Vec<String> = failure.error.detail.take().into_iter().collect();
    let restored = if drop_unknown {
        error = error.with_param("reason", "drop_outcome_unknown");
        false
    } else if report.applied.is_none() {
        // The CREATE may have run: a restore could not tell.
        error = error.with_param("reason", "create_outcome_unknown");
        false
    } else if session.abandoned() {
        false
    } else {
        match session.run(&original_ddl).await {
            Ok(()) => {
                error = error.with_param("reason", "restored");
                true
            }
            Err(e) => {
                details.push(e.detail.unwrap_or(e.code));
                false
            }
        }
    };
    error = error.with_param("restored", restored);
    if !details.is_empty() {
        error.detail = Some(details.join("\n"));
    }
    failure.error = IpcError::from(error);
    failure.original_ddl = Some(original_ddl);
}

/// The text has a Postgres `BEGIN ATOMIC` body (outside strings and
/// comments), which the statement split cuts.
fn begin_atomic(text: &str, mode: LexerMode) -> bool {
    let mut after_begin = false;
    for t in tokenize_with(text, SqlFlavor::Postgres, mode)
        .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
    {
        let word = |w: &str| t.kind == TokenKind::Word && t.text(text).eq_ignore_ascii_case(w);
        if after_begin && word("atomic") {
            return true;
        }
        after_begin = word("begin");
    }
    false
}

/// Postgres SQLSTATE `object_in_use`: other sessions are connected to the
/// database to drop or the template to copy, or it is the connection's own.
const OBJECT_IN_USE: &str = "55006";

/// The database `op` needs no other session in: the one it drops, or the
/// template it copies (Postgres copies `template1` when none is named).
fn held_database(op: &ObjectOp) -> Option<&str> {
    match op {
        ObjectOp::DropDatabase { name } => Some(name),
        ObjectOp::CreateDatabase { template, .. } => {
            Some(template.as_deref().unwrap_or("template1"))
        }
        _ => None,
    }
}

/// Gives that refusal its own code, `ddl.database_in_use {database}`; the
/// server's text stays in `detail`.
fn in_use(op: &ObjectOp, error: &mut IpcError) {
    let Some(database) = held_database(op) else {
        return;
    };
    if error.params.get("sqlstate").map(String::as_str) == Some(OBJECT_IN_USE) {
        error.code = codes::DDL_DATABASE_IN_USE.to_owned();
        error
            .params
            .insert("database".to_owned(), database.to_owned());
    }
}

/// The database the apply session opens, and the object's name for the
/// confirmation.
fn target(op: &ObjectOp) -> (Option<String>, String) {
    let in_db = |db: &str| (!db.is_empty()).then(|| db.to_owned());
    let owned =
        |owner: Option<&str>, db: &str, name: &str| format!("{}.{name}", owner.unwrap_or(db));
    match op {
        ObjectOp::CreateDatabase { name, .. }
        | ObjectOp::AlterDatabase { name, .. }
        | ObjectOp::DropDatabase { name } => (None, name.clone()),
        ObjectOp::CreateSchema { database, name } | ObjectOp::DropSchema { database, name, .. } => {
            (in_db(database), name.clone())
        }
        ObjectOp::DropObject { object } => (
            in_db(&object.database),
            owned(object.schema.as_deref(), &object.database, &object.name),
        ),
        ObjectOp::RenameTable { table, .. } => (
            in_db(&table.database),
            owned(table.schema.as_deref(), &table.database, &table.name),
        ),
    }
}

#[cfg(test)]
mod tests;
