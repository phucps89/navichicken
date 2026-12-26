//! Editor tabs of the open profile, autosaved by the UI every few seconds
//! and restored at start. Only the tab's kind, editor text (or a Mongo tab's
//! editor state as JSON), cursor, title, connection, database, saved query
//! and a saved query's missing database are stored: never a password.

use super::{blocking, profile::current};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::NcResult;
use nc_profile::{EditorTab, TabRepo};
use tauri::AppHandle;

/// Replaces the stored tabs with `tabs`, leaving the rows in `keep` alone.
pub fn save(state: &AppState, tabs: &[EditorTab], keep: &[String]) -> NcResult<()> {
    TabRepo::save_all(&current(state)?.db, tabs, keep)
}

/// The stored tabs, in order.
pub fn load(state: &AppState) -> NcResult<Vec<EditorTab>> {
    TabRepo::load_all(&current(state)?.db)
}

#[tauri::command]
pub async fn save_tabs(
    app: AppHandle,
    tabs: Vec<EditorTab>,
    keep: Vec<String>,
) -> Result<(), IpcError> {
    blocking(app, move |s| save(s, &tabs, &keep)).await
}

#[tauri::command]
pub async fn load_tabs(app: AppHandle) -> Result<Vec<EditorTab>, IpcError> {
    blocking(app, load).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;
    use nc_core::codes;

    fn tab(id: &str, position: i32, content: &str) -> EditorTab {
        EditorTab {
            id: id.into(),
            position,
            title: format!("Query {id}"),
            connection_id: Some(nc_core::ConnectionId::new()),
            database: Some("shop".into()),
            content: content.into(),
            cursor: 3,
            saved_query_id: Some("q-1".into()),
            missing_database: (id == "a").then(|| "gone".into()),
            missing_dismissed: id == "a",
            kind: if id == "b" {
                nc_profile::EditorTabKind::MongoCollection
            } else {
                nc_profile::EditorTabKind::Sql
            },
        }
    }

    #[test]
    fn tabs_round_trip_in_the_open_profile() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        assert_eq!(load(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        assert_eq!(
            save(&st, &[], &[]).unwrap_err().code,
            codes::PROFILE_NOT_OPEN
        );

        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();
        assert!(load(&st).unwrap().is_empty());

        let tabs = vec![tab("a", 0, "SELECT 1; -- tiếng Việt 🐔"), tab("b", 1, "")];
        save(&st, &tabs, &[]).unwrap();
        assert_eq!(load(&st).unwrap(), tabs);

        save(&st, &tabs[1..], &[]).unwrap();
        assert_eq!(load(&st).unwrap(), &tabs[1..]);
    }
}
