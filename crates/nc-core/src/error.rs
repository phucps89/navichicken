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
    /// server's error code/state (`server_code`, `sqlstate`) and `detail` its
    /// original message.
    ///
    /// Also an answer of the server the app cannot work with; then
    /// `params.reason` says why:
    /// - `version`: its version string is not understood;
    /// - `ddl_hidden`: it does not show this user the body of a routine;
    /// - `unexpected_catalog_row`: a catalog query returned an unknown value;
    /// - `metadata_changed` (MySQL `load_model`): its two descriptions of a
    ///   table disagree, most likely because the table was altered meanwhile.
    ///   `detail` names the column, index, foreign key or check;
    /// - `columns_hidden` (MySQL `load_model`): the user may alter the table
    ///   but has no privilege on some of its columns, so they are not shown.
    ///   Trying again does not help. `detail` lists them.
    ///
    /// `params.table` is the table being read, on every error (this code or
    /// another) MySQL's `load_model` hits while reading one table. Postgres'
    /// `load_model` reads the catalog of every table at once; it sets
    /// `params.table` on errors of the per-table steps (building the model,
    /// `has_rows`), and a failed catalog query has none.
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
    /// A connection option is unknown or malformed for the connection's
    /// kind; `params.key`, `params.value`.
    pub const CONFIG_INVALID_OPTION: &str = "config.invalid_option";
    /// The TLS mode cannot be honoured by this connection; `params.reason`:
    /// `cluster` (Redis Cluster TLS is either fully verified or not at all),
    /// `driver` (the driver cannot skip only the host-name check) or
    /// `via_ssh` (the certificate cannot match the tunnel's `127.0.0.1`).
    pub const CONFIG_TLS_MODE_UNSUPPORTED: &str = "config.tls_mode_unsupported";
    /// A Redis Cluster connection cannot go through an SSH tunnel (the
    /// cluster redirects to node addresses the tunnel does not forward). No
    /// params.
    pub const CONFIG_REDIS_CLUSTER_VIA_SSH_UNSUPPORTED: &str =
        "config.redis_cluster_via_ssh_unsupported";
    /// A Redis Cluster has only database 0, and another one was configured.
    /// No params.
    pub const CONFIG_REDIS_CLUSTER_SINGLE_DB: &str = "config.redis_cluster_single_db";
    /// MongoDB connections do not take a TLS client certificate (the driver
    /// would need its private key in a plain file). No params.
    pub const CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED: &str = "config.mongo_client_cert_unsupported";
    /// A MongoDB connection through SSH reaches one node only, so it needs
    /// `directConnection=true`. No params.
    pub const CONFIG_MONGO_SSH_NEEDS_DIRECT_CONNECTION: &str =
        "config.mongo_ssh_needs_direct_connection";
    /// The operation belongs to another kind of database than the connection
    /// (for example a SQL editor on a Redis connection); `params.expected` is
    /// the paradigm it needs (`sql`, `key_value`, `document`).
    pub const SESSION_WRONG_PARADIGM: &str = "session.wrong_paradigm";
    /// Bytes sent by the UI as base64 (`IpcBytes::Base64`) are not valid
    /// base64; `detail` holds the decoder message.
    pub const IPC_INVALID_BYTES: &str = "ipc.invalid_bytes";
    /// A Redis console line cannot be split into arguments (unbalanced
    /// quotes); `params.position` is the UTF-16 offset of the problem.
    pub const REDIS_PARSE_ERROR: &str = "redis.parse_error";
    /// The Redis console never sends this command (`params.command`), for
    /// example `MONITOR`, `AUTH` or `KEYS`.
    pub const REDIS_COMMAND_REFUSED: &str = "redis.command_refused";
    /// Inside a Redis console `MULTI`, a queued `SELECT` could not be checked
    /// against the server's database count (`CONFIG GET databases` is not
    /// allowed), so the dangerous command `params.command` queued after it is
    /// not sent: the database it would run in is uncertain.
    pub const REDIS_SELECT_UNVERIFIED: &str = "redis.select_unverified";
    /// The key holds another type than the operation needs (`WRONGTYPE`);
    /// `detail` keeps the server text.
    pub const REDIS_WRONG_TYPE: &str = "redis.wrong_type";
    /// The key (a new key, or a rename target) already exists; nothing was
    /// changed. No params.
    pub const REDIS_KEY_EXISTS: &str = "redis.key_exists";
    /// The key, or the hash field asked for, does not exist (any more). No
    /// params.
    pub const REDIS_KEY_NOT_FOUND: &str = "redis.key_not_found";
    /// The list element at the edited index is no longer the one shown (the
    /// list changed since it was read); nothing was changed. No params.
    pub const REDIS_LIST_CHANGED: &str = "redis.list_changed";
    /// Redis Cluster refused a command whose keys live in different slots
    /// (`CROSSSLOT`); `detail` keeps the server text.
    pub const REDIS_CROSSSLOT: &str = "redis.crossslot";
    /// The Redis ACL user may not run this command or touch this key
    /// (`NOPERM`); `detail` keeps the server text.
    pub const REDIS_NOPERM: &str = "redis.noperm";
    /// A Redis console reply was larger than the app sends at once (64 MB):
    /// the elements past `params.limit_mb` megabytes were left out (shown as
    /// omitted). A warning of a reply that was shown; the command ran.
    pub const REDIS_REPLY_TRUNCATED: &str = "redis.reply_truncated";
    /// The SRV/TXT lookup of a `mongodb+srv://` URI failed; `detail` holds the
    /// resolver message. The UI suggests a `mongodb://` URI with a host list.
    pub const MONGO_SRV_LOOKUP_FAILED: &str = "mongo.srv_lookup_failed";
    /// A Mongo query or document text is not valid; `params.what` (`filter`,
    /// `projection`, `sort`, `pipeline`, `document`, `documents`,
    /// `index_keys`, `value`), `params.line` and `params.column` (1-based).
    /// A dotted field path of an update that addresses no field (an empty
    /// segment, or one starting with `$`) has `what` = `path`, the text in
    /// `params.path`, and the column of the bad segment.
    pub const MONGO_JSON_INVALID: &str = "mongo.json_invalid";
    /// A replaced document's `_id` differs from the edited document's; nothing
    /// was changed. No params.
    pub const MONGO_ID_CHANGED: &str = "mongo.id_changed";
    /// The `_id_` index cannot be dropped. No params.
    pub const MONGO_CANNOT_DROP_ID_INDEX: &str = "mongo.cannot_drop_id_index";
    /// Warning: fewer documents were deleted than selected (the others were
    /// already gone); `params.expected`, `params.actual`.
    pub const MONGO_DOCUMENTS_MISSING: &str = "mongo.documents_missing";
    /// The stored document holds a sub-document shell-JSON cannot spell (one
    /// with an Extended JSON wrapper key such as `$oid` or `$date`): saving
    /// its text would change it, so it is not replaced; nothing was changed.
    /// Its other fields can still be edited one by one. No params.
    pub const MONGO_DOCUMENT_NOT_EDITABLE: &str = "mongo.document_not_editable";
    /// A view's documents cannot be edited. No params.
    pub const MONGO_VIEW_READ_ONLY: &str = "mongo.view_read_only";
    /// The server refused a command the MongoDB user is not authorized to
    /// run (`Unauthorized`, also what a connection without credentials gets
    /// from a server with access control); `detail` keeps the server text.
    pub const MONGO_UNAUTHORIZED: &str = "mongo.unauthorized";
    /// A MongoDB find or aggregation was started under an op id that
    /// another running operation already uses (two operations sharing a
    /// cancel tag could not be stopped apart); nothing was sent.
    /// `params.op_id`.
    pub const MONGO_OP_ID_IN_USE: &str = "mongo.op_id_in_use";
    /// The documents of a result are a projection or a pipeline's output,
    /// not the stored documents, so they cannot be edited: saving one would
    /// drop the fields left out or write computed ones. Edit the collection
    /// without a projection instead. No params.
    pub const MONGO_RESULT_RESHAPED: &str = "mongo.result_reshaped";

    // Phase 3a: structure management. Every `kind` param is one of `column`,
    // `index`, `foreign_key`, `check`, `primary_key`, `table`.

    /// The draft has no change from the table on the server. No params.
    pub const DDL_NO_CHANGES: &str = "ddl.no_changes";
    /// The draft has problems (listed as validation issues); `params.count`.
    pub const DDL_VALIDATION_FAILED: &str = "ddl.validation_failed";
    /// An element has no name; `params.kind`.
    pub const DDL_NAME_REQUIRED: &str = "ddl.name_required";
    /// Two elements of a kind share a name; `params.kind`, `params.name`.
    pub const DDL_DUPLICATE_NAME: &str = "ddl.duplicate_name";
    /// A table needs at least one column. No params.
    pub const DDL_NO_COLUMNS: &str = "ddl.no_columns";
    /// A key or index names a column the table does not have;
    /// `params.kind`, `params.name` (the element), `params.column`.
    pub const DDL_UNKNOWN_COLUMN: &str = "ddl.unknown_column";
    /// A column type the server does not know or that is malformed;
    /// `params.column`, `params.data_type`.
    pub const DDL_INVALID_TYPE: &str = "ddl.invalid_type";
    /// An auto-increment column must be (the first column of) a key;
    /// `params.column`.
    pub const DDL_AUTO_INCREMENT_NEEDS_KEY: &str = "ddl.auto_increment_needs_key";
    /// A foreign key lists another number of columns than it references;
    /// `params.foreign_key`.
    pub const DDL_FK_COLUMN_COUNT: &str = "ddl.fk_column_count";
    /// A foreign key column's type differs from the column it references;
    /// `params.foreign_key`, `params.column`, `params.ref_column`.
    pub const DDL_FK_TYPE_MISMATCH: &str = "ddl.fk_type_mismatch";
    /// The column (or key) is referenced by other tables' foreign keys, so
    /// it cannot be dropped, retyped or taken out of the primary key;
    /// `params.column`, `params.tables` (comma-separated).
    pub const DDL_REFERENCED_BY_OTHER_TABLE: &str = "ddl.referenced_by_other_table";
    /// The element is shown but cannot be edited here; `params.kind`,
    /// `params.name`.
    pub const DDL_READ_ONLY_ELEMENT: &str = "ddl.read_only_element";
    /// The column has an attribute the app cannot reproduce, so changing it
    /// would lose that attribute; `params.column`, `params.attribute`. For a
    /// key, check or the table, `params.column` is the column at fault or the
    /// element's name, and one more param names the element by its kind:
    /// `params.index`, `params.primary_key`, `params.foreign_key`,
    /// `params.check` or `params.table`.
    pub const DDL_UNSUPPORTED_ATTRIBUTE: &str = "ddl.unsupported_attribute";
    /// Columns cannot be reordered on this server (Postgres). No params.
    pub const DDL_REORDER_UNSUPPORTED: &str = "ddl.reorder_unsupported";
    /// `CHECK` constraints are not enforced by this server version;
    /// `params.version`.
    pub const DDL_CHECK_UNSUPPORTED: &str = "ddl.check_unsupported";
    /// A foreign key would have no index on its columns, which InnoDB then
    /// creates (an index the design does not have) or refuses to drop;
    /// `params.foreign_key`, `params.columns` (comma-separated).
    pub const DDL_FK_NEEDS_INDEX: &str = "ddl.fk_needs_index";
    /// A new key backs a foreign key whose index may be the one the server
    /// created for it, which the server then drops without a word;
    /// `params.index`, `params.foreign_key`.
    pub const DDL_FK_INDEX_REPLACED: &str = "ddl.fk_index_replaced";
    /// The changes cannot run in an order the server accepts: a column made
    /// nullable in a statement whose primary key still holds it, a second
    /// primary key, or a foreign key's column renamed in the statement that
    /// drops the index backing it; `params.name` (the column, or `PRIMARY`).
    pub const DDL_CHANGE_ORDER: &str = "ddl.change_order";
    /// A table with this name already exists; `params.table`.
    pub const DDL_TABLE_EXISTS: &str = "ddl.table_exists";
    /// The table changed on the server since the designer read it; nothing
    /// was run. `params.table`.
    pub const DDL_FINGERPRINT_MISMATCH: &str = "ddl.fingerprint_mismatch";
    /// The statements to run differ from the previewed ones; nothing was
    /// run. No params.
    pub const DDL_PREVIEW_STALE: &str = "ddl.preview_stale";
    /// Some statements lock or rewrite the table and run only after the
    /// user picks "Run with lock" (the preview lists them). No params.
    pub const DDL_LOCK_REQUIRED: &str = "ddl.lock_required";
    /// MySQL refused the online `ALGORITHM` / `LOCK` clause of a statement;
    /// `params.statement` (1-based).
    pub const DDL_ALGORITHM_UNSUPPORTED: &str = "ddl.algorithm_unsupported";
    /// A statement waited longer than the lock timeout for the table;
    /// `params.statement` (1-based), `params.secs`. Reading the table for
    /// the designer (`ModelScope::lock_timeout_secs`) gives it without
    /// `statement` (with `table` when known).
    pub const DDL_TABLE_BUSY: &str = "ddl.table_busy";
    /// A Postgres `CREATE INDEX CONCURRENTLY` failed (the invalid index it
    /// left was dropped); `params.index`.
    pub const DDL_CONCURRENT_INDEX_FAILED: &str = "ddl.concurrent_index_failed";
    /// The object text does not start with a `CREATE ..` header the app can
    /// read. No params.
    pub const DDL_OBJECT_HEADER_UNRECOGNIZED: &str = "ddl.object_header_unrecognized";
    /// The edited text creates another kind of object than the one opened;
    /// `params.expected`, `params.found`.
    pub const DDL_OBJECT_KIND_MISMATCH: &str = "ddl.object_kind_mismatch";
    /// The edited text names another object than the one opened;
    /// `params.expected`, `params.found`.
    pub const DDL_OBJECT_RENAMED: &str = "ddl.object_renamed";
    /// The app could not read a routine, trigger or event body safely (its
    /// blocks do not balance, or one statement of the plan holds several),
    /// or a statement after the `CREATE` is off the allow-list (`GRANT`,
    /// `REVOKE`, `ALTER` of the same object, Postgres `COMMENT ON`);
    /// nothing was run. No params.
    pub const DDL_OBJECT_BODY_UNBALANCED: &str = "ddl.object_body_unbalanced";
    /// The `DEFINER` clause names another user than the connection's, which
    /// the app does not set; `params.definer`.
    pub const DDL_DEFINER_NOT_ALLOWED: &str = "ddl.definer_not_allowed";
    /// The new object definition failed its trial run; the original is
    /// untouched. `params.object` (the trial copy's name);
    /// `params.reason = outcome_unknown` when the trial `CREATE` timed out
    /// or lost its connection and the copy may be left on the server.
    pub const DDL_PROBE_FAILED: &str = "ddl.probe_failed";
    /// Recreating the object failed after it was dropped; `params.object`,
    /// `params.statement` (1-based, the statement that failed),
    /// `params.restored` (`"true"` when the app ran the original
    /// definition again and it succeeded, else `"false"`) and
    /// `params.reason`: `restored`; `drop_outcome_unknown` when the `DROP`
    /// itself timed out or lost its connection (the object may be gone);
    /// `create_outcome_unknown` when the `CREATE` did (the new definition
    /// may be in place; in both cases no restore was tried); absent when
    /// the restore failed or could not be sent (the server's messages are
    /// in `detail`). The original definition is in
    /// the failure's `original_ddl`.
    pub const DDL_RECREATE_FAILED: &str = "ddl.recreate_failed";
    /// A new Postgres object's tab names a schema that no longer exists:
    /// its unqualified names would resolve in the next schema of the
    /// `search_path`. Nothing was run. `params.schema`.
    pub const DDL_SCHEMA_MISSING: &str = "ddl.schema_missing";
    /// The edited object's definition on the server is no longer the one
    /// the tab opened (`ObjectEdit::original_fingerprint`): someone changed
    /// it. Nothing was run. `params.object`.
    pub const DDL_OBJECT_CHANGED_ON_SERVER: &str = "ddl.object_changed_on_server";
    /// A recreate plan run without a transaction and without a trial copy
    /// (MySQL triggers) whose original has a `DEFINER` the connection's user
    /// may not set: if the new definition failed after the `DROP`, the
    /// original could not be created again. Nothing was run.
    /// `params.definer`.
    pub const DDL_RESTORE_NOT_POSSIBLE: &str = "ddl.restore_not_possible";
    /// A Postgres routine whose body is `BEGIN ATOMIC .. END` (PostgreSQL
    /// 14+): the app cannot edit it yet. Nothing was run. No params.
    pub const DDL_BEGIN_ATOMIC_UNSUPPORTED: &str = "ddl.begin_atomic_unsupported";
    /// A warning after a new object was created: the server does not have
    /// it where the edit named it (Postgres puts a view over a temporary
    /// table in `pg_temp_N`, and an unqualified name in the first schema
    /// of the `search_path`). The tab stays a new object. `params.object`
    /// (`schema.name`, MySQL `database.name`).
    pub const DDL_OBJECT_NOT_WHERE_EXPECTED: &str = "ddl.object_not_where_expected";
    /// A database option the server does not offer (from
    /// `database_options`); `params.option` (`charset`, `collation`,
    /// `owner`, `encoding`, `locale` or `template`), `params.value`.
    pub const DDL_OPTION_NOT_OFFERED: &str = "ddl.option_not_offered";
    /// Dropping or changing a system database or schema (MySQL `mysql`,
    /// `information_schema`, `performance_schema`, `sys`; Postgres
    /// `template0`, `template1`, `information_schema` and every `pg_*`
    /// schema) or an object in one; `params.name`.
    pub const DDL_SYSTEM_OBJECT: &str = "ddl.system_object";
    /// A new database, schema or table name longer than the server keeps
    /// (Postgres 63 bytes, MySQL 64 characters); `params.name`, `params.max`.
    pub const DDL_NAME_TOO_LONG: &str = "ddl.name_too_long";
    /// Postgres refused to drop a database, or to copy a template, while
    /// other sessions are connected to it (editor tabs, other clients), or
    /// because it is the connection's own database (SQLSTATE 55006; the
    /// server's text stays in `detail`); `params.database`.
    pub const DDL_DATABASE_IN_USE: &str = "ddl.database_in_use";
    /// The DDL lock timeout is out of range; `params.min`, `params.max`
    /// (seconds).
    pub const SETTINGS_INVALID_LOCK_TIMEOUT: &str = "settings.invalid_lock_timeout";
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
