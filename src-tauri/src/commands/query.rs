//! Query commands: run a script, page through its results, cancel, manual
//! transactions. Thin wrappers over [`crate::engine::run`]; the safety gate
//! lives there, so no command can send SQL around it.

use crate::engine::{
    FindPart, FindQuery, FindResult, IpcFullValue, ResultSort, RunEvent, RunMode, RunOutcome,
    SessionStateView, SortedResult,
};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{IpcValue, ResultId, SessionId};
use tauri::State;
use tauri::ipc::Channel;

/// Runs the statements `mode` picks from `script`. Progress is streamed on
/// `on_event`; the outcome says whether it ran, was blocked, or needs the
/// user to confirm (then call again with the returned token).
#[tauri::command]
pub async fn run_script(
    state: State<'_, AppState>,
    session_id: SessionId,
    script: String,
    mode: RunMode,
    confirm_token: Option<String>,
    on_event: Channel<RunEvent>,
) -> Result<RunOutcome, IpcError> {
    let ctx = state.engine_ctx()?;
    let mut send = |event: RunEvent| {
        if let Err(e) = on_event.send(event) {
            tracing::warn!(error = %e, "cannot send run event");
        }
    };
    Ok(state
        .engine
        .run_script(&ctx, session_id, script, mode, confirm_token, &mut send)
        .await?)
}

#[tauri::command]
pub async fn fetch_page(
    state: State<'_, AppState>,
    result_id: ResultId,
    offset: u64,
    limit: u32,
) -> Result<Vec<Vec<IpcValue>>, IpcError> {
    Ok(state.engine.fetch_page(result_id, offset, limit)?)
}

/// Sorts a buffered result (all its buffered rows) by `sorts`, by column
/// index; none restores the order the rows came in. Returns the first page.
#[tauri::command]
pub async fn sort_result(
    state: State<'_, AppState>,
    result_id: ResultId,
    sorts: Vec<ResultSort>,
) -> Result<SortedResult, IpcError> {
    Ok(state.engine.sort_result(result_id, sorts).await?)
}

/// One cell in full. `row` is a position in the order `generation` (the
/// one the grid shows: 0, or the last `sort_result`'s); a result sorted
/// again since is refused with `run.result_reordered`.
#[tauri::command]
pub async fn fetch_cell(
    state: State<'_, AppState>,
    result_id: ResultId,
    row: u64,
    col: u32,
    generation: u64,
) -> Result<IpcFullValue, IpcError> {
    Ok(state.engine.fetch_cell(result_id, row, col, generation)?)
}

/// The cells of buffered results (`parts`, their rows concatenated in this
/// order) whose displayed text contains `query.text`: case-insensitive
/// unless `match_case`, in one column or all, NULL never matching; at most
/// 10,000 (`capped` past that). Each part names the display order the grid
/// shows; a result sorted again since: `run.result_reordered`.
#[tauri::command]
pub async fn find_in_results(
    state: State<'_, AppState>,
    parts: Vec<FindPart>,
    query: FindQuery,
) -> Result<FindResult, IpcError> {
    Ok(state.engine.find_in_results(parts, query).await?)
}

#[tauri::command]
pub async fn release_result(
    state: State<'_, AppState>,
    result_id: ResultId,
) -> Result<(), IpcError> {
    state.engine.release_result(result_id);
    Ok(())
}

#[tauri::command]
pub async fn cancel_query(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> Result<(), IpcError> {
    Ok(state.engine.cancel_query(session_id).await?)
}

#[tauri::command]
pub async fn set_manual_transaction(
    state: State<'_, AppState>,
    session_id: SessionId,
    on: bool,
) -> Result<(), IpcError> {
    Ok(state.engine.set_manual_transaction(session_id, on).await?)
}

#[tauri::command]
pub async fn commit(state: State<'_, AppState>, session_id: SessionId) -> Result<(), IpcError> {
    Ok(state.engine.commit(session_id).await?)
}

#[tauri::command]
pub async fn rollback(state: State<'_, AppState>, session_id: SessionId) -> Result<(), IpcError> {
    Ok(state.engine.rollback(session_id).await?)
}

#[tauri::command]
pub async fn session_state(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> Result<SessionStateView, IpcError> {
    Ok(state.engine.session_state(session_id).await?)
}
