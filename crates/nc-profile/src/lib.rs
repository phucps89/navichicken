//! Profiles: an isolated workspace per profile, stored in a SQLCipher database
//! whose 32-byte key lives in the OS keychain or is wrapped by a master passphrase.

mod db;
mod manager;
mod migrations;
mod paths;
mod repo;
mod settings;
mod transfer;

pub use db::ProfileDb;
pub use manager::{NewProtection, OpenProfile, ProfileManager};
pub use paths::{AppPaths, DATA_DIR_ENV, DataDirSource};
pub use repo::*;
pub use settings::{AppSettings, ProfileMeta, ProtectionKind, Theme};
pub use transfer::*;

use nc_core::{NcError, codes};

pub(crate) fn io_err(e: impl std::fmt::Display) -> NcError {
    NcError::new(codes::PROFILE_IO).with_detail(e.to_string())
}
