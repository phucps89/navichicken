//! Process-wide state shared by every command.

use nc_core::DriverRegistry;
use nc_profile::{AppPaths, AppSettings, OpenProfile, ProfileManager};
use nc_secrets::{KeyVault, OsKeyVault, probe_os_vault};
use std::sync::{Arc, RwLock};

/// Sessions, result buffers and jobs. Filled in by Task 20.
#[derive(Debug, Default)]
pub struct Engine {
    /// How many times [`Engine::close_all`] ran (tests check profile switches call it).
    #[cfg(test)]
    pub(crate) close_all_calls: std::sync::atomic::AtomicUsize,
}

impl Engine {
    /// Closes every open session and drops their result buffers and jobs. All
    /// sessions belong to the open profile, so this runs whenever that profile
    /// is switched or deleted.
    ///
    /// Called while the `AppState::open_profile` write lock is held (so no
    /// command sees the new profile with old sessions): it must not touch
    /// `open_profile` (that would deadlock) and must not block for long, for
    /// example by awaiting a slow server-side close; hand that off instead.
    ///
    /// Placeholder: there are no sessions before Task 20, so nothing to close yet.
    pub fn close_all(&self) {
        #[cfg(test)]
        self.close_all_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub struct AppState {
    pub paths: AppPaths,
    /// Last `app.json` read or written by the app. The file stays the source of
    /// truth: commands reload it, since profile changes also write it.
    pub settings: RwLock<AppSettings>,
    pub registry: DriverRegistry,
    pub profiles: ProfileManager,
    pub open_profile: RwLock<Option<Arc<OpenProfile>>>,
    pub engine: Engine,
    /// Amazon RDS CA bundle (PEM), loaded from the bundled resource; empty when
    /// the resource could not be read.
    pub rds_ca: Arc<Vec<u8>>,
}

impl AppState {
    /// State for the real app: uses the OS keychain when it works on this machine.
    pub fn init(paths: AppPaths, rds_ca: Vec<u8>) -> Self {
        let os_vault = probe_os_vault().then(|| Arc::new(OsKeyVault::new()) as Arc<dyn KeyVault>);
        if os_vault.is_none() {
            tracing::warn!("OS keychain unavailable; only passphrase profiles can be used");
        }
        Self::new(paths, os_vault, rds_ca)
    }

    /// Registers the MySQL and Postgres drivers and reads `app.json`. A broken
    /// `app.json` is logged and replaced by defaults in memory only (never saved
    /// over), so the profile registry it holds is not lost.
    pub fn new(paths: AppPaths, os_vault: Option<Arc<dyn KeyVault>>, rds_ca: Vec<u8>) -> Self {
        let mut registry = DriverRegistry::new();
        registry.register(nc_driver_mysql::driver());
        registry.register(nc_driver_postgres::driver());
        let settings = AppSettings::load(&paths).unwrap_or_else(|e| {
            tracing::error!(code = %e.code, detail = ?e.detail, "cannot read app.json; using defaults");
            AppSettings::default()
        });
        let profiles = ProfileManager::new(paths.clone(), os_vault);
        Self {
            paths,
            settings: RwLock::new(settings),
            registry,
            profiles,
            open_profile: RwLock::new(None),
            engine: Engine::default(),
            rds_ca: Arc::new(rds_ca),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::DataSourceKind;

    #[test]
    fn new_state_registers_mysql_and_postgres() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(AppPaths::new(dir.path()), None, b"pem".to_vec());
        let kinds: Vec<_> = state.registry.infos().iter().map(|i| i.kind).collect();
        assert_eq!(kinds, [DataSourceKind::MySql, DataSourceKind::Postgres]);
        assert_eq!(state.rds_ca.as_slice(), b"pem");
        assert!(state.open_profile.read().unwrap().is_none());
    }

    #[test]
    fn corrupt_app_json_starts_with_defaults_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        std::fs::write(paths.app_json(), b"{ broken").unwrap();
        let state = AppState::new(paths.clone(), None, Vec::new());
        assert_eq!(*state.settings.read().unwrap(), AppSettings::default());
        assert_eq!(std::fs::read(paths.app_json()).unwrap(), b"{ broken");
    }
}
