//! MongoDB driver for Navichicken.
//!
//! * [`shell_json`]: the shell-JSON users type into the filter, projection,
//!   sort, pipeline and document editors (Extended JSON v2 plus the mongosh
//!   constructors), parsed to BSON and formatted back without loss.

pub mod shell_json;
