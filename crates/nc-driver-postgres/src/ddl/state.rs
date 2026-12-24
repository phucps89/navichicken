//! The tables of a diff as the earlier changes leave them.

use nc_core::TableRef;
use nc_core::model::{
    Column, ElementId, Index, SchemaChange, SchemaDiff, Table, TableChange, TableOption,
};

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

    /// What on the table uses `column`, the one rule every label and
    /// refusal follows: an index (or the primary key) that keys on it, names
    /// it in an expression or its predicate, or has `INCLUDE` columns (which
    /// the model does not list, so they may name it); a check that names it;
    /// a foreign key over it. One entry per element, by its strongest use.
    pub(super) fn uses(&self, column: &str) -> Vec<Use<'_>> {
        let t = &self.table;
        let included = |unsupported: &[String]| unsupported.iter().any(|u| u == "include");
        let mut uses = Vec::new();
        for index in &t.indexes {
            let texts = index.parts.iter().filter_map(|p| p.expression.as_deref());
            let how = if texts
                .chain(index.predicate.as_deref())
                .any(|sql| self.mentioned(column, sql))
            {
                Some(How::Expression)
            } else if index
                .parts
                .iter()
                .any(|p| p.column.as_deref() == Some(column))
            {
                Some(How::Key)
            } else if included(&index.unsupported) {
                Some(How::MaybeIncluded)
            } else {
                None
            };
            uses.extend(how.map(|how| Use::new(&index.id, "index", &index.name, how)));
        }
        if let Some(pk) = &t.primary_key {
            let name = pk.name.as_deref().unwrap_or("PRIMARY");
            let how = if pk.columns.iter().any(|c| c == column) {
                Some(How::Key)
            } else if included(&pk.unsupported) {
                Some(How::MaybeIncluded)
            } else {
                None
            };
            uses.extend(how.map(|how| Use::new(&pk.id, "primary_key", name, how)));
        }
        for check in &t.checks {
            if self.mentioned(column, &check.expression) {
                uses.push(Use::new(&check.id, "check", &check.name, How::Expression));
            }
        }
        for fk in &t.foreign_keys {
            if fk.columns.iter().any(|c| c == column) {
                uses.push(Use::new(&fk.id, "foreign_key", &fk.name, How::ForeignKey));
            }
        }
        uses
    }

    /// Every index and constraint name of the table, with the namespaces it
    /// takes.
    pub(super) fn names(&self) -> Vec<(&str, Namespaces)> {
        let t = &self.table;
        let mut names: Vec<(&str, Namespaces)> = t
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), Namespaces::of_index(i)))
            .collect();
        names.extend(
            t.primary_key
                .iter()
                .filter_map(|pk| Some((pk.name.as_deref()?, Namespaces::BOTH))),
        );
        names.extend(
            t.foreign_keys
                .iter()
                .map(|fk| (fk.name.as_str(), Namespaces::CONSTRAINT)),
        );
        names.extend(
            t.checks
                .iter()
                .map(|c| (c.name.as_str(), Namespaces::CONSTRAINT)),
        );
        names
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

/// How an element uses a column (see [`State::uses`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum How {
    /// A key column of an index or of the primary key.
    Key,
    /// Named in an index expression or predicate, or in a check.
    Expression,
    /// The index has `INCLUDE` columns, which may name it.
    MaybeIncluded,
    /// A column of a foreign key.
    ForeignKey,
}

/// One element that uses a column.
#[derive(Debug, Clone)]
pub(super) struct Use<'a> {
    pub(super) id: &'a ElementId,
    /// `index`, `primary_key`, `check` or `foreign_key`.
    pub(super) kind: &'static str,
    pub(super) name: &'a str,
    pub(super) how: How,
}

impl<'a> Use<'a> {
    fn new(id: &'a ElementId, kind: &'static str, name: &'a str, how: How) -> Self {
        Use {
            id,
            kind,
            name,
            how,
        }
    }

    /// An index or the primary key's index.
    pub(super) fn is_index(&self) -> bool {
        matches!(self.kind, "index" | "primary_key")
    }
}

/// The namespaces a name takes: a relation (an index, schema-wide) and a
/// constraint of the table. A unique constraint or primary key takes both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Namespaces {
    relation: bool,
    constraint: bool,
}

impl Namespaces {
    pub(super) const CONSTRAINT: Namespaces = Namespaces {
        relation: false,
        constraint: true,
    };
    pub(super) const BOTH: Namespaces = Namespaces {
        relation: true,
        constraint: true,
    };

    pub(super) fn of_index(index: &Index) -> Namespaces {
        Namespaces {
            relation: true,
            constraint: index.is_constraint,
        }
    }

    /// Whether two names in these namespaces clash when equal.
    pub(super) fn meets(self, other: Namespaces) -> bool {
        (self.relation && other.relation) || (self.constraint && other.constraint)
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
