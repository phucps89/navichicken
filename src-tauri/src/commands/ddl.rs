//! DDL settings of the open profile (the lock timeout of applies).

use super::{blocking, profile::current};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::NcResult;
use nc_profile::ProfileSettingsRepo;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::AppHandle;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DdlSettings {
    /// How long a DDL statement waits for a table lock (1–600 s, default 5).
    pub lock_timeout_secs: u32,
}

pub fn get(state: &AppState) -> NcResult<DdlSettings> {
    Ok(DdlSettings {
        lock_timeout_secs: ProfileSettingsRepo::ddl_lock_timeout_secs(&current(state)?.db)?,
    })
}

/// `settings.invalid_lock_timeout` outside 1–600 s. Takes effect at the
/// next apply.
pub fn set(state: &AppState, settings: &DdlSettings) -> NcResult<()> {
    ProfileSettingsRepo::set_ddl_lock_timeout_secs(&current(state)?.db, settings.lock_timeout_secs)
}

#[tauri::command]
pub async fn get_ddl_settings(app: AppHandle) -> Result<DdlSettings, IpcError> {
    blocking(app, get).await
}

#[tauri::command]
pub async fn set_ddl_settings(app: AppHandle, settings: DdlSettings) -> Result<(), IpcError> {
    blocking(app, move |s| set(s, &settings)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;
    use nc_core::codes;

    #[test]
    fn ddl_settings_command_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        assert_eq!(get(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();

        assert_eq!(
            get(&st).unwrap(),
            DdlSettings {
                lock_timeout_secs: 5
            }
        );
        set(
            &st,
            &DdlSettings {
                lock_timeout_secs: 30,
            },
        )
        .unwrap();
        assert_eq!(get(&st).unwrap().lock_timeout_secs, 30);
        let e = set(
            &st,
            &DdlSettings {
                lock_timeout_secs: 0,
            },
        )
        .unwrap_err();
        assert_eq!(e.code, codes::SETTINGS_INVALID_LOCK_TIMEOUT);
        assert_eq!(get(&st).unwrap().lock_timeout_secs, 30);
    }
}
