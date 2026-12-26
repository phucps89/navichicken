//! Plug-in contract every datasource driver implements (spec §6.1). The app layer
//! only talks to these traits, so they must stay object-safe.

use crate::config::{ConnectionConfig, DataSourceKind};
use crate::ddl::{
    DatabaseOptions, DdlFailure, DdlOptions, DdlStatement, ObjectEdit, ObjectHeader, ObjectOp,
    ObjectPlan, ServerVersion,
};
use crate::document::DocumentConnection;
use crate::error::{NcError, NcResult, codes};
use crate::exec::{ExecOptions, ExecSink, QueryCanceller};
use crate::kv::KeyValueConnection;
use crate::model::{ModelScope, SchemaDiff, SchemaModel, Table, ValidationIssue};
use crate::schema::{ColumnInfo, CompletionTable, ObjectRef, ObjectScope, TableKeys, TableRef};
use crate::secret::ResolvedSecrets;
use crate::sql::{LexerMode, SqlFlavor};
use crate::tls::TlsMaterial;
use crate::value::Value;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Paradigm {
    Sql,
    KeyValue,
    Document,
}

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct Capabilities: u64 {
        /// Run arbitrary statements.
        const QUERY           = 1 << 0;
        /// Object tree.
        const BROWSE          = 1 << 1;
        /// Edit data in the grid.
        const EDIT_DATA       = 1 << 2;
        /// Table designer, DDL generation.
        const DDL             = 1 << 3;
        /// Takes part in schema compare.
        const SCHEMA_DIFF     = 1 << 4;
        const CLONE           = 1 << 5;
        const TRANSACTIONS    = 1 << 6;
        const CANCEL_QUERY    = 1 << 7;
        /// Read-only is enforced on the server side.
        const READ_ONLY_GUARD = 1 << 8;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverInfo {
    pub kind: DataSourceKind,
    pub display_name: &'static str,
    pub default_port: u16,
    pub paradigm: Paradigm,
    pub capabilities: Capabilities,
}

/// Everything a driver needs to open a connection.
#[derive(Debug, Clone)]
pub struct ConnectParams {
    pub config: ConnectionConfig,
    /// Local address of an SSH tunnel to dial instead of the configured endpoint.
    /// TLS certificates are still checked against the original host where possible.
    pub tcp_override: Option<SocketAddr>,
    pub secrets: ResolvedSecrets,
    pub tls: Option<TlsMaterial>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ServerInfo {
    pub product: String,
    pub version: String,
}

#[async_trait]
pub trait Driver: Send + Sync {
    fn info(&self) -> &DriverInfo;
    /// Checks a configuration before it is saved (missing host, bad port, invalid option...).
    fn validate(&self, cfg: &ConnectionConfig) -> NcResult<()>;
    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>>;
}

#[async_trait]
pub trait Connection: Send + Sync {
    async fn ping(&self) -> NcResult<Duration>;
    async fn server_info(&self) -> NcResult<ServerInfo>;
    async fn close(&self);
    /// Non-fatal problems noticed while connecting (for example a TLS check that
    /// had to be weakened). The app shows them next to the connection status.
    fn warnings(&self) -> Vec<NcError> {
        Vec::new()
    }
    fn as_sql(&self) -> Option<&dyn SqlConnection> {
        None
    }
    /// The Redis-style API, for [`Paradigm::KeyValue`] drivers.
    fn as_key_value(&self) -> Option<&dyn KeyValueConnection> {
        None
    }
    /// The MongoDB-style API, for [`Paradigm::Document`] drivers.
    fn as_document(&self) -> Option<&dyn DocumentConnection> {
        None
    }
}

/// Options for a new editor session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionOptions {
    pub database: Option<String>,
    pub read_only: bool,
}

#[async_trait]
pub trait SqlConnection: Send + Sync {
    fn dialect(&self) -> Arc<dyn SqlDialect>;
    fn introspector(&self) -> Arc<dyn SchemaIntrospector>;
    /// Each editor tab gets its own session (keeps current database, session
    /// variables and transaction).
    async fn open_session(&self, opts: SessionOptions) -> NcResult<Box<dyn SqlSession>>;
    /// Refuses `op` for what only the live server can tell (MySQL: whether
    /// `MySQL` is the system database `mysql`, by `lower_case_table_names`),
    /// before it is rendered. Defaults to allowing it.
    async fn check_object_op(&self, _op: &ObjectOp) -> NcResult<()> {
        Ok(())
    }
    /// Closes the app's own idle connections that would stop `op` (Postgres
    /// metadata pools on a database to drop or a template to copy). Called
    /// after the safety gate, right before the statements run; other
    /// sessions are left alone. Defaults to nothing.
    fn release_for_object_op(&self, _op: &ObjectOp) {}
}

/// One server-side session. Only `Send` is required: the app owns each session
/// exclusively (behind a mutex) and cancels through [`SqlSession::canceller`].
#[async_trait]
pub trait SqlSession: Send {
    /// Runs `sql` (one statement or a server-side multi-result call), streaming
    /// results into `sink`.
    ///
    /// Contract every driver must keep:
    /// - **Sink break**: when `sink` returns `Break`, stop delivering events, drain
    ///   and discard whatever the server still sends for this call, and return
    ///   `Ok(())`. The session must stay usable for the next `execute`.
    /// - **Cancel**: when [`QueryCanceller::cancel`] stops the running statement,
    ///   return `Err` with code [`codes::QUERY_CANCELED`] (`db.query_canceled`).
    ///   The session must stay usable afterwards (pending rows drained/discarded).
    /// - **Lost connection**: if the connection is gone (I/O error, server gone,
    ///   closed client), return `Err` with code [`codes::SESSION_CONNECTION_LOST`]
    ///   (`session.connection_lost`). Never reconnect or re-run the statement. Any
    ///   open transaction is gone: [`SqlSession::in_transaction`] reports `false`,
    ///   and every later call on this session fails with the same code.
    ///
    /// [`codes::QUERY_CANCELED`]: crate::codes::QUERY_CANCELED
    /// [`codes::SESSION_CONNECTION_LOST`]: crate::codes::SESSION_CONNECTION_LOST
    async fn execute(
        &mut self,
        sql: &str,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
    ) -> NcResult<()>;
    /// A handle that cancels the running statement without borrowing the session.
    fn canceller(&self) -> Arc<dyn QueryCanceller>;
    async fn begin(&mut self) -> NcResult<()>;
    async fn commit(&mut self) -> NcResult<()>;
    async fn rollback(&mut self) -> NcResult<()>;
    fn in_transaction(&self) -> bool;
    async fn use_database(&mut self, db: &str) -> NcResult<()>;
    /// Whether the underlying connection still works. Never reconnects.
    async fn is_alive(&mut self) -> bool;
    /// The SQL flavor this session speaks.
    fn flavor(&self) -> SqlFlavor;
    /// The server settings that decide where strings end ([`LexerMode`]),
    /// as last read by [`SqlSession::refresh_lexer_mode`]. Defaults to the
    /// flavor's defaults for drivers that cannot change them.
    fn lexer_mode(&self) -> LexerMode {
        LexerMode::for_flavor(self.flavor())
    }
    /// Re-reads those settings from the server (one cheap query: MySQL
    /// `@@SESSION.sql_mode`, Postgres `standard_conforming_strings`) and
    /// returns the new [`SqlSession::lexer_mode`]. The app calls it before
    /// splitting every script, so a script is cut exactly where the server
    /// will cut it. Fails like `execute` (a lost connection gives
    /// `session.connection_lost`).
    async fn refresh_lexer_mode(&mut self) -> NcResult<LexerMode> {
        Ok(self.lexer_mode())
    }
    /// The client character set the server decodes statements with (MySQL
    /// `@@character_set_client`, Postgres `client_encoding`), as last read
    /// by [`SqlSession::refresh_lexer_mode`]. `None` when the driver does not
    /// report one (it cannot be changed from SQL then). The app refuses to
    /// run scripts under a charset that is not ASCII-safe
    /// ([`crate::sql::client_charset_is_ascii_safe`]).
    fn client_charset(&self) -> Option<String> {
        None
    }
    /// The session's current database as the server reports it now (MySQL
    /// `SELECT DATABASE()`). The app re-reads it after a statement that may
    /// switch it (a `USE x` in a script), so a reopened session and the
    /// query history use the database the user switched to. `Ok(None)` when
    /// no database is selected or SQL cannot switch it (Postgres); the app
    /// then keeps what it knew. Fails like `execute`.
    async fn current_database(&mut self) -> NcResult<Option<String>> {
        Ok(None)
    }
}

/// Dialect-specific SQL rendering. Splitting and classification use the shared
/// functions in [`crate::sql`] with [`SqlDialect::flavor`].
pub trait SqlDialect: Send + Sync {
    fn flavor(&self) -> SqlFlavor;
    fn quote_ident(&self, s: &str) -> String;
    fn render_literal(&self, v: &Value) -> String;
    fn qualified(&self, t: &TableRef) -> String;

    /// The canonical spelling of a column type on `server` (MySQL 8 `int(11)`
    /// is `int`, Postgres `int4` is `integer`, ..), so equal types compare
    /// equal. Defaults to the trimmed input.
    fn normalize_type(&self, data_type: &str, _server: &ServerVersion) -> String {
        data_type.trim().to_owned()
    }

    /// Server-specific problems of a draft table (unknown types, unsupported
    /// changes), on top of the driver-neutral checks. Defaults to none.
    fn validate_design(
        &self,
        _draft: &Table,
        _diff: &SchemaDiff,
        _server: &ServerVersion,
    ) -> Vec<ValidationIssue> {
        Vec::new()
    }

    /// The labelled statements that apply `diff`, in order. Defaults to
    /// `db.not_implemented` (`params.what = "render_changes"`).
    fn render_changes(
        &self,
        _diff: &SchemaDiff,
        _opts: &DdlOptions,
    ) -> NcResult<Vec<DdlStatement>> {
        Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "render_changes"))
    }

    /// The labelled statements of a database, schema or object operation
    /// on `server` (all `Impact::Instant`). Identifiers go through
    /// [`SqlDialect::quote_ident`], values through
    /// [`SqlDialect::render_literal`]; option values must already be
    /// checked against [`SchemaIntrospector::database_options`]. Dropping a
    /// system database or schema (or an object in one) gives
    /// `ddl.system_object`. Defaults to `db.not_implemented`
    /// (`params.what = "render_object_op"`), as does an operation the
    /// engine does not have.
    fn render_object_op(
        &self,
        _op: &ObjectOp,
        _server: &ServerVersion,
    ) -> NcResult<Vec<DdlStatement>> {
        Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "render_object_op"))
    }

    /// The `CREATE ..` header of a view, routine or trigger definition
    /// (comments before it skipped). Text without a header the dialect can
    /// read with certainty gives `ddl.object_header_unrecognized`; nothing
    /// is guessed. Defaults to `db.not_implemented`
    /// (`params.what = "object_header"`).
    fn object_header(&self, _stmt: &str) -> NcResult<ObjectHeader> {
        Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "object_header"))
    }

    /// The steps that apply `edit` on `server`. `statements` is the edit's
    /// text cut with [`crate::sql::split_object_statements`] in lexer
    /// `mode` (the session's): the first is the object's `CREATE` (read
    /// with [`SqlDialect::object_header`]; Postgres: a new trigger's plain
    /// `CREATE FUNCTION` statements may come first, each a step of the
    /// transaction); each later one must be on the allow-list of
    /// [`crate::ddl::check_trailing_statements`] and becomes a `Run` step,
    /// in order. When editing, the `CREATE` must name the same kind of
    /// object (`ddl.object_kind_mismatch`) and the same object
    /// (`ddl.object_renamed`) as `edit.original`. `ObjectPlan::identity`
    /// names the object the `CREATE` leaves in place, so a "new" tab
    /// switches to editing it without parsing SQL. Defaults to
    /// `db.not_implemented` (`params.what = "plan_object_apply"`).
    fn plan_object_apply(
        &self,
        _edit: &ObjectEdit,
        _statements: &[String],
        _server: &ServerVersion,
        _mode: LexerMode,
    ) -> NcResult<ObjectPlan> {
        Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "plan_object_apply"))
    }

    /// Statements the apply session runs before the DDL (lock and statement
    /// timeouts). Defaults to none.
    fn ddl_session_setup(&self, _opts: &DdlOptions) -> Vec<String> {
        Vec::new()
    }

    /// Classifies the error a DDL statement failed with. Defaults to
    /// [`DdlFailure::Other`].
    fn ddl_failure(&self, _e: &NcError) -> DdlFailure {
        DdlFailure::Other
    }
}

#[async_trait]
pub trait SchemaIntrospector: Send + Sync {
    async fn list_databases(&self) -> NcResult<Vec<String>>;
    async fn list_schemas(&self, db: &str) -> NcResult<Vec<String>>;
    async fn list_objects(&self, scope: &ObjectScope) -> NcResult<Vec<ObjectRef>>;
    async fn list_columns(&self, table: &TableRef) -> NcResult<Vec<ColumnInfo>>;
    async fn table_keys(&self, table: &TableRef) -> NcResult<TableKeys>;
    /// Whether other tables inherit from `table` (Postgres table
    /// inheritance; partitions of a partitioned table do not count). Reading
    /// such a table without `ONLY` returns their rows too. `false` for
    /// databases without inheritance.
    async fn has_inheritance_children(&self, _table: &TableRef) -> NcResult<bool> {
        Ok(false)
    }
    async fn object_ddl(&self, obj: &ObjectRef) -> NcResult<String>;
    async fn completion_schema(
        &self,
        db: &str,
        schema: Option<&str>,
    ) -> NcResult<Vec<CompletionTable>>;
    /// The normalized model of the tables in `scope`, with fresh element
    /// ids. Defaults to `db.not_implemented` (`params.what = "load_model"`).
    async fn load_model(&self, _scope: &ModelScope) -> NcResult<SchemaModel> {
        Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "load_model"))
    }
    /// What the server offers for a new database (charsets and collations;
    /// roles, encodings, templates and locales). Defaults to
    /// `db.not_implemented` (`params.what = "database_options"`).
    async fn database_options(&self) -> NcResult<DatabaseOptions> {
        Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "database_options"))
    }
    /// Whether the connection's user may create an object with `definer`
    /// in its `DEFINER` clause (MySQL). Defaults to `Ok(true)`.
    async fn definer_allowed(&self, _definer: &str) -> NcResult<bool> {
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::{DEFAULT_LOCK_TIMEOUT_SECS, LockMode, SqlProduct};

    /// Compile-time check that every driver trait is usable as a trait object.
    #[allow(dead_code)]
    struct ObjectSafe<'a> {
        driver: Arc<dyn Driver>,
        conn: Box<dyn Connection>,
        session: Box<dyn SqlSession>,
        dialect: Arc<dyn SqlDialect>,
        introspector: Arc<dyn SchemaIntrospector>,
        canceller: Arc<dyn QueryCanceller>,
        sink: &'a mut dyn ExecSink,
        sql: Option<&'a dyn SqlConnection>,
    }

    /// Sessions must be movable into spawned tasks.
    #[allow(dead_code)]
    fn assert_send<T: Send>() {}
    #[allow(dead_code)]
    fn sessions_are_send() {
        assert_send::<Box<dyn SqlSession>>();
        assert_send::<Box<dyn Connection>>();
    }

    #[test]
    fn capabilities_combine() {
        let c = Capabilities::QUERY | Capabilities::CANCEL_QUERY;
        assert!(c.contains(Capabilities::CANCEL_QUERY));
        assert!(!c.contains(Capabilities::DDL));
        assert_eq!(Capabilities::READ_ONLY_GUARD.bits(), 1 << 8);
    }

    struct NoWarnings;

    #[async_trait]
    impl Connection for NoWarnings {
        async fn ping(&self) -> NcResult<Duration> {
            Ok(Duration::ZERO)
        }
        async fn server_info(&self) -> NcResult<ServerInfo> {
            Err(NcError::new("test.unused"))
        }
        async fn close(&self) {}
    }

    #[test]
    fn connection_warnings_default_to_empty() {
        let c: Box<dyn Connection> = Box::new(NoWarnings);
        assert!(c.warnings().is_empty());
        assert!(c.as_sql().is_none());
    }

    #[test]
    fn connection_paradigm_accessors_default_none() {
        let c: Box<dyn Connection> = Box::new(NoWarnings);
        assert!(c.as_key_value().is_none());
        assert!(c.as_document().is_none());
    }

    /// Implements only the required methods, so every Phase 3a hook keeps
    /// its default.
    struct NoDdl;

    #[async_trait]
    impl SchemaIntrospector for NoDdl {
        async fn list_databases(&self) -> NcResult<Vec<String>> {
            Err(NcError::new("test.unused"))
        }
        async fn list_schemas(&self, _db: &str) -> NcResult<Vec<String>> {
            Err(NcError::new("test.unused"))
        }
        async fn list_objects(&self, _scope: &ObjectScope) -> NcResult<Vec<ObjectRef>> {
            Err(NcError::new("test.unused"))
        }
        async fn list_columns(&self, _table: &TableRef) -> NcResult<Vec<ColumnInfo>> {
            Err(NcError::new("test.unused"))
        }
        async fn table_keys(&self, _table: &TableRef) -> NcResult<TableKeys> {
            Err(NcError::new("test.unused"))
        }
        async fn object_ddl(&self, _obj: &ObjectRef) -> NcResult<String> {
            Err(NcError::new("test.unused"))
        }
        async fn completion_schema(
            &self,
            _db: &str,
            _schema: Option<&str>,
        ) -> NcResult<Vec<CompletionTable>> {
            Err(NcError::new("test.unused"))
        }
    }

    impl SqlDialect for NoDdl {
        fn flavor(&self) -> SqlFlavor {
            SqlFlavor::MySql
        }
        fn quote_ident(&self, s: &str) -> String {
            s.to_owned()
        }
        fn render_literal(&self, _v: &Value) -> String {
            String::new()
        }
        fn qualified(&self, t: &TableRef) -> String {
            t.name.clone()
        }
    }

    #[tokio::test]
    async fn hooks_default_to_not_implemented() {
        let introspector: Arc<dyn SchemaIntrospector> = Arc::new(NoDdl);
        let scope = ModelScope {
            database: "shop".into(),
            schema: None,
            tables: None,
            lock_timeout_secs: None,
        };
        let e = introspector.load_model(&scope).await.unwrap_err();
        assert_eq!(e.code, crate::codes::DB_NOT_IMPLEMENTED);
        assert_eq!(e.params["what"], "load_model");
        let e = introspector.database_options().await.unwrap_err();
        assert_eq!(e.params["what"], "database_options");
        assert!(introspector.definer_allowed("`x`@`%`").await.unwrap());

        let dialect: Arc<dyn SqlDialect> = Arc::new(NoDdl);
        let server = ServerVersion {
            product: SqlProduct::MySql,
            major: 8,
            minor: 0,
            patch: 36,
        };
        let opts = DdlOptions {
            server: server.clone(),
            lock_mode: LockMode::Safe,
            lock_timeout_secs: DEFAULT_LOCK_TIMEOUT_SECS,
            statement_timeout_secs: None,
        };
        let e = dialect
            .render_changes(&SchemaDiff::default(), &opts)
            .unwrap_err();
        assert_eq!(e.code, crate::codes::DB_NOT_IMPLEMENTED);
        assert_eq!(e.params["what"], "render_changes");
        let op = ObjectOp::DropDatabase { name: "x".into() };
        let e = dialect.render_object_op(&op, &server).unwrap_err();
        assert_eq!(e.code, crate::codes::DB_NOT_IMPLEMENTED);
        assert_eq!(e.params["what"], "render_object_op");
        assert_eq!(
            dialect.ddl_failure(&NcError::new(crate::codes::DB_SERVER_ERROR)),
            DdlFailure::Other
        );
        assert!(dialect.ddl_session_setup(&opts).is_empty());
        let e = dialect
            .object_header("CREATE VIEW v AS SELECT 1")
            .unwrap_err();
        assert_eq!(e.params["what"], "object_header");
        let edit = ObjectEdit {
            original: None,
            kind: crate::ObjectKind::View,
            database: "shop".into(),
            schema: None,
            text: "CREATE VIEW v AS SELECT 1".into(),
            original_fingerprint: None,
        };
        let e = dialect
            .plan_object_apply(
                &edit,
                std::slice::from_ref(&edit.text),
                &server,
                LexerMode::for_flavor(SqlFlavor::MySql),
            )
            .unwrap_err();
        assert_eq!(e.params["what"], "plan_object_apply");
        assert_eq!(dialect.normalize_type("  INT(11) ", &server), "INT(11)");
    }

    #[test]
    fn paradigm_serializes_snake_case() {
        assert_eq!(
            serde_json::to_value(Paradigm::KeyValue).unwrap(),
            "key_value"
        );
        assert_eq!(
            serde_json::to_value(Paradigm::Document).unwrap(),
            "document"
        );
        assert_eq!(serde_json::to_value(Paradigm::Sql).unwrap(), "sql");
    }

    #[test]
    fn server_info_serde_roundtrip() {
        let s = ServerInfo {
            product: "MySQL".into(),
            version: "8.0.36".into(),
        };
        let back: ServerInfo = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, back);
    }
}
