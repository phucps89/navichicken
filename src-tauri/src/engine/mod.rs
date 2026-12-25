//! The connection engine: opens connections (secrets, TLS material, SSH
//! tunnel with host key prompts), runs Test Connection step by step, owns the
//! editor sessions and handles lost connections.
//!
//! * [`host_keys`]: known-hosts check and the trust-on-first-use prompt.
//! * [`sessions`]: [`Engine`], open connections and editor sessions.
//! * [`run`]: running scripts (safety gate, results, history).
//! * [`redis`]: Redis browsing, gated edits, consoles and server panels.
//! * [`data`]: table pages, grid edits and result export.
//! * [`find`]: finding text in buffered results (the grid's find bar).
//! * [`ddl`]: the DDL gate, lock policy and executor; [`table_design`]: the
//!   table designer's load, preview, apply and reload; [`objects`]:
//!   database, schema and object operations.
//! * `connect`: the connect pipeline shared by open and test, and the
//!   [`TestReport`] it produces.

mod connect;
pub mod data;
pub mod ddl;
pub mod find;
pub mod host_keys;
pub mod mongo;
pub mod objects;
pub mod redis;
pub mod run;
pub mod sessions;
pub mod table_design;

pub use connect::{TestReport, TestStep, TestStepKind};
pub use data::{
    ApplyOutcome, CopyFormat, CopyPart, CopyTarget, ExportFormat, ExportSummary, TablePage,
};
pub use find::{FindMatch, FindPart, FindQuery, FindResult};
pub use host_keys::{
    AppHostKeyVerifier, HOST_KEY_PROMPT_EVENT, HOST_KEY_PROMPT_TIMEOUT, HostKeyPrompt,
    HostKeyPrompts, PromptSink,
};
pub use redis::ConsoleReply;
pub use run::{
    ConfirmItem, ConfirmReasonView, GatedOutcome, IpcFullValue, ResultSort, ResultStore, RunEvent,
    RunMode, RunOutcome, SessionStateView, SortedResult, StatementResultView, StatementResults,
};
pub use sessions::{ConnectionStatusView, EditorSession, Engine, OpenConnection, ShutdownDone};
pub use table_design::{DesignRequest, TableDesign, TableDesignReload, TablePreview};

use crate::ipc::error::IpcError;
use nc_core::{ConnectionId, DriverRegistry};
use nc_profile::OpenProfile;
use serde::Serialize;
use specta::Type;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// What the engine needs from the app state for one operation. Built by
/// [`Engine::context`] while the profile is known to be the open one.
#[derive(Clone)]
pub struct EngineCtx {
    /// The open profile: saved connections, secrets and known hosts.
    pub profile: Arc<OpenProfile>,
    pub registry: DriverRegistry,
    /// Bundled Amazon RDS CA certificates (PEM); empty when not available.
    pub rds_ca: Arc<Vec<u8>>,
    /// Cancelled when that profile's sessions are closed (profile switch).
    epoch: CancellationToken,
}

/// Tauri event carrying a [`ConnectionStatus`].
pub const CONNECTION_STATUS_EVENT: &str = "connection-status";

/// A change in an open connection's state, pushed to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ConnectionStatus {
    pub conn_id: ConnectionId,
    pub status: ConnectionState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionState {
    /// The SSH tunnel is back up after a reconnect.
    Connected,
    /// The SSH session dropped; the tunnel is reconnecting.
    Reconnecting,
    /// The tunnel gave up reconnecting: the connection is unusable until it
    /// is opened again.
    Down { error: IpcError },
    /// The connection was closed (by the user or a profile switch).
    Closed,
}

/// Delivers connection status changes to the UI (the Tauri layer emits an event).
pub trait StatusSink: Send + Sync {
    fn connection_status(&self, event: ConnectionStatus);
}

#[cfg(test)]
mod tests;
