//! Process-wide state shared by every command.

use crate::commands::session::TauriEvents;
use crate::commands::transfer::{IMPORT_SESSION_TTL, ImportSessions};
use crate::engine::{Engine, EngineCtx};
use nc_core::{DriverRegistry, NcError, NcResult, codes};
use nc_profile::{AppPaths, AppSettings, OpenProfile, ProfileManager};
use nc_secrets::{KeyVault, OsKeyVault, probe_os_vault};
use std::sync::{Arc, RwLock};

pub struct AppState {
    pub paths: AppPaths,
    /// Last `app.json` read or written by the app. The file stays the source of
    /// truth: commands reload it, since profile changes also write it.
    pub settings: RwLock<AppSettings>,
    pub registry: DriverRegistry,
    pub profiles: ProfileManager,
    pub open_profile: RwLock<Option<Arc<OpenProfile>>>,
    /// Open connections and editor sessions. Its `close_all` runs on every
    /// profile switch, under the `open_profile` write lock.
    pub engine: Engine,
    /// Forwards engine events (host key prompts, connection status) to the
    /// window once the app has started.
    pub events: Arc<TauriEvents>,
    /// Amazon RDS CA bundle (PEM), loaded from the bundled resource; empty when
    /// the resource could not be read.
    pub rds_ca: Arc<Vec<u8>>,
    /// Decrypted `.ncprofile` bundles waiting for `apply_import`; cleared on
    /// every profile switch.
    pub import_sessions: ImportSessions,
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

    /// Registers the MySQL, Postgres, Redis and MongoDB drivers (in that
    /// order) and reads `app.json`. A broken
    /// `app.json` is logged and replaced by defaults in memory only (never saved
    /// over), so the profile registry it holds is not lost.
    pub fn new(paths: AppPaths, os_vault: Option<Arc<dyn KeyVault>>, rds_ca: Vec<u8>) -> Self {
        let mut registry = DriverRegistry::new();
        registry.register(nc_driver_mysql::driver());
        registry.register(nc_driver_postgres::driver());
        registry.register(nc_driver_redis::driver());
        registry.register(nc_driver_mongo::driver());
        let settings = AppSettings::load(&paths).unwrap_or_else(|e| {
            tracing::error!(code = %e.code, detail = ?e.detail, "cannot read app.json; using defaults");
            AppSettings::default()
        });
        let profiles = ProfileManager::new(paths.clone(), os_vault);
        let events = Arc::new(TauriEvents::default());
        Self {
            paths,
            settings: RwLock::new(settings),
            registry,
            profiles,
            open_profile: RwLock::new(None),
            engine: Engine::new(events.clone(), events.clone()),
            events,
            rds_ca: Arc::new(rds_ca),
            import_sessions: ImportSessions::new(IMPORT_SESSION_TTL),
        }
    }
}

impl AppState {
    /// What the engine needs for one operation on the open profile
    /// (`profile.not_open` when there is none).
    pub fn engine_ctx(&self) -> NcResult<EngineCtx> {
        // Under the read lock: a profile switch (write lock + `close_all`)
        // happens wholly before or after, so the context never pairs one
        // profile with the next profile's sessions.
        let slot = self.open_profile.read().unwrap_or_else(|e| e.into_inner());
        let profile = slot
            .clone()
            .ok_or_else(|| NcError::new(codes::PROFILE_NOT_OPEN))?;
        Ok(self
            .engine
            .context(profile, self.registry.clone(), self.rds_ca.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{DataSourceKind, Paradigm};

    #[test]
    fn new_state_registers_four_drivers() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(AppPaths::new(dir.path()), None, b"pem".to_vec());
        let kinds: Vec<_> = state.registry.infos().iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            [
                DataSourceKind::MySql,
                DataSourceKind::Postgres,
                DataSourceKind::Redis,
                DataSourceKind::Mongo
            ]
        );
        let paradigms: Vec<_> = state.registry.infos().iter().map(|i| i.paradigm).collect();
        assert_eq!(
            paradigms,
            [
                Paradigm::Sql,
                Paradigm::Sql,
                Paradigm::KeyValue,
                Paradigm::Document
            ]
        );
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
