//! DDL for the table designer: turns the ordered changes of `nc-diff` into
//! MySQL statements, each with its [`Impact`] label and `data_loss` flag.
//!
//! **Clauses.** In [`LockMode::Safe`] every `ALTER TABLE` says how it must
//! run, `ALGORITHM=INSTANT` where this server can do that, otherwise
//! `ALGORITHM=INPLACE, LOCK=NONE`, so that the server refuses (error 1845 or
//! 1846, see [`failure`]) rather than lock the table. That holds for a
//! statement predicted to need a lock too. The label is a separate
//! prediction: adding a default is [`Impact::Instant`] on 5.7, which has no
//! `INSTANT`.
//!
//! **Labels** come from the kind of change, the server version and the table
//! (`SchemaDiff::tables`), followed through the changes before the statement:
//! see [`online`]. A statement a server refuses to run in place is
//! [`Impact::Locking`], and so is every change of a table the diff does not
//! hold.
//!
//! **Definitions.** `MODIFY` and `CHANGE COLUMN` drop every attribute they do
//! not repeat. So they always repeat the whole column, and a column with
//! an attribute the model cannot hold is refused ([`design_issues`]).
//!
//! **Text** is written for a session without `NO_BACKSLASH_ESCAPES` (see
//! [`session_setup`]): `load_model` keeps expressions and `ENUM` labels as
//! `SHOW CREATE TABLE` prints them, with backslash escapes.

mod columns;
mod keys;
mod online;
mod table;
#[cfg(test)]
mod tests;
mod types;
mod validate;

use nc_core::ddl::{
    DdlFailure, DdlOptions, DdlStatement, Impact, LockMode, ServerVersion, explain,
};
use nc_core::model::{SchemaChange, SchemaDiff, Table, TableChange};
use nc_core::{NcError, NcResult, SqlDialect, TableRef, codes};

use columns::{Member, Renderer, charset_options, comment_literal, definition, ident, word};
use keys::inline_keys;
use online::{Clause, Online};
use table::{TableState, Tables};
pub(crate) use validate::design_issues;

use crate::dialect::MySqlDialect;

// ------------------------------------------------------- session, errors

/// What the apply session runs first: the lock timeout, then backslash
/// escapes on (see the module docs), keeping the other SQL modes.
pub(crate) fn session_setup(opts: &DdlOptions) -> Vec<String> {
    vec![
        format!("SET SESSION lock_wait_timeout = {}", opts.lock_timeout_secs),
        "SET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SESSION.sql_mode, ','), \
         ',NO_BACKSLASH_ESCAPES,', ','))"
            .to_owned(),
    ]
}

pub(crate) fn failure(e: &NcError) -> DdlFailure {
    if e.code != codes::DB_SERVER_ERROR {
        return DdlFailure::Other;
    }
    match e.params.get("server_code").map(String::as_str) {
        // 4092: no column of this table can change instantly any more.
        Some("1845" | "1846" | "4092") => DdlFailure::AlgorithmUnsupported,
        Some("1205") => DdlFailure::LockTimeout,
        _ => DdlFailure::Other,
    }
}

/// A change this renderer cannot express, which no valid diff has.
fn refused(detail: &str) -> NcError {
    NcError::new(codes::DDL_VALIDATION_FAILED)
        .with_param("count", 1)
        .with_detail(detail)
}

// ------------------------------------------------------------ rendering

/// One `ALTER TABLE` of `changes`: a single change or a group. A group runs
/// the way its most demanding member needs, carries the strongest label and
/// is explained as its most significant member ([`most_significant`]). A
/// member that needs `ALGORITHM=COPY` (a foreign key) gets it in both lock
/// modes.
fn alter_table(
    table: &TableRef,
    state: Option<&TableState>,
    has_rows: Option<bool>,
    changes: &[&TableChange],
    opts: &DdlOptions,
) -> NcResult<DdlStatement> {
    let adds_primary_key = changes
        .iter()
        .any(|c| matches!(c, TableChange::AddPrimaryKey { .. }));
    let members = |allow_instant| -> NcResult<Vec<Member>> {
        let renderer = Renderer(Online {
            server: &opts.server,
            table: state,
            allow_instant,
            has_rows,
            adds_primary_key,
        });
        changes.iter().map(|c| renderer.member(c)).collect()
    };
    let mut parts = members(true)?;
    let instant = parts.iter().all(|m| m.clause == Clause::Instant);
    if !instant {
        // What is instant alone may rebuild the table in place.
        parts = members(false)?;
    }
    let copy = parts.iter().any(|m| m.clause == Clause::Copy);
    let clause = match (opts.lock_mode, instant, copy) {
        (_, _, true) => ", ALGORITHM=COPY",
        (LockMode::AllowLocking, _, _) => "",
        (LockMode::Safe, true, _) => ", ALGORITHM=INSTANT",
        (LockMode::Safe, false, _) => ", ALGORITHM=INPLACE, LOCK=NONE",
    };
    let sql: Vec<&str> = parts.iter().map(|m| m.statement.sql.as_str()).collect();
    let sql = format!(
        "ALTER TABLE {} {}{clause}",
        MySqlDialect.qualified(table),
        sql.join(", ")
    );
    let statements = || parts.iter().map(|m| &m.statement);
    let impact = statements().map(|s| s.impact).max();
    let data_loss = statements().any(|s| s.data_loss);
    let requires_lock = statements().any(|s| s.requires_lock);
    // Columns whose data another member than the explaining one may lose.
    let lost: Vec<String> = statements()
        .filter(|s| s.data_loss)
        .filter_map(|s| s.params.get("column").cloned())
        .collect();
    let chosen = most_significant(&parts).ok_or_else(|| refused("an empty group"))?;
    let chosen = parts.swap_remove(chosen);
    let chosen_loses = chosen.statement.data_loss;
    let mut statement = DdlStatement {
        sql,
        impact: impact.unwrap_or(chosen.statement.impact),
        data_loss,
        requires_lock,
        ..chosen.statement
    };
    // No Locking explanation of one member tells of the data the others
    // lose (an AUTO_INCREMENT surrogate key that replaces a key and its
    // columns).
    if statement.impact == Impact::Locking && data_loss && !chosen_loses && !lost.is_empty() {
        statement.explain_key = explain::MYSQL_LOCKING_WITH_DATA_LOSS.to_owned();
        statement.params = [("columns".to_owned(), lost.join(", "))].into();
    }
    Ok(statement)
}

/// The member a group is explained as, so that the explanation never
/// contradicts the label: one with the strongest impact, among those the
/// first that loses data, else the earliest.
fn most_significant(parts: &[Member]) -> Option<usize> {
    let strongest = parts.iter().map(|m| m.statement.impact).max()?;
    let is_strongest = |m: &&Member| m.statement.impact == strongest;
    let loses = parts
        .iter()
        .position(|m| is_strongest(&m) && m.statement.data_loss);
    loses.or_else(|| parts.iter().position(|m| is_strongest(&m)))
}

fn create_table(table: &Table, server: &ServerVersion) -> NcResult<DdlStatement> {
    let mut lines: Vec<String> = table
        .columns
        .iter()
        .map(|c| format!("{} {}", ident(&c.name), definition(c, server)))
        .collect();
    lines.extend(inline_keys(table, server)?);
    let mut sql = format!(
        "CREATE TABLE {} (\n  {}\n)",
        MySqlDialect.qualified(&table.table),
        lines.join(",\n  ")
    );
    let o = &table.options;
    let mut options = Vec::new();
    options.extend(o.engine.as_ref().map(|e| format!("ENGINE={}", word(e))));
    options.extend(charset_options(
        o.charset.as_ref(),
        o.collation.as_ref(),
        server,
    ));
    options.extend(
        o.comment
            .as_ref()
            .map(|c| format!("COMMENT={}", comment_literal(c))),
    );
    options.extend(o.auto_increment.map(|n| format!("AUTO_INCREMENT={n}")));
    for option in options {
        sql.push(' ');
        sql.push_str(&option);
    }
    Ok(table_statement(
        sql,
        explain::MYSQL_CREATE_TABLE,
        &table.table,
    ))
}

/// A statement about a whole table, which MySQL runs on its metadata.
fn table_statement(sql: String, explain_key: &str, table: &TableRef) -> DdlStatement {
    DdlStatement::new(sql, Impact::Instant, explain_key)
        .non_transactional()
        .param("table", &table.name)
}

/// The statements for `diff`, in order: one per change, or per group of
/// changes (adjacent, on one table), which must take effect together. A
/// statement depends on the changes before it, never on those after: the first
/// changes of a diff render to the first statements.
pub(crate) fn render(diff: &SchemaDiff, opts: &DdlOptions) -> NcResult<Vec<DdlStatement>> {
    let issues = design_issues(diff, &opts.server);
    if !issues.is_empty() {
        let found: Vec<String> = issues
            .iter()
            .map(|i| match i.params.get("column") {
                Some(column) => format!("{} (`{column}`)", i.code),
                None => i.code.clone(),
            })
            .collect();
        return Err(NcError::new(codes::DDL_VALIDATION_FAILED)
            .with_param("count", issues.len())
            .with_detail(found.join(", ")));
    }
    let mut out = Vec::new();
    let mut changes = diff.changes.iter().peekable();
    let mut tables = Tables::of(diff);
    while let Some(change) = changes.next() {
        let mut ran = vec![change];
        out.push(match change {
            SchemaChange::CreateTable { table } => create_table(table, &opts.server)?,
            SchemaChange::DropTable { table } => {
                let sql = format!("DROP TABLE {}", MySqlDialect.qualified(table));
                table_statement(sql, explain::MYSQL_DROP_TABLE, table).data_loss()
            }
            SchemaChange::RenameTable { from, to } => {
                let target = TableRef {
                    name: to.clone(),
                    ..from.clone()
                };
                let sql = format!(
                    "RENAME TABLE {} TO {}",
                    MySqlDialect.qualified(from),
                    MySqlDialect.qualified(&target)
                );
                table_statement(sql, explain::MYSQL_RENAME_TABLE, &target).param("from", &from.name)
            }
            SchemaChange::AlterTable {
                table,
                change,
                group,
                has_rows,
            } => {
                let mut members = vec![change];
                let same_group = |next: &&SchemaChange| {
                    matches!(next, SchemaChange::AlterTable { table: t, group: g, .. }
                        if g.is_some() && g == group && t == table)
                };
                while let Some(next) = changes.next_if(same_group) {
                    if let SchemaChange::AlterTable { change, .. } = next {
                        members.push(change);
                        ran.push(next);
                    }
                }
                alter_table(table, tables.get(table), *has_rows, &members, opts)?
            }
        });
        for change in ran {
            tables.apply(change);
        }
    }
    Ok(out)
}
