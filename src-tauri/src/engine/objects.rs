//! Database, schema and object operations (design §5, spec §10): create,
//! alter and drop a database, create and drop a schema, drop a table, view,
//! routine or trigger, rename a table.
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

use super::ddl::DdlApplyReport;
use super::run::GatedOutcome;
use super::{Engine, EngineCtx};
use crate::ipc::error::IpcError;
use nc_core::ddl::{DatabaseOptions, LockMode, ObjectOp};
use nc_core::{ConnectionId, LexerMode, NcResult, codes};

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
