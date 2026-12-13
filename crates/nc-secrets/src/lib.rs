//! Per-profile key storage (OS keychain or passphrase-wrapped file) and the
//! `SecretStore` abstraction over the encrypted profile database.

mod memory;
mod os_vault;
mod passphrase_vault;
mod vault;

pub use memory::{InMemoryStore, SecretStore};
pub use os_vault::{OsKeyVault, probe_os_vault};
pub use passphrase_vault::PassphraseKeyVault;
pub use vault::{InMemoryKeyVault, KeyVault, ProfileKey};

use nc_core::{NcError, codes};

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("wrong passphrase")]
    BadPassphrase,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("keychain error: {0}")]
    Keychain(String),
    #[error("stored key is corrupt: {0}")]
    Corrupt(String),
}

impl From<SecretError> for NcError {
    fn from(e: SecretError) -> Self {
        let code = match &e {
            SecretError::BadPassphrase => codes::SECRETS_BAD_PASSPHRASE,
            SecretError::Io(_) => codes::SECRETS_IO,
            SecretError::Keychain(_) => codes::SECRETS_KEYCHAIN,
            SecretError::Corrupt(_) => codes::SECRETS_CORRUPT,
        };
        let err = NcError::new(code);
        match e {
            SecretError::BadPassphrase => err,
            other => err.with_detail(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_error_maps_to_codes() {
        assert_eq!(
            NcError::from(SecretError::BadPassphrase).code,
            "secrets.bad_passphrase"
        );
        assert_eq!(
            NcError::from(SecretError::Keychain("x".into())).code,
            "secrets.keychain"
        );
        assert_eq!(
            NcError::from(SecretError::Corrupt("x".into())).code,
            "secrets.corrupt"
        );
        let io = std::io::Error::other("boom");
        assert_eq!(NcError::from(SecretError::Io(io)).code, "secrets.io");
    }
}
