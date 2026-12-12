//! Connection and editor-session commands, plus the bridge that turns engine
//! events into Tauri events.
//!
//! These commands await network I/O, so unlike the profile commands they run
//! on the async runtime; the engine moves its profile-database work to the
//! blocking pool itself.

use super::connections::{ConnectionInput, move_uri_password};
use crate::engine::{
    CONNECTION_STATUS_EVENT, ConnectionStatus, ConnectionStatusView, HOST_KEY_PROMPT_EVENT,
    HostKeyPrompt, PromptSink, StatusSink, TestReport,
};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{ConnectionId, NcResult, SessionId};
use serde::Serialize;
use std::sync::OnceLock;
use tauri::{AppHandle, Emitter, State};

/// Emits engine events to the window. Events raised before the app has
/// started (or in tests, where there is no window) are dropped.
#[derive(Default)]
pub struct TauriEvents {
    app: OnceLock<AppHandle>,
}

impl TauriEvents {
    /// Called once at startup, when the app handle exists.
    pub fn attach(&self, app: AppHandle) {
        let _ = self.app.set(app);
    }

    fn emit<T: Serialize + Clone>(&self, event: &str, payload: T) {
        if let Some(app) = self.app.get()
            && let Err(e) = app.emit(event, payload)
        {
            tracing::warn!(event, error = %e, "cannot emit event");
        }
    }
}

impl PromptSink for TauriEvents {
    fn host_key_prompt(&self, prompt: HostKeyPrompt) {
        self.emit(HOST_KEY_PROMPT_EVENT, prompt);
    }
}

impl StatusSink for TauriEvents {
    fn connection_status(&self, event: ConnectionStatus) {
        self.emit(CONNECTION_STATUS_EVENT, event);
    }
}

pub async fn open(state: &AppState, id: ConnectionId) -> NcResult<ConnectionStatusView> {
    let ctx = state.engine_ctx()?;
    state.engine.open(&ctx, id).await
}

/// Test Connection on the form's current settings (saved or not). A password
/// typed inside a URI endpoint is used as the DB password, as on save.
pub async fn test(state: &AppState, input: ConnectionInput) -> NcResult<TestReport> {
    let ctx = state.engine_ctx()?;
    let ConnectionInput {
        mut config,
        mut secrets,
    } = input;
    move_uri_password(&mut config, &mut secrets)?;
    state.engine.test(&ctx, config, secrets).await
}

#[tauri::command]
pub async fn open_connection(
    state: State<'_, AppState>,
    id: ConnectionId,
) -> Result<ConnectionStatusView, IpcError> {
    Ok(open(&state, id).await?)
}

#[tauri::command]
pub async fn close_connection(
    state: State<'_, AppState>,
    id: ConnectionId,
) -> Result<(), IpcError> {
    state.engine.close(id).await;
    Ok(())
}

#[tauri::command]
pub async fn test_connection(
    state: State<'_, AppState>,
    input: ConnectionInput,
) -> Result<TestReport, IpcError> {
    Ok(test(&state, input).await?)
}

/// The user's answer to a `host-key-prompt` event.
#[tauri::command]
pub async fn answer_host_key(
    state: State<'_, AppState>,
    prompt_id: String,
    trust: bool,
) -> Result<(), IpcError> {
    Ok(state.engine.answer_host_key(&prompt_id, trust)?)
}

#[tauri::command]
pub async fn open_editor_session(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    database: Option<String>,
) -> Result<SessionId, IpcError> {
    Ok(state.engine.open_editor_session(conn_id, database).await?)
}

#[tauri::command]
pub async fn close_editor_session(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), IpcError> {
    state.engine.close_editor_session(id).await;
    Ok(())
}
