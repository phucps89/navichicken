//! Query history of the open profile (search, clear) and its on/off switch.

use super::{blocking, profile::current};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::NcResult;
use nc_profile::{HistoryEntry, HistoryLanguage, HistoryRepo, ProfileSettingsRepo};
use tauri::AppHandle;

pub fn search(
    state: &AppState,
    text: &str,
    limit: u32,
    language: Option<HistoryLanguage>,
) -> NcResult<Vec<HistoryEntry>> {
    HistoryRepo::search(&current(state)?.db, text, limit, language)
}

pub fn clear(state: &AppState) -> NcResult<()> {
    HistoryRepo::clear(&current(state)?.db)
}

pub fn is_enabled(state: &AppState) -> NcResult<bool> {
    ProfileSettingsRepo::history_enabled(&current(state)?.db)
}

/// Takes effect at once: the engine reads the setting on every recording.
pub fn set_enabled(state: &AppState, enabled: bool) -> NcResult<()> {
    ProfileSettingsRepo::set_history_enabled(&current(state)?.db, enabled)
}

/// History entries whose text contains `text` (empty: all), newest first,
/// of one `language` (`None`: every language).
#[tauri::command]
pub async fn search_history(
    app: AppHandle,
    text: String,
    limit: u32,
    language: Option<HistoryLanguage>,
) -> Result<Vec<HistoryEntry>, IpcError> {
    blocking(app, move |s| search(s, &text, limit, language)).await
}

#[tauri::command]
pub async fn clear_history(app: AppHandle) -> Result<(), IpcError> {
    blocking(app, clear).await
}

#[tauri::command]
pub async fn get_history_enabled(app: AppHandle) -> Result<bool, IpcError> {
    blocking(app, is_enabled).await
}

#[tauri::command]
pub async fn set_history_enabled(app: AppHandle, enabled: bool) -> Result<(), IpcError> {
    blocking(app, move |s| set_enabled(s, enabled)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;
    use chrono::Utc;
    use nc_core::codes;

    fn entry(sql: &str) -> HistoryEntry {
        HistoryEntry {
            id: None,
            connection_id: None,
            database: None,
            sql: sql.into(),
            executed_at: Utc::now(),
            duration_ms: 3,
            ok: true,
            rows: Some(1),
            language: HistoryLanguage::Sql,
        }
    }

    #[test]
    fn history_toggle_command_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        assert_eq!(is_enabled(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        assert_eq!(
            search(&st, "", 10, None).unwrap_err().code,
            codes::PROFILE_NOT_OPEN
        );
        assert_eq!(clear(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();
        let db = &current(&st).unwrap().db;

        assert!(is_enabled(&st).unwrap(), "on by default");
        HistoryRepo::record(db, entry("SELECT 1")).unwrap();
        assert_eq!(search(&st, "select", 10, None).unwrap().len(), 1);
        // The language filter reaches the repository.
        let redis = HistoryEntry {
            language: HistoryLanguage::Redis,
            ..entry("GET select")
        };
        HistoryRepo::record(db, redis).unwrap();
        let only_sql = search(&st, "select", 10, Some(HistoryLanguage::Sql)).unwrap();
        assert_eq!(only_sql.len(), 1);
        assert_eq!(only_sql[0].sql, "SELECT 1");
        let only_redis = search(&st, "select", 10, Some(HistoryLanguage::Redis)).unwrap();
        assert_eq!(only_redis.len(), 1);
        assert_eq!(only_redis[0].sql, "GET select");
        assert_eq!(search(&st, "select", 10, None).unwrap().len(), 2);
        clear(&st).unwrap();
        HistoryRepo::record(db, entry("SELECT 1")).unwrap();

        set_enabled(&st, false).unwrap();
        assert!(!is_enabled(&st).unwrap());
        HistoryRepo::record(db, entry("SELECT 2")).unwrap();
        assert_eq!(
            search(&st, "", 10, None).unwrap().len(),
            1,
            "nothing recorded while off"
        );

        set_enabled(&st, true).unwrap();
        HistoryRepo::record(db, entry("SELECT 3")).unwrap();
        assert_eq!(search(&st, "", 10, None).unwrap().len(), 2);

        clear(&st).unwrap();
        assert!(search(&st, "", 10, None).unwrap().is_empty());
    }
}
