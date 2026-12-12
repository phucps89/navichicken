//! The one error shape every command returns: `{ code, params, detail }`.

use nc_core::{NcError, redact_sql};
use serde::Serialize;
use specta::Type;
use std::collections::BTreeMap;

/// Error returned by every command. `code` is a stable `group.name` key the UI
/// translates (`errors.<code>`); `detail` is the original DB/SSH message, shown
/// verbatim under "details". No display text is produced in Rust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct IpcError {
    pub code: String,
    pub params: BTreeMap<String, String>,
    pub detail: Option<String>,
}

impl From<NcError> for IpcError {
    fn from(e: NcError) -> Self {
        Self {
            code: e.code,
            params: e.params,
            // A server message can echo the failing statement (and a password in it).
            detail: e.detail.map(|d| redact_sql(&d).into_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_error_from_nc_error_keeps_code_params_detail() {
        let e = NcError::new("ssh.auth_failed")
            .with_param("user", "bob")
            .with_param("host", "bastion")
            .with_detail("Permission denied (publickey)");
        let ipc = IpcError::from(e);
        assert_eq!(ipc.code, "ssh.auth_failed");
        assert_eq!(ipc.params.len(), 2);
        assert_eq!(ipc.params["user"], "bob");
        assert_eq!(ipc.params["host"], "bastion");
        assert_eq!(ipc.detail.as_deref(), Some("Permission denied (publickey)"));

        let bare = IpcError::from(NcError::new("db.timeout"));
        assert!(bare.params.is_empty());
        assert_eq!(bare.detail, None);
    }

    #[test]
    fn ipc_error_serializes_as_code_params_detail() {
        let ipc = IpcError::from(NcError::new("db.timeout").with_param("secs", 10));
        assert_eq!(
            serde_json::to_value(&ipc).unwrap(),
            serde_json::json!({ "code": "db.timeout", "params": { "secs": "10" }, "detail": null })
        );
    }

    #[test]
    fn ipc_error_detail_is_redacted() {
        // A server error can echo the failing statement back.
        let e = NcError::new("db.server_error").with_detail(
            "You have an error in your SQL syntax near 'IDENTIFIED BY 'hunter2'' at line 1",
        );
        let ipc = IpcError::from(e);
        assert!(!ipc.detail.unwrap().contains("hunter2"));
    }
}
