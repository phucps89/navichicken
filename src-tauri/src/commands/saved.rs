//! Saved queries of the open profile.

use super::{blocking, profile::current};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{ConnectionId, NcError, NcResult, codes};
use nc_profile::{SavedQuery, SavedQueryRepo};
use tauri::AppHandle;
use uuid::Uuid;

/// With a connection: its queries plus the unbound ones. Without: all.
pub fn list(state: &AppState, conn_id: Option<ConnectionId>) -> NcResult<Vec<SavedQuery>> {
    SavedQueryRepo::list(&current(state)?.db, conn_id)
}

/// Creates or updates (same id) a saved query.
pub fn save(state: &AppState, query: &SavedQuery) -> NcResult<()> {
    SavedQueryRepo::upsert(&current(state)?.db, query)
}

pub fn remove(state: &AppState, id: Uuid) -> NcResult<()> {
    SavedQueryRepo::delete(&current(state)?.db, id)
}

#[tauri::command]
pub async fn list_saved_queries(
    app: AppHandle,
    conn_id: Option<ConnectionId>,
) -> Result<Vec<SavedQuery>, IpcError> {
    blocking(app, move |s| list(s, conn_id)).await
}

#[tauri::command]
pub async fn save_query(app: AppHandle, query: SavedQuery) -> Result<(), IpcError> {
    blocking(app, move |s| save(s, &query)).await
}

/// Parses the id a command receives as a string (`Uuid` has no specta type).
fn parse_id(id: &str) -> NcResult<Uuid> {
    Uuid::parse_str(id)
        .map_err(|_| NcError::new(codes::SAVED_QUERY_INVALID_ID).with_param("id", id))
}

#[tauri::command]
pub async fn delete_saved_query(app: AppHandle, id: String) -> Result<(), IpcError> {
    blocking(app, move |s| remove(s, parse_id(&id)?)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;
    use chrono::Utc;
    use nc_core::codes;

    fn query(name: &str, conn: Option<ConnectionId>) -> SavedQuery {
        SavedQuery {
            id: Uuid::new_v4(),
            name: name.into(),
            connection_id: conn,
            database: None,
            sql: "SELECT 1".into(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn saved_queries_save_update_list_delete() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        assert_eq!(list(&st, None).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();

        // Saved queries may point at a connection only after it exists.
        let unbound = query("b free", None);
        save(&st, &unbound).unwrap();
        let mut renamed = unbound.clone();
        renamed.name = "a renamed".into();
        save(&st, &renamed).unwrap();
        let all = list(&st, None).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "a renamed");

        assert_eq!(
            parse_id("not-a-uuid").unwrap_err().code,
            codes::SAVED_QUERY_INVALID_ID
        );
        remove(&st, parse_id(&unbound.id.to_string()).unwrap()).unwrap();
        assert!(list(&st, None).unwrap().is_empty());
    }
}
