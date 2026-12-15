//! MongoDB commands: explorer listings, find and aggregate, explain, count,
//! document text, JSON checks, cancel, writes and export. Thin wrappers
//! over [`crate::engine::mongo`]; the safety gate lives there, so no command
//! can write around it.

use crate::engine::mongo::{DocPage, DocResultView, DocWriteSummary, FindOrigin};
use crate::engine::{ExportFormat, ExportSummary, GatedOutcome};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::document::{
    AggregateRequest, CollectionInfo, DocTarget, DocWrite, ExplainTarget, ExplainVerbosity,
    FindRequest, IndexInfo, JsonInput,
};
use nc_core::{ConnectionId, ResultId};
use std::path::PathBuf;
use tauri::State;

#[tauri::command]
pub async fn mongo_list_databases(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
) -> Result<Vec<String>, IpcError> {
    Ok(state.engine.mongo_list_databases(conn_id).await?)
}

/// Collections, views and time-series collections of `db`.
#[tauri::command]
pub async fn mongo_list_collections(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    db: String,
) -> Result<Vec<CollectionInfo>, IpcError> {
    Ok(state.engine.mongo_list_collections(conn_id, &db).await?)
}

#[tauri::command]
pub async fn mongo_list_indexes(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    target: DocTarget,
) -> Result<Vec<IndexInfo>, IpcError> {
    Ok(state.engine.mongo_list_indexes(conn_id, &target).await?)
}

/// Runs a find. `op_id` (a UUID the UI makes) lets `mongo_cancel` stop it.
/// `collection`: one page of 500 (`has_more` says the server has more; not
/// recorded); `editor`: buffered up to the result caps and recorded in the
/// history.
#[tauri::command]
pub async fn mongo_find(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    req: FindRequest,
    op_id: String,
    origin: FindOrigin,
) -> Result<DocResultView, IpcError> {
    let ctx = state.engine_ctx()?;
    Ok(state
        .engine
        .mongo_find(&ctx, conn_id, req, op_id, origin)
        .await?)
}

/// Runs an aggregation behind the safety gate (a `$out` / `$merge`
/// pipeline is a write): it runs, is blocked, or needs the user to confirm
/// (then call again with the returned token). Recorded in the history.
#[tauri::command]
pub async fn mongo_aggregate(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    req: AggregateRequest,
    op_id: String,
    confirm_token: Option<String>,
) -> Result<GatedOutcome<DocResultView>, IpcError> {
    let ctx = state.engine_ctx()?;
    Ok(state
        .engine
        .mongo_aggregate(&ctx, conn_id, req, op_id, confirm_token)
        .await?)
}

/// The query plan as pretty relaxed Extended JSON.
#[tauri::command]
pub async fn mongo_explain(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    target: ExplainTarget,
    verbosity: ExplainVerbosity,
) -> Result<String, IpcError> {
    Ok(state
        .engine
        .mongo_explain(conn_id, &target, verbosity)
        .await?)
}

#[tauri::command]
pub async fn mongo_count(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    target: DocTarget,
    filter: String,
) -> Result<u64, IpcError> {
    Ok(state.engine.mongo_count(conn_id, &target, &filter).await?)
}

/// Buffered documents of a find / aggregate result.
#[tauri::command]
pub async fn mongo_fetch_docs(
    state: State<'_, AppState>,
    result_id: ResultId,
    offset: u64,
    limit: u32,
) -> Result<DocPage, IpcError> {
    Ok(state.engine.mongo_fetch_docs(result_id, offset, limit)?)
}

/// One buffered document, whole, as the editor's text.
#[tauri::command]
pub async fn mongo_document_text(
    state: State<'_, AppState>,
    result_id: ResultId,
    index: u64,
) -> Result<String, IpcError> {
    Ok(state.engine.mongo_document_text(result_id, index).await?)
}

/// Checks an editor's text without running anything.
#[tauri::command]
pub async fn mongo_check_json(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    text: String,
    what: JsonInput,
) -> Result<(), IpcError> {
    Ok(state.engine.mongo_check_json(conn_id, &text, what)?)
}

/// Stops the find / aggregate running under `op_id`; does nothing when none
/// does.
#[tauri::command]
pub async fn mongo_cancel(state: State<'_, AppState>, op_id: String) -> Result<(), IpcError> {
    Ok(state.engine.mongo_cancel(op_id).await?)
}

/// Applies one write behind the safety gate; confirm like
/// [`mongo_aggregate`].
#[tauri::command]
pub async fn mongo_write(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    target: DocTarget,
    op: DocWrite,
    confirm_token: Option<String>,
) -> Result<GatedOutcome<DocWriteSummary>, IpcError> {
    Ok(state
        .engine
        .mongo_write(conn_id, target, op, confirm_token)
        .await?)
}

/// Writes every buffered document of the result to `path` (from the save
/// dialog): JSON as canonical Extended JSON, CSV for spreadsheets.
#[tauri::command]
pub async fn mongo_export(
    state: State<'_, AppState>,
    result_id: ResultId,
    format: ExportFormat,
    path: String,
) -> Result<ExportSummary, IpcError> {
    Ok(state
        .engine
        .mongo_export(result_id, format, PathBuf::from(path))
        .await?)
}
