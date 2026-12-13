//! Exporting a buffered result to a file, and its rows as text for the
//! clipboard. The path comes from the native save dialog
//! (`tauri-plugin-dialog`): the webview has no general file-system access,
//! and Rust writes the file.

use crate::engine::{CopyFormat, CopyPart, CopyTarget, ExportFormat, ExportSummary};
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

/// Rows of buffered results as text for the clipboard (TSV, CSV, JSON or
/// `INSERT` statements, never run; `target` names their table and
/// dialect), from their full values, formatted like the file export. Over
/// 50 MB: `copy.too_large`. Each part names the display order its rows are
/// positions in; a result sorted again since: `run.result_reordered`.
#[tauri::command]
pub async fn copy_rows(
    state: State<'_, AppState>,
    parts: Vec<CopyPart>,
    columns: Option<Vec<u32>>,
    format: CopyFormat,
    header: bool,
    target: Option<CopyTarget>,
) -> Result<String, IpcError> {
    Ok(state
        .engine
        .copy_rows(parts, columns, format, header, target)
        .await?)
}
