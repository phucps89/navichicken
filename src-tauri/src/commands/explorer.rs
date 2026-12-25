//! Object explorer commands: the databases, schemas, objects and columns of an
//! open connection, an object's DDL, and the tables and columns the editor
//! completes. They read through the connection's metadata pool, never through
//! an editor session, so browsing never waits on a running query.
//!
//! Each command is a thin wrapper over a plain function taking the
//! [`Engine`], which the tests call.

use crate::engine::Engine;
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{
    ColumnInfo, CompletionTable, ConnectionId, NcError, NcResult, ObjectRef, ObjectScope,
    SchemaIntrospector, TableRef, codes,
};
use std::sync::Arc;
use tauri::State;

/// The introspector of an open SQL connection (`session.connection_not_open`
/// when it is not open, `session.wrong_paradigm` with `expected = sql` on
/// another kind of connection).
fn introspector(engine: &Engine, conn_id: ConnectionId) -> NcResult<Arc<dyn SchemaIntrospector>> {
    let conn = engine.connection(conn_id).ok_or_else(|| {
        NcError::new(codes::SESSION_CONNECTION_NOT_OPEN).with_param("id", conn_id)
    })?;
    Ok(conn.sql()?.introspector())
}

pub async fn databases(engine: &Engine, conn_id: ConnectionId) -> Result<Vec<String>, IpcError> {
    Ok(introspector(engine, conn_id)?.list_databases().await?)
}

pub async fn schemas(
    engine: &Engine,
    conn_id: ConnectionId,
    db: &str,
) -> Result<Vec<String>, IpcError> {
    Ok(introspector(engine, conn_id)?.list_schemas(db).await?)
}

pub async fn objects(
    engine: &Engine,
    conn_id: ConnectionId,
    scope: &ObjectScope,
) -> Result<Vec<ObjectRef>, IpcError> {
    Ok(introspector(engine, conn_id)?.list_objects(scope).await?)
}

pub async fn columns(
    engine: &Engine,
    conn_id: ConnectionId,
    table: &TableRef,
) -> Result<Vec<ColumnInfo>, IpcError> {
    Ok(introspector(engine, conn_id)?.list_columns(table).await?)
}

pub async fn ddl(
    engine: &Engine,
    conn_id: ConnectionId,
    obj: &ObjectRef,
) -> Result<String, IpcError> {
    Ok(introspector(engine, conn_id)?.object_ddl(obj).await?)
}

pub async fn completion(
    engine: &Engine,
    conn_id: ConnectionId,
    db: &str,
    schema: Option<&str>,
) -> Result<Vec<CompletionTable>, IpcError> {
    Ok(introspector(engine, conn_id)?
        .completion_schema(db, schema)
        .await?)
}

#[tauri::command]
pub async fn list_databases(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
) -> Result<Vec<String>, IpcError> {
    databases(&state.engine, conn_id).await
}

#[tauri::command]
pub async fn list_schemas(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    db: String,
) -> Result<Vec<String>, IpcError> {
    schemas(&state.engine, conn_id, &db).await
}

#[tauri::command]
pub async fn list_objects(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    scope: ObjectScope,
) -> Result<Vec<ObjectRef>, IpcError> {
    objects(&state.engine, conn_id, &scope).await
}

#[tauri::command]
pub async fn list_columns(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    table: TableRef,
) -> Result<Vec<ColumnInfo>, IpcError> {
    columns(&state.engine, conn_id, &table).await
}

#[tauri::command]
pub async fn object_ddl(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    obj: ObjectRef,
) -> Result<String, IpcError> {
    ddl(&state.engine, conn_id, &obj).await
}

/// Tables of `db` (in `schema`, or every schema on the search path when
/// `None`) with their column names, for autocompletion.
#[tauri::command]
pub async fn completion_schema(
    state: State<'_, AppState>,
    conn_id: ConnectionId,
    db: String,
    schema: Option<String>,
) -> Result<Vec<CompletionTable>, IpcError> {
    completion(&state.engine, conn_id, &db, schema.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;
    use crate::engine::host_keys::tests::FakeVerifierSink;
    use crate::engine::{ConnectionStatus, StatusSink};
    use nc_core::{
        AuthConfig, AuthMethod, ConnectionConfig, DataSourceKind, Endpoint, Environment,
        ObjectKind, SecretKind, Timeouts, TlsConfig, Value,
    };
    use nc_profile::ConnectionRepo;
    use nc_testkit::FakeDriver;
    use secrecy::SecretString;

    struct NoStatus;

    impl StatusSink for NoStatus {
        fn connection_status(&self, _event: ConnectionStatus) {}
    }

    fn users() -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: None,
            name: "users".into(),
        }
    }

    fn config() -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "fake".into(),
            kind: DataSourceKind::MySql,
            group_id: None,
            environment: Environment::Dev,
            read_only: false,
            endpoint: Endpoint::Tcp {
                host: "db.internal".into(),
                port: 3306,
            },
            auth: AuthConfig {
                username: Some("app".into()),
                method: AuthMethod::Password,
            },
            default_database: None,
            tls: TlsConfig::default(),
            ssh: None,
            timeouts: Timeouts::default(),
            options: Default::default(),
        }
    }

    /// An engine with one saved (not yet open) connection on `fake`.
    struct H {
        _dir: tempfile::TempDir,
        _st: AppState,
        engine: Engine,
        ctx: crate::engine::EngineCtx,
        conn: ConnectionId,
    }

    fn harness(fake: &FakeDriver) -> H {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();
        let mut registry = nc_core::DriverRegistry::new();
        registry.register(Arc::new(fake.clone()));
        let engine = Engine::new(Arc::new(FakeVerifierSink::default()), Arc::new(NoStatus));
        let ctx = engine.context(
            profile::current(&st).unwrap(),
            registry,
            Arc::new(Vec::new()),
        );
        let cfg = config();
        ConnectionRepo::save_with_secrets(
            &ctx.profile.db,
            &cfg,
            &[(
                SecretKind::DbPassword,
                Some(SecretString::from("pw".to_owned())),
            )],
        )
        .unwrap();
        H {
            _dir: dir,
            _st: st,
            engine,
            ctx,
            conn: cfg.id,
        }
    }

    fn table_scope() -> ObjectScope {
        ObjectScope {
            database: "shop".into(),
            schema: None,
            kind: ObjectKind::Table,
        }
    }

    #[tokio::test]
    async fn list_objects_command_maps_errors() {
        let fake = FakeDriver::new().with_table(
            users(),
            vec![ColumnInfo {
                name: "id".into(),
                db_type: "INT".into(),
                nullable: false,
                default: None,
                is_primary_key: true,
                ordinal: 1,
            }],
            vec![vec![Value::Int(1)]],
        );
        let h = harness(&fake);

        // Not open yet: a translated code naming the connection.
        let err = objects(&h.engine, h.conn, &table_scope())
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::SESSION_CONNECTION_NOT_OPEN);
        assert_eq!(err.params["id"], h.conn.to_string());

        h.engine.open(&h.ctx, h.conn).await.unwrap();
        let listed = objects(&h.engine, h.conn, &table_scope()).await.unwrap();
        assert_eq!(
            listed.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
            ["users"]
        );
        // Only Postgres routines carry a signature.
        assert_eq!(listed[0].signature, None);

        // A driver error keeps its code and params; the detail is redacted.
        fake.fail_next_metadata(
            NcError::new(codes::DB_TIMEOUT)
                .with_param("secs", 10)
                .with_detail("near 'IDENTIFIED BY 'hunter2'' at line 1"),
        );
        let err = objects(&h.engine, h.conn, &table_scope())
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::DB_TIMEOUT);
        assert_eq!(err.params["secs"], "10");
        assert!(!err.detail.unwrap().contains("hunter2"));

        // Every explorer command goes through the same mapping.
        let missing = TableRef {
            name: "nope".into(),
            ..users()
        };
        let err = columns(&h.engine, h.conn, &missing).await.unwrap_err();
        assert_eq!(err.code, codes::OBJECT_NOT_FOUND);
        assert_eq!(err.params["name"], "nope");
        let err = ddl(
            &h.engine,
            h.conn,
            &ObjectRef {
                kind: ObjectKind::Table,
                database: "shop".into(),
                schema: None,
                name: "nope".into(),
                parent: None,
                signature: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, codes::OBJECT_NOT_FOUND);

        h.engine.close(h.conn).await;
        let err = databases(&h.engine, h.conn).await.unwrap_err();
        assert_eq!(err.code, codes::SESSION_CONNECTION_NOT_OPEN);
    }

    #[tokio::test]
    async fn explorer_lists_columns_ddl_and_completion() {
        let fake = FakeDriver::new().with_table(
            users(),
            vec![
                ColumnInfo {
                    name: "id".into(),
                    db_type: "INT".into(),
                    nullable: false,
                    default: None,
                    is_primary_key: true,
                    ordinal: 1,
                },
                ColumnInfo {
                    name: "name".into(),
                    db_type: "TEXT".into(),
                    nullable: true,
                    default: None,
                    is_primary_key: false,
                    ordinal: 2,
                },
            ],
            Vec::new(),
        );
        let h = harness(&fake);
        h.engine.open(&h.ctx, h.conn).await.unwrap();

        assert_eq!(databases(&h.engine, h.conn).await.unwrap(), ["shop"]);
        assert!(schemas(&h.engine, h.conn, "shop").await.unwrap().is_empty());
        let cols = columns(&h.engine, h.conn, &users()).await.unwrap();
        assert_eq!(cols.len(), 2);
        let text = ddl(
            &h.engine,
            h.conn,
            &ObjectRef {
                kind: ObjectKind::Table,
                database: "shop".into(),
                schema: None,
                name: "users".into(),
                parent: None,
                signature: None,
            },
        )
        .await
        .unwrap();
        assert!(text.starts_with("CREATE TABLE"), "{text}");
        // An object the UI sends without `signature` (a tab saved before
        // it existed) still reads.
        let obj: ObjectRef = serde_json::from_value(serde_json::json!({
            "kind": "Table", "database": "shop", "schema": null, "name": "users", "parent": null
        }))
        .unwrap();
        assert_eq!(obj.signature, None);
        assert_eq!(ddl(&h.engine, h.conn, &obj).await.unwrap(), text);
        let tables = completion(&h.engine, h.conn, "shop", None).await.unwrap();
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].columns, ["id", "name"]);
    }
}
