//! UI-agnostic core types shared by every Navichicken crate.

pub mod config;
pub mod driver;
pub mod error;
pub mod exec;
pub mod ids;
pub mod registry;
pub mod result_buffer;
pub mod safety;
pub mod schema;
pub mod secret;
pub mod sql;
pub mod tls;
pub mod value;

pub use config::*;
pub use driver::*;
pub use error::{NcError, NcResult, codes};
pub use exec::*;
pub use ids::*;
pub use registry::DriverRegistry;
pub use result_buffer::{BufferedResult, DEFAULT_MAX_BYTES, DEFAULT_MAX_ROWS, ResultBuffer};
pub use safety::{ConfirmReason, SafetyDecision, evaluate};
pub use schema::*;
pub use secret::*;
pub use sql::SqlFlavor;
pub use tls::TlsMaterial;
pub use value::{IpcValue, Value};
