//! The typed IPC surface: every command is registered here, and the
//! `export_bindings` test writes the matching TypeScript to
//! `ui/src/ipc/bindings.ts`. CI re-runs the export and fails on any diff.
//!
//! Events are emitted by name (`crate::engine::*_EVENT`); their payload
//! types are exported with `.typ::<T>()`.
//!
//! Adding a command: register it in [`builder`], list it in `build.rs`
//! (`COMMANDS`) and grant `allow-<command>` in `capabilities/default.json`.

use crate::commands::{
    connections, data, ddl, explorer, export, history, known_hosts, mongo, profile, query, redis,
    saved, session, tabs, transfer,
};
use crate::engine::{ConnectionStatus, HostKeyPrompt};
use crate::exit_gate;
use crate::ipc;
use tauri_specta::{Builder, ErrorHandlingMode, collect_commands};

/// Path of the generated bindings, relative to this crate.
pub const BINDINGS_PATH: &str = "../ui/src/ipc/bindings.ts";

pub fn builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            ipc::get_app_info,
            ipc::get_app_settings,
            ipc::set_app_settings,
            profile::list_profiles,
            profile::create_profile,
            profile::rename_profile,
            profile::delete_profile,
            profile::open_profile,
            transfer::export_profile,
            transfer::read_import,
            transfer::apply_import,
            transfer::discard_import,
            connections::list_connections,
            connections::save_connection,
            connections::duplicate_connection,
            connections::delete_connection,
            connections::list_groups,
            connections::save_group,
            connections::delete_group,
            connections::parse_connection_uri,
            session::open_connection,
            session::close_connection,
            session::test_connection,
            session::answer_host_key,
            session::open_editor_session,
            session::close_editor_session,
            known_hosts::list_known_hosts,
            known_hosts::delete_known_host,
            known_hosts::import_known_hosts,
            query::run_script,
            query::fetch_page,
            query::sort_result,
            query::fetch_cell,
            query::find_in_results,
            query::release_result,
            query::cancel_query,
            query::set_manual_transaction,
            query::commit,
            query::rollback,
            query::session_state,
            redis::redis_overview,
            redis::redis_scan,
            redis::redis_key_info,
            redis::redis_read_value,
            redis::redis_apply,
            redis::redis_open_console,
            redis::redis_close_console,
            redis::redis_console_run,
            redis::redis_console_stop,
            redis::redis_server_info,
            redis::redis_client_list,
            redis::redis_slowlog,
            mongo::mongo_list_databases,
            mongo::mongo_list_collections,
            mongo::mongo_list_indexes,
            mongo::mongo_find,
            mongo::mongo_aggregate,
            mongo::mongo_explain,
            mongo::mongo_count,
            mongo::mongo_fetch_docs,
            mongo::mongo_document_text,
            mongo::mongo_check_json,
            mongo::mongo_cancel,
            mongo::mongo_write,
            mongo::mongo_export,
            data::open_table_page,
            data::count_rows,
            data::preview_edits,
            data::apply_edits,
            ddl::get_ddl_settings,
            ddl::set_ddl_settings,
            ddl::load_table_model,
            ddl::new_table_design,
            ddl::preview_table_changes,
            ddl::apply_table_changes,
            ddl::reload_table_design,
            ddl::database_options,
            ddl::create_database,
            ddl::alter_database,
            ddl::drop_database,
            ddl::create_schema,
            ddl::drop_schema,
            ddl::drop_object,
            ddl::rename_table,
            ddl::object_edit_source,
            ddl::preview_object_ddl,
            ddl::apply_object_ddl,
            export::export_result,
            export::copy_rows,
            explorer::list_databases,
            explorer::list_schemas,
            explorer::list_objects,
            explorer::list_columns,
            explorer::object_ddl,
            explorer::completion_schema,
            saved::list_saved_queries,
            saved::save_query,
            saved::delete_saved_query,
            history::search_history,
            history::clear_history,
            history::get_history_enabled,
            history::set_history_enabled,
            tabs::save_tabs,
            tabs::load_tabs,
            exit_gate::exit_ready,
        ])
        // Payloads of the `host-key-prompt` and `connection-status` events.
        .typ::<HostKeyPrompt>()
        .typ::<ConnectionStatus>()
        // Commands resolve to `{ status: "ok", data } | { status: "error", error }`;
        // `ui/src/ipc/client.ts` turns the error branch into an exception.
        .error_handling(ErrorHandlingMode::Result)
        // Some IPC types carry i64/u64/usize (e.g. `IpcValue::Int`, preview `len`).
        // Specta refuses to export those because JSON numbers lose precision past
        // 2^53 - 1. The backend already guarantees they never get there:
        // `IpcValue` sends integers outside ±(2^53 - 1) as `BigInt(String)` and
        // lengths are byte counts far below 2^53. So they are typed `number`.
        .dangerously_cast_bigints_to_number()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn crate_file(rel: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
    }

    /// Run by CI (`cargo test -p nc-app -- --ignored export_bindings`) followed by
    /// `git diff --exit-code ui/src/ipc/bindings.ts`.
    #[test]
    #[ignore = "writes ui/src/ipc/bindings.ts; run explicitly"]
    fn export_bindings() {
        let ts = specta_typescript::Typescript::default().header(
            "// Generated by `cargo test -p nc-app -- --ignored export_bindings`. Do not edit.",
        );
        builder()
            .export(ts, crate_file(BINDINGS_PATH))
            .expect("export TypeScript bindings");
    }

    /// Commands named in `build.rs` (each gets an `allow-<name>` permission).
    fn build_rs_commands() -> Vec<String> {
        let src = std::fs::read_to_string(crate_file("build.rs")).unwrap();
        let list = src
            .split_once("const COMMANDS: &[&str] = &[")
            .and_then(|(_, rest)| rest.split_once("];"))
            .expect("COMMANDS list in build.rs")
            .0;
        regex::Regex::new(r#""([a-z0-9_]+)""#)
            .unwrap()
            .captures_iter(list)
            .map(|c| c[1].to_owned())
            .collect()
    }

    /// Commands the generated bindings invoke.
    fn exported_commands() -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bindings.ts");
        builder()
            .export(specta_typescript::Typescript::default(), &path)
            .unwrap();
        let ts = std::fs::read_to_string(path).unwrap();
        let mut names: Vec<String> = regex::Regex::new(r#"__TAURI_INVOKE\(\s*"([a-z0-9_]+)""#)
            .unwrap()
            .captures_iter(&ts)
            .map(|c| c[1].to_owned())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    #[test]
    fn build_rs_lists_every_registered_command() {
        let mut listed = build_rs_commands();
        listed.sort();
        assert!(!listed.is_empty());
        assert_eq!(listed, exported_commands());
    }

    #[test]
    fn capability_grants_only_core_dialog_and_app_commands() {
        let cap: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(crate_file("capabilities/default.json")).unwrap(),
        )
        .unwrap();
        let mut granted: Vec<String> = cap["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().expect("plain permission identifiers").to_owned())
            .collect();
        granted.sort();
        // `core:window:allow-set-title`: the "[PROD]" window title (not in `core:default`).
        let mut expected: Vec<String> = [
            "core:default",
            "core:window:allow-set-title",
            "dialog:allow-open",
            "dialog:allow-save",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain(
            build_rs_commands()
                .iter()
                .map(|c| format!("allow-{}", c.replace('_', "-"))),
        )
        .collect();
        expected.sort();
        assert_eq!(granted, expected);
    }

    #[test]
    fn tauri_conf_security_settings() {
        let conf: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(crate_file("tauri.conf.json")).unwrap())
                .unwrap();
        assert_eq!(
            conf["app"]["security"]["csp"],
            "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src ipc: http://ipc.localhost"
        );
        assert_eq!(
            conf["bundle"]["resources"],
            serde_json::json!(["resources/rds-ca-bundle.pem"])
        );
        // Devtools stay debug-only: the window must not force them on.
        assert!(conf["app"]["windows"][0].get("devtools").is_none());
    }
}
