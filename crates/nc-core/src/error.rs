//! IPC-safe error model: `{ code, params, detail }`. No display text lives in the backend.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Error codes of the form `group.error_name`. Extended by later tasks.
pub mod codes {
    pub const CONFIG_INVALID_URI: &str = "config.invalid_uri";
    pub const DRIVER_NOT_REGISTERED: &str = "driver.not_registered";
    pub const QUERY_CANCELED: &str = "db.query_canceled";
    pub const OBJECT_NOT_FOUND: &str = "db.object_not_found";
    pub const READ_ONLY_TRANSACTION: &str = "db.read_only_transaction";
    pub const SESSION_CONNECTION_LOST: &str = "session.connection_lost";
    pub const SAFETY_READ_ONLY_BLOCKED: &str = "safety.read_only_blocked";
    pub const EDIT_MISSING_KEY: &str = "edit.missing_key";
    pub const EDIT_NO_CHANGES: &str = "edit.no_changes";
    pub const TLS_CA_UNREADABLE: &str = "tls.ca_unreadable";
    pub const SECRETS_BAD_PASSPHRASE: &str = "secrets.bad_passphrase";
    pub const SECRETS_IO: &str = "secrets.io";
    pub const SECRETS_KEYCHAIN: &str = "secrets.keychain";
    pub const SECRETS_CORRUPT: &str = "secrets.corrupt";
    pub const PROFILE_BAD_KEY: &str = "profile.bad_key";
    pub const PROFILE_PASSPHRASE_REQUIRED: &str = "profile.passphrase_required";
    pub const PROFILE_OS_KEYCHAIN_UNAVAILABLE: &str = "profile.os_keychain_unavailable";
    pub const PROFILE_NOT_FOUND: &str = "profile.not_found";
    pub const PROFILE_IO: &str = "profile.io";
    pub const PROFILE_DB: &str = "profile.db";
    pub const PROFILE_EXPORT_WEAK_PASSPHRASE: &str = "profile.export.weak_passphrase";
    pub const PROFILE_EXPORT_SSH_KEY_UNREADABLE: &str = "profile.export.ssh_key_unreadable";
    pub const PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT: &str =
        "profile.import.bad_passphrase_or_corrupt";
    pub const PROFILE_IMPORT_UNSUPPORTED_VERSION: &str = "profile.import.unsupported_version";
    /// The `.ncprofile` file could not be read (`params.path`; `detail` holds
    /// the OS message), or is larger than any profile export.
    pub const PROFILE_IMPORT_FILE_UNREADABLE: &str = "profile.import.file_unreadable";
    /// The import token is unknown: it expired (10 minutes), was already
    /// applied, or the profile was switched. The file must be read again.
    pub const PROFILE_IMPORT_SESSION_EXPIRED: &str = "profile.import.session_expired";
    pub const SSH_CONNECT_FAILED: &str = "ssh.connect_failed";
    pub const SSH_AUTH_FAILED: &str = "ssh.auth_failed";
    pub const SSH_KEY_PARSE_FAILED: &str = "ssh.key_parse_failed";
    pub const SSH_KEY_PASSPHRASE_REQUIRED: &str = "ssh.key_passphrase_required";
    pub const SSH_AGENT_UNAVAILABLE: &str = "ssh.agent_unavailable";
    pub const SSH_TIMEOUT: &str = "ssh.timeout";
    pub const SSH_HOST_KEY_MISMATCH: &str = "ssh.host_key_mismatch";
    pub const SSH_HOST_KEY_REJECTED: &str = "ssh.host_key_rejected";
    pub const CONFIG_MISSING_HOST: &str = "config.missing_host";
    pub const CONFIG_UNIX_SOCKET_UNSUPPORTED: &str = "config.unix_socket_unsupported";
    /// A TLS mode that requires TLS (`Require`/`VerifyCa`/`VerifyFull`) was
    /// combined with a Unix socket, where the driver does not use TLS.
    pub const CONFIG_TLS_UNSUPPORTED_ON_SOCKET: &str = "config.tls_unsupported_on_socket";
    pub const DB_AUTH_FAILED: &str = "db.auth_failed";
    pub const DB_UNKNOWN_DATABASE: &str = "db.unknown_database";
    pub const DB_CONNECT_FAILED: &str = "db.connect_failed";
    pub const DB_TIMEOUT: &str = "db.timeout";
    /// Any other error reported by the database server; `params` carry the
    /// server's error code/state and `detail` its original message.
    pub const DB_SERVER_ERROR: &str = "db.server_error";
    /// Placeholder for driver features that are not implemented yet.
    pub const DB_NOT_IMPLEMENTED: &str = "db.not_implemented";
    pub const TLS_HANDSHAKE_FAILED: &str = "tls.handshake_failed";
    /// Warning: TLS mode `Prefer` could not complete a TLS handshake and the
    /// connection was made without TLS.
    pub const TLS_PREFER_PLAINTEXT_FALLBACK: &str = "tls.prefer_plaintext_fallback";
    /// TLS settings could not be built; `params.what` names the part: `roots`,
    /// `client_cert`, `client_key` (not valid PEM / not usable), `mode`
    /// (`Disable` has no TLS settings) or `provider` (crypto provider).
    pub const TLS_INVALID_MATERIAL: &str = "tls.invalid_material";
    /// The operation needs a session without an open transaction (for example
    /// switching the database of a Postgres session, which reopens it).
    pub const SESSION_IN_TRANSACTION: &str = "session.in_transaction";
    /// One `execute` call was given several statements where the driver can
    /// only run one; nothing was executed.
    pub const RUN_MULTIPLE_STATEMENTS: &str = "run.multiple_statements";
    /// `COPY .. FROM STDIN` / `COPY .. TO STDOUT` needs a client-side data
    /// stream that the editor does not provide; nothing was executed.
    pub const RUN_COPY_STDIO_UNSUPPORTED: &str = "run.copy_stdio_unsupported";
    /// `set_app_settings` was given a language the UI does not ship; `params.language`.
    pub const SETTINGS_INVALID_LANGUAGE: &str = "settings.invalid_language";
    /// An operation that needs an open profile (connections, groups, ...) was
    /// called while no profile is open.
    pub const PROFILE_NOT_OPEN: &str = "profile.not_open";
    /// A profile name is empty (after trimming).
    pub const PROFILE_NAME_REQUIRED: &str = "profile.name_required";
    /// A connection or group name is empty (after trimming).
    pub const CONFIG_NAME_REQUIRED: &str = "config.name_required";
    /// A connection or group refers to a group that does not exist.
    pub const CONFIG_GROUP_NOT_FOUND: &str = "config.group_not_found";
    /// A group would become its own ancestor.
    pub const CONFIG_GROUP_CYCLE: &str = "config.group_cycle";
    /// A connection URI carries a secret in a query parameter the app cannot
    /// store as a secret (`params.param`, e.g. `sslpassword`): use the
    /// corresponding form field instead.
    pub const CONFIG_URI_SECRET_PARAM_UNSUPPORTED: &str = "config.uri_secret_param_unsupported";
    /// Unexpected internal failure of the app (for example a background task
    /// that panicked); `detail` carries the technical message.
    pub const APP_INTERNAL: &str = "app.internal";
    /// An answer was given to a host key prompt that is no longer waiting
    /// (already answered, timed out, or dropped by a profile switch).
    pub const SSH_HOST_KEY_PROMPT_EXPIRED: &str = "ssh.host_key_prompt_expired";
    /// The OpenSSH `known_hosts` file could not be read; `params.path`.
    pub const SSH_KNOWN_HOSTS_UNREADABLE: &str = "ssh.known_hosts_unreadable";
    /// An SSH tunnel needs a TCP endpoint (host and port, or a single-host
    /// URI); a Unix socket or a multi-host URI cannot be tunnelled.
    pub const CONFIG_SSH_NEEDS_TCP: &str = "config.ssh_needs_tcp";
    /// The connection is not (or no longer) saved in the open profile.
    pub const CONFIG_CONNECTION_NOT_FOUND: &str = "config.connection_not_found";
    /// Warning: the editor session had been lost with a transaction open; a new
    /// session was opened and the earlier transaction's changes are gone.
    pub const SESSION_REOPENED_TRANSACTION_LOST: &str = "session.reopened_transaction_lost";
    /// No editor session with this id (closed, or its connection was closed).
    pub const SESSION_NOT_FOUND: &str = "session.not_found";
    /// The operation needs an open connection, and this one is not open.
    pub const SESSION_CONNECTION_NOT_OPEN: &str = "session.connection_not_open";
    /// The connection was closed (or the profile switched) while it was opening.
    pub const SESSION_CLOSED: &str = "session.closed";
    /// Nothing to run: the script (or selection) holds no statement.
    pub const RUN_NO_STATEMENT: &str = "run.no_statement";
    /// A statement ran longer than the connection's query timeout and was
    /// cancelled; `params.secs`. With `params.outcome_unknown = "true"` it
    /// could not be stopped in time and may have completed (the UI shows
    /// `errors.run.timeout_outcome_unknown`: check before running it again).
    pub const RUN_TIMEOUT: &str = "run.timeout";
    /// A statement that changes how the server reads statement text, or may
    /// do so, must be the last statement run: it sets `sql_mode` /
    /// `standard_conforming_strings`, changes the client character set
    /// (`SET NAMES`, `SET CHARACTER SET`, `character_set_*`,
    /// `client_encoding`), or runs SQL the check cannot see (`EXECUTE`, `DO`,
    /// `set_config`, a `U&"..."` identifier); see
    /// `nc_core::sql::changes_lexer_mode`. `params`: `statement_index`
    /// (0-based among the statements run), `statement_preview` (its start,
    /// redacted) and `hint = "run_statement_alone"`. Nothing was executed.
    pub const RUN_LEXER_MODE_CHANGE_MUST_RUN_ALONE: &str = "run.lexer_mode_change_must_run_alone";
    /// The server's lexing settings (`sql_mode` /
    /// `standard_conforming_strings`) or client character set changed while
    /// the run went on, through something no static rule sees (a function
    /// calling `set_config`, a transaction end reverting `SET LOCAL`, a
    /// procedure). Settings are re-read after every statement but the last;
    /// the run stopped before the statement `params.statement_index`, which
    /// and all later ones were not executed.
    pub const RUN_LEXER_MODE_CHANGED: &str = "run.lexer_mode_changed";
    /// The result was released (or its session closed).
    pub const RUN_RESULT_NOT_FOUND: &str = "run.result_not_found";
    /// The row or column is outside the result; `params.row`, `params.col`.
    pub const RUN_CELL_NOT_FOUND: &str = "run.cell_not_found";
    /// The cell is larger than `fetch_cell` returns (64 MB); `params.len`.
    pub const RUN_CELL_TOO_LARGE: &str = "run.cell_too_large";
    /// The result's rows were sorted again since the grid showed them: a
    /// copy or cell asked for by row position in the order shown would read
    /// other rows, so nothing is returned (try again once the new order is
    /// shown).
    pub const RUN_RESULT_REORDERED: &str = "run.result_reordered";
    /// The session's client character set (`params.charset`) is not
    /// ASCII-safe (GBK, SJIS, ..): a multibyte character can hide a quote or a
    /// backslash from the splitter. Only a pure-ASCII statement changing the
    /// charset, run on its own, is accepted until it is changed back.
    pub const RUN_UNSAFE_CLIENT_CHARSET: &str = "run.unsafe_client_charset";
    /// A grid edit's `UPDATE` / `DELETE` affected another number of rows
    /// than its key promises (`params.statement`: 1-based number among the
    /// planned statements, `params.expected`, `params.actual`). Everything
    /// was rolled back.
    pub const EDIT_AFFECTED_ROWS_MISMATCH: &str = "edit.affected_rows_mismatch";
    /// A key value of the edited row reached the grid only as a preview (a
    /// long text or binary value), so it cannot identify the row.
    pub const EDIT_KEY_VALUE_TRUNCATED: &str = "edit.key_value_truncated";
    /// The Postgres table has inheritance children: its rows include theirs,
    /// so the grid does not edit it (query it with `FROM ONLY` to edit).
    pub const EDIT_INHERITED_TABLE: &str = "edit.inherited_table";
    /// The table's keys could not be read, so its rows are not edited.
    pub const EDIT_KEYS_UNAVAILABLE: &str = "edit.keys_unavailable";
    /// A column of the result does not say which table column it is, so
    /// the grid cannot write it: read-only.
    pub const EDIT_SOURCE_COLUMN_UNKNOWN: &str = "edit.source_column_unknown";
    /// A table data query (filters, `WHERE` typed by the user) is not one
    /// plain read; nothing was executed.
    pub const DATA_QUERY_NOT_READ: &str = "data.query_not_read";
    /// Writing the export file failed; `detail` holds the OS message.
    pub const EXPORT_IO: &str = "export.io";
    /// The export path must be an absolute file path (from the save dialog).
    pub const EXPORT_INVALID_PATH: &str = "export.invalid_path";
    /// A saved query id that is not a UUID (`params.id`).
    pub const SAVED_QUERY_INVALID_ID: &str = "saved_query.invalid_id";
    /// Warning: the exported result had been cut at the buffer cap, so the
    /// file holds only the buffered rows (`params.rows`).
    pub const EXPORT_RESULT_TRUNCATED: &str = "export.result_truncated";
    /// The rows to copy make more text than the clipboard takes
    /// (`params.mb`, the cap in MB).
    pub const COPY_TOO_LARGE: &str = "copy.too_large";
    /// A `<`, `<=`, `>`, `>=` or `LIKE` table filter has no value (or NULL), or
    /// an `IN` / `NOT IN` filter an empty list, which never matches a row;
    /// `params.column` names its column.
    pub const PAGING_FILTER_VALUE_REQUIRED: &str = "paging.filter_value_required";
    /// A `NOT IN` table filter lists NULL, which makes it match no row;
    /// `params.column` names its column.
    pub const PAGING_NOT_IN_NULL: &str = "paging.not_in_null";
    /// An `IN` / `NOT IN` table filter lists more than `params.max` values;
    /// `params.column` names its column.
    pub const PAGING_FILTER_TOO_MANY_VALUES: &str = "paging.filter_too_many_values";
    /// The server asked for a client file (MySQL `LOAD DATA LOCAL INFILE`),
    /// which the app never sends. The session is closed like a lost one (the
    /// next run opens a new session).
    pub const RUN_LOCAL_INFILE_UNSUPPORTED: &str = "run.local_infile_unsupported";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct NcError {
    pub code: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub detail: Option<String>,
}

impl NcError {
    pub fn new(code: &str) -> Self {
        Self {
            code: code.to_owned(),
            params: BTreeMap::new(),
            detail: None,
        }
    }

    #[must_use]
    pub fn with_param(mut self, k: &str, v: impl ToString) -> Self {
        self.params.insert(k.to_owned(), v.to_string());
        self
    }

    #[must_use]
    pub fn with_detail(mut self, d: impl Into<String>) -> Self {
        self.detail = Some(d.into());
        self
    }
}

impl fmt::Display for NcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for NcError {}

pub type NcResult<T> = Result<T, NcError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nc_error_builder() {
        let e = NcError::new("ssh.auth_failed")
            .with_param("user", "bob")
            .with_detail("x");
        assert_eq!(e.params["user"], "bob");
        assert_eq!(e.detail.as_deref(), Some("x"));
        assert_eq!(e.to_string(), "ssh.auth_failed");
    }
}
