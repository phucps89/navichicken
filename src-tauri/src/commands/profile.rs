//! Profile commands: list, create, rename, delete and open (unlock) profiles.

use super::{SecretInput, blocking};
use crate::ipc::{self, error::IpcError};
use crate::state::AppState;
use nc_core::{NcError, NcResult, ProfileId, codes};
use nc_profile::{NewProtection, OpenProfile, ProfileMeta};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;
use std::time::Duration;
use tauri::AppHandle;

/// What the profile switcher shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ProfilesView {
    pub profiles: Vec<ProfileMeta>,
    /// The profile open right now, if any.
    pub active: Option<ProfileId>,
    /// `false` when this machine has no usable OS keychain: new profiles must
    /// then be protected by a passphrase.
    pub os_keychain_available: bool,
}

/// How a new profile's key is protected. `Debug` never shows the passphrase.
#[derive(Debug, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewProtectionInput {
    /// Key stored in the OS keychain.
    Os,
    /// Key wrapped with a master passphrase, asked for on every open.
    Passphrase {
        #[specta(type = String)]
        passphrase: SecretString,
    },
}

/// The open profile, or `profile.not_open`.
pub fn current(state: &AppState) -> NcResult<Arc<OpenProfile>> {
    state
        .open_profile
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| NcError::new(codes::PROFILE_NOT_OPEN))
}

fn active_id(state: &AppState) -> Option<ProfileId> {
    state
        .open_profile
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|p| p.meta.id)
}

fn require_name(name: &str) -> NcResult<&str> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NcError::new(codes::PROFILE_NAME_REQUIRED));
    }
    Ok(name)
}

/// Refreshes the cached `app.json` after a profile command rewrote it. The
/// command already succeeded, so a read failure is only logged.
pub(super) fn refresh_settings_cache(state: &AppState) {
    if let Err(e) = ipc::app_settings(state) {
        tracing::warn!(code = %e.code, "cannot re-read app.json after a profile change");
    }
}

pub fn view(state: &AppState) -> ProfilesView {
    ProfilesView {
        profiles: state.profiles.list(),
        active: active_id(state),
        os_keychain_available: state.profiles.os_keychain_available(),
    }
}

pub fn create(
    state: &AppState,
    name: &str,
    protection: NewProtectionInput,
) -> NcResult<ProfileMeta> {
    let name = require_name(name)?;
    let protection = match protection {
        NewProtectionInput::Os => NewProtection::OsKeychain,
        NewProtectionInput::Passphrase { passphrase } => {
            if passphrase.expose_secret().is_empty() {
                return Err(NcError::new(codes::PROFILE_PASSPHRASE_REQUIRED));
            }
            NewProtection::Passphrase(passphrase)
        }
    };
    let meta = state.profiles.create(name, protection)?;
    refresh_settings_cache(state);
    Ok(meta)
}

pub fn rename(state: &AppState, id: ProfileId, name: &str) -> NcResult<()> {
    state.profiles.rename(id, require_name(name)?)?;
    refresh_settings_cache(state);
    Ok(())
}

/// How long deleting the open profile waits for its connections to shut
/// down (each is bounded on its own; this only caps the total).
const PROFILE_CLOSE_WAIT: Duration = Duration::from_secs(15);

/// Deletes a profile. The open profile is closed first (its sessions too),
/// and its connections are shut down before the directory is removed: a
/// tunnel's host-key verifier holds the profile database open, which on
/// Windows would keep the file from being deleted.
pub fn remove(state: &AppState, id: ProfileId) -> NcResult<()> {
    let shutdown = {
        let mut slot = state
            .open_profile
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|p| p.meta.id == id) {
            let done = state.engine.close_all();
            state.import_sessions.clear();
            *slot = None;
            Some(done)
        } else {
            None
        }
    };
    // Waited for without the lock, so other commands are not held up.
    if let Some(done) = shutdown
        && !done.wait(PROFILE_CLOSE_WAIT)
    {
        tracing::warn!(profile_id = %id, "connections still closing; deleting the profile anyway");
    }
    state.profiles.delete(id)?;
    refresh_settings_cache(state);
    Ok(())
}

/// Opens (unlocks) a profile and makes it the active one: the previous
/// profile's sessions are closed, and `last_profile` is saved so the next start
/// reopens it. Opening the profile that is already open changes nothing.
///
/// The new profile is unlocked before anything is closed, so a wrong
/// passphrase leaves the current profile and its sessions untouched.
pub fn open(
    state: &AppState,
    id: ProfileId,
    passphrase: Option<SecretString>,
) -> NcResult<ProfileMeta> {
    if let Ok(cur) = current(state)
        && cur.meta.id == id
    {
        return Ok(cur.meta.clone());
    }
    let opened = state.profiles.open(id, passphrase)?;
    Ok(activate(state, opened))
}

/// Makes an unlocked profile the active one: the previous profile's sessions
/// and pending imports are dropped, and `last_profile` is saved so the next
/// start reopens it.
pub(super) fn activate(state: &AppState, opened: OpenProfile) -> ProfileMeta {
    let id = opened.meta.id;
    let meta = opened.meta.clone();
    // Held while `last_profile` is written, so concurrent opens cannot leave
    // app.json naming a different profile than the one open.
    let mut slot = state
        .open_profile
        .write()
        .unwrap_or_else(|e| e.into_inner());
    // A concurrent open of the same profile may have won while this one was
    // unlocking: keep its sessions and drop this second handle.
    if let Some(cur) = slot.as_ref()
        && cur.meta.id == id
    {
        return cur.meta.clone();
    }
    state.engine.close_all();
    // Their previews were computed against the profile being left.
    state.import_sessions.clear();
    *slot = Some(Arc::new(opened));
    match state
        .profiles
        .update_settings(|s| s.last_profile = Some(id))
    {
        Ok(settings) => ipc::cache(state, &settings),
        // The profile is open; only "reopen it next time" is lost.
        Err(e) => tracing::warn!(code = %e.code, "cannot save the last opened profile"),
    }
    meta
}

#[tauri::command]
pub async fn list_profiles(app: AppHandle) -> Result<ProfilesView, IpcError> {
    blocking(app, |s| Ok(view(s))).await
}

#[tauri::command]
pub async fn create_profile(
    app: AppHandle,
    name: String,
    protection: NewProtectionInput,
) -> Result<ProfileMeta, IpcError> {
    blocking(app, move |s| create(s, &name, protection)).await
}

#[tauri::command]
pub async fn rename_profile(app: AppHandle, id: ProfileId, name: String) -> Result<(), IpcError> {
    blocking(app, move |s| rename(s, id, &name)).await
}

#[tauri::command]
pub async fn delete_profile(app: AppHandle, id: ProfileId) -> Result<(), IpcError> {
    blocking(app, move |s| remove(s, id)).await
}

#[tauri::command]
pub async fn open_profile(
    app: AppHandle,
    id: ProfileId,
    passphrase: Option<SecretInput>,
) -> Result<ProfileMeta, IpcError> {
    blocking(app, move |s| open(s, id, passphrase.map(|p| p.0))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::{state, state_with};
    use nc_profile::{AppPaths, AppSettings, ProtectionKind};
    use std::sync::atomic::Ordering;

    fn pass(s: &str) -> NewProtectionInput {
        NewProtectionInput::Passphrase {
            passphrase: SecretString::from(s.to_owned()),
        }
    }

    fn closes(st: &AppState) -> usize {
        st.engine.close_all_calls.load(Ordering::SeqCst)
    }

    #[test]
    fn open_profile_closes_previous_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let a = create(&st, "A", NewProtectionInput::Os).unwrap();
        let b = create(&st, "B", pass("master pass")).unwrap();

        open(&st, a.id, None).unwrap();
        assert_eq!(view(&st).active, Some(a.id));
        let before = closes(&st);

        open(&st, b.id, Some(SecretString::from("master pass"))).unwrap();
        assert_eq!(closes(&st), before + 1, "A's sessions were closed");
        assert_eq!(view(&st).active, Some(b.id));
        assert_eq!(current(&st).unwrap().meta.id, b.id);
        // last_profile is written to app.json (the source of truth) and the cache.
        let on_disk = AppSettings::load(&AppPaths::new(dir.path())).unwrap();
        assert_eq!(on_disk.last_profile, Some(b.id));
        assert_eq!(st.settings.read().unwrap().last_profile, Some(b.id));
    }

    #[test]
    fn failed_unlock_keeps_the_current_profile_open() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let a = create(&st, "A", NewProtectionInput::Os).unwrap();
        let b = create(&st, "B", pass("master pass")).unwrap();
        open(&st, a.id, None).unwrap();
        let before = closes(&st);

        let e = open(&st, b.id, Some(SecretString::from("wrong"))).unwrap_err();
        assert_eq!(e.code, codes::SECRETS_BAD_PASSPHRASE);
        let e = open(&st, b.id, None).unwrap_err();
        assert_eq!(e.code, codes::PROFILE_PASSPHRASE_REQUIRED);
        assert_eq!(view(&st).active, Some(a.id));
        assert_eq!(closes(&st), before, "nothing was closed");
    }

    #[test]
    fn reopening_the_open_profile_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let a = create(&st, "A", NewProtectionInput::Os).unwrap();
        open(&st, a.id, None).unwrap();
        let before = closes(&st);
        let first = current(&st).unwrap();
        open(&st, a.id, None).unwrap();
        assert_eq!(closes(&st), before);
        assert!(Arc::ptr_eq(&first, &current(&st).unwrap()));
    }

    #[test]
    fn list_profiles_reports_keychain_availability_and_active() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with(dir.path(), false);
        let v = view(&st);
        assert!(!v.os_keychain_available);
        assert!(v.profiles.is_empty());
        assert_eq!(v.active, None);

        let e = create(&st, "Work", NewProtectionInput::Os).unwrap_err();
        assert_eq!(e.code, codes::PROFILE_OS_KEYCHAIN_UNAVAILABLE);
        let meta = create(&st, "  Work  ", pass("pw")).unwrap();
        assert_eq!(meta.name, "Work");
        assert_eq!(meta.protection, ProtectionKind::Passphrase);
        assert_eq!(view(&st).profiles, vec![meta]);

        let dir2 = tempfile::tempdir().unwrap();
        assert!(view(&state(dir2.path())).os_keychain_available);
    }

    #[test]
    fn create_requires_a_name_and_a_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        assert_eq!(
            create(&st, "  ", NewProtectionInput::Os).unwrap_err().code,
            codes::PROFILE_NAME_REQUIRED
        );
        assert_eq!(
            create(&st, "P", pass("")).unwrap_err().code,
            codes::PROFILE_PASSPHRASE_REQUIRED
        );
        assert!(view(&st).profiles.is_empty());
    }

    #[test]
    fn rename_and_delete_profile() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let a = create(&st, "A", NewProtectionInput::Os).unwrap();
        rename(&st, a.id, " Work ").unwrap();
        assert_eq!(view(&st).profiles[0].name, "Work");
        assert_eq!(
            rename(&st, a.id, "").unwrap_err().code,
            codes::PROFILE_NAME_REQUIRED
        );
        assert_eq!(st.settings.read().unwrap().profiles[0].name, "Work");

        open(&st, a.id, None).unwrap();
        let before = closes(&st);
        remove(&st, a.id).unwrap();
        assert_eq!(closes(&st), before + 1, "the open profile was closed first");
        let v = view(&st);
        assert!(v.profiles.is_empty());
        assert_eq!(v.active, None);
        assert_eq!(current(&st).err().unwrap().code, codes::PROFILE_NOT_OPEN);
        assert!(!AppPaths::new(dir.path()).profile_dir(a.id).exists());
        assert_eq!(st.settings.read().unwrap().last_profile, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn deleting_the_open_profile_waits_for_its_connections_to_close() {
        use nc_core::{
            AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint,
            Environment, Timeouts, TlsConfig,
        };
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let a = create(&st, "A", NewProtectionInput::Os).unwrap();
        open(&st, a.id, None).unwrap();
        let fake = nc_testkit::FakeDriver::new();
        let mut registry = nc_core::DriverRegistry::new();
        registry.register(Arc::new(fake.clone()));
        let profile = current(&st).unwrap();
        let cfg = ConnectionConfig {
            id: ConnectionId::new(),
            name: "fake".into(),
            kind: DataSourceKind::MySql,
            group_id: None,
            environment: Environment::Dev,
            read_only: false,
            endpoint: Endpoint::Tcp {
                host: "db.internal".into(),
                port: 3306,
            },
            auth: AuthConfig {
                username: Some("app".into()),
                method: AuthMethod::None,
            },
            default_database: None,
            tls: TlsConfig::default(),
            ssh: None,
            timeouts: Timeouts::default(),
            options: Default::default(),
        };
        nc_profile::ConnectionRepo::upsert(&profile.db, &cfg).unwrap();
        let ctx = st.engine.context(profile, registry, Arc::new(Vec::new()));
        st.engine.open(&ctx, cfg.id).await.unwrap();
        drop(ctx);

        let (st, dir) = tokio::task::spawn_blocking(move || {
            remove(&st, a.id).unwrap();
            (st, dir)
        })
        .await
        .unwrap();
        // Shut down before the directory went, not later in the background.
        assert_eq!(fake.closed_connections(), 1);
        assert!(!AppPaths::new(dir.path()).profile_dir(a.id).exists());
        assert!(view(&st).profiles.is_empty());
    }

    #[test]
    fn deleting_another_profile_keeps_the_open_one() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let a = create(&st, "A", NewProtectionInput::Os).unwrap();
        let b = create(&st, "B", NewProtectionInput::Os).unwrap();
        open(&st, a.id, None).unwrap();
        let before = closes(&st);
        remove(&st, b.id).unwrap();
        assert_eq!(closes(&st), before);
        assert_eq!(view(&st).active, Some(a.id));
    }

    #[test]
    fn protection_input_debug_hides_the_passphrase() {
        let d = format!("{:?}", pass("hunter2-master"));
        assert!(!d.contains("hunter2-master"), "{d}");
        let parsed: NewProtectionInput =
            serde_json::from_str(r#"{ "kind": "passphrase", "passphrase": "pw" }"#).unwrap();
        assert!(matches!(parsed, NewProtectionInput::Passphrase { .. }));
        let parsed: NewProtectionInput = serde_json::from_str(r#"{ "kind": "os" }"#).unwrap();
        assert!(matches!(parsed, NewProtectionInput::Os));
    }
}
