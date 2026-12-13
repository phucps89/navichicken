//! Streaming execution contract between a SQL session and whoever consumes its results.

use crate::error::NcResult;
use crate::schema::TableRef;
use crate::value::Value;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::ops::ControlFlow;

/// Default number of rows a driver reads per batch (spec: first page is 500 rows).
pub const DEFAULT_FETCH_BATCH: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ColumnMeta {
    pub name: String,
    pub db_type: String,
    pub nullable: Option<bool>,
    pub is_primary_key: bool,
    /// Table the column was read from, when the server reports it.
    pub source_table: Option<TableRef>,
    /// The column's name in `source_table`, which differs from `name` when
    /// the query renames it (`SELECT id AS x`). `None` for expressions and
    /// whenever `source_table` is `None`.
    #[serde(default)]
    pub source_column: Option<String>,
}

/// One step of a statement's output. A statement may produce several results;
/// each is `ResultStart`, zero or more `Rows`, then `ResultEnd`. Statements that
/// return no rows may send only `ResultEnd`.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecEvent {
    ResultStart {
        columns: Vec<ColumnMeta>,
    },
    Rows(Vec<Vec<Value>>),
    ResultEnd {
        affected: Option<u64>,
        last_insert_id: Option<u64>,
    },
}

/// Receives execution events. Returning `Break` tells the driver to stop reading
/// (for example when the buffer is full); the driver then returns `Ok(())`.
pub trait ExecSink: Send {
    fn on_event(&mut self, ev: ExecEvent) -> ControlFlow<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecOptions {
    /// Rows per `ExecEvent::Rows` batch.
    pub fetch_batch: usize,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            fetch_batch: DEFAULT_FETCH_BATCH,
        }
    }
}

/// Cancels the statement currently running on one session. Usable while the
/// session itself is borrowed by `execute`.
#[async_trait]
pub trait QueryCanceller: Send + Sync {
    /// Stops the statement running on the session right now, if any. That
    /// statement's `execute` then returns `Err` with code `db.query_canceled`
    /// ([`crate::codes::QUERY_CANCELED`]) and the session stays usable. With
    /// nothing running this is a no-op that returns `Ok(())`; it never affects a
    /// statement started later.
    async fn cancel(&self) -> NcResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_options_default_batch_is_500() {
        assert_eq!(ExecOptions::default().fetch_batch, 500);
    }

    #[test]
    fn column_meta_serde_roundtrip() {
        let c = ColumnMeta {
            name: "id".into(),
            db_type: "BIGINT".into(),
            nullable: Some(false),
            is_primary_key: true,
            source_table: Some(TableRef {
                database: "shop".into(),
                schema: Some("public".into()),
                name: "users".into(),
            }),
            source_column: Some("user_id".into()),
        };
        let back: ColumnMeta = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(c, back);
        // Older JSON without `source_column` still reads (as None).
        let old = r#"{"name":"x","db_type":"INT","nullable":null,"is_primary_key":false,"source_table":null}"#;
        let m: ColumnMeta = serde_json::from_str(old).unwrap();
        assert_eq!(m.source_column, None);
    }
}
