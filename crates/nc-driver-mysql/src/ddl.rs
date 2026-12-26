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

use columns::{Member, Renderer, charset_options, comment_literal, definition, ident, moved_to};
pub(crate) use columns::{charset_name, word};
use keys::inline_keys;
use online::{Clause, Online, RENAME_COLUMN, supports};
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

/// One `ALTER TABLE` of `changes`: a single change or a group, written one
/// clause per column and index ([`clauses`]). A group runs the way its most
/// demanding member needs, carries the strongest label and is explained as
/// its most significant member ([`most_significant`]). A member that needs
/// `ALGORITHM=COPY` (a foreign key) gets it in both lock modes.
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
    let sql: Vec<String> = clauses(changes, &parts, &opts.server)?
        .into_iter()
        .flatten()
        .collect();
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

/// A column or an index, by the name it has before the statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Element {
    Column,
    Index,
}

/// The clause of each member of one `ALTER TABLE`, one clause per column
/// and per index (Task-6 fix round 4); `None` for a member folded into an
/// earlier one's clause.
///
/// MySQL reads the clauses of one statement against the table as it was
/// before it, and checks the result as a whole (probed on 5.7.44 and
/// 8.0.46):
///
/// - The column or index a clause acts on (`DROP`, `CHANGE`, `MODIFY`,
///   `ALTER COLUMN`, `RENAME COLUMN`, `RENAME INDEX`) is named as before the
///   statement, and each at most once. `RENAME COLUMN a TO b, MODIFY COLUMN b`
///   and `… MODIFY COLUMN a` both give 1054, as do two `MODIFY` of one
///   column; a second clause on one index gives 1176. A name a `DROP` or a
///   rename frees can be taken by another clause, whatever the clause order:
///   `DROP COLUMN code, CHANGE COLUMN alt code bigint`, the swap `RENAME
///   COLUMN a TO b, RENAME COLUMN b TO a`, the same with `CHANGE` on 5.7 or
///   with indexes.
/// - What the statement makes is named as it leaves the table: `AFTER`
///   names a column by its new name (1054 for the old one, or a dropped one),
///   and an added column only once an earlier clause adds it; of two
///   `FIRST`, the later ends up first. Key column lists name the columns of
///   the result (1072 for an old name), an added one in any clause order.
/// - The result is checked once: making a column nullable in the statement
///   that drops the primary key holding it is accepted (1171 alone), and so
///   is `ADD PRIMARY KEY (…), DROP PRIMARY KEY` (1068 without the drop).
///
/// `nc-diff` lists the members of a group each as the earlier ones leave
/// the table, so a column may have several: a rename and then its new
/// definition, or renames through a temporary name. Following the names
/// through the members, a column's members become one clause, at the place
/// of its first: `CHANGE COLUMN old new <definition>` when it is renamed and
/// redefined (or renamed on a server without `RENAME COLUMN`), `RENAME
/// COLUMN old TO new` when only renamed, `MODIFY COLUMN` when only
/// redefined. An index's renames become one `RENAME INDEX`. A column or
/// index with one member keeps that member's clause. Members that still
/// name an element twice (dropped and changed, or changed after the
/// statement adds it) are refused: no single statement does that.
fn clauses(
    changes: &[&TableChange],
    parts: &[Member],
    server: &ServerVersion,
) -> NcResult<Vec<Option<String>>> {
    let lower = |name: &str| name.to_lowercase();
    // Names the statement has given (renames) and taken (adds), and those
    // it has freed and not given again.
    let mut renamed: Vec<(Element, String, String)> = Vec::new();
    let mut added: Vec<(Element, String)> = Vec::new();
    let mut freed: Vec<(Element, String)> = Vec::new();
    // Each element the members act on, by its name before the statement.
    let mut owners: Vec<(Element, String, Vec<usize>)> = Vec::new();
    for (i, change) in changes.iter().enumerate() {
        let (kind, name, to) = match change {
            TableChange::AddColumn { column, .. } => {
                let name = lower(&column.name);
                freed.retain(|f| *f != (Element::Column, name.clone()));
                added.push((Element::Column, name));
                continue;
            }
            TableChange::AddIndex { index } => {
                let name = lower(&index.name);
                freed.retain(|f| *f != (Element::Index, name.clone()));
                added.push((Element::Index, name));
                continue;
            }
            TableChange::DropColumn { column } => (Element::Column, &column.name, None),
            TableChange::RenameColumn { from, column } => {
                (Element::Column, from, Some(&column.name))
            }
            TableChange::AlterColumn { to, .. } => (Element::Column, &to.name, None),
            TableChange::DropIndex { index } => (Element::Index, &index.name, None),
            TableChange::RenameIndex { from, index } => (Element::Index, from, Some(&index.name)),
            _ => continue,
        };
        let key = (kind, lower(name));
        let original = match renamed
            .iter()
            .position(|(k, now, _)| (*k, now.clone()) == key)
        {
            Some(at) => renamed.remove(at).2,
            None if added.contains(&key) || freed.contains(&key) => {
                return Err(refused(&format!(
                    "`{name}` is changed in the statement that adds or drops it"
                )));
            }
            None => name.clone(),
        };
        match to {
            Some(to) => {
                let to = lower(to);
                freed.retain(|f| *f != (kind, to.clone()));
                freed.push(key);
                renamed.push((kind, to, original.clone()));
            }
            None if matches!(change, TableChange::AlterColumn { .. }) => {
                renamed.push((kind, key.1, original.clone()));
            }
            None => freed.push(key),
        }
        match owners
            .iter_mut()
            .find(|(k, o, _)| *k == kind && lower(o) == lower(&original))
        {
            Some((.., members)) => members.push(i),
            None => owners.push((kind, original, vec![i])),
        }
    }
    let mut out: Vec<Option<String>> = parts
        .iter()
        .map(|m| Some(m.statement.sql.clone()))
        .collect();
    for (kind, original, members) in owners.iter().filter(|(.., m)| m.len() > 1) {
        let of = |i: &usize| changes[*i];
        if members.iter().map(of).any(|c| {
            matches!(
                c,
                TableChange::DropColumn { .. } | TableChange::DropIndex { .. }
            )
        }) {
            return Err(refused(&format!(
                "`{original}` is dropped and changed in one statement"
            )));
        }
        let clause = match kind {
            Element::Column => column_clause(original, members.iter().map(of), server)?,
            Element::Index => {
                let last = members.iter().rev().map(of).find_map(|c| match c {
                    TableChange::RenameIndex { index, .. } => Some(&index.name),
                    _ => None,
                });
                let last = last.ok_or_else(|| refused("an index changed twice"))?;
                format!("RENAME INDEX {} TO {}", ident(original), ident(last))
            }
        };
        out[members[0]] = Some(clause);
        for &i in &members[1..] {
            out[i] = None;
        }
    }
    Ok(out)
}

/// The one clause for the renames and definition changes of the column
/// named `original` before the statement (see [`clauses`]).
fn column_clause<'a>(
    original: &str,
    members: impl Iterator<Item = &'a TableChange>,
    server: &ServerVersion,
) -> NcResult<String> {
    // The column as the members leave it, and where they move it.
    let mut column = None;
    let mut position = None;
    let mut redefined = false;
    for member in members {
        match member {
            TableChange::RenameColumn { column: c, .. } => column = Some(c),
            TableChange::AlterColumn {
                to, position: p, ..
            } => {
                column = Some(to);
                redefined = true;
                position = p.as_ref().or(position);
            }
            _ => {
                return Err(refused(
                    "a column change that is not a rename or redefinition",
                ));
            }
        }
    }
    let column = column.ok_or_else(|| refused("a column without a change"))?;
    let renamed = column.name != original;
    let clause = if renamed && !redefined && supports(server, RENAME_COLUMN) {
        format!(
            "RENAME COLUMN {} TO {}",
            ident(original),
            ident(&column.name)
        )
    } else if renamed {
        format!(
            "CHANGE COLUMN {} {} {}{}",
            ident(original),
            ident(&column.name),
            definition(column, server),
            moved_to(position)?
        )
    } else {
        format!(
            "MODIFY COLUMN {} {}{}",
            ident(original),
            definition(column, server),
            moved_to(position)?
        )
    };
    Ok(clause)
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
    // The index of the first change the next statement carries out.
    let mut first = 0u32;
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
        // One statement per change or group: its members are consecutive.
        let count = u32::try_from(ran.len()).unwrap_or(u32::MAX);
        if let Some(statement) = out.last_mut() {
            statement.changes = (first..first.saturating_add(count)).collect();
        }
        first = first.saturating_add(count);
        for change in ran {
            tables.apply(change);
        }
    }
    Ok(out)
}
