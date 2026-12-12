//! Navichicken desktop app: the only crate that touches Tauri.

pub mod bindings;
pub mod commands;
pub mod engine;
pub mod ipc;
pub mod logging;
pub mod state;

use nc_profile::AppPaths;
use state::AppState;
use std::path::PathBuf;
use tauri::Manager;
use tauri::path::BaseDirectory;

/// Folder under the OS data dir (macOS: `~/Library/Application Support/navichicken`).
pub const APP_DIR_NAME: &str = "navichicken";
/// Bundled resource (see `tauri.conf.json` > `bundle.resources`).
pub const RDS_CA_RESOURCE: &str = "resources/rds-ca-bundle.pem";

/// Keeps the background log writer alive (and flushing) for the app's lifetime.
struct LogGuard(#[allow(dead_code)] tracing_appender::non_blocking::WorkerGuard);

fn app_paths(app: &tauri::App) -> tauri::Result<AppPaths> {
    Ok(AppPaths::new(app.path().data_dir()?.join(APP_DIR_NAME)))
}

/// The RDS CA bundle, or an empty one (logged) when the resource is missing:
/// the app still runs, only "use RDS CA bundle" connections fail verification.
fn load_rds_ca(app: &tauri::App) -> Vec<u8> {
    let path: tauri::Result<PathBuf> = app.path().resolve(RDS_CA_RESOURCE, BaseDirectory::Resource);
    match path
        .map_err(|e| e.to_string())
        .and_then(|p| std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display())))
    {
        Ok(pem) => pem,
        Err(e) => {
            tracing::error!(error = %e, "cannot load the RDS CA bundle");
            Vec::new()
        }
    }
}

fn log_panics() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(panic = %info, "panic");
        default_hook(info);
    }));
}

pub fn run() {
    // Before any driver builds a TLS config.
    nc_core::tls::ensure_crypto_provider();
    let builder = bindings::builder();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(builder.invoke_handler())
        .setup(move |app| {
            builder.mount_events(app)?;
            let paths = app_paths(app)?;
            match logging::init(&paths.logs_dir()) {
                Ok(guard) => {
                    app.manage(LogGuard(guard));
                }
                // No subscriber yet, so stderr is the only place to say so.
                Err(e) => eprintln!("navichicken: file logging disabled: {e}"),
            }
            log_panics();
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
            let rds_ca = load_rds_ca(app);
            let state = AppState::init(paths, rds_ca);
            state.events.attach(app.handle().clone());
            app.manage(state);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the Tauri application");
}
