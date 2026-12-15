//! Redis commands: the key browser and value viewers, typed edits, the
//! console and the server panels. Thin wrappers over [`crate::engine::redis`];
//! the safety gate lives there, so no command can write around it.

use crate::engine::{ConsoleReply, GatedOutcome};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::kv::{
    ClientEntry, InfoSection, KeyInfo, KvBytes, KvOp, KvOverview, KvReply, ScanPage, ScanRequest,
    SlowlogEntry, ValuePage, ValueRequest,
};
use nc_core::{ConnectionId, SessionId};
use tauri::State;

/// Mode, nodes, databases (with key counts) and the key separator.
#[tauri::command]
pub async fn redis_overview(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
) -> Result<KvOverview, IpcError> {
    Ok(state.engine.redis_overview(conn_id).await?)
}

/// One page of keys (`SCAN` only); pass the returned cursor back for the
/// next page.
#[tauri::command]
pub async fn redis_scan(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    req: ScanRequest,
) -> Result<ScanPage, IpcError> {
    Ok(state.engine.redis_scan(conn_id, &req).await?)
}

/// Type, TTL, length, encoding and memory of a key; `null` when it does not
/// exist.
#[tauri::command]
pub async fn redis_key_info(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    db: u32,
    key: KvBytes,
) -> Result<Option<KeyInfo>, IpcError> {
    Ok(state.engine.redis_key_info(conn_id, db, &key).await?)
}

/// A window of a key's value (items over 64 KiB arrive as previews).
#[tauri::command]
pub async fn redis_read_value(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    db: u32,
    key: KvBytes,
    req: ValueRequest,
) -> Result<ValuePage, IpcError> {
    Ok(state
        .engine
        .redis_read_value(conn_id, db, &key, &req)
        .await?)
}

/// Applies one edit behind the safety gate: it runs, is blocked, or needs
/// the user to confirm (then call again with the returned token).
#[tauri::command]
pub async fn redis_apply(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    db: u32,
    op: KvOp,
    confirm_token: Option<String>,
) -> Result<GatedOutcome<KvReply>, IpcError> {
    Ok(state
        .engine
        .redis_apply(conn_id, db, op, confirm_token)
        .await?)
}

/// Opens a console (its own server connection) in database `db`.
#[tauri::command]
pub async fn redis_open_console(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    db: u32,
) -> Result<SessionId, IpcError> {
    Ok(state.engine.redis_open_console(conn_id, db).await?)
}

#[tauri::command]
pub async fn redis_close_console(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> Result<(), IpcError> {
    state.engine.redis_close_console(session_id).await;
    Ok(())
}

/// Runs one console line behind the safety gate (and records it in the
/// history); confirm like [`redis_apply`].
#[tauri::command]
pub async fn redis_console_run(
    state: State<'_, AppState>,
    session_id: SessionId,
    line: String,
    confirm_token: Option<String>,
) -> Result<GatedOutcome<ConsoleReply>, IpcError> {
    let ctx = state.engine_ctx()?;
    Ok(state
        .engine
        .redis_console_run(&ctx, session_id, line, confirm_token)
        .await?)
}

/// Stops the console's running line at once by abandoning its connection;
/// the next line reopens the console.
#[tauri::command]
pub async fn redis_console_stop(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> Result<(), IpcError> {
    Ok(state.engine.redis_console_stop(session_id).await?)
}

/// `INFO` of `node` (`null`: the default node).
#[tauri::command]
pub async fn redis_server_info(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    node: Option<String>,
) -> Result<Vec<InfoSection>, IpcError> {
    Ok(state
        .engine
        .redis_server_info(conn_id, node.as_deref())
        .await?)
}

/// `CLIENT LIST` of `node` (`null`: the default node).
#[tauri::command]
pub async fn redis_client_list(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    node: Option<String>,
) -> Result<Vec<ClientEntry>, IpcError> {
    Ok(state
        .engine
        .redis_client_list(conn_id, node.as_deref())
        .await?)
}

/// The last `count` `SLOWLOG` entries of `node` (`null`: the default node).
#[tauri::command]
pub async fn redis_slowlog(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    node: Option<String>,
    count: u32,
) -> Result<Vec<SlowlogEntry>, IpcError> {
    Ok(state
        .engine
        .redis_slowlog(conn_id, node.as_deref(), count)
        .await?)
}
