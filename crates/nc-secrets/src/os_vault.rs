//! OS keychain vault: one hex-encoded 32-byte key per profile.

use crate::{KeyVault, ProfileKey, SecretError};
use nc_core::ProfileId;
use zeroize::Zeroizing;

const SERVICE: &str = "navichicken";

fn account(p: ProfileId) -> String {
    format!("profile/{p}")
}

fn kc(e: keyring::Error) -> SecretError {
    SecretError::Keychain(e.to_string())
}

#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeyVault;

impl OsKeyVault {
    pub fn new() -> Self {
        Self
    }

    fn entry(account: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, account).map_err(kc)
    }
}

impl KeyVault for OsKeyVault {
    fn load(&self, p: ProfileId) -> Result<Option<ProfileKey>, SecretError> {
        match Self::entry(&account(p))?.get_password() {
            Ok(h) => {
                let h = Zeroizing::new(h);
                ProfileKey::from_hex(&h).map(Some).ok_or_else(|| {
                    SecretError::Corrupt("keychain entry is not a 32-byte hex key".into())
                })
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(kc(e)),
        }
    }

    fn store(&self, p: ProfileId, k: &ProfileKey) -> Result<(), SecretError> {
        Self::entry(&account(p))?
            .set_password(&k.to_hex())
            .map_err(kc)
    }

    fn delete(&self, p: ProfileId) -> Result<(), SecretError> {
        match Self::entry(&account(p))?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(kc(e)),
        }
    }
}

/// Checks whether the OS keychain is usable: writes, reads back, then deletes a
/// throwaway `probe/<uuid>` entry. Never call from tests that must not touch the keychain.
pub fn probe_os_vault() -> bool {
    let acct = format!("probe/{}", uuid::Uuid::new_v4());
    let Ok(entry) = keyring::Entry::new(SERVICE, &acct) else {
        return false;
    };
    let ok =
        entry.set_password("probe").is_ok() && entry.get_password().is_ok_and(|v| v == "probe");
    let _ = entry.delete_credential();
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::ProfileId;

    #[test]
    fn account_name_format() {
        let p = ProfileId::new();
        assert_eq!(account(p), format!("profile/{p}"));
    }

    /// Touches the real OS keychain. Run with `NC_TEST_OS_KEYCHAIN=1 cargo test -- --ignored`.
    #[test]
    #[ignore = "writes to the real OS keychain; needs NC_TEST_OS_KEYCHAIN=1"]
    fn os_vault_roundtrip() {
        if std::env::var("NC_TEST_OS_KEYCHAIN").as_deref() != Ok("1") {
            return;
        }
        assert!(probe_os_vault());
        let v = OsKeyVault::new();
        let (p, k) = (ProfileId::new(), ProfileKey::generate());
        v.store(p, &k).unwrap();
        assert_eq!(v.load(p).unwrap().unwrap().as_bytes(), k.as_bytes());
        v.delete(p).unwrap();
        assert!(v.load(p).unwrap().is_none());
    }
}
