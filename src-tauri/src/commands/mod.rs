//! Profile and connection commands. As in [`crate::ipc`], each command is a thin
//! async wrapper over a plain function taking `&AppState`, which the tests call.
//!
//! The plain functions do blocking work (SQLCipher, scrypt, keychain, file
//! I/O), so the wrappers run them on the blocking thread pool via [`blocking`].

pub mod connections;
pub mod data;
pub mod ddl;
pub mod explorer;
pub mod export;
pub mod history;
pub mod known_hosts;
pub mod mongo;
pub mod profile;
pub mod query;
pub mod redis;
pub mod saved;
pub mod session;
pub mod tabs;
pub mod transfer;
pub(crate) mod uri;

use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{NcError, NcResult, codes};
use secrecy::SecretString;
use serde::Deserialize;
use specta::Type;
use tauri::{AppHandle, Manager};

/// A secret typed into the UI (a password or passphrase), turned into a
/// [`SecretString`] as it is deserialized. `Debug` never shows it.
#[derive(Debug, Deserialize, Type)]
#[serde(transparent)]
pub struct SecretInput(#[specta(type = String)] pub SecretString);

/// Runs `f` with the app state on the blocking thread pool, so the async
/// runtime never waits on disk, keychain or key-derivation work.
pub(crate) async fn blocking<T, F>(app: AppHandle, f: F) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> NcResult<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || f(&app.state::<AppState>()))
        .await
        .map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))?
        .map_err(IpcError::from)
}

#[cfg(test)]
pub(crate) mod testutil {
    use crate::state::AppState;
    use nc_profile::{AppPaths, ProfileManager};
    use nc_secrets::{InMemoryKeyVault, KeyVault, PassphraseKeyVault};
    use std::path::Path;
    use std::sync::Arc;

    /// App state over `dir` with an in-memory "OS keychain" (or none) and a
    /// fast passphrase vault.
    pub fn state_with(dir: &Path, os_keychain: bool) -> AppState {
        let paths = AppPaths::new(dir);
        let vault: Option<Arc<dyn KeyVault>> =
            os_keychain.then(|| Arc::new(InMemoryKeyVault::default()) as Arc<dyn KeyVault>);
        let mut state = AppState::new(paths.clone(), vault.clone(), Vec::new());
        state.profiles = ProfileManager::new(paths.clone(), vault).with_passphrase_vault(
            PassphraseKeyVault::with_work_factor(paths.profiles_dir(), 2),
        );
        state
    }

    pub fn state(dir: &Path) -> AppState {
        state_with(dir, true)
    }

    /// Like [`state`], also returning the in-memory "OS keychain".
    pub fn state_and_keychain(dir: &Path) -> (AppState, Arc<InMemoryKeyVault>) {
        let paths = AppPaths::new(dir);
        let keychain = Arc::new(InMemoryKeyVault::default());
        let vault = Some(keychain.clone() as Arc<dyn KeyVault>);
        let mut state = AppState::new(paths.clone(), vault.clone(), Vec::new());
        state.profiles = ProfileManager::new(paths.clone(), vault).with_passphrase_vault(
            PassphraseKeyVault::with_work_factor(paths.profiles_dir(), 2),
        );
        (state, keychain)
    }
}
