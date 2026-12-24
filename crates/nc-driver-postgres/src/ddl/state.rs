//! The tables of a diff as the earlier changes leave them.

use nc_core::TableRef;
use nc_core::model::{Column, SchemaChange, SchemaDiff, Table, TableChange, TableOption};

use super::expr::mentions;

/// A table as the changes before a statement leave it.
#[derive(Debug, Clone)]
pub(super) struct State {
    pub(super) table: Table,
    /// `(current, former)` names of the columns earlier changes renamed:
    /// checks and index expressions keep the names they were read with.
    pub(super) former: Vec<(String, String)>,
}

impl State {
    pub(super) fn partitioned(&self) -> bool {
        self.table.options.partition.is_some()
    }

    pub(super) fn has(&self, entry: &str) -> bool {
        self.table.unsupported.iter().any(|u| u == entry)
    }

    pub(super) fn column(&self, name: &str) -> Option<&Column> {
        self.table.columns.iter().find(|c| c.name == name)
    }

    /// Whether `sql` (read with the table) names `column`, under its name
    /// now or a former one, or the whole row.
    pub(super) fn mentioned(&self, column: &str, sql: &str) -> bool {
        let mut names = vec![column];
        names.extend(
            self.former
                .iter()
                .filter(|(now, _)| now == column)
                .map(|(_, was)| was.as_str()),
        );
        mentions(sql, &names, &self.table.table.name)
    }

    pub(super) fn apply(&mut self, change: &TableChange) {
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
pub(super) struct Tables(Vec<State>);

impl Tables {
    pub(super) fn of(diff: &SchemaDiff) -> Self {
        let states = diff.tables.iter().map(|t| State {
            table: t.clone(),
            former: Vec::new(),
        });
        Tables(states.collect())
    }

    pub(super) fn get(&self, t: &TableRef) -> Option<&State> {
        self.0.iter().find(|s| same_table(&s.table.table, t))
    }

    pub(super) fn apply(&mut self, change: &SchemaChange) {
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

pub(super) fn same_table(a: &TableRef, b: &TableRef) -> bool {
    a.schema == b.schema && a.name == b.name
}
