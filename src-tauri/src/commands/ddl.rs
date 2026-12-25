//! DDL settings of the open profile (the lock timeout of applies), and the
//! table designer: thin wrappers over [`crate::engine::table_design`].

use super::{blocking, profile::current};
use crate::engine::ddl::DdlApplyReport;
use crate::engine::{DesignRequest, GatedOutcome, TableDesign, TableDesignReload, TablePreview};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::model::{SchemaChange, Table};
use nc_core::{ConnectionId, NcResult, TableRef};
use nc_profile::ProfileSettingsRepo;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, State};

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

/// `table` as the server has it, for the designer.
#[tauri::command]
pub async fn load_table_model(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    table: TableRef,
) -> Result<TableDesign, IpcError> {
    let ctx = state.engine_ctx()?;
    Ok(state.engine.load_table_model(&ctx, conn_id, &table).await?)
}

/// An empty table to design in `database` (and `schema`).
#[tauri::command]
pub async fn new_table_design(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    database: String,
    schema: Option<String>,
) -> Result<TableDesign, IpcError> {
    Ok(state
        .engine
        .new_table_design(conn_id, database, schema)
        .await?)
}

/// The statements applying `request` would run, or its issues.
#[tauri::command]
pub async fn preview_table_changes(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    request: DesignRequest,
) -> Result<TablePreview, IpcError> {
    let ctx = state.engine_ctx()?;
    Ok(state
        .engine
        .preview_table_changes(&ctx, conn_id, request)
        .await?)
}

/// Applies the previewed statements of `request` through the safety gate.
#[tauri::command]
pub async fn apply_table_changes(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    request: DesignRequest,
    expected_fingerprint: String,
    preview_hash: String,
    confirm_token: Option<String>,
) -> Result<GatedOutcome<DdlApplyReport>, IpcError> {
    let ctx = state.engine_ctx()?;
    Ok(state
        .engine
        .apply_table_changes(
            &ctx,
            conn_id,
            request,
            expected_fingerprint,
            preview_hash,
            confirm_token,
        )
        .await?)
}

/// Reads `table` again and carries the draft over to it (`applied`: the
/// last apply's log, `null` when unknown).
#[tauri::command]
pub async fn reload_table_design(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    table: TableRef,
    original: Table,
    draft: Table,
    applied: Option<Vec<SchemaChange>>,
) -> Result<TableDesignReload, IpcError> {
    let ctx = state.engine_ctx()?;
    Ok(state
        .engine
        .reload_table_design(&ctx, conn_id, &table, original, draft, applied)
        .await?)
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
