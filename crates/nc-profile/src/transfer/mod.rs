//! Encrypted profile export/import (`.ncprofile`, spec §11.4). The file is always
//! age-encrypted under a passphrase; there is no plaintext export path.

mod bundle;
mod export;
mod import;
mod key_path;
#[cfg(test)]
mod tests;

pub use bundle::{BundledConnection, BundledProfile, FORMAT_VERSION, ProfileBundle};
pub use export::{ExportOptions, export_profile, validate_export_passphrase};
pub use import::{
    ConflictResolution, ImportItem, ImportPreview, ImportReport, apply_import, preview_import,
    read_bundle,
};
