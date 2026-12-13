//! Generates the Tauri context and the ACL permissions of the app's own commands.
//!
//! Declaring the command list here turns on Tauri's app ACL: a command is only
//! callable when `capabilities/default.json` grants its `allow-<command>`
//! permission. Every command registered in `src/bindings.rs` must be listed here
//! and in the capability (the `capability_*` tests in `src/bindings.rs` check it).

const COMMANDS: &[&str] = &[
    "get_app_info",
    "get_app_settings",
    "set_app_settings",
    "list_profiles",
    "create_profile",
    "rename_profile",
    "delete_profile",
    "open_profile",
    "export_profile",
    "read_import",
    "apply_import",
    "discard_import",
    "list_connections",
    "save_connection",
    "duplicate_connection",
    "delete_connection",
    "list_groups",
    "save_group",
    "delete_group",
    "parse_connection_uri",
    "open_connection",
    "close_connection",
    "test_connection",
    "answer_host_key",
    "open_editor_session",
    "close_editor_session",
    "list_known_hosts",
    "delete_known_host",
    "import_known_hosts",
    "run_script",
    "fetch_page",
    "sort_result",
    "fetch_cell",
    "find_in_results",
    "release_result",
    "cancel_query",
    "set_manual_transaction",
    "commit",
    "rollback",
    "session_state",
    "open_table_page",
    "count_rows",
    "preview_edits",
    "apply_edits",
    "export_result",
    "copy_rows",
    "list_databases",
    "list_schemas",
    "list_objects",
    "list_columns",
    "object_ddl",
    "completion_schema",
    "list_saved_queries",
    "save_query",
    "delete_saved_query",
    "search_history",
    "clear_history",
    "get_history_enabled",
    "set_history_enabled",
    "save_tabs",
    "load_tabs",
    "exit_ready",
];

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}
