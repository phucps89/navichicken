//! Navichicken desktop app: the only crate that touches Tauri.

pub mod app_windows;
pub mod bindings;
pub mod commands;
pub mod engine;
pub mod exit_gate;
pub mod ipc;
pub mod logging;
pub mod state;
pub mod text_input;

use nc_profile::{AppPaths, DATA_DIR_ENV, DataDirSource};
use state::AppState;
use std::path::PathBuf;
use tauri::Manager;
use tauri::path::BaseDirectory;

/// Folder under the OS data dir (macOS: `~/Library/Application Support/navichicken`).
pub const APP_DIR_NAME: &str = "navichicken";
/// Bundled resource (see `tauri.conf.json` > `bundle.resources`).
pub const RDS_CA_RESOURCE: &str = "resources/rds-ca-bundle.pem";

/// The OS data dir, or `NC_DATA_DIR` when it holds an absolute path (logs go
/// there too: they live under the data dir).
fn app_paths(app: &tauri::App) -> tauri::Result<(AppPaths, DataDirSource)> {
    Ok(AppPaths::from_env(
        app.path().data_dir()?.join(APP_DIR_NAME),
    ))
}

/// Says where the data dir comes from, once logging is up.
fn log_data_dir(paths: &AppPaths, source: &DataDirSource) {
    match source {
        DataDirSource::Default => {}
        DataDirSource::Env => {
            tracing::info!(root = %paths.root.display(), "data dir set by {DATA_DIR_ENV}");
        }
        DataDirSource::IgnoredRelative(dir) => tracing::warn!(
            value = %dir.display(),
            root = %paths.root.display(),
            "{DATA_DIR_ENV} is not an absolute path; ignored"
        ),
    }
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

/// The macOS menu bar: Tauri's default menu without "Close Window", whose
/// ⌘W shortcut would close the app instead of the editor tab (the UI binds
/// ⌘W to "close tab"); the window still closes with its close button. Quit
/// is the app's own item, so quitting goes through [`exit_gate`] and the
/// editor tabs are saved first (the built-in Quit terminates at once).
#[cfg(target_os = "macos")]
fn macos_menu<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<tauri::menu::Menu<R>> {
    use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem as Item, Submenu};
    let pkg = app.package_info();
    let about = AboutMetadata {
        name: Some(pkg.name.clone()),
        version: Some(pkg.version.to_string()),
        ..Default::default()
    };
    Menu::with_items(
        app,
        &[
            &Submenu::with_items(
                app,
                pkg.name.clone(),
                true,
                &[
                    &Item::about(app, None, Some(about))?,
                    &Item::separator(app)?,
                    &Item::services(app, None)?,
                    &Item::separator(app)?,
                    &Item::hide(app, None)?,
                    &Item::hide_others(app, None)?,
                    &Item::separator(app)?,
                    &MenuItem::with_id(
                        app,
                        exit_gate::QUIT_MENU_ID,
                        format!("Quit {}", pkg.name),
                        true,
                        Some("CmdOrCtrl+Q"),
                    )?,
                ],
            )?,
            &Submenu::with_items(
                app,
                "Edit",
                true,
                &[
                    &Item::undo(app, None)?,
                    &Item::redo(app, None)?,
                    &Item::separator(app)?,
                    &Item::cut(app, None)?,
                    &Item::copy(app, None)?,
                    &Item::paste(app, None)?,
                    &Item::select_all(app, None)?,
                ],
            )?,
            &Submenu::with_items(app, "View", true, &[&Item::fullscreen(app, None)?])?,
            &Submenu::with_items(
                app,
                "Window",
                true,
                &[&Item::minimize(app, None)?, &Item::maximize(app, None)?],
            )?,
        ],
    )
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
    // Before the first webview: WebKit reads these once (smart quotes off).
    #[cfg(target_os = "macos")]
    text_input::disable_text_substitutions();
    let builder = bindings::builder();
    let app = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let app = app.menu(macos_menu).on_menu_event(|app, event| {
        if event.id() == exit_gate::QUIT_MENU_ID {
            exit_gate::quit(app);
        }
    });
    app.plugin(tauri_plugin_dialog::init())
        .invoke_handler(builder.invoke_handler())
        .setup(move |app| {
            builder.mount_events(app)?;
            let (paths, source) = app_paths(app)?;
            match logging::init(&paths.logs_dir()) {
                Ok(guard) => {
                    app.manage(logging::LogGuard::new(guard));
                }
                // No subscriber yet, so stderr is the only place to say so.
                Err(e) => eprintln!("navichicken: file logging disabled: {e}"),
            }
            log_panics();
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
            log_data_dir(&paths, &source);
            let rds_ca = load_rds_ca(app);
            let state = AppState::init(paths, rds_ca);
            state.events.attach(app.handle().clone());
            app.manage(state);
            app.manage(exit_gate::ExitGate::default());
            app_windows::create(app)?;
            tracing::info!("setup done");
            Ok(())
        })
        // Startup tracing: the webview is up once its first page loads.
        .on_page_load(|webview, payload| {
            tracing::info!(webview = webview.label(), event = ?payload.event(), "page load");
        })
        .build(tauri::generate_context!())
        .expect("error while building the Tauri application")
        .run(|app, event| match event {
            // A user's exit request (not `AppHandle::exit`, which passes a code)
            // waits for the UI to save its tabs.
            tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } if exit_gate::on_quit(app) => api.prevent_exit(),
            // Managed state is never dropped: flush the log file now.
            tauri::RunEvent::Exit => {
                tracing::info!("exiting");
                if let Some(guard) = app.try_state::<logging::LogGuard>() {
                    guard.finish();
                }
            }
            _ => {}
        });
}
