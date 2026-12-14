//! MongoDB driver for Navichicken.
//!
//! * [`guard`]: detects `$out`/`$merge` write stages in aggregation pipelines.
//! * [`shell_json`]: the shell-JSON users type into the filter, projection,
//!   sort, pipeline and document editors (Extended JSON v2 plus the mongosh
//!   constructors), parsed to BSON and formatted back without loss.

pub mod guard;
pub mod shell_json;

pub use guard::{classify_pipeline, pipeline_write_stage};
