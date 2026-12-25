//! One change of an existing table: its statements and their labels.

use nc_core::ddl::{DdlStatement, Impact, explain};
use nc_core::model::{
    Column, ColumnDefault, IdentityKind, Index, PrimaryKey, SchemaChange, TableChange, TableOption,
};
use nc_core::{NcResult, TableRef};

use super::expr::may_be_volatile;
use super::sql::{
    column_comment, column_definition, comment, create_index, default_sql, foreign_key_clause,
    ident, primary_key_clause, qualified, sibling, typed, unique_constraint,
};
use super::state::{How, State, same_table};
use super::types::{PgType, is_builtin, keeps_values, relabels};
use super::{Out, refused};
use crate::model::normalize_pg_type;

/// One change of an existing table.
pub(super) struct Alter<'a> {
    pub(super) table: &'a TableRef,
    /// The table as the earlier changes leave it; `None` when the diff does
    /// not hold it.
    pub(super) state: Option<&'a State>,
    /// `has_rows != Some(false)`.
    pub(super) rows: bool,
    /// The changes after this one.
    pub(super) later: &'a [SchemaChange],
    /// Tables that got a unique index built outside the transaction.
    pub(super) built_later: &'a mut Vec<TableRef>,
}

impl Alter<'_> {
    pub(super) fn alter(&self, clause: &str) -> String {
        format!("ALTER TABLE {} {clause}", qualified(self.table))
    }

    pub(super) fn partitioned(&self) -> bool {
        self.state.is_some_and(State::partitioned)
    }

    pub(super) fn change(&mut self, change: &TableChange, out: &mut Out) -> NcResult<()> {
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
    pub(super) fn add_column(&self, c: &Column, out: &mut Out) {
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
    pub(super) fn alter_column(&self, from: &Column, to: &Column, out: &mut Out) {
        if is_no_op(from, to) {
            return;
        }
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
    pub(super) fn retype(&self, from: &Column, to: &Column) -> DdlStatement {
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
            // A generated column is computed again; the server refuses
            // `USING` there (probed).
            let using = match &to.generated {
                Some(_) => String::new(),
                None => format!(" USING {column}::{new}"),
            };
            let sql = self.alter(&format!("ALTER COLUMN {column} TYPE {}{using}", typed(to)));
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
    /// table the diff does not hold may hide any of these, and so may a
    /// partition's own check or index (`partition_objects`, probed).
    pub(super) fn retype_rebuilds(&self, column: &str, collation_changed: bool) -> bool {
        let Some(state) = self.state else {
            return true;
        };
        // Constraints and indexes the model does not hold: an exclusion
        // constraint, or a partition's own check or index.
        if state.has("exclusion") || state.has("partition_objects") {
            return true;
        }
        // A plain index is kept as it is, but rebuilt on a partitioned table
        // or for a changed collation; an INCLUDE column counts as keyed
        // (probed on a partitioned table).
        let keyed_rebuilt = collation_changed || state.partitioned();
        state.uses(column).iter().any(|u| match u.how {
            How::Expression => true,
            How::Key | How::MaybeIncluded => keyed_rebuilt,
            How::ForeignKey => false,
        })
    }

    pub(super) fn add_primary_key(&self, key: &PrimaryKey, out: &mut Out) {
        let sql = self.alter(&format!("ADD {}", primary_key_clause(key)));
        let statement = if self.rows {
            // Builds the index and reads every row under ACCESS EXCLUSIVE.
            DdlStatement::new(sql, Impact::Locking, explain::PG_ADD_PRIMARY_KEY).requires_lock()
        } else {
            DdlStatement::new(sql, Impact::Instant, explain::PG_ADD_PRIMARY_KEY_EMPTY)
        };
        out.push(statement.param("columns", key.columns.join(", ")));
    }

    pub(super) fn drop_primary_key(&self, key: &PrimaryKey, out: &mut Out) -> NcResult<()> {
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

    pub(super) fn drop_constraint(&self, name: &str, explain_key: &str) -> DdlStatement {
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
    pub(super) fn add_index(&mut self, index: &Index, out: &mut Out) {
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
                .no_lock_timeout()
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
    pub(super) fn drop_index(&self, index: &Index, out: &mut Out) {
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
            .no_lock_timeout()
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
    pub(super) fn later_meets_index(&self) -> bool {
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
    pub(super) fn add_constraint(
        &self,
        name: &str,
        clause: String,
        kind: Constraint,
        out: &mut Out,
    ) {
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
                    .no_lock_timeout()
                    .cleanup(drop),
            ));
        }
    }

    pub(super) fn set_option(&self, option: &TableOption, out: &mut Out) -> NcResult<()> {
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
pub(super) enum Constraint<'a> {
    /// To this table.
    ForeignKey(&'a TableRef),
    Check,
}

/// Whether an `AlterColumn` changes nothing this renderer writes (type,
/// collation, identity, nullability, default, comment), so it renders no
/// statement. Any other attribute a draft can change is refused by
/// `design_issues` (generated expression, `serial`, MySQL attributes), and a
/// rename or move is a change of its own.
pub(super) fn is_no_op(from: &Column, to: &Column) -> bool {
    !is_retyped(from, to)
        && from.identity == to.identity
        && from.nullable == to.nullable
        && from.default == to.default
        && from.comment == to.comment
}

pub(super) fn is_retyped(from: &Column, to: &Column) -> bool {
    normalize_pg_type(&from.data_type) != normalize_pg_type(&to.data_type)
        || from.collation != to.collation
}
