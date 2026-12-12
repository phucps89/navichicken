use crate::{AppPaths, AppSettings, ProfileDb, ProfileMeta, ProtectionKind, io_err};
use chrono::Utc;
use nc_core::{NcError, NcResult, ProfileId, codes};
use nc_secrets::{KeyVault, PassphraseKeyVault, ProfileKey};
use secrecy::SecretString;
use std::sync::Arc;

pub enum NewProtection {
    OsKeychain,
    Passphrase(SecretString),
}

pub struct OpenProfile {
    pub meta: ProfileMeta,
    pub db: ProfileDb,
}

pub struct ProfileManager {
    paths: AppPaths,
    os_vault: Option<Arc<dyn KeyVault>>,
    passphrase_vault: PassphraseKeyVault,
}

fn not_found() -> NcError {
    NcError::new(codes::PROFILE_NOT_FOUND)
}

impl ProfileManager {
    pub fn new(paths: AppPaths, os_vault: Option<Arc<dyn KeyVault>>) -> Self {
        let passphrase_vault = PassphraseKeyVault::new(paths.profiles_dir());
        Self {
            paths,
            os_vault,
            passphrase_vault,
        }
    }

    /// Replaces the passphrase vault (tests use a low scrypt work factor).
    #[must_use]
    pub fn with_passphrase_vault(mut self, v: PassphraseKeyVault) -> Self {
        self.passphrase_vault = v;
        self
    }

    pub fn list(&self) -> Vec<ProfileMeta> {
        AppSettings::load(&self.paths)
            .map(|s| s.profiles)
            .unwrap_or_else(|e| {
                tracing::warn!(code = %e.code, "cannot read app settings; listing no profiles");
                Vec::new()
            })
    }

    pub fn create(&self, name: &str, protection: NewProtection) -> NcResult<ProfileMeta> {
        let kind = match &protection {
            NewProtection::OsKeychain => {
                if self.os_vault.is_none() {
                    return Err(NcError::new(codes::PROFILE_OS_KEYCHAIN_UNAVAILABLE));
                }
                ProtectionKind::OsKeychain
            }
            NewProtection::Passphrase(_) => ProtectionKind::Passphrase,
        };
        let meta = ProfileMeta {
            id: ProfileId::new(),
            name: name.trim().to_owned(),
            protection: kind,
            created_at: Utc::now(),
        };
        let result = self.provision(&meta, &protection);
        if result.is_err() {
            // Roll back partial state; failures here cannot improve the error we return.
            if let Some(v) = &self.os_vault {
                let _ = v.delete(meta.id);
            }
            let _ = std::fs::remove_dir_all(self.paths.profile_dir(meta.id));
        }
        result?;
        let mut settings = AppSettings::load(&self.paths)?;
        settings.profiles.push(meta.clone());
        settings.save(&self.paths)?;
        Ok(meta)
    }

    /// Creates the profile dir, stores a fresh key and initialises the database.
    fn provision(&self, meta: &ProfileMeta, protection: &NewProtection) -> NcResult<()> {
        std::fs::create_dir_all(self.paths.profile_dir(meta.id)).map_err(io_err)?;
        let key = ProfileKey::generate();
        match protection {
            NewProtection::OsKeychain => {
                let vault = self
                    .os_vault
                    .as_ref()
                    .ok_or_else(|| NcError::new(codes::PROFILE_OS_KEYCHAIN_UNAVAILABLE))?;
                vault.store(meta.id, &key)?;
            }
            NewProtection::Passphrase(pass) => self.passphrase_vault.create(meta.id, &key, pass)?,
        }
        ProfileDb::open(&self.paths.profile_db(meta.id), &key)?;
        Ok(())
    }

    pub fn rename(&self, id: ProfileId, name: &str) -> NcResult<()> {
        let mut settings = AppSettings::load(&self.paths)?;
        let meta = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(not_found)?;
        meta.name = name.trim().to_owned();
        settings.save(&self.paths)
    }

    /// Removes the profile directory (database and passphrase key file), its OS
    /// keychain entry and its registry entry. Idempotent.
    pub fn delete(&self, id: ProfileId) -> NcResult<()> {
        let mut settings = AppSettings::load(&self.paths)?;
        let protection = settings
            .profiles
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.protection);
        if protection == Some(ProtectionKind::OsKeychain)
            && let Some(vault) = &self.os_vault
        {
            vault.delete(id)?;
        }
        match std::fs::remove_dir_all(self.paths.profile_dir(id)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(e)),
        }
        settings.profiles.retain(|p| p.id != id);
        if settings.last_profile == Some(id) {
            settings.last_profile = None;
        }
        settings.save(&self.paths)
    }

    pub fn open(&self, id: ProfileId, passphrase: Option<SecretString>) -> NcResult<OpenProfile> {
        let meta = AppSettings::load(&self.paths)?
            .profiles
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(not_found)?;
        let key = match meta.protection {
            ProtectionKind::OsKeychain => {
                let vault = self
                    .os_vault
                    .as_ref()
                    .ok_or_else(|| NcError::new(codes::PROFILE_OS_KEYCHAIN_UNAVAILABLE))?;
                vault.load(id)?.ok_or_else(|| {
                    NcError::new(codes::PROFILE_BAD_KEY).with_detail("key missing from keychain")
                })?
            }
            ProtectionKind::Passphrase => {
                let pass =
                    passphrase.ok_or_else(|| NcError::new(codes::PROFILE_PASSPHRASE_REQUIRED))?;
                self.passphrase_vault.unlock(id, &pass)?
            }
        };
        let db = ProfileDb::open(&self.paths.profile_db(id), &key)?;
        Ok(OpenProfile { meta, db })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_secrets::{InMemoryKeyVault, ProfileKey};
    use secrecy::SecretString;

    fn mgr(dir: &std::path::Path, os: bool) -> (ProfileManager, Arc<InMemoryKeyVault>) {
        let vault = Arc::new(InMemoryKeyVault::default());
        let paths = AppPaths::new(dir);
        let os_vault: Option<Arc<dyn KeyVault>> = os.then(|| vault.clone() as Arc<dyn KeyVault>);
        let pv = PassphraseKeyVault::with_work_factor(paths.profiles_dir(), 2);
        (
            ProfileManager::new(paths, os_vault).with_passphrase_vault(pv),
            vault,
        )
    }

    fn pass(s: &str) -> SecretString {
        SecretString::from(s.to_owned())
    }

    #[test]
    fn create_and_open_os_profile() {
        let dir = tempfile::tempdir().unwrap();
        let (m, vault) = mgr(dir.path(), true);
        let meta = m.create("Work", NewProtection::OsKeychain).unwrap();
        assert_eq!(meta.name, "Work");
        assert_eq!(m.list(), vec![meta.clone()]);
        assert!(vault.load(meta.id).unwrap().is_some());

        let open = m.open(meta.id, None).unwrap();
        assert_eq!(open.meta, meta);
        let n: i64 = open
            .db
            .conn()
            .query_row("SELECT count(*) FROM connections", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn os_profile_without_vault_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), false);
        let e = m.create("x", NewProtection::OsKeychain).err().unwrap();
        assert_eq!(e.code, "profile.os_keychain_unavailable");
        assert!(m.list().is_empty());
    }

    #[test]
    fn create_and_open_passphrase_profile() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), false);
        let meta = m
            .create("P", NewProtection::Passphrase(pass("correct horse")))
            .unwrap();
        assert!(AppPaths::new(dir.path()).profile_key_file(meta.id).exists());
        m.open(meta.id, Some(pass("correct horse"))).unwrap();
        let e = m.open(meta.id, Some(pass("wrong"))).err().unwrap();
        assert_eq!(e.code, "secrets.bad_passphrase");
    }

    #[test]
    fn open_passphrase_profile_without_passphrase_errors() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), false);
        let meta = m
            .create("P", NewProtection::Passphrase(pass("correct horse")))
            .unwrap();
        let e = m.open(meta.id, None).err().unwrap();
        assert_eq!(e.code, "profile.passphrase_required");
    }

    #[test]
    fn open_unknown_profile_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let e = m.open(ProfileId::new(), None).err().unwrap();
        assert_eq!(e.code, "profile.not_found");
    }

    #[test]
    fn wrong_key_fails_with_bad_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.db");
        ProfileDb::open(&path, &ProfileKey::generate()).unwrap();
        let e = ProfileDb::open(&path, &ProfileKey::generate())
            .err()
            .unwrap();
        assert_eq!(e.code, "profile.bad_key");
    }

    #[test]
    fn db_file_is_not_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.db");
        let key = ProfileKey::generate();
        {
            let db = ProfileDb::open(&path, &key).unwrap();
            db.conn()
                .execute(
                    "INSERT INTO settings(key, value) VALUES ('probe','HELLO_PLAINTEXT_123')",
                    [],
                )
                .unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() >= 16);
        assert!(!bytes.starts_with(b"SQLite format 3"));
        let needle = b"HELLO_PLAINTEXT_123";
        assert!(!bytes.windows(needle.len()).any(|w| w == needle));
        // and the data is there with the right key
        let db = ProfileDb::open(&path, &key).unwrap();
        let v: String = db
            .conn()
            .query_row("SELECT value FROM settings WHERE key='probe'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(v, "HELLO_PLAINTEXT_123");
    }

    #[test]
    fn migrations_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let meta = m.create("W", NewProtection::OsKeychain).unwrap();
        for _ in 0..2 {
            let open = m.open(meta.id, None).unwrap();
            let tables: i64 = open
                .db
                .conn()
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN \
                     ('connections','groups','secrets','known_hosts','saved_queries','query_history','editor_tabs','settings')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(tables, 8);
        }
    }

    #[test]
    fn rename_persists() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let meta = m.create("A", NewProtection::OsKeychain).unwrap();
        m.rename(meta.id, "B").unwrap();
        assert_eq!(m.list()[0].name, "B");
        assert_eq!(
            m.rename(ProfileId::new(), "C").err().unwrap().code,
            "profile.not_found"
        );
    }

    #[test]
    fn delete_profile_removes_dir_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let (m, vault) = mgr(dir.path(), true);
        let meta = m.create("A", NewProtection::OsKeychain).unwrap();
        let pdir = AppPaths::new(dir.path()).profile_dir(meta.id);
        assert!(pdir.exists());
        m.delete(meta.id).unwrap();
        assert!(!pdir.exists());
        assert!(vault.load(meta.id).unwrap().is_none());
        assert!(m.list().is_empty());
        // idempotent
        m.delete(meta.id).unwrap();
        m.delete(ProfileId::new()).unwrap();
    }

    #[test]
    fn delete_passphrase_profile_removes_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), false);
        let meta = m
            .create("P", NewProtection::Passphrase(pass("correct horse")))
            .unwrap();
        m.delete(meta.id).unwrap();
        assert!(!AppPaths::new(dir.path()).profile_dir(meta.id).exists());
    }
}
