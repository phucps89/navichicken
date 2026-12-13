use crate::{AppPaths, AppSettings, ProfileDb, ProfileMeta, ProtectionKind, io_err};
use chrono::Utc;
use nc_core::{NcError, NcResult, ProfileId, codes};
use nc_secrets::{KeyVault, PassphraseKeyVault, ProfileKey};
use secrecy::SecretString;
use std::sync::{Arc, Mutex};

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
    /// Serialises every load-modify-save of app.json.
    registry: Mutex<()>,
}

fn not_found() -> NcError {
    NcError::new(codes::PROFILE_NOT_FOUND)
}

impl ProfileManager {
    pub fn new(paths: AppPaths, os_vault: Option<Arc<dyn KeyVault>>) -> Self {
        let passphrase_vault = PassphraseKeyVault::new(paths.profiles_dir());
        let this = Self {
            paths,
            os_vault,
            passphrase_vault,
            registry: Mutex::new(()),
        };
        this.sweep_tombstones();
        this
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tombstone(&self, id: ProfileId) -> std::path::PathBuf {
        self.paths.profiles_dir().join(format!(".{id}.deleting"))
    }

    /// Best-effort removal of directories left behind by an interrupted delete. A
    /// tombstone whose profile is still registered (or an unreadable registry) is kept.
    fn sweep_tombstones(&self) {
        let Ok(entries) = std::fs::read_dir(self.paths.profiles_dir()) else {
            return;
        };
        let Ok(settings) = AppSettings::load(&self.paths) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            let Some(id) = name
                .strip_prefix('.')
                .and_then(|n| n.strip_suffix(".deleting"))
            else {
                continue;
            };
            if settings.profiles.iter().any(|p| p.id.to_string() == id) {
                continue;
            }
            if let Err(err) = std::fs::remove_dir_all(e.path()) {
                tracing::warn!(error = %err, "cannot remove stale deleted-profile dir");
            }
        }
    }

    /// Replaces the passphrase vault (tests use a low scrypt work factor).
    #[must_use]
    pub fn with_passphrase_vault(mut self, v: PassphraseKeyVault) -> Self {
        self.passphrase_vault = v;
        self
    }

    /// Whether profiles protected by the OS keychain can be created and opened.
    pub fn os_keychain_available(&self) -> bool {
        self.os_vault.is_some()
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
        let _guard = self.lock();
        // Load first: a broken registry must fail before anything is provisioned.
        let mut settings = AppSettings::load(&self.paths)?;
        let meta = ProfileMeta {
            id: ProfileId::new(),
            name: name.trim().to_owned(),
            protection: kind,
            created_at: Utc::now(),
        };
        let result = self.provision(&meta, &protection).and_then(|()| {
            settings.profiles.push(meta.clone());
            settings.save(&self.paths)
        });
        if let Err(e) = result {
            // Roll back partial state; failures here cannot improve the error we return.
            if let Some(v) = &self.os_vault {
                let _ = v.delete(meta.id);
            }
            let _ = std::fs::remove_dir_all(self.paths.profile_dir(meta.id));
            return Err(e);
        }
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
        ProfileDb::create(&self.paths.profile_db(meta.id), &key)?;
        Ok(())
    }

    /// Load-modify-save of `app.json` under the same lock as profile create/rename/
    /// delete, so changing UI preferences can never drop a concurrently added
    /// profile. A broken `app.json` is an error and is left untouched.
    pub fn update_settings(&self, f: impl FnOnce(&mut AppSettings)) -> NcResult<AppSettings> {
        let _guard = self.lock();
        let mut settings = AppSettings::load(&self.paths)?;
        f(&mut settings);
        settings.save(&self.paths)?;
        Ok(settings)
    }

    pub fn rename(&self, id: ProfileId, name: &str) -> NcResult<()> {
        let _guard = self.lock();
        let mut settings = AppSettings::load(&self.paths)?;
        let meta = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(not_found)?;
        meta.name = name.trim().to_owned();
        settings.save(&self.paths)
    }

    /// Removes a profile. Order: rename the dir to a tombstone (atomic; failure changes
    /// nothing), drop the registry entry, delete the keychain key, then best-effort
    /// remove the tombstone (stale ones are swept on the next start). Idempotent.
    pub fn delete(&self, id: ProfileId) -> NcResult<()> {
        let _guard = self.lock();
        let mut settings = AppSettings::load(&self.paths)?;
        let protection = settings
            .profiles
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.protection);
        let tomb = self.tombstone(id);
        match std::fs::rename(self.paths.profile_dir(id), &tomb) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(e)),
        }
        settings.profiles.retain(|p| p.id != id);
        if settings.last_profile == Some(id) {
            settings.last_profile = None;
        }
        if let Err(e) = settings.save(&self.paths) {
            // Still registered: put the data back so nothing is lost.
            let _ = std::fs::rename(&tomb, self.paths.profile_dir(id));
            return Err(e);
        }
        // If this fails the registry entry is already gone, so the keychain entry is
        // orphaned; the error is returned so the caller can report it.
        let key_result = match (&self.os_vault, protection) {
            (Some(vault), Some(ProtectionKind::OsKeychain)) => vault.delete(id),
            _ => Ok(()),
        };
        self.sweep_tombstones();
        Ok(key_result?)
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
    fn reports_whether_the_os_keychain_is_available() {
        let dir = tempfile::tempdir().unwrap();
        assert!(mgr(dir.path(), true).0.os_keychain_available());
        assert!(!mgr(dir.path(), false).0.os_keychain_available());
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
    fn update_settings_keeps_profiles_and_persists_prefs() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let meta = m.create("Work", NewProtection::OsKeychain).unwrap();
        let out = m
            .update_settings(|s| {
                s.language = Some("vi".into());
                s.theme = crate::Theme::Dark;
            })
            .unwrap();
        assert_eq!(out.language.as_deref(), Some("vi"));
        assert_eq!(out.profiles, vec![meta]);
        assert_eq!(AppSettings::load(&AppPaths::new(dir.path())).unwrap(), out);
    }

    #[test]
    fn update_settings_on_corrupt_registry_fails_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let paths = AppPaths::new(dir.path());
        std::fs::write(paths.app_json(), b"{ not json").unwrap();
        let e = m.update_settings(|s| s.language = None).unwrap_err();
        assert_eq!(e.code, "profile.io");
        assert_eq!(std::fs::read(paths.app_json()).unwrap(), b"{ not json");
    }

    #[test]
    fn open_unknown_profile_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let e = m.open(ProfileId::new(), None).err().unwrap();
        assert_eq!(e.code, "profile.not_found");
    }

    #[test]
    fn open_profile_whose_database_is_gone_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let meta = m.create("W", NewProtection::OsKeychain).unwrap();
        let db_path = AppPaths::new(dir.path()).profile_db(meta.id);
        std::fs::remove_file(&db_path).unwrap();
        let e = m.open(meta.id, None).err().unwrap();
        assert_eq!(e.code, "profile.not_found");
        assert!(!db_path.exists(), "no empty profile created in its place");
    }

    #[test]
    fn wrong_key_fails_with_bad_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.db");
        ProfileDb::create(&path, &ProfileKey::generate()).unwrap();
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
            let db = ProfileDb::create(&path, &key).unwrap();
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
        let profiles = AppPaths::new(dir.path()).profiles_dir();
        let leftovers = std::fs::read_dir(&profiles).unwrap().count();
        assert_eq!(leftovers, 0, "no profile dir or tombstone remains");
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

    /// Counts keys currently held, to prove rollbacks leave no keychain orphans.
    #[derive(Default)]
    struct CountingVault(std::sync::Mutex<std::collections::HashSet<ProfileId>>);

    impl KeyVault for CountingVault {
        fn load(&self, _: ProfileId) -> Result<Option<ProfileKey>, nc_secrets::SecretError> {
            Ok(None)
        }
        fn store(&self, p: ProfileId, _: &ProfileKey) -> Result<(), nc_secrets::SecretError> {
            self.0.lock().unwrap().insert(p);
            Ok(())
        }
        fn delete(&self, p: ProfileId) -> Result<(), nc_secrets::SecretError> {
            self.0.lock().unwrap().remove(&p);
            Ok(())
        }
    }

    #[test]
    fn create_with_broken_registry_leaves_no_dir_or_key() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        let vault = Arc::new(CountingVault::default());
        let m = ProfileManager::new(paths.clone(), Some(vault.clone() as Arc<dyn KeyVault>));
        std::fs::write(paths.app_json(), b"{ broken").unwrap();
        let e = m.create("A", NewProtection::OsKeychain).err().unwrap();
        assert_eq!(e.code, "profile.io");
        assert!(
            !paths.profiles_dir().exists()
                || std::fs::read_dir(paths.profiles_dir()).unwrap().count() == 0
        );
        assert!(vault.0.lock().unwrap().is_empty());
    }

    #[test]
    fn stale_tombstones_are_swept_on_construction() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        let stale = paths
            .profiles_dir()
            .join(format!(".{}.deleting", ProfileId::new()));
        std::fs::create_dir_all(stale.join("sub")).unwrap();
        let _ = mgr(dir.path(), true);
        assert!(!stale.exists());
    }

    #[test]
    fn concurrent_creates_keep_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let m = Arc::new(m);
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let m = m.clone();
                std::thread::spawn(move || {
                    m.create(&format!("p{i}"), NewProtection::OsKeychain)
                        .unwrap()
                })
            })
            .collect();
        let ids: Vec<_> = handles.into_iter().map(|h| h.join().unwrap().id).collect();
        let listed = m.list();
        assert_eq!(listed.len(), 8);
        for id in ids {
            assert!(listed.iter().any(|p| p.id == id));
        }
        AppSettings::load(&AppPaths::new(dir.path())).unwrap();
    }

    /// Makes `app.json` unwritable (new files in the root fail) while leaving
    /// `profiles/` writable. Returns false when permissions are not enforced (root).
    #[cfg(unix)]
    fn lock_root(root: &std::path::Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::File::create(root.join("probe")).is_err()
    }

    #[cfg(unix)]
    fn unlock_root(root: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn create_rolls_back_dir_and_key_when_late_step_fails() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        std::fs::create_dir_all(paths.profiles_dir()).unwrap();
        let vault = Arc::new(CountingVault::default());
        let m = ProfileManager::new(paths.clone(), Some(vault.clone() as Arc<dyn KeyVault>));
        if !lock_root(dir.path()) {
            unlock_root(dir.path());
            return;
        }
        // Key stored and DB created, then the registry save fails.
        let res = m.create("A", NewProtection::OsKeychain);
        unlock_root(dir.path());
        assert_eq!(res.err().unwrap().code, "profile.io");
        assert!(vault.0.lock().unwrap().is_empty(), "key must be deleted");
        assert_eq!(std::fs::read_dir(paths.profiles_dir()).unwrap().count(), 0);
        assert!(m.list().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn delete_registry_save_failure_restores_profile() {
        let dir = tempfile::tempdir().unwrap();
        let (m, vault) = mgr(dir.path(), true);
        let meta = m.create("A", NewProtection::OsKeychain).unwrap();
        let paths = AppPaths::new(dir.path());
        if !lock_root(dir.path()) {
            unlock_root(dir.path());
            return;
        }
        let res = m.delete(meta.id);
        unlock_root(dir.path());
        assert_eq!(res.err().unwrap().code, "profile.io");
        assert!(paths.profile_db(meta.id).exists(), "profile dir restored");
        assert_eq!(m.list(), vec![meta.clone()]);
        assert!(vault.load(meta.id).unwrap().is_some(), "key untouched");
        m.open(meta.id, None).unwrap();
    }

    #[test]
    fn sweep_skips_tombstone_of_listed_profile() {
        let dir = tempfile::tempdir().unwrap();
        let (m, _) = mgr(dir.path(), true);
        let listed = m.create("A", NewProtection::OsKeychain).unwrap();
        let paths = AppPaths::new(dir.path());
        let kept = paths
            .profiles_dir()
            .join(format!(".{}.deleting", listed.id));
        let stale = paths
            .profiles_dir()
            .join(format!(".{}.deleting", ProfileId::new()));
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::create_dir_all(&stale).unwrap();
        let _ = mgr(dir.path(), true); // construction sweeps
        assert!(kept.exists());
        assert!(!stale.exists());
    }
}
