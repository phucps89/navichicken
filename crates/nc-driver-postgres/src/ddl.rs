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
//!   table could meet the index (see [`Alter::later_meets_index`]);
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
//! `standard_conforming_strings` on, as `load_model` reads it.

use nc_core::ddl::{DdlFailure, DdlOptions, DdlStatement, Impact, explain};
use nc_core::model::{
    Column, ColumnDefault, ColumnPosition, ElementId, FkAction, ForeignKey, IdentityKind, Index,
    PrimaryKey, SchemaChange, SchemaDiff, Table, TableChange, TableOption, ValidationIssue,
};
use nc_core::{NcError, NcResult, SqlDialect, TableRef, codes};

use crate::dialect::{PgDialect, string_literal};
use crate::model::normalize_pg_type;

// ------------------------------------------------------- session, errors

/// What the apply session runs first: the lock and statement timeouts, then
/// the output settings `load_model` reads under, so that a default or an
/// expression written back from the model means what it meant when read.
/// `search_path` stays as the connection gives it, as in `load_model`.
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

fn ident(name: &str) -> String {
    PgDialect.quote_ident(name)
}

fn qualified(t: &TableRef) -> String {
    PgDialect.qualified(t)
}

/// A relation in `table`'s schema (an index).
fn sibling(table: &TableRef, name: &str) -> String {
    qualified(&TableRef {
        name: name.to_owned(),
        ..table.clone()
    })
}

fn idents(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|n| ident(n)).collect();
    quoted.join(", ")
}

fn same_table(a: &TableRef, b: &TableRef) -> bool {
    a.schema == b.schema && a.name == b.name
}

fn default_sql(d: &ColumnDefault) -> String {
    match d {
        ColumnDefault::Literal { value } => string_literal(value),
        ColumnDefault::Expression { sql } => format!("({sql})"),
    }
}

fn fk_action(a: FkAction) -> &'static str {
    match a {
        FkAction::NoAction => "NO ACTION",
        FkAction::Restrict => "RESTRICT",
        FkAction::Cascade => "CASCADE",
        FkAction::SetNull => "SET NULL",
        FkAction::SetDefault => "SET DEFAULT",
    }
}

/// The column's type, with its collation when the type takes one (a type
/// change writes it again: the column would take the new type's default
/// otherwise).
fn typed(c: &Column) -> String {
    let t = normalize_pg_type(&c.data_type);
    match &c.collation {
        Some(collation) if collatable(&t) => format!("{t} COLLATE {}", ident(collation)),
        _ => t,
    }
}

/// A column as `ADD COLUMN` and `CREATE TABLE` write it (its comment is a
/// statement of its own).
fn column_definition(c: &Column) -> String {
    let mut sql = format!("{} {}", ident(&c.name), typed(c));
    match c.identity {
        Some(IdentityKind::Always) => sql.push_str(" GENERATED ALWAYS AS IDENTITY"),
        Some(IdentityKind::ByDefault) => sql.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
        None => {}
    }
    if let Some(g) = &c.generated {
        sql.push_str(&format!(" GENERATED ALWAYS AS ({}) STORED", g.expression));
    }
    if !c.nullable {
        sql.push_str(" NOT NULL");
    }
    if let Some(d) = &c.default {
        sql.push_str(" DEFAULT ");
        sql.push_str(&default_sql(d));
    }
    sql
}

fn method(index: &Index) -> String {
    index
        .method
        .as_deref()
        .unwrap_or("btree")
        .to_ascii_lowercase()
}

/// The access methods of a stock server.
const METHODS: [&str; 6] = ["btree", "hash", "gist", "gin", "spgist", "brin"];

fn create_index(table: &TableRef, index: &Index, concurrently: bool) -> String {
    let parts: Vec<String> = index
        .parts
        .iter()
        .map(|p| {
            let key = match (&p.column, &p.expression) {
                (Some(column), _) => ident(column),
                (None, expression) => format!("({})", expression.as_deref().unwrap_or_default()),
            };
            if p.descending {
                format!("{key} DESC")
            } else {
                key
            }
        })
        .collect();
    let mut sql = format!(
        "CREATE {}INDEX {}{} ON {} USING {} ({})",
        if index.unique { "UNIQUE " } else { "" },
        if concurrently { "CONCURRENTLY " } else { "" },
        ident(&index.name),
        qualified(table),
        method(index),
        parts.join(", ")
    );
    if let Some(predicate) = &index.predicate {
        sql.push_str(&format!(" WHERE ({predicate})"));
    }
    sql
}

/// `CONSTRAINT "x" UNIQUE ("a", ..)` of an index that backs a constraint.
fn unique_constraint(index: &Index) -> String {
    let columns: Vec<String> = index
        .parts
        .iter()
        .filter_map(|p| p.column.clone())
        .collect();
    format!(
        "CONSTRAINT {} UNIQUE ({})",
        ident(&index.name),
        idents(&columns)
    )
}

fn primary_key_clause(key: &PrimaryKey) -> String {
    let columns = idents(&key.columns);
    match &key.name {
        Some(name) => format!("CONSTRAINT {} PRIMARY KEY ({columns})", ident(name)),
        None => format!("PRIMARY KEY ({columns})"),
    }
}

fn foreign_key_clause(fk: &ForeignKey) -> String {
    format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON DELETE {} ON UPDATE {}",
        ident(&fk.name),
        idents(&fk.columns),
        qualified(&fk.ref_table),
        idents(&fk.ref_columns),
        fk_action(fk.on_delete),
        fk_action(fk.on_update)
    )
}

/// `COMMENT ON <target> IS ..`: it takes a lock writers do not wait for
/// (`SHARE UPDATE EXCLUSIVE`, probed).
fn comment(target: String, text: Option<&String>, explain_key: &str) -> DdlStatement {
    let value = text.map_or_else(|| "NULL".to_owned(), |t| string_literal(t));
    DdlStatement::new(
        format!("COMMENT ON {target} IS {value}"),
        Impact::Instant,
        explain_key,
    )
}

fn column_comment(table: &TableRef, column: &str, text: Option<&String>) -> DdlStatement {
    let target = format!("COLUMN {}.{}", qualified(table), ident(column));
    comment(target, text, explain::PG_COLUMN_COMMENT).param("column", column)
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

/// One change of an existing table.
struct Alter<'a> {
    table: &'a TableRef,
    /// The table as the earlier changes leave it; `None` when the diff does
    /// not hold it.
    state: Option<&'a State>,
    /// `has_rows != Some(false)`.
    rows: bool,
    /// The changes after this one.
    later: &'a [SchemaChange],
    /// Tables that got a unique index built outside the transaction.
    built_later: &'a mut Vec<TableRef>,
}

impl Alter<'_> {
    fn alter(&self, clause: &str) -> String {
        format!("ALTER TABLE {} {clause}", qualified(self.table))
    }

    fn partitioned(&self) -> bool {
        self.state.is_some_and(State::partitioned)
    }

    fn change(&mut self, change: &TableChange, out: &mut Out) -> NcResult<()> {
        match change {
            TableChange::AddColumn { column, .. } => self.add_column(column, out),
            TableChange::DropColumn { column } => out.push(
                DdlStatement::new(
                    self.alter(&format!("DROP COLUMN {}", ident(&column.name))),
                    Impact::Instant,
                    explain::PG_DROP_COLUMN,
                )
                .data_loss()
                .param("column", &column.name),
            ),
            TableChange::RenameColumn { from, column } => out.push(
                DdlStatement::new(
                    self.alter(&format!(
                        "RENAME COLUMN {} TO {}",
                        ident(from),
                        ident(&column.name)
                    )),
                    Impact::Instant,
                    explain::PG_RENAME_COLUMN,
                )
                .param("from", from)
                .param("column", &column.name),
            ),
            TableChange::AlterColumn { from, to, .. } => self.alter_column(from, to, out),
            TableChange::AddPrimaryKey { key } => self.add_primary_key(key, out),
            TableChange::DropPrimaryKey { key } => self.drop_primary_key(key, out)?,
            TableChange::ReplacePrimaryKey { from, to } => {
                self.drop_primary_key(from, out)?;
                self.add_primary_key(to, out);
            }
            TableChange::AddIndex { index } => self.add_index(index, out),
            TableChange::DropIndex { index } => self.drop_index(index, out),
            TableChange::RenameIndex { from, index } => out.push(
                DdlStatement::new(
                    format!(
                        "ALTER INDEX {} RENAME TO {}",
                        sibling(self.table, from),
                        ident(&index.name)
                    ),
                    Impact::Instant,
                    explain::PG_RENAME_INDEX,
                )
                .param("from", from)
                .param("index", &index.name),
            ),
            TableChange::AddForeignKey { fk } => self.add_constraint(
                &fk.name,
                foreign_key_clause(fk),
                Constraint::ForeignKey(&fk.ref_table),
                out,
            ),
            TableChange::DropForeignKey { fk } => out.push(
                self.drop_constraint(&fk.name, explain::PG_DROP_FOREIGN_KEY)
                    .param("foreign_key", &fk.name),
            ),
            TableChange::AddCheck { check } => self.add_constraint(
                &check.name,
                format!(
                    "CONSTRAINT {} CHECK ({})",
                    ident(&check.name),
                    check.expression
                ),
                Constraint::Check,
                out,
            ),
            TableChange::DropCheck { check } => out.push(
                self.drop_constraint(&check.name, explain::PG_DROP_CHECK)
                    .param("check", &check.name),
            ),
            TableChange::SetOption { option } => self.set_option(option, out)?,
            TableChange::ConvertCharset { .. } => return Err(refused("a character set change")),
        }
        Ok(())
    }

    /// `Rewrite` when every row gets its own value: an identity, a stored
    /// generated column, a default that may differ from row to row, or a
    /// type that is not built in (a domain with a constraint checks every
    /// row, probed even without a default). Otherwise the value is stored
    /// once (`Instant`).
    fn add_column(&self, c: &Column, out: &mut Out) {
        let volatile =
            matches!(&c.default, Some(ColumnDefault::Expression { sql }) if may_be_volatile(sql));
        let rewrites =
            c.identity.is_some() || c.generated.is_some() || volatile || !is_builtin(&c.data_type);
        let sql = self.alter(&format!("ADD COLUMN {}", column_definition(c)));
        let statement = if rewrites {
            DdlStatement::new(sql, Impact::Rewrite, explain::PG_ADD_COLUMN_REWRITE).requires_lock()
        } else {
            DdlStatement::new(sql, Impact::Instant, explain::PG_ADD_COLUMN)
        };
        out.push(statement.param("column", &c.name));
        if c.comment.is_some() {
            out.push(column_comment(self.table, &c.name, c.comment.as_ref()));
        }
    }

    /// One statement per attribute, in this order: the old default goes
    /// before a type change (it may not cast to the new type, probed) and is
    /// set again after it; then identity, type, nullability, default,
    /// identity kind (`SET GENERATED`, which keeps the sequence) and comment.
    fn alter_column(&self, from: &Column, to: &Column, out: &mut Out) {
        let name = &to.name;
        let column = |clause: &str| self.alter(&format!("ALTER COLUMN {} {clause}", ident(name)));
        let statement = |clause: &str, impact, key: &str| {
            DdlStatement::new(column(clause), impact, key).param("column", name)
        };
        let retyped = is_retyped(from, to);
        if retyped && from.default.is_some() {
            out.push(statement(
                "DROP DEFAULT",
                Impact::Instant,
                explain::PG_COLUMN_DEFAULT,
            ));
        }
        if from.identity.is_some() && to.identity.is_none() {
            out.push(statement(
                "DROP IDENTITY",
                Impact::Instant,
                explain::PG_DROP_IDENTITY,
            ));
        }
        if retyped {
            out.push(self.retype(from, to));
        }
        if from.nullable != to.nullable {
            out.push(if to.nullable {
                statement(
                    "DROP NOT NULL",
                    Impact::Instant,
                    explain::PG_COLUMN_NULLABLE,
                )
            } else {
                // Every row is read under ACCESS EXCLUSIVE (probed).
                statement("SET NOT NULL", Impact::Locking, explain::PG_COLUMN_NOT_NULL)
                    .requires_lock()
                    .data_loss()
            });
        }
        if (retyped && to.default.is_some()) || (!retyped && from.default != to.default) {
            let clause = match &to.default {
                Some(d) => format!("SET DEFAULT {}", default_sql(d)),
                None => "DROP DEFAULT".to_owned(),
            };
            out.push(statement(
                &clause,
                Impact::Instant,
                explain::PG_COLUMN_DEFAULT,
            ));
        }
        if let (Some(_), Some(kind)) = (from.identity, to.identity)
            && from.identity != to.identity
        {
            let clause = match kind {
                IdentityKind::Always => "SET GENERATED ALWAYS",
                IdentityKind::ByDefault => "SET GENERATED BY DEFAULT",
            };
            out.push(statement(
                clause,
                Impact::Instant,
                explain::PG_COLUMN_IDENTITY,
            ));
        }
        if from.comment != to.comment {
            out.push(column_comment(self.table, name, to.comment.as_ref()));
        }
    }

    /// `ALTER COLUMN .. TYPE`. A change Postgres makes without touching the
    /// rows ([`relabels`]) has no `USING` and is `Instant`, or `Locking`
    /// when it must check or rebuild something ([`Alter::retype_rebuilds`]).
    /// Any other change is a `Rewrite` with `USING "c"::<type>`: the cast
    /// names the type exactly as the `TYPE` clause does, so both resolve to
    /// the same type whatever the `search_path`, and a cast is looked up by
    /// the two types, never by a function name.
    fn retype(&self, from: &Column, to: &Column) -> DdlStatement {
        let (old, new) = (
            normalize_pg_type(&from.data_type),
            normalize_pg_type(&to.data_type),
        );
        let (a, b) = (PgType::parse(&old), PgType::parse(&new));
        let column = ident(&to.name);
        let statement = if relabels(&a, &b) {
            let sql = self.alter(&format!("ALTER COLUMN {column} TYPE {}", typed(to)));
            if self.retype_rebuilds(&to.name, from.collation != to.collation) {
                DdlStatement::new(sql, Impact::Locking, explain::PG_COLUMN_TYPE_LOCKING)
                    .requires_lock()
            } else {
                DdlStatement::new(sql, Impact::Instant, explain::PG_COLUMN_TYPE)
            }
        } else {
            let sql = self.alter(&format!(
                "ALTER COLUMN {column} TYPE {} USING {column}::{new}",
                typed(to)
            ));
            let s = DdlStatement::new(sql, Impact::Rewrite, explain::PG_COLUMN_TYPE_REWRITE)
                .requires_lock();
            if keeps_values(&a, &b) {
                s
            } else {
                s.data_loss()
            }
        };
        statement
            .param("column", &to.name)
            .param("from", old)
            .param("to", new)
    }

    /// Whether a type change that keeps the stored values still reads the
    /// table while writers wait (probed): a check naming the column is
    /// checked again, an index whose expression or predicate names it is
    /// rebuilt, and so is an index on it when the collation changes or the
    /// table is partitioned. An exclusion constraint (not in the model) or a
    /// table the diff does not hold may hide any of these.
    fn retype_rebuilds(&self, column: &str, collation_changed: bool) -> bool {
        let Some(state) = self.state else {
            return true;
        };
        if state.has("exclusion") {
            return true;
        }
        let t = &state.table;
        let mentioned = |sql: &str| state.mentioned(column, sql);
        let keyed_rebuilt = collation_changed || state.partitioned();
        t.checks.iter().any(|c| mentioned(&c.expression))
            || t.indexes.iter().any(|i| {
                let expressions = i.parts.iter().filter_map(|p| p.expression.as_deref());
                let keyed = i.parts.iter().any(|p| p.column.as_deref() == Some(column));
                expressions.chain(i.predicate.as_deref()).any(mentioned) || (keyed && keyed_rebuilt)
            })
            || (keyed_rebuilt
                && t.primary_key
                    .iter()
                    .any(|pk| pk.columns.iter().any(|c| c == column)))
    }

    fn add_primary_key(&self, key: &PrimaryKey, out: &mut Out) {
        let sql = self.alter(&format!("ADD {}", primary_key_clause(key)));
        let statement = if self.rows {
            // Builds the index and reads every row under ACCESS EXCLUSIVE.
            DdlStatement::new(sql, Impact::Locking, explain::PG_ADD_PRIMARY_KEY).requires_lock()
        } else {
            DdlStatement::new(sql, Impact::Instant, explain::PG_ADD_PRIMARY_KEY_EMPTY)
        };
        out.push(statement.param("columns", key.columns.join(", ")));
    }

    fn drop_primary_key(&self, key: &PrimaryKey, out: &mut Out) -> NcResult<()> {
        let name = key
            .name
            .as_deref()
            .ok_or_else(|| refused("a primary key without a name"))?;
        out.push(
            self.drop_constraint(name, explain::PG_DROP_PRIMARY_KEY)
                .param("columns", key.columns.join(", ")),
        );
        Ok(())
    }

    fn drop_constraint(&self, name: &str, explain_key: &str) -> DdlStatement {
        let sql = self.alter(&format!("DROP CONSTRAINT {}", ident(name)));
        DdlStatement::new(sql, Impact::Instant, explain_key)
    }

    /// - Empty table: `CREATE [UNIQUE] INDEX` (or `ADD CONSTRAINT .. UNIQUE`),
    ///   `Instant`.
    /// - Partitioned table with rows: the same, `Locking` (no `CONCURRENTLY`
    ///   or `USING INDEX` there).
    /// - Otherwise `CREATE [UNIQUE] INDEX CONCURRENTLY` outside the
    ///   transaction, `InPlace`, then for a unique constraint `ADD
    ///   CONSTRAINT .. UNIQUE USING INDEX`, `Instant`; a failure of either
    ///   drops the index.
    fn add_index(&mut self, index: &Index, out: &mut Out) {
        let name = &index.name;
        let plain = || {
            if index.is_constraint {
                self.alter(&format!("ADD {}", unique_constraint(index)))
            } else {
                create_index(self.table, index, false)
            }
        };
        if !self.rows {
            out.push(
                DdlStatement::new(plain(), Impact::Instant, explain::PG_ADD_INDEX)
                    .param("index", name),
            );
        } else if self.partitioned() {
            out.push(
                DdlStatement::new(plain(), Impact::Locking, explain::PG_ADD_INDEX_LOCKING)
                    .requires_lock()
                    .param("index", name),
            );
        } else {
            let cleanup = format!(
                "DROP INDEX CONCURRENTLY IF EXISTS {}",
                sibling(self.table, name)
            );
            out.push(
                DdlStatement::new(
                    create_index(self.table, index, true),
                    Impact::InPlace,
                    explain::PG_ADD_INDEX_CONCURRENTLY,
                )
                .non_transactional()
                .param("index", name)
                .cleanup(&cleanup),
            );
            if index.is_constraint {
                let sql = self.alter(&format!(
                    "ADD CONSTRAINT {0} UNIQUE USING INDEX {0}",
                    ident(name)
                ));
                out.push(
                    DdlStatement::new(sql, Impact::Instant, explain::PG_ATTACH_UNIQUE)
                        .non_transactional()
                        .param("name", name)
                        .cleanup(cleanup),
                );
            }
            if index.unique {
                self.built_later.push(self.table.clone());
            }
        }
    }

    /// A unique constraint: `DROP CONSTRAINT`. Otherwise `DROP INDEX
    /// CONCURRENTLY` outside the transaction on a table with rows (`InPlace`;
    /// a failure after its first step leaves the index invalid, so the
    /// cleanup drops it), unless the table is partitioned (no `CONCURRENTLY`
    /// there) or a later change could meet the index: then `DROP INDEX` in
    /// the transaction, `Instant`.
    fn drop_index(&self, index: &Index, out: &mut Out) {
        let name = &index.name;
        let target = sibling(self.table, name);
        let statement = if index.is_constraint {
            self.drop_constraint(name, explain::PG_DROP_UNIQUE)
                .param("index", name)
        } else if self.rows && !self.partitioned() && !self.later_meets_index() {
            DdlStatement::new(
                format!("DROP INDEX CONCURRENTLY {target}"),
                Impact::InPlace,
                explain::PG_DROP_INDEX_CONCURRENTLY,
            )
            .non_transactional()
            .param("name", name)
            .cleanup(format!("DROP INDEX CONCURRENTLY IF EXISTS {target}"))
        } else {
            DdlStatement::new(
                format!("DROP INDEX {target}"),
                Impact::Instant,
                explain::PG_DROP_INDEX,
            )
            .param("index", name)
        };
        out.push(if index.unique {
            statement.data_loss()
        } else {
            statement
        });
    }

    /// Whether a later change of this table could meet an index dropped
    /// after the transaction: a dropped or retyped column (the index would
    /// go with it, or be rebuilt in vain), a renamed index or a new primary
    /// key (either may take its name).
    fn later_meets_index(&self) -> bool {
        self.later.iter().any(|c| match c {
            SchemaChange::AlterTable { table, change, .. } if same_table(table, self.table) => {
                match change {
                    TableChange::DropColumn { .. }
                    | TableChange::RenameIndex { .. }
                    | TableChange::AddPrimaryKey { .. }
                    | TableChange::ReplacePrimaryKey { .. } => true,
                    TableChange::AlterColumn { from, to, .. } => is_retyped(from, to),
                    _ => false,
                }
            }
            _ => false,
        })
    }

    /// A foreign key or check. Empty table: one statement, `Instant`. A
    /// partitioned table cannot take a `NOT VALID` foreign key (probed): one
    /// statement that reads every row while writers wait, `Locking`.
    /// Otherwise `ADD CONSTRAINT .. NOT VALID` (`Instant`), then `VALIDATE
    /// CONSTRAINT` after the transaction (`InPlace`; on failure the
    /// unvalidated constraint is dropped, F06). A foreign key to its own
    /// table after a unique index built concurrently runs after that index
    /// too.
    fn add_constraint(&self, name: &str, clause: String, kind: Constraint, out: &mut Out) {
        let add = self.alter(&format!("ADD {clause}"));
        let (one, not_valid, validate, locking) = match kind {
            Constraint::ForeignKey(_) => (
                explain::PG_ADD_FOREIGN_KEY,
                explain::PG_ADD_FOREIGN_KEY_NOT_VALID,
                explain::PG_VALIDATE_FOREIGN_KEY,
                explain::PG_ADD_FOREIGN_KEY_LOCKING,
            ),
            Constraint::Check => (
                explain::PG_ADD_CHECK,
                explain::PG_ADD_CHECK_NOT_VALID,
                explain::PG_VALIDATE_CHECK,
                explain::PG_ADD_CHECK,
            ),
        };
        let named = |s: DdlStatement| match kind {
            Constraint::ForeignKey(to) => s.param("foreign_key", name).param("table", &to.name),
            Constraint::Check => s.param("check", name),
        };
        let fk_on_partitions = matches!(kind, Constraint::ForeignKey(_)) && self.partitioned();
        if !self.rows {
            out.push(named(DdlStatement::new(add, Impact::Instant, one)));
        } else if fk_on_partitions {
            out.push(named(
                DdlStatement::new(add, Impact::Locking, locking).requires_lock(),
            ));
        } else {
            let drop = self.alter(&format!("DROP CONSTRAINT IF EXISTS {}", ident(name)));
            let mut first = named(DdlStatement::new(
                format!("{add} NOT VALID"),
                Impact::Instant,
                not_valid,
            ));
            let waits = matches!(kind, Constraint::ForeignKey(to) if same_table(to, self.table))
                && self.built_later.iter().any(|t| same_table(t, self.table));
            if waits {
                first = first.non_transactional().cleanup(&drop);
            }
            out.push(first);
            let sql = self.alter(&format!("VALIDATE CONSTRAINT {}", ident(name)));
            out.push(named(
                DdlStatement::new(sql, Impact::InPlace, validate)
                    .non_transactional()
                    .cleanup(drop),
            ));
        }
    }

    fn set_option(&self, option: &TableOption, out: &mut Out) -> NcResult<()> {
        match option {
            TableOption::Comment { comment: text } => {
                let target = format!("TABLE {}", qualified(self.table));
                out.push(
                    comment(target, text.as_ref(), explain::PG_TABLE_COMMENT)
                        .param("table", &self.table.name),
                );
            }
            TableOption::Tablespace { tablespace } => {
                let sql = self.alter(&format!("SET TABLESPACE {}", ident(tablespace)));
                // A partitioned table holds no rows: only the default of
                // its future partitions changes (probed).
                let statement = if self.partitioned() {
                    DdlStatement::new(sql, Impact::Instant, explain::PG_SET_TABLESPACE_PARTITIONED)
                } else {
                    DdlStatement::new(sql, Impact::Rewrite, explain::PG_SET_TABLESPACE)
                        .requires_lock()
                };
                out.push(statement.param("tablespace", tablespace));
            }
            _ => return Err(refused("a MySQL table option")),
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Constraint<'a> {
    /// To this table.
    ForeignKey(&'a TableRef),
    Check,
}

fn is_retyped(from: &Column, to: &Column) -> bool {
    normalize_pg_type(&from.data_type) != normalize_pg_type(&to.data_type)
        || from.collation != to.collation
}

// ---------------------------------------------------------- table state

/// A table as the changes before a statement leave it.
#[derive(Debug, Clone)]
struct State {
    table: Table,
    /// `(current, former)` names of the columns earlier changes renamed:
    /// checks and index expressions keep the names they were read with.
    former: Vec<(String, String)>,
}

impl State {
    fn partitioned(&self) -> bool {
        self.table.options.partition.is_some()
    }

    fn has(&self, entry: &str) -> bool {
        self.table.unsupported.iter().any(|u| u == entry)
    }

    fn column(&self, name: &str) -> Option<&Column> {
        self.table.columns.iter().find(|c| c.name == name)
    }

    /// Whether `sql` (read with the table) names `column`, under its name
    /// now or a former one, or the whole row.
    fn mentioned(&self, column: &str, sql: &str) -> bool {
        let mut names = vec![column];
        names.extend(
            self.former
                .iter()
                .filter(|(now, _)| now == column)
                .map(|(_, was)| was.as_str()),
        );
        mentions(sql, &names, &self.table.table.name)
    }

    fn apply(&mut self, change: &TableChange) {
        let t = &mut self.table;
        match change {
            TableChange::AddColumn { column, .. } => t.columns.push(column.clone()),
            TableChange::DropColumn { column } => t.columns.retain(|c| c.name != column.name),
            TableChange::RenameColumn { from, column } => {
                let rename = |n: &mut String| {
                    if n == from {
                        n.clone_from(&column.name);
                    }
                };
                t.columns.iter_mut().for_each(|c| rename(&mut c.name));
                for index in &mut t.indexes {
                    index
                        .parts
                        .iter_mut()
                        .filter_map(|p| p.column.as_mut())
                        .for_each(rename);
                }
                if let Some(pk) = &mut t.primary_key {
                    pk.columns.iter_mut().for_each(rename);
                }
                for fk in &mut t.foreign_keys {
                    fk.columns.iter_mut().for_each(rename);
                }
                self.former.iter_mut().for_each(|(now, _)| rename(now));
                self.former.push((column.name.clone(), from.clone()));
            }
            TableChange::AlterColumn { to, .. } => {
                if let Some(c) = t.columns.iter_mut().find(|c| c.name == to.name) {
                    *c = to.clone();
                }
            }
            TableChange::AddPrimaryKey { key } | TableChange::ReplacePrimaryKey { to: key, .. } => {
                t.primary_key = Some(key.clone());
            }
            TableChange::DropPrimaryKey { .. } => t.primary_key = None,
            TableChange::AddIndex { index } => t.indexes.push(index.clone()),
            TableChange::DropIndex { index } => t.indexes.retain(|i| i.name != index.name),
            TableChange::RenameIndex { from, index } => {
                for i in t.indexes.iter_mut().filter(|i| i.name == *from) {
                    i.name.clone_from(&index.name);
                }
            }
            TableChange::AddForeignKey { fk } => t.foreign_keys.push(fk.clone()),
            TableChange::DropForeignKey { fk } => t.foreign_keys.retain(|f| f.name != fk.name),
            TableChange::AddCheck { check } => t.checks.push(check.clone()),
            TableChange::DropCheck { check } => t.checks.retain(|c| c.name != check.name),
            TableChange::SetOption {
                option: TableOption::Comment { comment },
            } => t.options.comment.clone_from(comment),
            TableChange::SetOption {
                option: TableOption::Tablespace { tablespace },
            } => t.options.tablespace = Some(tablespace.clone()),
            TableChange::SetOption { .. } | TableChange::ConvertCharset { .. } => {}
        }
    }
}

/// The tables of a diff, followed through its changes.
struct Tables(Vec<State>);

impl Tables {
    fn of(diff: &SchemaDiff) -> Self {
        let states = diff.tables.iter().map(|t| State {
            table: t.clone(),
            former: Vec::new(),
        });
        Tables(states.collect())
    }

    fn get(&self, t: &TableRef) -> Option<&State> {
        self.0.iter().find(|s| same_table(&s.table.table, t))
    }

    fn apply(&mut self, change: &SchemaChange) {
        match change {
            SchemaChange::CreateTable { table } => self.0.push(State {
                table: table.clone(),
                former: Vec::new(),
            }),
            SchemaChange::DropTable { table } => {
                self.0.retain(|s| !same_table(&s.table.table, table))
            }
            SchemaChange::RenameTable { from, to } => {
                for s in self
                    .0
                    .iter_mut()
                    .filter(|s| same_table(&s.table.table, from))
                {
                    s.table.table.name.clone_from(to);
                }
            }
            SchemaChange::AlterTable { table, change, .. } => {
                for s in self
                    .0
                    .iter_mut()
                    .filter(|s| same_table(&s.table.table, table))
                {
                    s.apply(change);
                }
            }
        }
    }
}

// ------------------------------------------------------------ validation

/// Table entries that make the table read-only: its columns and keys belong
/// to a parent (a partition), or changes reach other tables (inheritance).
const READ_ONLY_TABLE: [&str; 2] = ["partition_of", "inheritance"];
/// Table entries a dropped column could take along without a word (an
/// exclusion constraint, a `NOT VALID` constraint, an invalid index, probed).
const DROP_GUARDED: [&str; 3] = ["exclusion", "not_valid", "invalid_index"];
/// Table entries a type change could change: an invalid index on the column
/// would be rebuilt, valid. (A retype keeps an exclusion constraint and a
/// `NOT VALID` one as they are, probed.)
const RETYPE_GUARDED: [&str; 1] = ["invalid_index"];
/// Postgres truncates longer names (`NAMEDATALEN - 1` bytes).
const MAX_NAME_BYTES: usize = 63;

/// What [`render`] refuses in `diff`, per element:
///
/// - `ddl.reorder_unsupported`: a column added anywhere but last, or moved.
/// - `ddl.invalid_type`: a type that is not one type and nothing more, or of
///   the `serial` family (`params.data_type`, so the UI suggests identity).
/// - `ddl.unsupported_attribute` (`params.column`, `params.attribute`), for
///   what would be lost or changed without a word:
///   - a column the diff writes out (added, created, retyped) with an entry
///     in `unsupported` (`storage`, `compression`, `collation_schema`), and
///     a retyped column's own entries;
///   - a table whose `unsupported` holds `partition_of` or `inheritance`
///     (any change; `params.column` and `params.table` are the table),
///     `exclusion`, `not_valid` or `invalid_index` (a dropped column),
///     `invalid_index` (a retyped column), or any entry for a created table;
///   - `not_valid`: a foreign key or check added in place of one the diff
///     drops by that name on a table with a `NOT VALID` constraint (it would
///     be validated, or lost when that fails);
///   - `generated` (a changed or virtual generated column, PG < 17 has no
///     `SET EXPRESSION`), `identity` (identity added to an existing column:
///     its sequence would start at 1 whatever the rows hold),
///     `nullability` (a nullable identity column, made NOT NULL by the
///     server), `auto_increment`, `charset`, `on_update` (MySQL only),
///     `default` / `expression` (text that would not stay inside its
///     parentheses), `name_length` (a name Postgres would truncate);
///   - keys: `primary_key_nullable` (a primary key over a nullable column,
///     which the server makes NOT NULL, as on MySQL), `index_type`,
///     `prefix_length`, `expression`, `unique_constraint` (a unique
///     constraint must be a plain ascending B-tree on columns), and an added
///     key's own `unsupported` entries (`params.column` is the element).
/// - `ddl.unknown_column` (`params.kind`, `params.name`, `params.column`):
///   a check, or an index expression or predicate, that names a column the
///   diff drops: the server would drop it with the column.
/// - `ddl.read_only_element` (`kind = options`): MySQL table options and a
///   created table's partitioning.
pub(crate) fn design_issues(diff: &SchemaDiff) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let mut tables = Tables::of(diff);
    for (i, change) in diff.changes.iter().enumerate() {
        match change {
            SchemaChange::CreateTable { table } => created_table_issues(table, &mut issues),
            SchemaChange::RenameTable { to, .. } => name_issue(None, to, &mut issues),
            SchemaChange::DropTable { .. } => {}
            SchemaChange::AlterTable { table, change, .. } => {
                let checks = Checks {
                    table,
                    state: tables.get(table),
                    earlier: &diff.changes[..i],
                };
                checks.change(change, &mut issues);
            }
        }
        tables.apply(change);
    }
    let mut unique: Vec<ValidationIssue> = Vec::new();
    for issue in issues {
        if !unique.contains(&issue) {
            unique.push(issue);
        }
    }
    unique
}

fn created_table_issues(table: &Table, issues: &mut Vec<ValidationIssue>) {
    for entry in &table.unsupported {
        issues.push(table_issue(&table.table, entry));
    }
    if table.options.partition.is_some() {
        issues.push(option_issue("partition"));
    }
    name_issue(None, &table.table.name, issues);
    for c in &table.columns {
        column_issues(c, issues);
    }
    if let Some(key) = &table.primary_key {
        primary_key_issues(
            key,
            |name| table.columns.iter().find(|c| c.name == name),
            issues,
        );
    }
    for index in &table.indexes {
        index_issues(index, issues);
    }
    for fk in &table.foreign_keys {
        element_issues(&fk.id, &fk.name, &fk.unsupported, "foreign_key", issues);
    }
    for check in &table.checks {
        check_issues(
            &check.id,
            &check.name,
            &check.expression,
            &check.unsupported,
            issues,
        );
    }
}

/// The checks of one change of an existing table.
struct Checks<'a> {
    table: &'a TableRef,
    state: Option<&'a State>,
    earlier: &'a [SchemaChange],
}

impl Checks<'_> {
    fn has(&self, entry: &str) -> bool {
        self.state.is_some_and(|s| s.has(entry))
    }

    /// Whether an earlier change drops a foreign key or check named `name`.
    fn replaces(&self, name: &str) -> bool {
        self.earlier.iter().any(|c| match c {
            SchemaChange::AlterTable { table, change, .. } if same_table(table, self.table) => {
                matches!(change,
                    TableChange::DropForeignKey { fk } if fk.name == name)
                    || matches!(change, TableChange::DropCheck { check } if check.name == name)
            }
            _ => false,
        })
    }

    fn change(&self, change: &TableChange, issues: &mut Vec<ValidationIssue>) {
        for entry in READ_ONLY_TABLE.into_iter().filter(|e| self.has(e)) {
            issues.push(table_issue(self.table, entry));
        }
        let guarded = |entries: &[&'static str]| {
            let found: Vec<&str> = entries.iter().copied().filter(|e| self.has(e)).collect();
            found
        };
        match change {
            TableChange::AddColumn { column, position } => {
                // `nc-diff` places each added column after the one before it
                // in the draft: appended when that one is last by then.
                let last = self.state.and_then(|s| s.table.columns.last());
                let appended = match position {
                    ColumnPosition::Last => true,
                    ColumnPosition::After { column: c } => last.is_some_and(|l| l.name == *c),
                    ColumnPosition::First => false,
                };
                if !appended {
                    issues.push(issue(
                        Some(&column.id),
                        None,
                        codes::DDL_REORDER_UNSUPPORTED,
                        &[],
                    ));
                }
                column_issues(column, issues);
            }
            TableChange::DropColumn { column } => {
                for entry in guarded(&DROP_GUARDED) {
                    issues.push(attribute_issue(column, None, entry));
                }
                if let Some(state) = self.state {
                    self.dependents(state, &column.name, issues);
                }
            }
            TableChange::RenameColumn { column, .. } => {
                name_issue(Some(&column.id), &column.name, issues);
            }
            TableChange::AlterColumn { from, to, position } => {
                if position.is_some() {
                    issues.push(issue(
                        Some(&to.id),
                        None,
                        codes::DDL_REORDER_UNSUPPORTED,
                        &[],
                    ));
                }
                if from.generated != to.generated {
                    issues.push(attribute_issue(to, Some("expression"), "generated"));
                }
                if from.identity.is_none() && to.identity.is_some() {
                    issues.push(attribute_issue(to, None, "identity"));
                }
                if is_retyped(from, to) {
                    let forgotten = from
                        .unsupported
                        .iter()
                        .filter(|a| !to.unsupported.contains(a));
                    for entry in to.unsupported.iter().chain(forgotten) {
                        issues.push(attribute_issue(to, None, entry));
                    }
                    for entry in guarded(&RETYPE_GUARDED) {
                        issues.push(attribute_issue(to, None, entry));
                    }
                    type_issue(to, issues);
                }
                attribute_issues(to, issues);
            }
            TableChange::AddPrimaryKey { key } | TableChange::ReplacePrimaryKey { to: key, .. } => {
                let column = |name: &str| self.state.and_then(|s| s.column(name));
                primary_key_issues(key, column, issues);
            }
            TableChange::AddIndex { index } => index_issues(index, issues),
            TableChange::RenameIndex { index, .. } => {
                name_issue(Some(&index.id), &index.name, issues)
            }
            TableChange::AddForeignKey { fk } => {
                element_issues(&fk.id, &fk.name, &fk.unsupported, "foreign_key", issues);
                if self.has("not_valid") && self.replaces(&fk.name) {
                    issues.push(key_issue(
                        &fk.id,
                        &fk.name,
                        "not_valid",
                        ("foreign_key", &fk.name),
                    ));
                }
            }
            TableChange::AddCheck { check } => {
                check_issues(
                    &check.id,
                    &check.name,
                    &check.expression,
                    &check.unsupported,
                    issues,
                );
                if self.has("not_valid") && self.replaces(&check.name) {
                    issues.push(key_issue(
                        &check.id,
                        &check.name,
                        "not_valid",
                        ("check", &check.name),
                    ));
                }
            }
            TableChange::SetOption { option } => match option {
                TableOption::Engine { .. } => issues.push(option_issue("engine")),
                TableOption::DefaultCharset { .. } => issues.push(option_issue("charset")),
                TableOption::AutoIncrement { .. } => issues.push(option_issue("auto_increment")),
                TableOption::Comment { .. } | TableOption::Tablespace { .. } => {}
            },
            TableChange::ConvertCharset { .. } => issues.push(option_issue("charset")),
            TableChange::DropPrimaryKey { .. }
            | TableChange::DropIndex { .. }
            | TableChange::DropForeignKey { .. }
            | TableChange::DropCheck { .. } => {}
        }
    }

    /// The checks and index expressions or predicates that name a dropped
    /// column (the server drops them with it, probed).
    fn dependents(&self, state: &State, column: &str, issues: &mut Vec<ValidationIssue>) {
        let unknown = |id: &ElementId, kind: &str, name: &str| {
            let params = [("kind", kind), ("name", name), ("column", column)];
            issue(Some(id), None, codes::DDL_UNKNOWN_COLUMN, &params)
        };
        for check in &state.table.checks {
            if state.mentioned(column, &check.expression) {
                issues.push(unknown(&check.id, "check", &check.name));
            }
        }
        for index in &state.table.indexes {
            let texts = index.parts.iter().filter_map(|p| p.expression.as_deref());
            if texts
                .chain(index.predicate.as_deref())
                .any(|sql| state.mentioned(column, sql))
            {
                issues.push(unknown(&index.id, "index", &index.name));
            }
        }
    }
}

/// A column the diff writes out whole.
fn column_issues(c: &Column, issues: &mut Vec<ValidationIssue>) {
    type_issue(c, issues);
    for entry in &c.unsupported {
        issues.push(attribute_issue(c, None, entry));
    }
    attribute_issues(c, issues);
}

/// What any column the diff touches must not have.
fn attribute_issues(c: &Column, issues: &mut Vec<ValidationIssue>) {
    let flags = [
        (c.auto_increment, "auto_increment"),
        (c.charset.is_some(), "charset"),
        (c.on_update.is_some(), "on_update"),
        (c.identity.is_some() && c.nullable, "nullability"),
    ];
    for (_, attribute) in flags.into_iter().filter(|(on, _)| *on) {
        issues.push(attribute_issue(c, None, attribute));
    }
    if let Some(g) = &c.generated
        && (!g.stored || !fits(&g.expression))
    {
        issues.push(attribute_issue(c, Some("expression"), "generated"));
    }
    if let Some(ColumnDefault::Expression { sql }) = &c.default
        && !fits(sql)
    {
        issues.push(attribute_issue(c, Some("default"), "default"));
    }
    name_issue(Some(&c.id), &c.name, issues);
}

fn type_issue(c: &Column, issues: &mut Vec<ValidationIssue>) {
    let t = normalize_pg_type(&c.data_type);
    if !is_type(&t) || is_serial(&c.data_type) {
        let params = [
            ("column", c.name.as_str()),
            ("data_type", c.data_type.as_str()),
        ];
        issues.push(issue(
            Some(&c.id),
            Some("data_type"),
            codes::DDL_INVALID_TYPE,
            &params,
        ));
    }
}

fn primary_key_issues<'a>(
    key: &PrimaryKey,
    column: impl Fn(&str) -> Option<&'a Column>,
    issues: &mut Vec<ValidationIssue>,
) {
    let name = key.name.as_deref().unwrap_or("PRIMARY");
    element_issues(&key.id, name, &key.unsupported, "primary_key", issues);
    for c in key
        .columns
        .iter()
        .filter_map(|n| column(n))
        .filter(|c| c.nullable)
    {
        issues.push(attribute_issue(c, None, "primary_key_nullable"));
    }
}

fn index_issues(index: &Index, issues: &mut Vec<ValidationIssue>) {
    let named = ("index", index.name.as_str());
    let mut push = |column: &str, attribute: &str| {
        issues.push(key_issue(&index.id, column, attribute, named));
    };
    let method = method(index);
    if !METHODS.contains(&method.as_str()) {
        push(&index.name, "index_type");
    }
    for part in &index.parts {
        let column = part.column.as_deref().unwrap_or(&index.name);
        if part.length.is_some() {
            push(column, "prefix_length");
        }
        let expression_fits = part.expression.as_deref().is_some_and(fits);
        if part.column.is_none() && !expression_fits {
            push(column, "expression");
        }
    }
    if index.predicate.as_deref().is_some_and(|p| !fits(p)) {
        push(&index.name, "expression");
    }
    let constraint_shape = index.unique
        && method == "btree"
        && index.predicate.is_none()
        && index
            .parts
            .iter()
            .all(|p| p.column.is_some() && !p.descending);
    if index.is_constraint && !constraint_shape {
        push(&index.name, "unique_constraint");
    }
    element_issues(&index.id, &index.name, &index.unsupported, "index", issues);
}

fn check_issues(
    id: &ElementId,
    name: &str,
    expression: &str,
    unsupported: &[String],
    issues: &mut Vec<ValidationIssue>,
) {
    if !fits(expression) {
        issues.push(key_issue(id, name, "expression", ("check", name)));
    }
    element_issues(id, name, unsupported, "check", issues);
}

/// An added key's own `unsupported` entries and its name.
fn element_issues(
    id: &ElementId,
    name: &str,
    unsupported: &[String],
    kind: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    for entry in unsupported {
        issues.push(key_issue(id, name, entry, (kind, name)));
    }
    name_issue(Some(id), name, issues);
}

fn name_issue(element: Option<&ElementId>, name: &str, issues: &mut Vec<ValidationIssue>) {
    if name.len() > MAX_NAME_BYTES {
        let params = [("column", name), ("attribute", "name_length")];
        issues.push(issue(
            element,
            Some("name"),
            codes::DDL_UNSUPPORTED_ATTRIBUTE,
            &params,
        ));
    }
}

fn issue(
    element: Option<&ElementId>,
    field: Option<&str>,
    code: &str,
    params: &[(&str, &str)],
) -> ValidationIssue {
    ValidationIssue {
        element: element.cloned(),
        field: field.map(str::to_owned),
        code: code.to_owned(),
        params: params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

fn attribute_issue(c: &Column, field: Option<&str>, attribute: &str) -> ValidationIssue {
    let params = [("column", c.name.as_str()), ("attribute", attribute)];
    issue(
        Some(&c.id),
        field,
        codes::DDL_UNSUPPORTED_ATTRIBUTE,
        &params,
    )
}

/// `ddl.unsupported_attribute` of a key or check; `column` is the column at
/// fault or the element's name, `named` names the element.
fn key_issue(
    element: &ElementId,
    column: &str,
    attribute: &str,
    named: (&str, &str),
) -> ValidationIssue {
    let params = [("column", column), ("attribute", attribute), named];
    issue(
        Some(element),
        None,
        codes::DDL_UNSUPPORTED_ATTRIBUTE,
        &params,
    )
}

fn table_issue(table: &TableRef, entry: &str) -> ValidationIssue {
    let name = table.name.as_str();
    let params = [("column", name), ("attribute", entry), ("table", name)];
    issue(None, None, codes::DDL_UNSUPPORTED_ATTRIBUTE, &params)
}

fn option_issue(name: &str) -> ValidationIssue {
    let params = [("kind", "options"), ("name", name)];
    issue(None, Some("option"), codes::DDL_READ_ONLY_ELEMENT, &params)
}

// ----------------------------------------------------------- expressions

/// A token of an expression, as far as the checks here need one.
#[derive(Debug, Clone, PartialEq)]
enum Token {
    /// An unquoted name or keyword, as written.
    Word(String),
    /// A double-quoted name, unescaped.
    Quoted(String),
    Punct(char),
    /// A string, number or other constant.
    Constant,
}

/// The tokens of `sql`, or `None` when it would not stay inside one pair of
/// parentheses: a comment (it would hide the closing one), a `;`, an
/// unclosed string, quoted name or dollar quote, or parentheses that do not
/// balance. `E'..'` strings take backslash escapes, other strings do not
/// (`standard_conforming_strings` on).
fn tokens(sql: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = sql.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(c) = at(i) {
        match c {
            c if c.is_whitespace() => i += 1,
            '-' if at(i + 1) == Some('-') => return None,
            '/' if at(i + 1) == Some('*') => return None,
            ';' => return None,
            '\'' => {
                i = string_end(&chars, i + 1, false)?;
                out.push(Token::Constant);
            }
            '"' => {
                let mut name = String::new();
                i += 1;
                loop {
                    match at(i)? {
                        '"' if at(i + 1) == Some('"') => {
                            name.push('"');
                            i += 2;
                        }
                        '"' => break,
                        ch => {
                            name.push(ch);
                            i += 1;
                        }
                    }
                }
                i += 1;
                out.push(Token::Quoted(name));
            }
            '$' if !at(i + 1).is_some_and(|c| c.is_ascii_digit()) => {
                let mut end = i + 1;
                while at(end).is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    end += 1;
                }
                if at(end) != Some('$') {
                    return None;
                }
                let tag: Vec<char> = chars[i..=end].to_vec();
                let body = end + 1;
                let close = (body..chars.len()).find(|&j| chars[j..].starts_with(&tag))?;
                i = close + tag.len();
                out.push(Token::Constant);
            }
            '(' => {
                depth += 1;
                out.push(Token::Punct('('));
                i += 1;
            }
            ')' => {
                depth = depth.checked_sub(1)?;
                out.push(Token::Punct(')'));
                i += 1;
            }
            c if c.is_ascii_digit() => {
                while at(i).is_some_and(|c| c.is_alphanumeric() || c == '.' || c == '_') {
                    i += 1;
                }
                out.push(Token::Constant);
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while at(i).is_some_and(is_word) {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                if at(i) == Some('\'') {
                    // E'..', B'..', X'..', N'..'.
                    i = string_end(&chars, i + 1, word.eq_ignore_ascii_case("e"))?;
                    out.push(Token::Constant);
                } else {
                    out.push(Token::Word(word));
                }
            }
            c => {
                out.push(Token::Punct(c));
                i += 1;
            }
        }
    }
    (depth == 0).then_some(out)
}

/// The index after the quote that closes a string whose body starts at `i`.
fn string_end(chars: &[char], mut i: usize, escapes: bool) -> Option<usize> {
    loop {
        match *chars.get(i)? {
            '\\' if escapes => i += 2,
            '\'' if chars.get(i + 1) == Some(&'\'') => i += 2,
            '\'' => return Some(i + 1),
            _ => i += 1,
        }
    }
}

/// Whether `sql` stays one expression inside the parentheses it is written
/// in.
fn fits(sql: &str) -> bool {
    tokens(sql).is_some()
}

/// Whether `sql` names one of `names` (unquoted, as Postgres folds ASCII
/// letters, or quoted) or `table` (a whole-row reference). Text that does
/// not read as an expression counts as naming everything.
fn mentions(sql: &str, names: &[&str], table: &str) -> bool {
    let Some(tokens) = tokens(sql) else {
        return true;
    };
    tokens.iter().any(|t| match t {
        Token::Word(w) => {
            let w = w.to_ascii_lowercase();
            names.contains(&w.as_str()) || w == table
        }
        Token::Quoted(q) => names.contains(&q.as_str()) || q == table,
        _ => false,
    })
}

/// Calls whose value does not change from row to row within a statement
/// (immutable or stable functions), which an added column's default may
/// use without a rewrite: Postgres stores the value once (probed: `now()`
/// is instant, `random()` rewrites). Also the SQL forms written like calls
/// and the type names a cast writes with a modifier (`numeric(10,2)`).
const STABLE_CALLS: &[&str] = &[
    "now",
    "transaction_timestamp",
    "statement_timestamp",
    "current_timestamp",
    "current_time",
    "localtime",
    "localtimestamp",
    "date_trunc",
    "date_part",
    "extract",
    "make_date",
    "make_time",
    "make_timestamp",
    "make_timestamptz",
    "make_interval",
    "to_char",
    "to_date",
    "to_timestamp",
    "to_number",
    "timezone",
    "lower",
    "upper",
    "btrim",
    "ltrim",
    "rtrim",
    "trim",
    "substring",
    "substr",
    "replace",
    "concat",
    "length",
    "lpad",
    "rpad",
    "abs",
    "round",
    "floor",
    "ceil",
    "ceiling",
    "trunc",
    "coalesce",
    "nullif",
    "greatest",
    "least",
    "cast",
    "row",
    "jsonb_build_object",
    "json_build_object",
    "jsonb_build_array",
    "json_build_array",
    "numeric",
    "decimal",
    "varchar",
    "char",
    "character",
    "varying",
    "bpchar",
    "bit",
    "varbit",
    "timestamp",
    "timestamptz",
    "time",
    "timetz",
    "interval",
    "float",
];

/// Whether a default may call a function not known to be stable
/// ([`STABLE_CALLS`]): `nextval`, `random`, `gen_random_uuid`, any user
/// function or one named with a schema other than `pg_catalog`.
fn may_be_volatile(sql: &str) -> bool {
    let Some(tokens) = tokens(sql) else {
        return true;
    };
    let stable = |name: &str| STABLE_CALLS.contains(&name);
    (0..tokens.len().saturating_sub(1)).any(|k| {
        if tokens[k + 1] != Token::Punct('(') {
            return false;
        }
        let name = match &tokens[k] {
            Token::Word(w) => w.to_ascii_lowercase(),
            Token::Quoted(q) => q.clone(),
            _ => return false,
        };
        let schema = k
            .checked_sub(2)
            .filter(|&j| tokens[j + 1] == Token::Punct('.'))
            .map(|j| &tokens[j]);
        match schema {
            None => !stable(&name),
            Some(Token::Word(s)) if s.eq_ignore_ascii_case("pg_catalog") => !stable(&name),
            Some(_) => true,
        }
    })
}

// ----------------------------------------------------------------- types

/// A normalized type, split: `character varying(10)[]` is the base
/// `character varying`, the modifiers `[10]` and an array.
#[derive(Debug, PartialEq)]
struct PgType {
    base: String,
    mods: Vec<u32>,
    array: bool,
}

impl PgType {
    fn parse(t: &str) -> PgType {
        let mut s = t.trim();
        let mut array = false;
        while let Some(rest) = s.strip_suffix("[]") {
            s = rest.trim_end();
            array = true;
        }
        let mut base = s.to_owned();
        let mut mods = Vec::new();
        if let Some((open, close)) = paren_group(s) {
            let numbers: Option<Vec<u32>> = s[open + 1..close]
                .split(',')
                .map(|m| m.trim().parse().ok())
                .collect();
            if let Some(numbers) = numbers {
                mods = numbers;
                base = format!("{} {}", &s[..open], &s[close + 1..]);
            }
        }
        PgType {
            base: base.split_whitespace().collect::<Vec<_>>().join(" "),
            mods,
            array,
        }
    }

    /// Fractional-second digits (6 when unset).
    fn precision(&self) -> u32 {
        self.mods.first().copied().unwrap_or(6)
    }
}

/// Byte offsets of the first `(` outside double quotes and of the `)` after
/// it.
fn paren_group(s: &str) -> Option<(usize, usize)> {
    let mut quoted = false;
    let mut open = None;
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted && open.is_none() => open = Some(i),
            ')' if !quoted => return open.map(|o| (o, i)),
            _ => {}
        }
    }
    None
}

/// Built-in names of several words, as `format_type` prints them.
const MULTI_WORD_TYPES: &[&str] = &[
    "character varying",
    "bit varying",
    "double precision",
    "timestamp without time zone",
    "timestamp with time zone",
    "time without time zone",
    "time with time zone",
];

const INTERVAL_FIELDS: &[&str] = &[
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "year to month",
    "day to hour",
    "day to minute",
    "day to second",
    "hour to minute",
    "hour to second",
    "minute to second",
];

/// Built-in types without constraints of their own, by base name.
const BUILT_IN_TYPES: &[&str] = &[
    "smallint",
    "integer",
    "bigint",
    "numeric",
    "real",
    "double precision",
    "boolean",
    "text",
    "character varying",
    "character",
    "bpchar",
    "\"char\"",
    "name",
    "bytea",
    "date",
    "time without time zone",
    "time with time zone",
    "timestamp without time zone",
    "timestamp with time zone",
    "interval",
    "uuid",
    "json",
    "jsonb",
    "xml",
    "inet",
    "cidr",
    "macaddr",
    "macaddr8",
    "money",
    "bit",
    "bit varying",
    "point",
    "line",
    "lseg",
    "box",
    "path",
    "polygon",
    "circle",
    "tsvector",
    "tsquery",
    "oid",
    "int4range",
    "int8range",
    "numrange",
    "tsrange",
    "tstzrange",
    "daterange",
    "pg_lsn",
];

const SERIAL_TYPES: [&str; 6] = [
    "serial",
    "serial4",
    "bigserial",
    "serial8",
    "smallserial",
    "serial2",
];

/// Whether `t` (normalized) is one type and nothing more, so that it cannot
/// carry a clause into the statement: one name, possibly schema-qualified
/// or quoted, or a built-in name of several words; at most one list of
/// numbers as modifiers; array brackets.
fn is_type(t: &str) -> bool {
    let parsed = PgType::parse(t);
    let base = parsed.base.as_str();
    let interval = base
        .strip_prefix("interval ")
        .is_some_and(|fields| INTERVAL_FIELDS.contains(&fields));
    MULTI_WORD_TYPES.contains(&base) || interval || is_name_chain(base)
}

/// `name(.name)*`, each bare or double-quoted.
fn is_name_chain(s: &str) -> bool {
    let mut rest = s;
    loop {
        let after = if let Some(quoted) = rest.strip_prefix('"') {
            let mut end = None;
            let mut chars = quoted.char_indices().peekable();
            while let Some((i, c)) = chars.next() {
                if c == '"' {
                    if chars.peek().is_some_and(|(_, n)| *n == '"') {
                        chars.next();
                    } else {
                        end = Some(i);
                        break;
                    }
                }
            }
            match end {
                Some(0) | None => return false,
                Some(i) if quoted[..i].contains('\0') => return false,
                Some(i) => &quoted[i + 1..],
            }
        } else {
            let len = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                .unwrap_or(rest.len());
            let first = rest.chars().next();
            if len == 0 || first.is_some_and(|c| c.is_ascii_digit() || c == '$') {
                return false;
            }
            &rest[len..]
        };
        match after.strip_prefix('.') {
            Some(next) => rest = next,
            None => return after.is_empty(),
        }
    }
}

/// `serial` and its kin, as typed (`normalize_pg_type` reads them as the
/// integer type underneath).
fn is_serial(t: &str) -> bool {
    let parsed = PgType::parse(t);
    !parsed.array && SERIAL_TYPES.contains(&parsed.base.to_ascii_lowercase().as_str())
}

fn is_builtin(t: &str) -> bool {
    let base = PgType::parse(&normalize_pg_type(t)).base;
    BUILT_IN_TYPES.contains(&base.as_str()) || base.starts_with("interval ")
}

/// Types that take a collation; one the app does not know may.
fn collatable(t: &str) -> bool {
    let base = PgType::parse(t).base;
    matches!(
        base.as_str(),
        "text" | "character varying" | "character" | "bpchar" | "name" | "citext"
    ) || !is_builtin(t)
}

/// Whether Postgres changes `from` to `to` without touching the rows
/// (probed: no rewrite, no new `relfilenode`): a longer or unbounded
/// `varchar` or `varbit`, `varchar` to `text` and `text` to unbounded
/// `varchar`, `numeric(p,s)` to unbounded or a larger precision with the
/// same scale, more fractional digits for `timestamp`, `timestamptz` and
/// `time`, or the same type (a collation change).
fn relabels(from: &PgType, to: &PgType) -> bool {
    if from.array || to.array {
        return from == to;
    }
    let grows = to.mods.is_empty() || (!from.mods.is_empty() && to.mods[0] >= from.mods[0]);
    match (from.base.as_str(), to.base.as_str()) {
        (a, b) if a == b && from.mods == to.mods => true,
        ("character varying", "character varying") | ("bit varying", "bit varying") => grows,
        ("character varying", "text") => true,
        ("text", "character varying") => to.mods.is_empty(),
        ("numeric", "numeric") => {
            to.mods.is_empty()
                || (from.mods.len() == 2
                    && to.mods.len() == 2
                    && to.mods[0] >= from.mods[0]
                    && to.mods[1] == from.mods[1])
        }
        (
            a @ ("timestamp without time zone"
            | "timestamp with time zone"
            | "time without time zone"),
            b,
        ) if a == b => to.precision() >= from.precision(),
        _ => false,
    }
}

/// Whether a rewriting type change keeps every value: a wider integer or
/// float, an integer to unbounded `numeric`, a `numeric` with room for as
/// many digits on both sides of the point, a `date` to `timestamp`, or a
/// value with a fixed text form to `text` or unbounded `varchar` (dates
/// print in the pinned `ISO` style).
fn keeps_values(from: &PgType, to: &PgType) -> bool {
    if relabels(from, to) {
        return true;
    }
    if from.array || to.array {
        return false;
    }
    let rank = |t: &str| {
        ["smallint", "integer", "bigint"]
            .iter()
            .position(|i| *i == t)
    };
    let textual = [
        "smallint",
        "integer",
        "bigint",
        "numeric",
        "real",
        "double precision",
        "boolean",
        "uuid",
        "date",
        "text",
        "character varying",
    ];
    match (from.base.as_str(), to.base.as_str()) {
        (a, b) if rank(a).is_some() && rank(b).is_some() => rank(b) >= rank(a),
        (a, "numeric") if rank(a).is_some() => to.mods.is_empty(),
        ("real", "double precision") => true,
        ("numeric", "numeric") => {
            let (f, t) = (&from.mods, &to.mods);
            let whole = |m: &[u32]| i64::from(m[0]) - i64::from(m[1]);
            f.len() == 2 && t.len() == 2 && t[1] >= f[1] && whole(t) >= whole(f)
        }
        ("date", "timestamp without time zone") => true,
        (a, "text") => textual.contains(&a),
        (a, "character varying") => textual.contains(&a) && to.mods.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::ddl::{LockMode, ServerVersion, SqlProduct};
    use nc_core::model::{Check, GeneratedColumn, IndexPart, TableOptions};

    fn pg(major: u16) -> ServerVersion {
        ServerVersion {
            product: SqlProduct::Postgres,
            major,
            minor: 0,
            patch: 0,
        }
    }

    fn opts(server: ServerVersion, lock: u32, statement: Option<u32>) -> DdlOptions {
        DdlOptions {
            server,
            lock_mode: LockMode::Safe,
            lock_timeout_secs: lock,
            statement_timeout_secs: statement,
        }
    }

    fn tref(name: &str) -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: Some("public".into()),
            name: name.into(),
        }
    }

    fn col(name: &str, data_type: &str) -> Column {
        Column {
            id: ElementId::new(),
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default: None,
            auto_increment: false,
            identity: None,
            comment: None,
            charset: None,
            collation: None,
            generated: None,
            on_update: None,
            unsupported: vec![],
        }
    }

    fn not_null(c: Column) -> Column {
        Column {
            nullable: false,
            ..c
        }
    }

    fn literal(value: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Literal {
            value: value.into(),
        })
    }

    fn expression(sql: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Expression { sql: sql.into() })
    }

    fn part(column: &str, descending: bool) -> IndexPart {
        IndexPart {
            column: Some(column.into()),
            expression: None,
            length: None,
            descending,
        }
    }

    fn index(name: &str, columns: &[&str]) -> Index {
        Index {
            id: ElementId::new(),
            name: name.into(),
            parts: columns.iter().map(|c| part(c, false)).collect(),
            unique: false,
            method: Some("btree".into()),
            is_constraint: false,
            predicate: None,
            unsupported: vec![],
        }
    }

    fn unique_constraint(name: &str, columns: &[&str]) -> Index {
        Index {
            unique: true,
            is_constraint: true,
            ..index(name, columns)
        }
    }

    fn pk(columns: &[&str]) -> PrimaryKey {
        PrimaryKey {
            id: ElementId::new(),
            name: Some("t_pkey".into()),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unsupported: vec![],
        }
    }

    fn fk(name: &str, column: &str, to: &str, ref_column: &str) -> ForeignKey {
        ForeignKey {
            id: ElementId::new(),
            name: name.into(),
            columns: vec![column.into()],
            ref_table: tref(to),
            ref_columns: vec![ref_column.into()],
            on_delete: FkAction::NoAction,
            on_update: FkAction::NoAction,
            unsupported: vec![],
        }
    }

    fn check(name: &str, expression: &str) -> Check {
        Check {
            id: ElementId::new(),
            name: name.into(),
            expression: expression.into(),
            unsupported: vec![],
        }
    }

    /// `public.t` with rows: `v` has a plain index, `cv` a check, `e` an
    /// index on `lower(e)`.
    fn base() -> Table {
        let lower_e = Index {
            parts: vec![IndexPart {
                column: None,
                expression: Some("lower(e)".into()),
                length: None,
                descending: false,
            }],
            ..index("t_lower_e", &[])
        };
        Table {
            id: ElementId::new(),
            table: tref("t"),
            columns: vec![
                not_null(col("id", "integer")),
                col("v", "character varying(10)"),
                col("cv", "character varying(10)"),
                col("e", "text"),
                col("n", "numeric(10,2)"),
                col("a", "integer"),
            ],
            primary_key: None,
            indexes: vec![index("t_v", &["v"]), lower_e],
            foreign_keys: vec![],
            checks: vec![check("t_cv_check", "(length((cv)::text) < 9)")],
            options: TableOptions::default(),
            referenced_by: vec![],
            has_rows: Some(true),
            unsupported: vec![],
        }
    }

    /// `public.t` partitioned, with rows; `v` has an index.
    fn partitioned() -> Table {
        let mut t = base();
        t.options.partition = Some("RANGE (id)".into());
        t.indexes.truncate(1);
        t.checks.clear();
        t
    }

    fn empty() -> Table {
        Table {
            has_rows: Some(false),
            ..base()
        }
    }

    fn diff_of(table: &Table, changes: Vec<TableChange>) -> SchemaDiff {
        SchemaDiff {
            changes: changes
                .into_iter()
                .map(|change| SchemaChange::AlterTable {
                    table: table.table.clone(),
                    has_rows: table.has_rows,
                    change,
                    group: None,
                })
                .collect(),
            tables: vec![table.clone()],
        }
    }

    fn rendered(table: &Table, changes: Vec<TableChange>) -> Vec<DdlStatement> {
        let diff = diff_of(table, changes);
        render(&diff).unwrap_or_else(|e| panic!("{e:?}: {:?}", design_issues(&diff)))
    }

    /// `sql`, impact, and flags: `d` data loss, `l` requires the lock, `n`
    /// not transactional.
    type Row = (String, Impact, String);

    fn rows(statements: &[DdlStatement]) -> Vec<Row> {
        statements
            .iter()
            .map(|s| {
                let mut flags = String::new();
                for (on, f) in [
                    (s.data_loss, 'd'),
                    (s.requires_lock, 'l'),
                    (!s.transactional, 'n'),
                ] {
                    if on {
                        flags.push(f);
                    }
                }
                (s.sql.clone(), s.impact, flags)
            })
            .collect()
    }

    fn row(sql: &str, impact: Impact, flags: &str) -> Row {
        (sql.to_owned(), impact, flags.to_owned())
    }

    const T: &str = "ALTER TABLE \"public\".\"t\" ";

    fn t(clause: &str) -> String {
        format!("{T}{clause}")
    }

    fn column(table: &Table, name: &str) -> Column {
        table
            .columns
            .iter()
            .find(|c| c.name == name)
            .unwrap()
            .clone()
    }

    fn alter_column(table: &Table, name: &str, edit: impl FnOnce(&mut Column)) -> TableChange {
        let from = column(table, name);
        let mut to = from.clone();
        edit(&mut to);
        TableChange::AlterColumn {
            from,
            to,
            position: None,
        }
    }

    fn add_column(c: Column) -> TableChange {
        TableChange::AddColumn {
            column: c,
            position: ColumnPosition::Last,
        }
    }

    use Impact::{InPlace, Instant, Locking, Rewrite};

    #[test]
    fn pg_impact_table() {
        let b = base();
        let identity = not_null(Column {
            identity: Some(IdentityKind::Always),
            ..col("b", "bigint")
        });
        let generated = Column {
            generated: Some(GeneratedColumn {
                expression: "(a * 2)".into(),
                stored: true,
            }),
            ..col("b", "integer")
        };
        let cases: Vec<(&str, Table, Vec<TableChange>, Vec<Row>)> = vec![
            (
                "add column",
                b.clone(),
                vec![add_column(col("b", "integer"))],
                vec![row(&t("ADD COLUMN \"b\" integer"), Instant, "")],
            ),
            (
                "add column, constant default",
                b.clone(),
                vec![add_column(not_null(Column {
                    default: literal("0"),
                    ..col("b", "integer")
                }))],
                vec![row(
                    &t("ADD COLUMN \"b\" integer NOT NULL DEFAULT '0'"),
                    Instant,
                    "",
                )],
            ),
            (
                "add column, stable default",
                b.clone(),
                vec![add_column(Column {
                    default: expression("now()"),
                    ..col("b", "timestamp with time zone")
                })],
                vec![row(
                    &t("ADD COLUMN \"b\" timestamp with time zone DEFAULT (now())"),
                    Instant,
                    "",
                )],
            ),
            (
                "add column, volatile default",
                b.clone(),
                vec![add_column(Column {
                    default: expression("random()"),
                    ..col("b", "double precision")
                })],
                vec![row(
                    &t("ADD COLUMN \"b\" double precision DEFAULT (random())"),
                    Rewrite,
                    "l",
                )],
            ),
            (
                "add identity",
                b.clone(),
                vec![add_column(identity)],
                vec![row(
                    &t("ADD COLUMN \"b\" bigint GENERATED ALWAYS AS IDENTITY NOT NULL"),
                    Rewrite,
                    "l",
                )],
            ),
            (
                "add generated",
                b.clone(),
                vec![add_column(generated)],
                vec![row(
                    &t("ADD COLUMN \"b\" integer GENERATED ALWAYS AS ((a * 2)) STORED"),
                    Rewrite,
                    "l",
                )],
            ),
            (
                "add column of a user type",
                b.clone(),
                vec![add_column(col("b", "mood"))],
                vec![row(&t("ADD COLUMN \"b\" mood"), Rewrite, "l")],
            ),
            (
                "drop column",
                b.clone(),
                vec![TableChange::DropColumn {
                    column: column(&b, "a"),
                }],
                vec![row(&t("DROP COLUMN \"a\""), Instant, "d")],
            ),
            (
                "rename column",
                b.clone(),
                vec![TableChange::RenameColumn {
                    from: "a".into(),
                    column: col("b", "integer"),
                }],
                vec![row(&t("RENAME COLUMN \"a\" TO \"b\""), Instant, "")],
            ),
            (
                "longer varchar, plain index",
                b.clone(),
                vec![alter_column(&b, "v", |c| {
                    c.data_type = "character varying(20)".into()
                })],
                vec![row(
                    &t("ALTER COLUMN \"v\" TYPE character varying(20)"),
                    Instant,
                    "",
                )],
            ),
            (
                "varchar to text",
                b.clone(),
                vec![alter_column(&b, "v", |c| c.data_type = "text".into())],
                vec![row(&t("ALTER COLUMN \"v\" TYPE text"), Instant, "")],
            ),
            (
                "numeric unbounded",
                b.clone(),
                vec![alter_column(&b, "n", |c| c.data_type = "numeric".into())],
                vec![row(&t("ALTER COLUMN \"n\" TYPE numeric"), Instant, "")],
            ),
            (
                "longer varchar, checked",
                b.clone(),
                vec![alter_column(&b, "cv", |c| {
                    c.data_type = "character varying(20)".into()
                })],
                vec![row(
                    &t("ALTER COLUMN \"cv\" TYPE character varying(20)"),
                    Locking,
                    "l",
                )],
            ),
            (
                "text to varchar, expression index",
                b.clone(),
                vec![alter_column(&b, "e", |c| {
                    c.data_type = "character varying".into()
                })],
                vec![row(
                    &t("ALTER COLUMN \"e\" TYPE character varying"),
                    Locking,
                    "l",
                )],
            ),
            (
                "integer to bigint",
                b.clone(),
                vec![alter_column(&b, "a", |c| c.data_type = "bigint".into())],
                vec![row(
                    &t("ALTER COLUMN \"a\" TYPE bigint USING \"a\"::bigint"),
                    Rewrite,
                    "l",
                )],
            ),
            (
                "shorter varchar",
                b.clone(),
                vec![alter_column(&b, "v", |c| {
                    c.data_type = "character varying(5)".into()
                })],
                vec![row(
                    &t(
                        "ALTER COLUMN \"v\" TYPE character varying(5) USING \"v\"::character varying(5)",
                    ),
                    Rewrite,
                    "dl",
                )],
            ),
            (
                "numeric to integer",
                b.clone(),
                vec![alter_column(&b, "n", |c| c.data_type = "integer".into())],
                vec![row(
                    &t("ALTER COLUMN \"n\" TYPE integer USING \"n\"::integer"),
                    Rewrite,
                    "dl",
                )],
            ),
            (
                "retype with a default",
                b.clone(),
                vec![TableChange::AlterColumn {
                    from: Column {
                        default: literal("1"),
                        ..column(&b, "a")
                    },
                    to: Column {
                        default: literal("1"),
                        ..col("a", "bigint")
                    },
                    position: None,
                }],
                vec![
                    row(&t("ALTER COLUMN \"a\" DROP DEFAULT"), Instant, ""),
                    row(
                        &t("ALTER COLUMN \"a\" TYPE bigint USING \"a\"::bigint"),
                        Rewrite,
                        "l",
                    ),
                    row(&t("ALTER COLUMN \"a\" SET DEFAULT '1'"), Instant, ""),
                ],
            ),
            (
                "collation kept",
                b.clone(),
                vec![TableChange::AlterColumn {
                    from: Column {
                        collation: Some("C".into()),
                        ..column(&b, "a")
                    },
                    to: Column {
                        collation: Some("C".into()),
                        ..col("a", "text")
                    },
                    position: None,
                }],
                vec![row(
                    &t("ALTER COLUMN \"a\" TYPE text COLLATE \"C\" USING \"a\"::text"),
                    Rewrite,
                    "l",
                )],
            ),
            (
                "set not null",
                b.clone(),
                vec![alter_column(&b, "a", |c| c.nullable = false)],
                vec![row(&t("ALTER COLUMN \"a\" SET NOT NULL"), Locking, "dl")],
            ),
            (
                "drop not null",
                b.clone(),
                vec![alter_column(&b, "id", |c| c.nullable = true)],
                vec![row(&t("ALTER COLUMN \"id\" DROP NOT NULL"), Instant, "")],
            ),
            (
                "set default",
                b.clone(),
                vec![alter_column(&b, "a", |c| c.default = expression("42"))],
                vec![row(&t("ALTER COLUMN \"a\" SET DEFAULT (42)"), Instant, "")],
            ),
            (
                "drop default",
                b.clone(),
                vec![TableChange::AlterColumn {
                    from: Column {
                        default: literal("1"),
                        ..column(&b, "a")
                    },
                    to: column(&b, "a"),
                    position: None,
                }],
                vec![row(&t("ALTER COLUMN \"a\" DROP DEFAULT"), Instant, "")],
            ),
            (
                "identity kind",
                b.clone(),
                vec![TableChange::AlterColumn {
                    from: Column {
                        identity: Some(IdentityKind::ByDefault),
                        ..column(&b, "id")
                    },
                    to: Column {
                        identity: Some(IdentityKind::Always),
                        ..column(&b, "id")
                    },
                    position: None,
                }],
                vec![row(
                    &t("ALTER COLUMN \"id\" SET GENERATED ALWAYS"),
                    Instant,
                    "",
                )],
            ),
            (
                "drop identity",
                b.clone(),
                vec![TableChange::AlterColumn {
                    from: Column {
                        identity: Some(IdentityKind::ByDefault),
                        ..column(&b, "id")
                    },
                    to: column(&b, "id"),
                    position: None,
                }],
                vec![row(&t("ALTER COLUMN \"id\" DROP IDENTITY"), Instant, "")],
            ),
            (
                "column comment",
                b.clone(),
                vec![alter_column(&b, "a", |c| {
                    c.comment = Some("số lượng".into())
                })],
                vec![row(
                    "COMMENT ON COLUMN \"public\".\"t\".\"a\" IS 'số lượng'",
                    Instant,
                    "",
                )],
            ),
            (
                "table comment",
                b.clone(),
                vec![TableChange::SetOption {
                    option: TableOption::Comment { comment: None },
                }],
                vec![row(
                    "COMMENT ON TABLE \"public\".\"t\" IS NULL",
                    Instant,
                    "",
                )],
            ),
            (
                "add index, rows",
                b.clone(),
                vec![TableChange::AddIndex {
                    index: Index {
                        parts: vec![part("a", true)],
                        ..index("ix", &[])
                    },
                }],
                vec![row(
                    "CREATE INDEX CONCURRENTLY \"ix\" ON \"public\".\"t\" USING btree (\"a\" DESC)",
                    InPlace,
                    "n",
                )],
            ),
            (
                "add index, empty",
                empty(),
                vec![TableChange::AddIndex {
                    index: index("ix", &["a"]),
                }],
                vec![row(
                    "CREATE INDEX \"ix\" ON \"public\".\"t\" USING btree (\"a\")",
                    Instant,
                    "",
                )],
            ),
            (
                "add unique constraint, rows",
                b.clone(),
                vec![TableChange::AddIndex {
                    index: unique_constraint("t_a_key", &["a"]),
                }],
                vec![
                    row(
                        "CREATE UNIQUE INDEX CONCURRENTLY \"t_a_key\" ON \"public\".\"t\" USING btree (\"a\")",
                        InPlace,
                        "n",
                    ),
                    row(
                        &t("ADD CONSTRAINT \"t_a_key\" UNIQUE USING INDEX \"t_a_key\""),
                        Instant,
                        "n",
                    ),
                ],
            ),
            (
                "add unique constraint, empty",
                empty(),
                vec![TableChange::AddIndex {
                    index: unique_constraint("t_a_key", &["a"]),
                }],
                vec![row(
                    &t("ADD CONSTRAINT \"t_a_key\" UNIQUE (\"a\")"),
                    Instant,
                    "",
                )],
            ),
            (
                "drop index, rows",
                b.clone(),
                vec![TableChange::DropIndex {
                    index: index("t_v", &["v"]),
                }],
                vec![row(
                    "DROP INDEX CONCURRENTLY \"public\".\"t_v\"",
                    InPlace,
                    "n",
                )],
            ),
            (
                "drop unique index, empty",
                empty(),
                vec![TableChange::DropIndex {
                    index: Index {
                        unique: true,
                        ..index("t_v", &["v"])
                    },
                }],
                vec![row("DROP INDEX \"public\".\"t_v\"", Instant, "d")],
            ),
            (
                "drop unique constraint",
                b.clone(),
                vec![TableChange::DropIndex {
                    index: unique_constraint("t_a_key", &["a"]),
                }],
                vec![row(&t("DROP CONSTRAINT \"t_a_key\""), Instant, "d")],
            ),
            (
                "rename index",
                b.clone(),
                vec![TableChange::RenameIndex {
                    from: "t_v".into(),
                    index: index("t_v2", &["v"]),
                }],
                vec![row(
                    "ALTER INDEX \"public\".\"t_v\" RENAME TO \"t_v2\"",
                    Instant,
                    "",
                )],
            ),
            (
                "add primary key, rows",
                b.clone(),
                vec![TableChange::AddPrimaryKey { key: pk(&["id"]) }],
                vec![row(
                    &t("ADD CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\")"),
                    Locking,
                    "l",
                )],
            ),
            (
                "add primary key, empty",
                empty(),
                vec![TableChange::AddPrimaryKey { key: pk(&["id"]) }],
                vec![row(
                    &t("ADD CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\")"),
                    Instant,
                    "",
                )],
            ),
            (
                "drop primary key",
                b.clone(),
                vec![TableChange::DropPrimaryKey { key: pk(&["id"]) }],
                vec![row(&t("DROP CONSTRAINT \"t_pkey\""), Instant, "")],
            ),
            (
                "replace primary key",
                b.clone(),
                vec![TableChange::ReplacePrimaryKey {
                    from: pk(&["a"]),
                    to: pk(&["id"]),
                }],
                vec![
                    row(&t("DROP CONSTRAINT \"t_pkey\""), Instant, ""),
                    row(
                        &t("ADD CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\")"),
                        Locking,
                        "l",
                    ),
                ],
            ),
            (
                "add foreign key, rows",
                b.clone(),
                vec![TableChange::AddForeignKey {
                    fk: fk("fk", "a", "r", "id"),
                }],
                vec![
                    row(
                        &t(
                            "ADD CONSTRAINT \"fk\" FOREIGN KEY (\"a\") REFERENCES \"public\".\"r\" (\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION NOT VALID",
                        ),
                        Instant,
                        "",
                    ),
                    row(&t("VALIDATE CONSTRAINT \"fk\""), InPlace, "n"),
                ],
            ),
            (
                "add foreign key, empty",
                empty(),
                vec![TableChange::AddForeignKey {
                    fk: fk("fk", "a", "r", "id"),
                }],
                vec![row(
                    &t(
                        "ADD CONSTRAINT \"fk\" FOREIGN KEY (\"a\") REFERENCES \"public\".\"r\" (\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION",
                    ),
                    Instant,
                    "",
                )],
            ),
            (
                "add check, rows",
                b.clone(),
                vec![TableChange::AddCheck {
                    check: check("ck", "(a > 0)"),
                }],
                vec![
                    row(
                        &t("ADD CONSTRAINT \"ck\" CHECK ((a > 0)) NOT VALID"),
                        Instant,
                        "",
                    ),
                    row(&t("VALIDATE CONSTRAINT \"ck\""), InPlace, "n"),
                ],
            ),
            (
                "add check, empty",
                empty(),
                vec![TableChange::AddCheck {
                    check: check("ck", "(a > 0)"),
                }],
                vec![row(
                    &t("ADD CONSTRAINT \"ck\" CHECK ((a > 0))"),
                    Instant,
                    "",
                )],
            ),
            (
                "drop foreign key",
                b.clone(),
                vec![TableChange::DropForeignKey {
                    fk: fk("fk", "a", "r", "id"),
                }],
                vec![row(&t("DROP CONSTRAINT \"fk\""), Instant, "")],
            ),
            (
                "drop check",
                b.clone(),
                vec![TableChange::DropCheck {
                    check: check("t_cv_check", "x"),
                }],
                vec![row(&t("DROP CONSTRAINT \"t_cv_check\""), Instant, "")],
            ),
            (
                "tablespace",
                b.clone(),
                vec![TableChange::SetOption {
                    option: TableOption::Tablespace {
                        tablespace: "fast".into(),
                    },
                }],
                vec![row(&t("SET TABLESPACE \"fast\""), Rewrite, "l")],
            ),
            (
                "partitioned: add index",
                partitioned(),
                vec![TableChange::AddIndex {
                    index: index("ix", &["a"]),
                }],
                vec![row(
                    "CREATE INDEX \"ix\" ON \"public\".\"t\" USING btree (\"a\")",
                    Locking,
                    "l",
                )],
            ),
            (
                "partitioned: unique constraint",
                partitioned(),
                vec![TableChange::AddIndex {
                    index: unique_constraint("t_a_key", &["id", "a"]),
                }],
                vec![row(
                    &t("ADD CONSTRAINT \"t_a_key\" UNIQUE (\"id\", \"a\")"),
                    Locking,
                    "l",
                )],
            ),
            (
                "partitioned: drop index",
                partitioned(),
                vec![TableChange::DropIndex {
                    index: index("t_v", &["v"]),
                }],
                vec![row("DROP INDEX \"public\".\"t_v\"", Instant, "")],
            ),
            (
                "partitioned: longer varchar, plain index",
                partitioned(),
                vec![alter_column(&b, "v", |c| {
                    c.data_type = "character varying(20)".into()
                })],
                vec![row(
                    &t("ALTER COLUMN \"v\" TYPE character varying(20)"),
                    Locking,
                    "l",
                )],
            ),
            (
                "partitioned: foreign key",
                partitioned(),
                vec![TableChange::AddForeignKey {
                    fk: fk("fk", "a", "r", "id"),
                }],
                vec![row(
                    &t(
                        "ADD CONSTRAINT \"fk\" FOREIGN KEY (\"a\") REFERENCES \"public\".\"r\" (\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION",
                    ),
                    Locking,
                    "l",
                )],
            ),
            (
                "partitioned: check",
                partitioned(),
                vec![TableChange::AddCheck {
                    check: check("ck", "(a > 0)"),
                }],
                vec![
                    row(
                        &t("ADD CONSTRAINT \"ck\" CHECK ((a > 0)) NOT VALID"),
                        Instant,
                        "",
                    ),
                    row(&t("VALIDATE CONSTRAINT \"ck\""), InPlace, "n"),
                ],
            ),
            (
                "partitioned: tablespace",
                partitioned(),
                vec![TableChange::SetOption {
                    option: TableOption::Tablespace {
                        tablespace: "fast".into(),
                    },
                }],
                vec![row(&t("SET TABLESPACE \"fast\""), Instant, "")],
            ),
        ];
        for (name, table, changes, expected) in cases {
            assert_eq!(rows(&rendered(&table, changes)), expected, "{name}");
        }
    }

    #[test]
    fn table_statements() {
        let created = Table {
            columns: vec![
                not_null(Column {
                    identity: Some(IdentityKind::ByDefault),
                    ..col("id", "bigint")
                }),
                Column {
                    comment: Some("tên".into()),
                    collation: Some("C".into()),
                    ..col("name", "text")
                },
            ],
            primary_key: Some(pk(&["id"])),
            indexes: vec![
                unique_constraint("t_name_key", &["name"]),
                index("t_name", &["name"]),
            ],
            checks: vec![check("ck", "(length(name) > 0)")],
            options: TableOptions {
                comment: Some("x".into()),
                tablespace: Some("fast".into()),
                ..TableOptions::default()
            },
            has_rows: None,
            ..base()
        };
        let diff = SchemaDiff {
            changes: vec![
                SchemaChange::CreateTable { table: created },
                SchemaChange::RenameTable {
                    from: tref("a"),
                    to: "b".into(),
                },
                SchemaChange::DropTable { table: tref("c") },
            ],
            tables: vec![],
        };
        assert_eq!(
            rows(&render(&diff).unwrap()),
            [
                row(
                    "CREATE TABLE \"public\".\"t\" (\n  \"id\" bigint GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \"name\" text COLLATE \"C\",\n  CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\"),\n  CONSTRAINT \"t_name_key\" UNIQUE (\"name\"),\n  CONSTRAINT \"ck\" CHECK ((length(name) > 0))\n) TABLESPACE \"fast\"",
                    Instant,
                    ""
                ),
                row(
                    "CREATE INDEX \"t_name\" ON \"public\".\"t\" USING btree (\"name\")",
                    Instant,
                    ""
                ),
                row("COMMENT ON TABLE \"public\".\"t\" IS 'x'", Instant, ""),
                row(
                    "COMMENT ON COLUMN \"public\".\"t\".\"name\" IS 'tên'",
                    Instant,
                    ""
                ),
                row("ALTER TABLE \"public\".\"a\" RENAME TO \"b\"", Instant, ""),
                row("DROP TABLE \"public\".\"c\"", Instant, "d"),
            ]
        );
    }

    #[test]
    fn session_setup_sets_lock_and_statement_timeout() {
        assert_eq!(
            PgDialect.ddl_session_setup(&opts(pg(16), 5, Some(60))),
            [
                "SET lock_timeout = '5s'",
                "SET statement_timeout = '60s'",
                "SET TimeZone = 'UTC'",
                "SET DateStyle = 'ISO, MDY'",
                "SET IntervalStyle = 'postgres'",
                "SET extra_float_digits = 3",
            ]
        );
        assert_eq!(
            PgDialect.ddl_session_setup(&opts(pg(16), 5, None))[1],
            "SET statement_timeout = 0"
        );
    }

    #[test]
    fn concurrent_index_carries_cleanup() {
        let statements = rendered(
            &base(),
            vec![TableChange::AddIndex {
                index: index("ix", &["a"]),
            }],
        );
        let [s] = statements.as_slice() else {
            panic!("{statements:?}")
        };
        assert!(!s.transactional);
        assert_eq!(
            s.cleanup_on_failure.as_deref(),
            Some("DROP INDEX CONCURRENTLY IF EXISTS \"public\".\"ix\"")
        );
        assert_eq!(s.params["index"], "ix");
        assert_eq!(s.explain_key, explain::PG_ADD_INDEX_CONCURRENTLY);
    }

    #[test]
    fn fk_on_rows_is_not_valid_then_validate() {
        let statements = rendered(
            &base(),
            vec![TableChange::AddForeignKey {
                fk: fk("fk", "a", "r", "id"),
            }],
        );
        let [add, validate] = statements.as_slice() else {
            panic!("{statements:?}")
        };
        assert!(add.sql.ends_with(" NOT VALID") && add.transactional);
        assert_eq!((add.impact, add.requires_lock), (Instant, false));
        assert_eq!(validate.sql, t("VALIDATE CONSTRAINT \"fk\""));
        assert_eq!((validate.impact, validate.transactional), (InPlace, false));
        assert_eq!(add.params["table"], "r");
    }

    #[test]
    fn validate_constraint_carries_cleanup() {
        for change in [
            TableChange::AddForeignKey {
                fk: fk("fk", "a", "r", "id"),
            },
            TableChange::AddCheck {
                check: check("fk", "(a > 0)"),
            },
        ] {
            let statements = rendered(&base(), vec![change]);
            let validate = &statements[1];
            assert_eq!(
                validate.cleanup_on_failure.as_deref(),
                Some("ALTER TABLE \"public\".\"t\" DROP CONSTRAINT IF EXISTS \"fk\"")
            );
            assert!(!validate.params.contains_key("index"), "{validate:?}");
        }
    }

    #[test]
    fn rewrite_and_locking_require_lock() {
        let mut all = render(&every_change()).unwrap();
        all.extend(render(&diff_of(&partitioned(), partitioned_changes())).unwrap());
        assert!(all.iter().any(|s| s.impact == Locking) && all.iter().any(|s| s.impact == Rewrite));
        for s in &all {
            let strong = matches!(s.impact, Rewrite | Locking);
            assert_eq!(s.requires_lock, strong, "{}", s.sql);
            // Whatever runs outside the transaction leaves nothing behind.
            assert_eq!(
                !s.transactional,
                s.cleanup_on_failure.is_some(),
                "{}",
                s.sql
            );
        }
    }

    #[test]
    fn render_quotes_weird_identifiers_pg() {
        let mut table = base();
        table.table = TableRef {
            schema: Some("Cửa hàng".into()),
            ..tref("OrderItems")
        };
        let renamed = TableChange::RenameColumn {
            from: "a".into(),
            column: col("tên khách", "integer"),
        };
        let indexed = TableChange::AddIndex {
            index: index("a\"b", &["tên khách"]),
        };
        let sql: Vec<String> = rendered(&table, vec![renamed, indexed])
            .into_iter()
            .map(|s| s.sql)
            .collect();
        assert_eq!(
            sql,
            [
                "ALTER TABLE \"Cửa hàng\".\"OrderItems\" RENAME COLUMN \"a\" TO \"tên khách\"",
                "CREATE INDEX CONCURRENTLY \"a\"\"b\" ON \"Cửa hàng\".\"OrderItems\" USING btree (\"tên khách\")",
            ]
        );
    }

    #[test]
    fn ddl_failure_maps_55p03() {
        let server =
            |state: &str| NcError::new(codes::DB_SERVER_ERROR).with_param("sqlstate", state);
        assert_eq!(
            PgDialect.ddl_failure(&server("55P03")),
            DdlFailure::LockTimeout
        );
        assert_eq!(PgDialect.ddl_failure(&server("57014")), DdlFailure::Other);
        let canceled = NcError::new(codes::QUERY_CANCELED).with_param("sqlstate", "55P03");
        assert_eq!(PgDialect.ddl_failure(&canceled), DdlFailure::Other);
    }

    /// Every kind of change of `base()`, in the order `nc-diff` gives.
    fn every_change() -> SchemaDiff {
        let b = base();
        let mut diff = diff_of(
            &b,
            vec![
                TableChange::DropForeignKey {
                    fk: fk("fk_old", "a", "r", "id"),
                },
                TableChange::DropCheck {
                    check: check("t_cv_check", "(length((cv)::text) < 9)"),
                },
                TableChange::DropIndex {
                    index: Index {
                        unique: true,
                        ..index("t_v", &["v"])
                    },
                },
                TableChange::DropIndex {
                    index: index("t_lower_e", &[]),
                },
                TableChange::DropColumn {
                    column: column(&b, "e"),
                },
                TableChange::RenameColumn {
                    from: "n".into(),
                    column: col("amount", "numeric(10,2)"),
                },
                TableChange::AlterColumn {
                    from: col("amount", "numeric(10,2)"),
                    to: Column {
                        comment: Some("tiền".into()),
                        ..col("amount", "numeric(12,2)")
                    },
                    position: None,
                },
                alter_column(&b, "a", |c| {
                    c.data_type = "bigint".into();
                    c.nullable = false;
                    c.default = literal("0");
                }),
                TableChange::SetOption {
                    option: TableOption::Tablespace {
                        tablespace: "fast".into(),
                    },
                },
                add_column(Column {
                    default: expression("now()"),
                    ..col("at", "timestamp with time zone")
                }),
                TableChange::AddPrimaryKey { key: pk(&["id"]) },
                TableChange::AddIndex {
                    index: unique_constraint("t_cv_key", &["cv"]),
                },
                TableChange::AddCheck {
                    check: check("ck", "(a >= 0)"),
                },
                TableChange::AddForeignKey {
                    fk: fk("fk_r", "a", "r", "id"),
                },
            ],
        );
        diff.changes.push(SchemaChange::CreateTable {
            table: Table {
                table: tref("log"),
                columns: vec![col("line", "text")],
                indexes: vec![],
                checks: vec![],
                has_rows: None,
                ..base()
            },
        });
        diff
    }

    fn partitioned_changes() -> Vec<TableChange> {
        let p = partitioned();
        vec![
            TableChange::DropIndex {
                index: index("t_v", &["v"]),
            },
            alter_column(&p, "v", |c| c.data_type = "text".into()),
            alter_column(&p, "a", |c| c.data_type = "bigint".into()),
            TableChange::AddIndex {
                index: index("ix", &["a"]),
            },
            TableChange::AddForeignKey {
                fk: fk("fk", "a", "r", "id"),
            },
        ]
    }

    fn snapshot(statements: &[DdlStatement]) -> String {
        let lines: Vec<String> = statements
            .iter()
            .map(|s| {
                let mut flags = vec![format!("{:?}", s.impact)];
                flags.extend(s.data_loss.then(|| "data_loss".to_owned()));
                flags.extend(s.requires_lock.then(|| "requires_lock".to_owned()));
                flags.extend((!s.transactional).then(|| "after_transaction".to_owned()));
                let mut line = format!(
                    "[{}] {}\n  explain {} {:?}",
                    flags.join(", "),
                    s.sql,
                    s.explain_key,
                    s.params
                );
                if let Some(cleanup) = &s.cleanup_on_failure {
                    line.push_str(&format!("\n  cleanup {cleanup}"));
                }
                line
            })
            .collect();
        lines.join("\n")
    }

    #[test]
    fn render_snapshots_pg_12_16() {
        for major in [12, 16] {
            let o = opts(pg(major), 5, None);
            let mut statements = PgDialect.render_changes(&every_change(), &o).unwrap();
            statements.extend(
                PgDialect
                    .render_changes(&diff_of(&partitioned(), partitioned_changes()), &o)
                    .unwrap(),
            );
            insta::assert_snapshot!(format!("pg_render_{major}"), snapshot(&statements));
        }
    }

    #[test]
    fn statements_outside_the_transaction_run_after_it() {
        let statements = render(&every_change()).unwrap();
        let first_later = statements.iter().position(|s| !s.transactional).unwrap();
        assert!(statements[first_later..].iter().all(|s| !s.transactional));
        // The unique index dropped while a later change drops a column
        // stays in the transaction.
        assert!(
            statements
                .iter()
                .any(|s| s.sql == "DROP INDEX \"public\".\"t_v\"" && s.transactional)
        );

        let b = base();
        let alone = rendered(
            &b,
            vec![TableChange::DropIndex {
                index: index("t_v", &["v"]),
            }],
        );
        assert!(!alone[0].transactional);
        for later in [
            TableChange::DropColumn {
                column: column(&b, "a"),
            },
            alter_column(&b, "a", |c| c.data_type = "bigint".into()),
            TableChange::RenameIndex {
                from: "t_lower_e".into(),
                index: index("t_v", &[]),
            },
            TableChange::AddPrimaryKey { key: pk(&["id"]) },
        ] {
            let statements = rendered(
                &b,
                vec![
                    TableChange::DropIndex {
                        index: index("t_v", &["v"]),
                    },
                    later,
                ],
            );
            assert_eq!(statements[0].sql, "DROP INDEX \"public\".\"t_v\"");
            assert!(statements[0].transactional);
        }
        // A later comment or added column does not meet the index.
        let statements = rendered(
            &b,
            vec![
                TableChange::DropIndex {
                    index: index("t_v", &["v"]),
                },
                add_column(col("z", "integer")),
                alter_column(&b, "a", |c| c.comment = Some("x".into())),
            ],
        );
        assert_eq!(
            statements.last().unwrap().sql,
            "DROP INDEX CONCURRENTLY \"public\".\"t_v\""
        );

        // A foreign key to the table's own new unique key waits for it.
        let statements = rendered(
            &b,
            vec![
                TableChange::AddIndex {
                    index: unique_constraint("t_a_key", &["a"]),
                },
                TableChange::AddForeignKey {
                    fk: fk("fk_self", "id", "t", "a"),
                },
            ],
        );
        assert!(
            statements.iter().all(|s| !s.transactional),
            "{statements:?}"
        );
        assert!(
            statements[0]
                .sql
                .starts_with("CREATE UNIQUE INDEX CONCURRENTLY")
        );
        assert!(statements[1].sql.contains("USING INDEX"));
        assert!(statements[2].sql.ends_with("NOT VALID"));
        assert_eq!(
            statements[2].cleanup_on_failure.as_deref(),
            Some("ALTER TABLE \"public\".\"t\" DROP CONSTRAINT IF EXISTS \"fk_self\"")
        );
        assert!(statements[3].sql.contains("VALIDATE"));
        // To another table it stays in the transaction.
        let statements = rendered(
            &b,
            vec![
                TableChange::AddIndex {
                    index: unique_constraint("t_a_key", &["a"]),
                },
                TableChange::AddForeignKey {
                    fk: fk("fk_r", "id", "r", "id"),
                },
            ],
        );
        assert!(statements[0].sql.ends_with("NOT VALID") && statements[0].transactional);
    }

    #[test]
    fn retype_labels_follow_the_table() {
        let b = base();
        let grow = |table: &Table, name: &str| {
            let change = alter_column(table, name, |c| {
                c.data_type = "character varying(40)".into()
            });
            rendered(table, vec![change])[0].impact
        };
        assert_eq!(grow(&b, "v"), Instant);
        assert_eq!(grow(&b, "cv"), Locking);
        // The check names the column under its old name.
        let renamed = TableChange::RenameColumn {
            from: "cv".into(),
            column: col("code", "character varying(10)"),
        };
        let retyped = TableChange::AlterColumn {
            from: col("code", "character varying(10)"),
            to: col("code", "character varying(40)"),
            position: None,
        };
        assert_eq!(rendered(&b, vec![renamed, retyped])[1].impact, Locking);
        // A partial index names it in its predicate.
        let mut partial = b.clone();
        partial.indexes.push(Index {
            predicate: Some("(v IS NOT NULL)".into()),
            ..index("t_id", &["id"])
        });
        partial.checks.clear();
        assert_eq!(grow(&partial, "v"), Locking);
        // A changed collation rebuilds the plain index.
        let recollated = alter_column(&b, "v", |c| c.collation = Some("C".into()));
        let statements = rendered(&b, vec![recollated]);
        assert_eq!(
            (statements[0].sql.as_str(), statements[0].impact),
            (
                t("ALTER COLUMN \"v\" TYPE character varying(10) COLLATE \"C\"").as_str(),
                Locking
            )
        );
        // An exclusion constraint or an unknown table may hide anything.
        let mut excluded = b.clone();
        excluded.unsupported.push("exclusion".into());
        excluded.columns.push(col("w", "character varying(10)"));
        assert_eq!(grow(&excluded, "w"), Locking);
        let mut unknown = diff_of(
            &b,
            vec![alter_column(&b, "v", |c| c.data_type = "text".into())],
        );
        unknown.tables.clear();
        assert_eq!(render(&unknown).unwrap()[0].impact, Locking);
        // Precision growth keeps the rows.
        let mut times = b.clone();
        times.columns.push(col("at", "timestamp(3) with time zone"));
        let change = alter_column(&times, "at", |c| {
            c.data_type = "timestamp(6) with time zone".into()
        });
        assert_eq!(rendered(&times, vec![change])[0].impact, Instant);
    }

    fn issue_attributes(table: &Table, changes: Vec<TableChange>) -> Vec<(String, String)> {
        design_issues(&diff_of(table, changes))
            .into_iter()
            .map(|i| {
                let detail = i
                    .params
                    .get("attribute")
                    .or(i.params.get("data_type"))
                    .or(i.params.get("name"));
                (i.code, detail.cloned().unwrap_or_default())
            })
            .collect()
    }

    fn found(code: &str, detail: &str) -> (String, String) {
        (code.to_owned(), detail.to_owned())
    }

    #[test]
    fn design_issues_refuse_what_would_be_lost() {
        let b = base();
        let unsupported = codes::DDL_UNSUPPORTED_ATTRIBUTE;
        // Types.
        for bad in [
            "serial",
            "bigserial",
            "integer primary key",
            "int; drop table t",
            "varchar(10) not null",
            "numeric(a)",
        ] {
            assert_eq!(
                issue_attributes(&b, vec![add_column(col("x", bad))]),
                [found(codes::DDL_INVALID_TYPE, bad)],
                "{bad}"
            );
        }
        for good in [
            "integer",
            "varchar(10)",
            "numeric(10,2)[]",
            "timestamp(3) with time zone",
            "interval day to second(2)",
            "public.mood",
            "\"Mood\"",
            "double precision",
        ] {
            let found = issue_attributes(&empty(), vec![add_column(col("x", good))]);
            assert_eq!(found, [], "{good}");
        }
        // Reordering.
        let moved = TableChange::AddColumn {
            column: col("x", "integer"),
            position: ColumnPosition::First,
        };
        assert_eq!(
            issue_attributes(&b, vec![moved]),
            [found(codes::DDL_REORDER_UNSUPPORTED, "")]
        );
        let after = |c: &str| ColumnPosition::After { column: c.into() };
        let inside = TableChange::AddColumn {
            column: col("x", "integer"),
            position: after("id"),
        };
        assert_eq!(
            issue_attributes(&b, vec![inside]),
            [found(codes::DDL_REORDER_UNSUPPORTED, "")]
        );
        let appended = vec![
            TableChange::AddColumn {
                column: col("x", "integer"),
                position: after("a"),
            },
            TableChange::AddColumn {
                column: col("y", "integer"),
                position: ColumnPosition::Last,
            },
        ];
        assert_eq!(issue_attributes(&b, appended), []);
        // A column the type change would reset.
        let mut stored = b.clone();
        stored.columns[5].unsupported = vec!["storage".into()];
        assert_eq!(
            issue_attributes(
                &stored,
                vec![alter_column(&stored, "a", |c| c.data_type = "bigint".into())]
            ),
            [found(unsupported, "storage")]
        );
        assert_eq!(
            issue_attributes(
                &stored,
                vec![alter_column(&stored, "a", |c| c.nullable = false)]
            ),
            []
        );
        // Table entries.
        let mut child = b.clone();
        child.unsupported = vec!["inheritance".into()];
        assert_eq!(
            issue_attributes(&child, vec![add_column(col("x", "integer"))]),
            [found(unsupported, "inheritance")]
        );
        let mut excluded = b.clone();
        excluded.unsupported = vec!["exclusion".into()];
        assert_eq!(
            issue_attributes(
                &excluded,
                vec![TableChange::DropColumn {
                    column: column(&b, "a")
                }]
            ),
            [found(unsupported, "exclusion")]
        );
        assert_eq!(
            issue_attributes(&excluded, vec![add_column(col("x", "integer"))]),
            []
        );
        let retyped = alter_column(&b, "a", |c| c.data_type = "bigint".into());
        assert_eq!(issue_attributes(&excluded, vec![retyped.clone()]), []);
        let mut invalid = b.clone();
        invalid.unsupported = vec!["invalid_index".into()];
        assert_eq!(
            issue_attributes(&invalid, vec![retyped]),
            [found(unsupported, "invalid_index")]
        );
        let mut not_valid = b.clone();
        not_valid.unsupported = vec!["not_valid".into()];
        let readded = vec![
            TableChange::DropCheck {
                check: check("t_cv_check", "x"),
            },
            TableChange::AddCheck {
                check: check("t_cv_check", "(cv <> '')"),
            },
        ];
        assert_eq!(
            issue_attributes(&not_valid, readded),
            [found(unsupported, "not_valid")]
        );
        // Column attributes.
        let generated = alter_column(&b, "a", |c| {
            c.generated = Some(GeneratedColumn {
                expression: "(id * 2)".into(),
                stored: true,
            })
        });
        assert_eq!(
            issue_attributes(&b, vec![generated]),
            [found(unsupported, "generated")]
        );
        let identity = alter_column(&b, "id", |c| c.identity = Some(IdentityKind::Always));
        assert_eq!(
            issue_attributes(&b, vec![identity]),
            [found(unsupported, "identity")]
        );
        let nullable_identity = Column {
            identity: Some(IdentityKind::Always),
            ..col("x", "bigint")
        };
        assert_eq!(
            issue_attributes(&b, vec![add_column(nullable_identity)]),
            [found(unsupported, "nullability")]
        );
        for escape in [
            "1) NOT NULL, ADD COLUMN y int DEFAULT (1",
            "1 -- )",
            "1; DROP TABLE t",
            "'unclosed",
        ] {
            let c = Column {
                default: expression(escape),
                ..col("x", "integer")
            };
            assert_eq!(
                issue_attributes(&b, vec![add_column(c)]),
                [found(unsupported, "default")],
                "{escape}"
            );
        }
        // Keys.
        assert_eq!(
            issue_attributes(&b, vec![TableChange::AddPrimaryKey { key: pk(&["v"]) }]),
            [found(unsupported, "primary_key_nullable")]
        );
        assert_eq!(
            issue_attributes(&b, vec![TableChange::AddPrimaryKey { key: pk(&["id"]) }]),
            []
        );
        let prefixed = Index {
            parts: vec![IndexPart {
                length: Some(4),
                ..part("v", false)
            }],
            ..index("ix", &[])
        };
        assert_eq!(
            issue_attributes(&b, vec![TableChange::AddIndex { index: prefixed }]),
            [found(unsupported, "prefix_length")]
        );
        let descending = Index {
            parts: vec![part("v", true)],
            ..unique_constraint("ux", &[])
        };
        assert_eq!(
            issue_attributes(&b, vec![TableChange::AddIndex { index: descending }]),
            [found(unsupported, "unique_constraint")]
        );
        let odd = Index {
            method: Some("ivfflat".into()),
            ..index("ix", &["v"])
        };
        assert_eq!(
            issue_attributes(&b, vec![TableChange::AddIndex { index: odd }]),
            [found(unsupported, "index_type")]
        );
        // A dropped column a check or an index expression names.
        assert_eq!(
            issue_attributes(
                &b,
                vec![TableChange::DropColumn {
                    column: column(&b, "cv")
                }]
            ),
            [found(codes::DDL_UNKNOWN_COLUMN, "t_cv_check")]
        );
        assert_eq!(
            issue_attributes(
                &b,
                vec![TableChange::DropColumn {
                    column: column(&b, "e")
                }]
            ),
            [found(codes::DDL_UNKNOWN_COLUMN, "t_lower_e")]
        );
        // Names Postgres would truncate.
        let long = "x".repeat(64);
        assert_eq!(
            issue_attributes(&b, vec![add_column(col(&long, "integer"))]),
            [found(unsupported, "name_length")]
        );
        // MySQL options.
        let engine = TableChange::SetOption {
            option: TableOption::Engine {
                engine: "InnoDB".into(),
            },
        };
        assert_eq!(
            issue_attributes(&b, vec![engine]),
            [found(codes::DDL_READ_ONLY_ELEMENT, "engine")]
        );
        // Refused at render time too.
        let e = render(&diff_of(&b, vec![add_column(col("x", "serial"))])).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.params["count"].as_str()),
            (codes::DDL_VALIDATION_FAILED, "1")
        );
    }

    #[test]
    fn expressions_stay_inside_their_parentheses() {
        for ok in [
            "now()",
            "'a''b'",
            "E'it\\'s'",
            "$$x) ; --$$",
            "$tag$a$b$tag$",
            "(\"a\"\"b\" > 0)",
            "'{1,2}'::integer[]",
            "lower((e)::text)",
        ] {
            assert!(fits(ok), "{ok}");
        }
        for bad in [
            "1)",
            "(1",
            "1; select 2",
            "1 -- x",
            "1 /* x */",
            "'x",
            "\"x",
            "$$x",
            "E'x\\'",
        ] {
            assert!(!fits(bad), "{bad}");
        }
        assert!(mentions("(length((cv)::text) < 9)", &["cv"], "t"));
        assert!(!mentions("(length((cv)::text) < 9)", &["v"], "t"));
        assert!(mentions("(\"Tên\" > 0)", &["Tên"], "t"));
        assert!(!mentions("(\"Tên\" > 0)", &["tên"], "t"));
        assert!(mentions("(QTY > 0)", &["qty"], "t"));
        assert!(!mentions("('qty' <> x)", &["qty"], "t"));
        assert!(mentions("f(t.*)", &["qty"], "t"));
        for stable in [
            "now()",
            "CURRENT_TIMESTAMP",
            "'x'::character varying(10)",
            "lower('A')",
            "pg_catalog.now()",
            "('now'::text)::date",
            "42",
        ] {
            assert!(!may_be_volatile(stable), "{stable}");
        }
        for volatile in [
            "random()",
            "gen_random_uuid()",
            "nextval('s'::regclass)",
            "clock_timestamp()",
            "public.now()",
            "my_func(1)",
        ] {
            assert!(may_be_volatile(volatile), "{volatile}");
        }
    }

    #[test]
    fn type_changes_by_kind() {
        let p = |t: &str| PgType::parse(&normalize_pg_type(t));
        for (from, to) in [
            ("varchar(10)", "varchar(20)"),
            ("varchar(10)", "varchar"),
            ("varchar(10)", "text"),
            ("text", "varchar"),
            ("numeric(10,2)", "numeric(12,2)"),
            ("numeric(10,2)", "numeric"),
            ("timestamp(3)", "timestamp"),
            ("timestamptz(2)", "timestamptz(5)"),
            ("time(2)", "time(5)"),
            ("varbit(4)", "varbit(8)"),
        ] {
            assert!(relabels(&p(from), &p(to)), "{from} -> {to}");
            assert!(keeps_values(&p(from), &p(to)), "{from} -> {to}");
        }
        for (from, to) in [
            ("varchar(10)", "varchar(5)"),
            ("text", "varchar(10)"),
            ("numeric(10,2)", "numeric(10,3)"),
            ("timestamp(3)", "timestamp(0)"),
            ("integer", "bigint"),
            ("char(5)", "text"),
            ("varchar(10)[]", "varchar(20)[]"),
        ] {
            assert!(!relabels(&p(from), &p(to)), "{from} -> {to}");
        }
        for (from, to, kept) in [
            ("integer", "bigint", true),
            ("bigint", "integer", false),
            ("integer", "numeric", true),
            ("numeric(10,2)", "numeric(12,4)", true),
            ("numeric(10,2)", "numeric(10,3)", false),
            ("real", "double precision", true),
            ("date", "timestamp", true),
            ("integer", "text", true),
            ("char(5)", "text", false),
            ("text", "integer", false),
            ("timestamp", "date", false),
        ] {
            assert_eq!(keeps_values(&p(from), &p(to)), kept, "{from} -> {to}");
        }
        assert!(
            collatable("character varying(10)") && collatable("mood") && !collatable("integer")
        );
        assert!(
            is_builtin("int4")
                && is_builtin("interval day to second")
                && !is_builtin("public.mood")
        );
    }
}
