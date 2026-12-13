//! Driver-neutral references to schema objects, used by the explorer and editor.

use serde::{Deserialize, Serialize};

/// A table (or view) addressed by database, optional schema and name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TableRef {
    pub database: String,
    pub schema: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum ObjectKind {
    Database,
    Schema,
    Table,
    View,
    Procedure,
    Function,
    Trigger,
    Sequence,
    Index,
}

/// One node of the object tree. `parent` names the owning table for triggers and indexes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ObjectRef {
    pub kind: ObjectKind,
    pub database: String,
    pub schema: Option<String>,
    pub name: String,
    pub parent: Option<String>,
}

/// Which objects to list: every object of `kind` inside `database` (and `schema`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ObjectScope {
    pub database: String,
    pub schema: Option<String>,
    pub kind: ObjectKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ColumnInfo {
    pub name: String,
    pub db_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub is_primary_key: bool,
    /// 1-based position in the table.
    pub ordinal: u32,
}

/// Keys that identify a row: the primary key, and unique keys whose columns are all NOT NULL.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TableKeys {
    pub primary: Vec<String>,
    pub unique_not_null: Vec<Vec<String>>,
}

/// A table and its column names, for editor autocompletion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CompletionTable {
    pub schema: Option<String>,
    pub name: String,
    pub columns: Vec<String>,
}
