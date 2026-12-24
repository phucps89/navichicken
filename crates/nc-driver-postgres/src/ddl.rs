//! DDL for the table designer on PostgreSQL: the ordered changes of
//! `nc-diff` as statements, each with its [`Impact`] label, `data_loss` flag
//! and explanation.
//!
//! **Transactions and order.** The apply engine runs the transactional
//! statements in one transaction, so that a failure rolls all of them back,
//! and every other statement (`CREATE INDEX CONCURRENTLY`, `DROP INDEX
//! CONCURRENTLY`, `VALIDATE CONSTRAINT`, and what must follow one of them)
//! alone, after it. [`render`] returns them in that order: the transactional
//! statements in diff order, then the others in diff order. Nothing in the
//! transaction depends on a statement that runs after it:
//! - a `DROP INDEX` stays in the transaction when a later change of its
//!   table could meet the index (see [`alter::Alter::later_meets_index`]);
//! - a foreign key to its own table, added after a unique index built
//!   concurrently, is added after that index, outside the transaction.
//!
//! Every statement outside the transaction carries a cleanup that removes
//! what it leaves behind when it fails: the invalid index of a failed
//! concurrent build (or drop), the index a failed `ADD CONSTRAINT … USING
//! INDEX` leaves unattached, the `NOT VALID` constraint of a failed
//! `VALIDATE` (F06).
//!
//! **Labels** follow probes on PostgreSQL 12.22 and 16.16 (Task 8 report),
//! by what a statement does while it holds its lock: `Instant` reads no row
//! and rewrites nothing (its lock, `ACCESS EXCLUSIVE` for most, is brief);
//! `InPlace` reads every row under a lock writers do not wait for;
//! `Locking` reads every row, or builds an index, while writers wait;
//! `Rewrite` writes the table anew (`pg_class.relfilenode` changes). A
//! label depends on the table as the earlier changes leave it
//! (`SchemaDiff::tables`): a type change that keeps the stored values is
//! `Locking` when a check or an index expression names the column (Postgres
//! checks or rebuilds them), or when an index on it must be rebuilt (a
//! partitioned table, a changed collation). A table the diff does not hold
//! gets the strict label.
//!
//! **Expressions** (defaults, generated columns, checks, index parts and
//! predicates) are written inside parentheses, and [`design_issues`] refuses
//! one that would not stay inside them. Text is read as with
//! `standard_conforming_strings` on: `load_model` reads under it and the
//! apply session runs under it ([`session_setup`]).

mod alter;
mod expr;
mod sql;
mod state;
#[cfg(test)]
mod tests;
mod types;
mod validate;

use nc_core::ddl::{DdlFailure, DdlOptions, DdlStatement, Impact, explain};
use nc_core::model::{Index, SchemaChange, SchemaDiff, Table};
use nc_core::{NcError, NcResult, codes};

use alter::Alter;
use sql::{
    column_comment, column_definition, comment, create_index, foreign_key_clause, ident,
    primary_key_clause, qualified, unique_constraint,
};
use state::Tables;
pub(crate) use validate::design_issues;

// ------------------------------------------------------- session, errors

/// What the apply session runs first: the lock and statement timeouts, then
/// the settings `load_model` reads under, so that a default or an expression
/// written back from the model means what it meant when read (with
/// `standard_conforming_strings` off, the `'a\b'` it printed would be an
/// escape). `search_path` stays as the connection gives it, as in
/// `load_model`.
pub(crate) fn session_setup(opts: &DdlOptions) -> Vec<String> {
    let statement_timeout = match opts.statement_timeout_secs {
        Some(secs) => format!("'{secs}s'"),
        None => "0".to_owned(),
    };
    vec![
        format!("SET lock_timeout = '{}s'", opts.lock_timeout_secs),
        format!("SET statement_timeout = {statement_timeout}"),
        "SET TimeZone = 'UTC'".to_owned(),
        "SET DateStyle = 'ISO, MDY'".to_owned(),
        "SET IntervalStyle = 'postgres'".to_owned(),
        "SET extra_float_digits = 3".to_owned(),
        "SET standard_conforming_strings = on".to_owned(),
    ]
}

/// SQLSTATE `55P03` (`lock_not_available`): a lock wait passed
/// `lock_timeout`.
pub(crate) fn failure(e: &NcError) -> DdlFailure {
    let sqlstate = e.params.get("sqlstate").map(String::as_str);
    if e.code == codes::DB_SERVER_ERROR && sqlstate == Some("55P03") {
        DdlFailure::LockTimeout
    } else {
        DdlFailure::Other
    }
}

/// A change this renderer cannot express, which no valid diff has.
fn refused(detail: &str) -> NcError {
    NcError::new(codes::DDL_VALIDATION_FAILED)
        .with_param("count", 1)
        .with_detail(detail)
}

// ------------------------------------------------------------ rendering

/// The statements for `diff`: the transactional ones in diff order, then
/// the others in diff order (see the module docs). Fails with
/// `ddl.validation_failed` when [`design_issues`] finds anything.
pub(crate) fn render(diff: &SchemaDiff) -> NcResult<Vec<DdlStatement>> {
    let issues = design_issues(diff);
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
    let mut out = Out::default();
    let mut tables = Tables::of(diff);
    let mut built_later = Vec::new();
    for (i, change) in diff.changes.iter().enumerate() {
        let before = (out.now.len(), out.later.len());
        match change {
            SchemaChange::CreateTable { table } => create_table(table, &mut out),
            SchemaChange::DropTable { table } => out.push(
                DdlStatement::new(
                    format!("DROP TABLE {}", qualified(table)),
                    Impact::Instant,
                    explain::PG_DROP_TABLE,
                )
                .data_loss()
                .param("table", &table.name),
            ),
            SchemaChange::RenameTable { from, to } => out.push(
                DdlStatement::new(
                    format!("ALTER TABLE {} RENAME TO {}", qualified(from), ident(to)),
                    Impact::Instant,
                    explain::PG_RENAME_TABLE,
                )
                .param("from", &from.name)
                .param("table", to),
            ),
            SchemaChange::AlterTable {
                table,
                has_rows,
                change,
                ..
            } => {
                let mut alter = Alter {
                    table,
                    state: tables.get(table),
                    rows: *has_rows != Some(false),
                    later: &diff.changes[i + 1..],
                    built_later: &mut built_later,
                };
                alter.change(change, &mut out)?;
            }
        }
        let index = u32::try_from(i).unwrap_or(u32::MAX);
        let made = out.now[before.0..]
            .iter_mut()
            .chain(&mut out.later[before.1..]);
        made.for_each(|s| s.changes = vec![index]);
        tables.apply(change);
    }
    let mut statements = out.now;
    statements.extend(out.later);
    Ok(statements)
}

/// Statements in the transaction, and those that run after it.
#[derive(Default)]
struct Out {
    now: Vec<DdlStatement>,
    later: Vec<DdlStatement>,
}

impl Out {
    fn push(&mut self, s: DdlStatement) {
        if s.transactional {
            self.now.push(s);
        } else {
            self.later.push(s);
        }
    }
}

/// `CREATE TABLE` with its columns, keys and checks; then its plain
/// indexes and comments, one statement each. Nothing reads the new table,
/// so every statement is `Instant`.
fn create_table(table: &Table, out: &mut Out) {
    let t = &table.table;
    let mut lines: Vec<String> = table.columns.iter().map(column_definition).collect();
    lines.extend(table.primary_key.iter().map(primary_key_clause));
    let (constraints, indexes): (Vec<&Index>, Vec<&Index>) =
        table.indexes.iter().partition(|i| i.is_constraint);
    lines.extend(constraints.into_iter().map(unique_constraint));
    lines.extend(table.foreign_keys.iter().map(foreign_key_clause));
    lines.extend(
        table
            .checks
            .iter()
            .map(|c| format!("CONSTRAINT {} CHECK ({})", ident(&c.name), c.expression)),
    );
    let mut sql = format!(
        "CREATE TABLE {} (\n  {}\n)",
        qualified(t),
        lines.join(",\n  ")
    );
    if let Some(tablespace) = &table.options.tablespace {
        sql.push_str(&format!(" TABLESPACE {}", ident(tablespace)));
    }
    out.push(
        DdlStatement::new(sql, Impact::Instant, explain::PG_CREATE_TABLE).param("table", &t.name),
    );
    for index in indexes {
        out.push(
            DdlStatement::new(
                create_index(t, index, false),
                Impact::Instant,
                explain::PG_ADD_INDEX,
            )
            .param("index", &index.name),
        );
    }
    if let Some(text) = &table.options.comment {
        let target = format!("TABLE {}", qualified(t));
        out.push(comment(target, Some(text), explain::PG_TABLE_COMMENT).param("table", &t.name));
    }
    for c in table.columns.iter().filter(|c| c.comment.is_some()) {
        out.push(column_comment(t, &c.name, c.comment.as_ref()));
    }
}
