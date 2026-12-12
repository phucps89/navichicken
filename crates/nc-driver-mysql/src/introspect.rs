//! Schema introspection: placeholder until Task 15, which implements every
//! method over the metadata pool. Each call fails with `db.not_implemented`.

use async_trait::async_trait;
use nc_core::{
    ColumnInfo, CompletionTable, NcError, NcResult, ObjectRef, ObjectScope, SchemaIntrospector,
    TableKeys, TableRef, codes,
};

#[derive(Debug, Default)]
pub struct MySqlIntrospector;

fn not_yet() -> NcError {
    NcError::new(codes::DB_NOT_IMPLEMENTED)
}

#[async_trait]
impl SchemaIntrospector for MySqlIntrospector {
    async fn list_databases(&self) -> NcResult<Vec<String>> {
        Err(not_yet())
    }
    async fn list_schemas(&self, _db: &str) -> NcResult<Vec<String>> {
        Err(not_yet())
    }
    async fn list_objects(&self, _scope: &ObjectScope) -> NcResult<Vec<ObjectRef>> {
        Err(not_yet())
    }
    async fn list_columns(&self, _table: &TableRef) -> NcResult<Vec<ColumnInfo>> {
        Err(not_yet())
    }
    async fn table_keys(&self, _table: &TableRef) -> NcResult<TableKeys> {
        Err(not_yet())
    }
    async fn object_ddl(&self, _obj: &ObjectRef) -> NcResult<String> {
        Err(not_yet())
    }
    async fn completion_schema(
        &self,
        _db: &str,
        _schema: Option<&str>,
    ) -> NcResult<Vec<CompletionTable>> {
        Err(not_yet())
    }
}
