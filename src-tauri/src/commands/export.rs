//! Exporting a buffered result to a file. The path comes from the native save
//! dialog (`tauri-plugin-dialog`): the webview has no general file-system
//! access, and Rust writes the file.

use crate::engine::{ExportFormat, ExportSummary};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::ResultId;
use std::path::PathBuf;
use tauri::State;

/// Writes every buffered row of the result (full values, not previews) as
/// CSV or JSON to `path`. The summary warns when the result had been cut at
/// the buffer cap.
#[tauri::command]
pub async fn export_result(
    state: State<'_, AppState>,
    result_id: ResultId,
    format: ExportFormat,
    path: String,
) -> Result<ExportSummary, IpcError> {
    Ok(state
        .engine
        .export_result(result_id, format, PathBuf::from(path))
        .await?)
}
