//! Quitting waits for the UI to save the editor tabs.
//!
//! When the user quits (the app menu's Quit, ⌘Q / Ctrl+Q, or an exit
//! request while a window is still open), the app emits
//! [`EXIT_REQUESTED_EVENT`]; the UI saves its pending tab edits and calls
//! [`exit_ready`]. The app then exits, or after [`FLUSH_TIMEOUT`] if the UI
//! never answers, so a hung page cannot keep the app from quitting.
//!
//! Closing the window is handled by the UI itself (it saves before the
//! window closes). A quit the app never hears about first (Dock → Quit and
//! logout on macOS terminate the process directly) loses at most the last
//! autosave interval.

use crate::ipc::error::IpcError;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

/// Emitted to the UI when the app is about to quit; answer with [`exit_ready`].
pub const EXIT_REQUESTED_EVENT: &str = "app-exit-requested";

/// How long a quit waits for the UI to save.
pub const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// Id of the app menu's Quit item (macOS).
pub const QUIT_MENU_ID: &str = "quit";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Phase {
    #[default]
    Running,
    /// The UI was asked to save; the app exits when it answers or times out.
    Saving,
    /// Exiting: further exit requests go through.
    Released,
}

/// What to do with a quit request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Let the app exit now.
    Exit,
    /// Keep running, ask the UI to save, and start the timeout.
    AskUi,
    /// Keep running: the UI is already saving.
    Wait,
}

/// The quit state of the app.
#[derive(Debug, Default)]
pub struct ExitGate {
    phase: Mutex<Phase>,
}

impl ExitGate {
    /// A quit was requested. `ui_present`: a window is open that can save.
    pub fn request(&self, ui_present: bool) -> Decision {
        let mut phase = self.phase.lock().unwrap_or_else(PoisonError::into_inner);
        match *phase {
            Phase::Released => Decision::Exit,
            Phase::Saving => Decision::Wait,
            Phase::Running if !ui_present => {
                *phase = Phase::Released;
                Decision::Exit
            }
            Phase::Running => {
                *phase = Phase::Saving;
                Decision::AskUi
            }
        }
    }

    /// The UI saved (or the timeout fired). Returns `true` the first time
    /// while a quit is pending: the caller then exits the app.
    pub fn release(&self) -> bool {
        let mut phase = self.phase.lock().unwrap_or_else(PoisonError::into_inner);
        if *phase == Phase::Saving {
            *phase = Phase::Released;
            true
        } else {
            false
        }
    }
}

fn ui_present<R: Runtime>(app: &AppHandle<R>) -> bool {
    !app.webview_windows().is_empty()
}

/// Starts quitting: asks the UI to save first when a window is open.
/// Returns whether the exit must be held back (the caller prevents it).
pub fn on_quit<R: Runtime>(app: &AppHandle<R>) -> bool {
    let gate = app.state::<ExitGate>();
    match gate.request(ui_present(app)) {
        Decision::Exit => false,
        Decision::Wait => true,
        Decision::AskUi => {
            if let Err(e) = app.emit(EXIT_REQUESTED_EVENT, ()) {
                tracing::warn!(error = %e, "cannot ask the UI to save before quitting");
            }
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(FLUSH_TIMEOUT).await;
                if app.state::<ExitGate>().release() {
                    tracing::warn!("the UI did not confirm saving in time; quitting");
                    app.exit(0);
                }
            });
            true
        }
    }
}

/// The menu's Quit item: quit through the gate.
pub fn quit<R: Runtime>(app: &AppHandle<R>) {
    if !on_quit(app) {
        app.exit(0);
    }
}

/// The UI saved its tabs after [`EXIT_REQUESTED_EVENT`]: quit now.
#[tauri::command]
pub async fn exit_ready(app: AppHandle, gate: State<'_, ExitGate>) -> Result<(), IpcError> {
    if gate.release() {
        app.exit(0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_waits_for_the_ui_once_then_exits() {
        let gate = ExitGate::default();
        assert!(!gate.release(), "nothing to release before a quit");
        assert_eq!(gate.request(true), Decision::AskUi);
        // A second quit while saving does not ask again.
        assert_eq!(gate.request(true), Decision::Wait);
        // The UI answers (or the timeout fires): exit, once.
        assert!(gate.release());
        assert!(!gate.release(), "the UI and the timeout cannot both exit");
        // The exit that follows goes through.
        assert_eq!(gate.request(true), Decision::Exit);
    }

    #[test]
    fn quit_without_a_window_exits_at_once() {
        let gate = ExitGate::default();
        assert_eq!(gate.request(false), Decision::Exit);
        assert_eq!(gate.request(true), Decision::Exit);
        assert!(!gate.release());
    }
}
