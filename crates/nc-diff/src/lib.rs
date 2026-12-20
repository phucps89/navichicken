//! Structure diff (spec §5, design §8): compares an original table with the
//! designer's edited copy and orders the changes so they can run one by one.
//!
//! Elements are matched by their [`ElementId`](nc_core::model::ElementId)
//! only, so a rename stays a rename. Depends on `nc-core` only, never on a
//! driver; Phase 4 (schema compare) reuses [`order_changes`].
//!
//! Before a draft is diffed, [`validate_table`] reports what no server would
//! accept or what the designer must not change; when the table is read
//! again (a concurrent change, a partly applied MySQL change, a restart),
//! [`merge_draft`] carries the draft over to it, keeping the ids.
//!
//! **Change groups.** Most changes render to their own statement. A few must
//! take effect together, because MySQL requires an `AUTO_INCREMENT` column
//! to be the first part of a key at the end of every statement (error 1075):
//! a new `AUTO_INCREMENT` column and the key added for it, and the drop and
//! add of a changed index that keys such a column. Likewise MySQL keeps an
//! index on the columns of every foreign key (error 1553): the drops of the
//! last indexes that back a foreign key the draft keeps, and the add of the
//! one that backs it next, share a group. And MySQL refuses a nullable
//! primary key column (error 1171): a column made nullable as the
//! `ReplacePrimaryKey` takes it out of the key shares that change's group.
//! These carry the same `SchemaChange::AlterTable::group` (numbered from 1
//! in order of appearance), sit next to each other in the ordered diff, and
//! a MySQL renderer emits each group as one `ALTER TABLE`; a Postgres
//! renderer may emit the members one by one. The members describe one
//! statement, each as the earlier ones leave the table (a column may have a
//! rename and then a new definition); the renderer writes one clause per
//! column. A new table keeps the index that keys such a column inside its
//! `CreateTable` instead.

mod diff;
mod merge;
mod order;
mod validate;

pub use diff::diff_table;
pub use merge::{MergeOutcome, merge_draft};
pub use order::order_changes;
pub use validate::validate_table;

/// Tables and helpers shared by the test modules.
#[cfg(test)]
pub(crate) mod fixtures {
    use nc_core::model::*;
    use nc_core::schema::TableRef;

    pub fn tref(name: &str) -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: None,
            name: name.into(),
        }
    }

    pub fn column(name: &str, data_type: &str) -> Column {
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

    pub fn primary_key(columns: &[&str]) -> PrimaryKey {
        PrimaryKey {
            id: ElementId::new(),
            name: None,
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unsupported: vec![],
        }
    }

    pub fn index(name: &str, column: &str) -> Index {
        Index {
            id: ElementId::new(),
            name: name.into(),
            parts: vec![IndexPart {
                column: Some(column.into()),
                expression: None,
                length: None,
                descending: false,
            }],
            unique: false,
            method: None,
            is_constraint: false,
            predicate: None,
            unsupported: vec![],
        }
    }

    pub fn foreign_key(name: &str, column: &str, ref_table: &str) -> ForeignKey {
        ForeignKey {
            id: ElementId::new(),
            name: name.into(),
            columns: vec![column.into()],
            ref_table: tref(ref_table),
            ref_columns: vec!["id".into()],
            on_delete: FkAction::Cascade,
            on_update: FkAction::NoAction,
            unsupported: vec![],
        }
    }

    pub fn check(name: &str, expression: &str) -> Check {
        Check {
            id: ElementId::new(),
            name: name.into(),
            expression: expression.into(),
            unsupported: vec![],
        }
    }

    /// `shop.orders (id int PK, customer_id int, note varchar(20))` and an
    /// identical draft (same ids).
    pub fn orders() -> (Table, Table) {
        let mut id = column("id", "int");
        id.nullable = false;
        let table = Table {
            id: ElementId::new(),
            table: tref("orders"),
            columns: vec![
                id,
                column("customer_id", "int"),
                column("note", "varchar(20)"),
            ],
            primary_key: Some(primary_key(&["id"])),
            indexes: vec![],
            foreign_keys: vec![],
            checks: vec![],
            options: TableOptions {
                engine: Some("InnoDB".into()),
                auto_increment: Some(1),
                ..TableOptions::default()
            },
            referenced_by: vec![],
            has_rows: Some(true),
            unsupported: vec![],
        };
        (table.clone(), table)
    }

    /// [`orders`] plus index `ix_customer (customer_id)` and FK
    /// `fk_customer (customer_id) -> customers (id)`.
    pub fn orders_with_keys() -> (Table, Table) {
        let (mut table, _) = orders();
        table.indexes = vec![index("ix_customer", "customer_id")];
        table.foreign_keys = vec![foreign_key("fk_customer", "customer_id", "customers")];
        (table.clone(), table)
    }

    /// The variant name of each change (the table change for `AlterTable`).
    pub fn kinds(changes: &[SchemaChange]) -> Vec<&'static str> {
        changes
            .iter()
            .map(|c| match c {
                SchemaChange::CreateTable { .. } => "CreateTable",
                SchemaChange::DropTable { .. } => "DropTable",
                SchemaChange::RenameTable { .. } => "RenameTable",
                SchemaChange::AlterTable { change, .. } => match change {
                    TableChange::AddColumn { .. } => "AddColumn",
                    TableChange::DropColumn { .. } => "DropColumn",
                    TableChange::RenameColumn { .. } => "RenameColumn",
                    TableChange::AlterColumn { .. } => "AlterColumn",
                    TableChange::AddPrimaryKey { .. } => "AddPrimaryKey",
                    TableChange::DropPrimaryKey { .. } => "DropPrimaryKey",
                    TableChange::ReplacePrimaryKey { .. } => "ReplacePrimaryKey",
                    TableChange::AddIndex { .. } => "AddIndex",
                    TableChange::DropIndex { .. } => "DropIndex",
                    TableChange::RenameIndex { .. } => "RenameIndex",
                    TableChange::AddForeignKey { .. } => "AddForeignKey",
                    TableChange::DropForeignKey { .. } => "DropForeignKey",
                    TableChange::AddCheck { .. } => "AddCheck",
                    TableChange::DropCheck { .. } => "DropCheck",
                    TableChange::SetOption { .. } => "SetOption",
                    TableChange::ConvertCharset { .. } => "ConvertCharset",
                },
            })
            .collect()
    }

    /// The group of each change (`None` for table-level changes).
    pub fn groups(changes: &[SchemaChange]) -> Vec<Option<u32>> {
        changes
            .iter()
            .map(|c| match c {
                SchemaChange::AlterTable { group, .. } => *group,
                _ => None,
            })
            .collect()
    }

    /// The table changes of a diff, in order.
    pub fn table_changes(changes: &[SchemaChange]) -> Vec<&TableChange> {
        changes
            .iter()
            .filter_map(|c| match c {
                SchemaChange::AlterTable { change, .. } => Some(change),
                _ => None,
            })
            .collect()
    }
}
