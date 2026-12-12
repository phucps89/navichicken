//! Generates the Tauri context and the ACL permissions of the app's own commands.
//!
//! Declaring the command list here turns on Tauri's app ACL: a command is only
//! callable when `capabilities/default.json` grants its `allow-<command>`
//! permission. Every command registered in `src/bindings.rs` must be listed here
//! and in the capability (the `capability_*` tests in `src/bindings.rs` check it).

const COMMANDS: &[&str] = &["get_app_info", "get_app_settings", "set_app_settings"];

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}
