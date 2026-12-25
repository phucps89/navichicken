//! Normalized schema model (spec §7.3) the table designer edits and the
//! differ compares.
//!
//! Every element carries an [`ElementId`] assigned fresh by each
//! `load_model`: ids mean something only inside one design session, where
//! they let the differ tell a rename from a drop and a create.

use crate::schema::{ObjectKind, TableRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Identity of a model element within one design session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(transparent)]
pub struct ElementId(pub String);

impl ElementId {
    /// A new random id (UUID v4, simple form: 32 hex digits).
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().simple().to_string())
    }
}

impl Default for ElementId {
    fn default() -> Self {
        Self::new()
    }
}

/// The objects of one database (or schema). Phase 3a's `load_model` fills
/// `tables` and `defaults` only; the other lists are declared for Phase 4.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct SchemaModel {
    pub tables: Vec<Table>,
    pub views: Vec<View>,
    pub routines: Vec<Routine>,
    pub triggers: Vec<Trigger>,
    pub sequences: Vec<Sequence>,
    pub custom_types: Vec<CustomType>,
    pub defaults: ModelDefaults,
}

/// Database-level defaults (MySQL database charset and collation).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ModelDefaults {
    pub charset: Option<String>,
    pub collation: Option<String>,
}

/// What `load_model` reads: one database (and schema), and the named tables
/// in it, or every table when `tables` is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ModelScope {
    pub database: String,
    pub schema: Option<String>,
    pub tables: Option<Vec<String>>,
    /// How long each read waits for a lock on a table (the designer's DDL
    /// lock timeout), `None`: as long as the metadata timeout allows. A
    /// lock wait past it makes `has_rows` `None` ("may have rows"); on a
    /// structural read it fails with `ddl.table_busy {secs}`.
    #[serde(default)]
    pub lock_timeout_secs: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct View {
    pub id: ElementId,
    pub name: TableRef,
    pub definition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct Routine {
    pub id: ElementId,
    /// [`ObjectKind::Procedure`] or [`ObjectKind::Function`].
    pub kind: ObjectKind,
    pub name: TableRef,
    /// Argument types, for overloaded Postgres routines.
    pub signature: Option<String>,
    pub definition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct Trigger {
    pub id: ElementId,
    pub name: String,
    pub table: TableRef,
    pub definition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct Sequence {
    pub id: ElementId,
    pub name: TableRef,
    pub definition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct CustomType {
    pub id: ElementId,
    pub name: TableRef,
    pub definition: String,
}

/// One table as the designer edits it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct Table {
    pub id: ElementId,
    pub table: TableRef,
    /// In table order.
    pub columns: Vec<Column>,
    pub primary_key: Option<PrimaryKey>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    pub checks: Vec<Check>,
    pub options: TableOptions,
    /// Foreign keys of other tables that point at this one.
    pub referenced_by: Vec<InboundForeignKey>,
    /// Whether the table holds at least one row; `None` when unknown (a new
    /// table, or not read).
    pub has_rows: Option<bool>,
    /// Table attributes no renderer can reproduce.
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct Column {
    pub id: ElementId,
    pub name: String,
    /// Normalized by the dialect (`SqlDialect::normalize_type`).
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<ColumnDefault>,
    pub auto_increment: bool,
    pub identity: Option<IdentityKind>,
    pub comment: Option<String>,
    /// Set only when it differs from the table default. Read-only in the
    /// designer, re-emitted by renderers (as are `collation`, `generated`
    /// and `on_update`).
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub generated: Option<GeneratedColumn>,
    pub on_update: Option<String>,
    /// Attributes no renderer can reproduce (e.g. `"srid"`, `"invisible"`).
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ColumnDefault {
    /// A constant, rendered as a literal of the column's type.
    Literal { value: String },
    /// SQL rendered as written (`CURRENT_TIMESTAMP`, `now()`, ..).
    Expression { sql: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum IdentityKind {
    Always,
    ByDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct GeneratedColumn {
    pub expression: String,
    pub stored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct PrimaryKey {
    pub id: ElementId,
    pub name: Option<String>,
    pub columns: Vec<String>,
    /// Attributes no renderer can reproduce (Postgres `"include"`,
    /// `"deferrable"`, `"initially_deferred"`): such a key is not changed by
    /// the designer (`ddl.read_only_element`), only kept or dropped.
    #[serde(default)]
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct Index {
    pub id: ElementId,
    pub name: String,
    pub parts: Vec<IndexPart>,
    pub unique: bool,
    pub method: Option<String>,
    /// Backs a `UNIQUE` constraint (Postgres) rather than being a plain index.
    pub is_constraint: bool,
    /// Partial index `WHERE` clause.
    pub predicate: Option<String>,
    pub unsupported: Vec<String>,
}

/// One key part: a column (with an optional prefix length) or an expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct IndexPart {
    pub column: Option<String>,
    pub expression: Option<String>,
    pub length: Option<u32>,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ForeignKey {
    pub id: ElementId,
    pub name: String,
    pub columns: Vec<String>,
    pub ref_table: TableRef,
    pub ref_columns: Vec<String>,
    pub on_delete: FkAction,
    pub on_update: FkAction,
    /// Attributes no renderer can reproduce (Postgres `"deferrable"`,
    /// `"initially_deferred"`, `"match_full"`, `"match_partial"`): such a key
    /// is not changed by the designer (`ddl.read_only_element`), only kept or
    /// dropped.
    #[serde(default)]
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum FkAction {
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct Check {
    pub id: ElementId,
    pub name: String,
    pub expression: String,
    /// Attributes no renderer can reproduce (MySQL `"not_enforced"`,
    /// Postgres `"no_inherit"`): such a check is not changed by the designer
    /// (`ddl.read_only_element`), only kept or dropped.
    #[serde(default)]
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct TableOptions {
    pub engine: Option<String>,
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub comment: Option<String>,
    /// The next `AUTO_INCREMENT` value (not part of the fingerprint).
    pub auto_increment: Option<u64>,
    pub tablespace: Option<String>,
    /// Partitioning clause, read-only.
    pub partition: Option<String>,
}

/// A foreign key of another table that references this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct InboundForeignKey {
    pub name: String,
    /// The referencing table.
    pub table: TableRef,
    /// Its columns.
    pub columns: Vec<String>,
    /// The columns of this table they reference.
    pub ref_columns: Vec<String>,
}

/// Where a column goes (MySQL only; Postgres always appends).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ColumnPosition {
    First,
    After { column: String },
    Last,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TableOption {
    Engine {
        engine: String,
    },
    DefaultCharset {
        charset: String,
        collation: Option<String>,
    },
    Comment {
        comment: Option<String>,
    },
    AutoIncrement {
        value: u64,
    },
    Tablespace {
        tablespace: String,
    },
}

/// One change to an existing table. Each renders to one statement or a
/// fixed pair, so every statement keeps its own label and a failure stops
/// at a known point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
// Plain values crossing IPC, built once per preview: boxing the columns
// would only complicate every constructor and match.
#[allow(clippy::large_enum_variant)]
pub enum TableChange {
    AddColumn {
        column: Column,
        position: ColumnPosition,
    },
    DropColumn {
        column: Column,
    },
    RenameColumn {
        from: String,
        column: Column,
    },
    AlterColumn {
        from: Column,
        to: Column,
        position: Option<ColumnPosition>,
    },
    AddPrimaryKey {
        key: PrimaryKey,
    },
    DropPrimaryKey {
        key: PrimaryKey,
    },
    ReplacePrimaryKey {
        from: PrimaryKey,
        to: PrimaryKey,
    },
    AddIndex {
        index: Index,
    },
    DropIndex {
        index: Index,
    },
    RenameIndex {
        from: String,
        index: Index,
    },
    AddForeignKey {
        fk: ForeignKey,
    },
    DropForeignKey {
        fk: ForeignKey,
    },
    AddCheck {
        check: Check,
    },
    DropCheck {
        check: Check,
    },
    SetOption {
        option: TableOption,
    },
    /// MySQL `CONVERT TO CHARACTER SET`: also rewrites `affected_columns`.
    ConvertCharset {
        charset: String,
        collation: Option<String>,
        affected_columns: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SchemaChange {
    CreateTable {
        table: Table,
    },
    DropTable {
        table: TableRef,
    },
    RenameTable {
        from: TableRef,
        to: String,
    },
    AlterTable {
        table: TableRef,
        /// The altered table's `has_rows`, which some labels depend on.
        has_rows: Option<bool>,
        change: TableChange,
        /// Changes of one table that share a group sit next to each other in
        /// an ordered diff and must take effect together: MySQL renders them
        /// as one `ALTER TABLE` (an `AUTO_INCREMENT` column must be keyed by
        /// the end of every statement, error 1075); Postgres may render them
        /// one by one. Groups are numbered from 1 in order of appearance;
        /// `None` for a change that stands alone. Set by `nc-diff`.
        #[serde(default)]
        group: Option<u32>,
    },
}

/// Ordered changes, as the differ produced them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct SchemaDiff {
    pub changes: Vec<SchemaChange>,
    /// Every existing table the changes alter, as it was loaded: before any
    /// of them ran and under the name it had then. Renderers read from it
    /// what decides how a change runs (its engine, indexes, columns, charset).
    /// A table missing here is one nothing is known about; a created one is
    /// in its `CreateTable`.
    #[serde(default)]
    pub tables: Vec<Table>,
}

impl SchemaDiff {
    /// Whether there is nothing to run, whatever `tables` holds.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

/// A problem in a draft that stops it from being previewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct ValidationIssue {
    /// The element at fault; `None` for the table itself.
    pub element: Option<ElementId>,
    /// `name`, `data_type`, `default`, `columns`, `ref_columns`,
    /// `expression` or `option`.
    pub field: Option<String>,
    /// An error code from [`crate::codes`] (`ddl.*`).
    pub code: String,
    pub params: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    Column,
    PrimaryKey,
    Index,
    ForeignKey,
    Check,
    Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConflictReason {
    RemovedOnServer,
    ChangedOnServer {
        field: String,
        draft_value: String,
    },
    NameTakenOnServer,
    /// A pending swap (or cycle) of names among elements of identical
    /// definition, with no record of what ran: the server looks the same
    /// whether it ran or not. The swap stays pending until the user keeps
    /// it or drops it.
    SwapMayHaveRun,
}

/// A draft edit that collides with a change made on the server meanwhile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub struct MergeConflict {
    pub kind: ElementKind,
    pub id: ElementId,
    pub name: String,
    pub reason: ConflictReason,
}

/// SHA-256 (lower-case hex) of the canonical JSON of `t` with every id
/// emptied, `options.auto_increment` and `has_rows` cleared, and the
/// indexes, foreign keys, checks and inbound foreign keys sorted by name
/// (column order is kept: it is part of the table). Inbound foreign keys
/// count, since a new one changes what may be edited.
pub fn table_fingerprint(t: &Table) -> String {
    let mut t = t.clone();
    let blank = || ElementId(String::new());
    t.id = blank();
    t.options.auto_increment = None;
    t.has_rows = None;
    for c in &mut t.columns {
        c.id = blank();
    }
    if let Some(pk) = &mut t.primary_key {
        pk.id = blank();
    }
    for i in &mut t.indexes {
        i.id = blank();
    }
    for fk in &mut t.foreign_keys {
        fk.id = blank();
    }
    for c in &mut t.checks {
        c.id = blank();
    }
    t.indexes.sort_by(|a, b| a.name.cmp(&b.name));
    t.foreign_keys.sort_by(|a, b| a.name.cmp(&b.name));
    t.checks.sort_by(|a, b| a.name.cmp(&b.name));
    // Names of inbound keys are unique per referencing table only.
    t.referenced_by.sort_by(|a, b| {
        (&a.name, &a.table.database, &a.table.schema, &a.table.name).cmp(&(
            &b.name,
            &b.table.database,
            &b.table.schema,
            &b.table.name,
        ))
    });
    let json = serde_json::to_vec(&t).expect("a table serializes to JSON");
    Sha256::digest(&json)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::TableRef;

    fn tref(name: &str) -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn column(name: &str, data_type: &str) -> Column {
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

    fn index(name: &str, column: &str) -> Index {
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

    fn foreign_key(name: &str, column: &str, ref_table: &str) -> ForeignKey {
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

    fn check(name: &str, expression: &str) -> Check {
        Check {
            id: ElementId::new(),
            name: name.into(),
            expression: expression.into(),
            unsupported: vec![],
        }
    }

    fn inbound(name: &str, table: &str) -> InboundForeignKey {
        InboundForeignKey {
            name: name.into(),
            table: tref(table),
            columns: vec!["order_id".into()],
            ref_columns: vec!["id".into()],
        }
    }

    /// The same table every call, with fresh ids.
    fn orders() -> Table {
        Table {
            id: ElementId::new(),
            table: tref("orders"),
            columns: vec![
                column("id", "int"),
                column("customer_id", "int"),
                column("note", "varchar(20)"),
            ],
            primary_key: Some(PrimaryKey {
                id: ElementId::new(),
                name: None,
                columns: vec!["id".into()],
                unsupported: vec![],
            }),
            indexes: vec![index("ix_a", "note"), index("ix_b", "customer_id")],
            foreign_keys: vec![
                foreign_key("fk_a", "customer_id", "customers"),
                foreign_key("fk_b", "note", "notes"),
            ],
            checks: vec![check("ck_a", "id > 0"), check("ck_b", "note <> ''")],
            options: TableOptions {
                engine: Some("InnoDB".into()),
                auto_increment: Some(1),
                ..TableOptions::default()
            },
            referenced_by: vec![],
            has_rows: Some(true),
            unsupported: vec![],
        }
    }

    #[test]
    fn element_id_is_a_simple_uuid() {
        let a = ElementId::new();
        assert_eq!(a.0.len(), 32);
        assert!(a.0.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, ElementId::new());
        assert_eq!(serde_json::to_value(&a).unwrap(), serde_json::json!(a.0));
    }

    #[test]
    fn fingerprint_ignores_ids_auto_increment_and_rows() {
        let a = orders();
        let fp = table_fingerprint(&a);
        assert_eq!(fp.len(), 64);
        assert!(fp.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));

        let mut b = orders();
        assert_ne!(a.id, b.id);
        assert_ne!(a.columns[0].id, b.columns[0].id);
        b.options.auto_increment = Some(900);
        b.has_rows = None;
        assert_eq!(fp, table_fingerprint(&b));

        let mut retyped = a.clone();
        retyped.columns[2].data_type = "varchar(30)".into();
        assert_ne!(fp, table_fingerprint(&retyped));

        let mut keys_reordered = a.clone();
        keys_reordered.indexes.reverse();
        keys_reordered.foreign_keys.reverse();
        keys_reordered.checks.reverse();
        assert_eq!(fp, table_fingerprint(&keys_reordered));

        let mut columns_reordered = a.clone();
        columns_reordered.columns.swap(0, 1);
        assert_ne!(fp, table_fingerprint(&columns_reordered));

        let mut engine = a.clone();
        engine.options.engine = Some("MyISAM".into());
        assert_ne!(fp, table_fingerprint(&engine));
    }

    #[test]
    fn fingerprint_includes_inbound_foreign_keys() {
        let a = orders();
        let mut b = a.clone();
        b.referenced_by
            .push(inbound("fk_items_order", "order_items"));
        assert_ne!(table_fingerprint(&a), table_fingerprint(&b));

        b.referenced_by.push(inbound("fk_refunds_order", "refunds"));
        let mut c = b.clone();
        c.referenced_by.reverse();
        assert_eq!(table_fingerprint(&b), table_fingerprint(&c));
    }

    /// Task-1-review I1: an attribute the designer cannot reproduce on a
    /// constraint is part of what the fingerprint guards.
    #[test]
    fn fingerprint_includes_constraint_unsupported_attributes() {
        let a = orders();
        let fp = table_fingerprint(&a);

        let mut pk = a.clone();
        pk.primary_key.as_mut().unwrap().unsupported = vec!["include".into()];
        let mut fk = a.clone();
        fk.foreign_keys[0].unsupported = vec!["deferrable".into()];
        let mut ck = a.clone();
        ck.checks[1].unsupported = vec!["not_enforced".into()];
        for changed in [&pk, &fk, &ck] {
            assert_ne!(fp, table_fingerprint(changed));
        }
        // Still sorted by name: the attribute moves with its constraint.
        let mut fk_reordered = fk.clone();
        fk_reordered.foreign_keys.reverse();
        assert_eq!(table_fingerprint(&fk), table_fingerprint(&fk_reordered));
    }

    /// Drafts saved before the field existed still load (empty list).
    #[test]
    fn constraint_unsupported_defaults_to_empty() {
        let pk: PrimaryKey =
            serde_json::from_value(serde_json::json!({"id": "a", "name": null, "columns": ["id"]}))
                .unwrap();
        assert!(pk.unsupported.is_empty());
        let check: Check = serde_json::from_value(
            serde_json::json!({"id": "b", "name": "ck", "expression": "id > 0"}),
        )
        .unwrap();
        assert!(check.unsupported.is_empty());
        let mut fk = serde_json::to_value(orders().foreign_keys[0].clone()).unwrap();
        fk.as_object_mut().unwrap().remove("unsupported");
        let fk: ForeignKey = serde_json::from_value(fk).unwrap();
        assert!(fk.unsupported.is_empty());
    }

    #[test]
    fn schema_diff_and_changes_serialize_tagged() {
        assert!(SchemaDiff::default().is_empty());
        let diff = SchemaDiff {
            changes: vec![SchemaChange::AlterTable {
                table: tref("orders"),
                has_rows: Some(false),
                change: TableChange::SetOption {
                    option: TableOption::AutoIncrement { value: 10 },
                },
                group: None,
            }],
            tables: vec![],
        };
        assert!(!diff.is_empty());
        let only_tables = SchemaDiff {
            tables: vec![orders()],
            ..SchemaDiff::default()
        };
        assert!(only_tables.is_empty());
        let json = serde_json::to_value(&diff).unwrap();
        assert_eq!(json["changes"][0]["kind"], "alter_table");
        assert_eq!(json["changes"][0]["change"]["kind"], "set_option");
        assert_eq!(
            json["changes"][0]["change"]["option"],
            serde_json::json!({"kind": "auto_increment", "value": 10})
        );
        assert_eq!(json["changes"][0]["group"], serde_json::Value::Null);
        let back: SchemaDiff = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, diff);
        // A diff saved before `tables` and `group` existed still loads.
        let mut old = json;
        old.as_object_mut().unwrap().remove("tables");
        old["changes"][0].as_object_mut().unwrap().remove("group");
        assert_eq!(serde_json::from_value::<SchemaDiff>(old).unwrap(), diff);
        assert_eq!(
            serde_json::to_value(ColumnPosition::After {
                column: "id".into()
            })
            .unwrap(),
            serde_json::json!({"kind": "after", "column": "id"})
        );
        assert_eq!(serde_json::to_value(FkAction::SetNull).unwrap(), "set_null");
        assert_eq!(
            serde_json::to_value(IdentityKind::ByDefault).unwrap(),
            "by_default"
        );
    }
}
