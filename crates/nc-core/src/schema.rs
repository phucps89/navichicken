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
    /// The overload a Postgres function or procedure names, as
    /// `pg_get_function_identity_arguments` prints it (`a integer, text`).
    /// `None` for every other object, for MySQL, and to mean every overload
    /// of the name.
    #[serde(default)]
    pub signature: Option<String>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_ref_signature_defaults_to_none() {
        let json = r#"{"kind":"Function","database":"shop","schema":"s","name":"f","parent":null}"#;
        let o: ObjectRef = serde_json::from_str(json).unwrap();
        assert_eq!(o.signature, None);
        let with = ObjectRef {
            signature: Some("a integer".into()),
            ..o
        };
        let back: ObjectRef = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back, with);
    }
}
