//! UI-agnostic core types shared by every Navichicken crate.

pub mod config;
pub mod error;
pub mod ids;
pub mod secret;
pub mod value;

pub use config::*;
pub use error::{NcError, NcResult, codes};
pub use ids::*;
pub use secret::*;
pub use value::{IpcValue, Value};
