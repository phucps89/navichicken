//! UI-agnostic core types shared by every Navichicken crate.

pub mod config;
pub mod data_edit;
pub mod ddl;
pub mod document;
pub mod driver;
pub mod error;
pub mod exec;
pub mod ids;
pub mod kv;
pub mod model;
pub mod paging;
pub mod redact;
pub mod registry;
pub mod result_buffer;
pub mod safety;
pub mod schema;
pub mod secret;
pub mod sql;
#[cfg(test)]
pub(crate) mod testutil;
pub mod tls;
pub mod value;
pub mod value_order;

pub use config::*;
pub use data_edit::{PlannedStatement, RowEdit, plan_edits, plan_edits_only};
pub use driver::*;
pub use error::{NcError, NcResult, codes};
pub use exec::*;
pub use ids::*;
pub use paging::{
    ColumnFilter, FilterOp, MAX_FILTER_VALUES, PageRequest, SortSpec, build_count_select,
    build_paged_select,
};
pub use redact::{RedactingWriter, redact_redis_line, redact_sql, redact_uri};
pub use registry::DriverRegistry;
pub use result_buffer::{BufferedResult, DEFAULT_MAX_BYTES, DEFAULT_MAX_ROWS, ResultBuffer};
pub use safety::{ConfirmReason, SafetyDecision, evaluate};
pub use schema::*;
pub use secret::*;
pub use sql::{DangerReason, LexerMode, SqlFlavor, StatementKind};
pub use tls::TlsMaterial;
pub use value::{IpcBytes, IpcValue, Value};
