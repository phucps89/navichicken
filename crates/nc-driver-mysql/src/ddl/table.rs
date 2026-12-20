//! What is known about the tables of a diff at each of its statements.

use nc_core::TableRef;
use nc_core::model::{
    Column, ColumnPosition, ForeignKey, Index, SchemaChange, SchemaDiff, Table, TableChange,
    TableOption,
};

use crate::model::charset_of;

/// A table as the statements rendered so far leave it.
#[derive(Debug, Clone)]
pub(super) struct TableState {
    table: Table,
    /// InnoDB keeps the hidden column of a full-text index it dropped.
    dropped_fulltext: bool,
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub(super) fn is_virtual(column: &Column) -> bool {
    column.generated.as_ref().is_some_and(|g| !g.stored)
}

impl TableState {
    fn new(table: &Table) -> Self {
        Self {
            table: table.clone(),
            dropped_fulltext: false,
        }
    }

    /// The table as the changes so far leave it.
    pub(super) fn table(&self) -> &Table {
        &self.table
    }

    /// A table created without naming an engine gets the server's default,
    /// which is taken for InnoDB; a loaded one has its engine.
    pub(super) fn is_innodb(&self) -> bool {
        let engine = self.table.options.engine.as_deref();
        engine.is_none_or(|e| e.eq_ignore_ascii_case("innodb"))
    }

    /// Whether the primary key or an index has `column` as a part.
    pub(super) fn is_in_key(&self, column: &str) -> bool {
        let table = &self.table;
        let in_pk = table.primary_key.iter().flat_map(|pk| &pk.columns);
        let in_index = table.indexes.iter().flat_map(|i| &i.parts);
        let in_index = in_index.filter_map(|p| p.column.as_ref());
        in_pk.chain(in_index).any(|c| same_name(c, column))
    }

    /// `method` is `FULLTEXT` or `SPATIAL`.
    fn has_index(&self, method: &str) -> bool {
        let is = |i: &Index| {
            let own = i.method.as_deref();
            own.is_some_and(|m| m.eq_ignore_ascii_case(method))
        };
        self.table.indexes.iter().any(is)
    }

    pub(super) fn has_fulltext_index(&self) -> bool {
        self.has_index("FULLTEXT")
    }

    pub(super) fn has_spatial_index(&self) -> bool {
        self.has_index("SPATIAL")
    }

    /// Such an index is kept on a hidden virtual column after all others.
    fn has_expression_index(&self) -> bool {
        let mut parts = self.table.indexes.iter().flat_map(|i| &i.parts);
        parts.any(|p| p.expression.is_some())
    }

    /// Whether `change` gives a virtual column that stays another place in the
    /// column order (an expression index has a hidden one).
    pub(super) fn shifts_virtual_column(&self, change: &TableChange) -> bool {
        let mut after = self.clone();
        after.apply(change);
        let (before, after) = (&self.table.columns, &after.table.columns);
        let shifted = before.iter().enumerate().any(|(i, c)| {
            let now = after.iter().position(|a| a.name == c.name);
            is_virtual(c) && now.is_some_and(|now| now != i)
        });
        shifted || self.has_expression_index() && before.len() != after.len()
    }

    /// Whether a foreign key, of another table or of this one, points at
    /// `column`. A key may spell the name in another case.
    pub(super) fn is_referenced(&self, column: &str) -> bool {
        let table = &self.table;
        let own = table.foreign_keys.iter().filter(|fk| self.is_own(fk));
        let own = own.flat_map(|fk| &fk.ref_columns);
        let inbound = table.referenced_by.iter().flat_map(|fk| &fk.ref_columns);
        own.chain(inbound).any(|c| same_name(c, column))
    }

    fn is_own(&self, fk: &ForeignKey) -> bool {
        let (a, b) = (&fk.ref_table, &self.table.table);
        same_name(&a.database, &b.database) && same_name(&a.name, &b.name)
    }

    pub(super) fn is_partitioned(&self) -> bool {
        let mut other = self.table.unsupported.iter();
        self.table.options.partition.is_some() || other.any(|o| o == "partitioned")
    }

    /// Whether InnoDB may add and drop columns of this table instantly.
    /// `KEY_BLOCK_SIZE` alone makes it compressed too.
    pub(super) fn has_instant_columns(&self) -> bool {
        let compressed = self.table.unsupported.iter().any(|o| {
            let o = o.to_ascii_lowercase();
            o == "row_format=compressed" || o.starts_with("key_block_size=")
        });
        !(compressed || self.has_fulltext_index() || self.dropped_fulltext)
    }

    /// Whether a column added at `position` comes after all others.
    pub(super) fn is_last(&self, position: &ColumnPosition) -> bool {
        match position {
            ColumnPosition::Last => true,
            ColumnPosition::First => self.table.columns.is_empty(),
            ColumnPosition::After { column } => {
                self.table.columns.last().is_some_and(|c| c.name == *column)
            }
        }
    }

    /// The charset of a text column that names none.
    pub(super) fn charset(&self) -> Option<String> {
        let options = &self.table.options;
        let of_collation = || options.collation.as_deref().map(charset_of);
        options.charset.clone().or_else(of_collation)
    }

    fn insert(&mut self, column: Column, position: &ColumnPosition) {
        let columns = &mut self.table.columns;
        let at = match position {
            ColumnPosition::First => 0,
            ColumnPosition::Last => columns.len(),
            ColumnPosition::After { column } => columns
                .iter()
                .position(|c| c.name == *column)
                .map_or(columns.len(), |i| i + 1),
        };
        columns.insert(at, column);
    }

    /// The columns a foreign key names follow a rename.
    fn rename_in_foreign_keys(&mut self, from: &str, to: &str) {
        let rename = |names: &mut Vec<String>| {
            for name in names.iter_mut().filter(|n| same_name(n, from)) {
                *name = to.to_owned();
            }
        };
        let own: Vec<bool> = self
            .table
            .foreign_keys
            .iter()
            .map(|fk| self.is_own(fk))
            .collect();
        for (fk, own) in self.table.foreign_keys.iter_mut().zip(own) {
            rename(&mut fk.columns);
            if own {
                rename(&mut fk.ref_columns);
            }
        }
        for fk in &mut self.table.referenced_by {
            rename(&mut fk.ref_columns);
        }
    }

    /// Follows `change`. Checks too, for [`super::design_issues`].
    pub(super) fn apply(&mut self, change: &TableChange) {
        let table = &mut self.table;
        match change {
            TableChange::AddColumn { column, position } => self.insert(column.clone(), position),
            TableChange::DropColumn { column } => {
                table.columns.retain(|c| c.name != column.name);
                if let Some(pk) = &mut table.primary_key {
                    pk.columns.retain(|c| *c != column.name);
                    if pk.columns.is_empty() {
                        table.primary_key = None;
                    }
                }
                for index in &mut table.indexes {
                    let kept = |c: &Option<String>| c.as_ref() != Some(&column.name);
                    index.parts.retain(|p| kept(&p.column));
                }
                table.indexes.retain(|i| !i.parts.is_empty());
            }
            TableChange::RenameColumn { from, column } => {
                for c in table.columns.iter_mut().filter(|c| c.name == *from) {
                    *c = column.clone();
                }
                let parts = table.indexes.iter_mut().flat_map(|i| &mut i.parts);
                for part in parts.filter(|p| p.column.as_ref() == Some(from)) {
                    part.column = Some(column.name.clone());
                }
                let in_pk = table.primary_key.iter_mut().flat_map(|pk| &mut pk.columns);
                for name in in_pk.filter(|c| *c == from) {
                    *name = column.name.clone();
                }
                self.rename_in_foreign_keys(from, &column.name);
            }
            TableChange::AlterColumn { from, to, position } => match position {
                Some(position) => {
                    table.columns.retain(|c| c.name != from.name);
                    self.insert(to.clone(), position);
                }
                None => {
                    for c in table.columns.iter_mut().filter(|c| c.name == from.name) {
                        *c = to.clone();
                    }
                }
            },
            TableChange::AddPrimaryKey { key } | TableChange::ReplacePrimaryKey { to: key, .. } => {
                table.primary_key = Some(key.clone());
            }
            TableChange::DropPrimaryKey { .. } => table.primary_key = None,
            TableChange::AddIndex { index } => table.indexes.push(index.clone()),
            TableChange::DropIndex { index } => {
                let before = self.has_fulltext_index();
                self.table.indexes.retain(|i| i.name != index.name);
                self.dropped_fulltext |= before && !self.has_fulltext_index();
            }
            TableChange::RenameIndex { from, index } => {
                for i in table.indexes.iter_mut().filter(|i| i.name == *from) {
                    i.name = index.name.clone();
                }
            }
            TableChange::SetOption { option } => match option {
                TableOption::Engine { engine } => table.options.engine = Some(engine.clone()),
                TableOption::DefaultCharset { charset, collation } => {
                    table.options.charset = Some(charset.clone());
                    table.options.collation = collation.clone();
                }
                TableOption::Comment { .. }
                | TableOption::AutoIncrement { .. }
                | TableOption::Tablespace { .. } => {}
            },
            TableChange::ConvertCharset {
                charset, collation, ..
            } => {
                table.options.charset = Some(charset.clone());
                table.options.collation = collation.clone();
                for c in &mut table.columns {
                    c.charset = None;
                    c.collation = None;
                }
            }
            TableChange::AddForeignKey { fk } => table.foreign_keys.push(fk.clone()),
            TableChange::DropForeignKey { fk } => {
                table.foreign_keys.retain(|f| f.name != fk.name);
            }
            TableChange::AddCheck { check } => table.checks.push(check.clone()),
            TableChange::DropCheck { check } => table.checks.retain(|c| c.name != check.name),
        }
    }
}

/// The tables of a diff, followed through its changes.
pub(super) struct Tables(Vec<TableState>);

impl Tables {
    pub(super) fn of(diff: &SchemaDiff) -> Self {
        Self(diff.tables.iter().map(TableState::new).collect())
    }

    /// `None` for a table the diff says nothing about.
    pub(super) fn get(&self, table: &TableRef) -> Option<&TableState> {
        self.0.iter().find(|t| t.table.table == *table)
    }

    pub(super) fn all(&self) -> impl Iterator<Item = &TableState> {
        self.0.iter()
    }

    pub(super) fn apply(&mut self, change: &SchemaChange) {
        match change {
            SchemaChange::CreateTable { table } => self.0.push(TableState::new(table)),
            SchemaChange::DropTable { table } => self.0.retain(|t| t.table.table != *table),
            SchemaChange::RenameTable { from, to } => {
                for t in &mut self.0 {
                    // Foreign keys follow the table.
                    let names = t.table.foreign_keys.iter_mut().map(|fk| &mut fk.ref_table);
                    for name in names.chain([&mut t.table.table]).filter(|n| **n == *from) {
                        name.name = to.clone();
                    }
                }
            }
            SchemaChange::AlterTable { table, change, .. } => {
                if let Some(t) = self.0.iter_mut().find(|t| t.table.table == *table) {
                    t.apply(change);
                }
            }
        }
    }
}
