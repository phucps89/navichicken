//! Tauri commands. Each command is a thin wrapper over a plain function taking
//! `&AppState`, which is what the tests call.

pub mod error;
pub mod types;

use crate::state::AppState;
use error::IpcError;
use nc_core::{NcError, NcResult, codes};
use nc_profile::{AppSettings, Theme};
use tauri::State;
use types::{AppInfo, DriverInfoView};

/// Languages the UI ships translations for.
pub const LANGUAGES: &[&str] = &["vi", "en"];

pub fn app_info(state: &AppState) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        os: std::env::consts::OS.to_owned(),
        drivers: state
            .registry
            .infos()
            .iter()
            .map(DriverInfoView::from)
            .collect(),
    }
}

/// Replaces the cached copy of `app.json` with what was just read or written.
pub(crate) fn cache(state: &AppState, settings: &AppSettings) {
    *state.settings.write().unwrap_or_else(|e| e.into_inner()) = settings.clone();
}

/// Reloads `app.json` (profile commands also write it) and refreshes the cache.
pub fn app_settings(state: &AppState) -> NcResult<AppSettings> {
    let settings = AppSettings::load(&state.paths)?;
    cache(state, &settings);
    Ok(settings)
}

/// `language: None` means "follow the system language".
pub fn update_app_settings(
    state: &AppState,
    language: Option<String>,
    theme: Theme,
) -> NcResult<AppSettings> {
    if let Some(lang) = &language
        && !LANGUAGES.contains(&lang.as_str())
    {
        return Err(NcError::new(codes::SETTINGS_INVALID_LANGUAGE).with_param("language", lang));
    }
    // Under the profile manager's lock: profile commands rewrite the same file.
    let settings = state.profiles.update_settings(|s| {
        s.language = language;
        s.theme = theme;
    })?;
    cache(state, &settings);
    Ok(settings)
}

#[tauri::command]
pub async fn get_app_info(state: State<'_, AppState>) -> Result<AppInfo, IpcError> {
    Ok(app_info(&state))
}

#[tauri::command]
pub async fn get_app_settings(state: State<'_, AppState>) -> Result<AppSettings, IpcError> {
    Ok(app_settings(&state)?)
}

#[tauri::command]
pub async fn set_app_settings(
    state: State<'_, AppState>,
    language: Option<String>,
    theme: Theme,
) -> Result<AppSettings, IpcError> {
    Ok(update_app_settings(&state, language, theme)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::DataSourceKind;
    use nc_profile::AppPaths;

    fn state(dir: &std::path::Path) -> AppState {
        AppState::new(AppPaths::new(dir), None, Vec::new())
    }

    #[test]
    fn app_info_reports_version_os_and_drivers() {
        let dir = tempfile::tempdir().unwrap();
        let info = app_info(&state(dir.path()));
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.os, std::env::consts::OS);
        let mysql = &info.drivers[0];
        assert_eq!(mysql.kind, DataSourceKind::MySql);
        assert_eq!(mysql.default_port, 3306);
        assert!(mysql.capabilities.iter().any(|c| c == "query"));
        assert_eq!(info.drivers[1].kind, DataSourceKind::Postgres);
    }

    #[test]
    fn set_app_settings_persists_and_updates_cache() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let out = update_app_settings(&st, Some("vi".into()), Theme::Dark).unwrap();
        assert_eq!(out.language.as_deref(), Some("vi"));
        assert_eq!(out.theme, Theme::Dark);
        assert_eq!(*st.settings.read().unwrap(), out);
        // A fresh state (next app start) reads the same settings back.
        assert_eq!(app_settings(&state(dir.path())).unwrap(), out);

        let back = update_app_settings(&st, None, Theme::System).unwrap();
        assert_eq!(back.language, None);
    }

    #[test]
    fn set_app_settings_rejects_unknown_language() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let e = update_app_settings(&st, Some("fr".into()), Theme::Light).unwrap_err();
        assert_eq!(e.code, codes::SETTINGS_INVALID_LANGUAGE);
        assert_eq!(e.params["language"], "fr");
        assert!(!AppPaths::new(dir.path()).app_json().exists());
    }

    #[test]
    fn get_app_settings_sees_changes_made_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let paths = AppPaths::new(dir.path());
        let on_disk = AppSettings {
            language: Some("en".into()),
            ..AppSettings::default()
        };
        on_disk.save(&paths).unwrap();
        assert_eq!(app_settings(&st).unwrap(), on_disk);
        assert_eq!(*st.settings.read().unwrap(), on_disk);
    }

    #[test]
    fn command_errors_cross_ipc_as_ipc_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(AppPaths::new(dir.path()).app_json(), b"{ broken").unwrap();
        let st = state(dir.path());
        let e: IpcError = app_settings(&st).unwrap_err().into();
        assert_eq!(e.code, codes::PROFILE_IO);
        assert!(e.detail.is_some());
    }
}
