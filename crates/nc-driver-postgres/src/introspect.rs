//! Schema introspection over the metadata pools (`pg_catalog` queries).
//!
//! Every call reads the catalog of the database it names
//! (`ObjectScope::database`, `TableRef::database`, `ObjectRef::database`)
//! through that database's metadata pool (see
//! [`MetadataPools`](crate::connect::MetadataPools)); an empty name is the
//! profile's database.
//!
//! Names are never spliced into these queries: they are bound parameters of
//! prepared statements. Without a schema, a table (or routine) is looked up
//! the way an unqualified name is in SQL (visible on the search path), and
//! lists cover the schemas of the search path.
//!
//! DDL: views, routines, triggers and indexes come from the server's
//! `pg_get_*def` functions. Postgres has none for tables, so a table's
//! `CREATE TABLE` is assembled from `pg_attribute` (name, type, collation,
//! identity / generated / default, NOT NULL) and `pg_get_constraintdef`,
//! followed by its other indexes (`pg_get_indexdef`). Not reproduced: storage
//! options, tablespace, inheritance and partition bounds, comments, grants,
//! ownership, identity sequence options.

use std::time::Duration;

use async_trait::async_trait;
use nc_core::ddl::DatabaseOptions;
use nc_core::model::{ModelScope, SchemaModel};
use nc_core::{
    ColumnInfo, CompletionTable, NcError, NcResult, ObjectKind, ObjectRef, ObjectScope,
    SchemaIntrospector, SqlDialect, TableKeys, TableRef, Value, codes,
};
use std::sync::Arc;
use tokio_postgres::Row;
use tokio_postgres::types::ToSql;

use crate::connect::{MetadataPools, connect_error, db_error, timeout_error};
use crate::dialect::PgDialect;

/// Upper bound for one metadata query (getting a pool connection is bounded
/// by the connect timeout on top of this).
pub(crate) const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
/// At most this many tables (and views) are returned by `completion_schema`.
const COMPLETION_TABLE_LIMIT: i64 = 5000;

/// `$1` is the scope's schema: that schema, or (NULL) the schemas of the
/// search path. `n` is the object's `pg_namespace`.
macro_rules! in_schema_scope {
    () => {
        "(CASE WHEN $1::text IS NULL \
              THEN n.nspname = ANY (pg_catalog.current_schemas(false)) \
              ELSE n.nspname = $1::text END)"
    };
}

/// `$1` / `$2` are a relation's schema and name; without a schema the
/// relation visible on the search path. `c` is its `pg_class` row.
macro_rules! is_relation {
    () => {
        "c.relname = $2::text AND (CASE WHEN $1::text IS NULL \
              THEN pg_catalog.pg_table_is_visible(c.oid) \
              ELSE n.nspname = $1::text END)"
    };
}

const DATABASES_SQL: &str = "SELECT datname FROM pg_catalog.pg_database \
     WHERE NOT datistemplate ORDER BY datname";

/// Every schema but TOAST storage and the per-session temporary schemas.
const SCHEMAS_SQL: &str = "SELECT nspname FROM pg_catalog.pg_namespace \
     WHERE nspname <> 'pg_toast' AND nspname !~ '^pg_(toast_)?temp_' \
     ORDER BY nspname";

/// Rows of the object lists: schema, name, parent table (or NULL).
const TABLES_SQL: &str = concat!(
    "SELECT n.nspname, c.relname, NULL::name \
     FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('r', 'p', 'f') AND ",
    in_schema_scope!(),
    " ORDER BY n.nspname, c.relname"
);
const VIEWS_SQL: &str = concat!(
    "SELECT n.nspname, c.relname, NULL::name \
     FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('v', 'm') AND ",
    in_schema_scope!(),
    " ORDER BY n.nspname, c.relname"
);
/// Sequences, but not those of identity columns (part of their column).
const SEQUENCES_SQL: &str = concat!(
    "SELECT n.nspname, c.relname, NULL::name \
     FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind = 'S' AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
         WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass \
           AND d.objid = c.oid AND d.deptype = 'i') AND ",
    in_schema_scope!(),
    " ORDER BY n.nspname, c.relname"
);
const INDEXES_SQL: &str = concat!(
    "SELECT n.nspname, ic.relname, tc.relname \
     FROM pg_catalog.pg_index i \
     JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
     JOIN pg_catalog.pg_class tc ON tc.oid = i.indrelid \
     JOIN pg_catalog.pg_namespace n ON n.oid = ic.relnamespace \
     WHERE ",
    in_schema_scope!(),
    " ORDER BY n.nspname, tc.relname, ic.relname"
);
const TRIGGERS_SQL: &str = concat!(
    "SELECT n.nspname, t.tgname, c.relname \
     FROM pg_catalog.pg_trigger t \
     JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE NOT t.tgisinternal AND ",
    in_schema_scope!(),
    " ORDER BY n.nspname, c.relname, t.tgname"
);
/// One row per overload, with its identity arguments as the signature.
const FUNCTIONS_SQL: &str = concat!(
    "SELECT n.nspname, p.proname, NULL::name, \
     pg_catalog.pg_get_function_identity_arguments(p.oid) \
     FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
     WHERE p.prokind = 'f' AND ",
    in_schema_scope!(),
    " ORDER BY n.nspname, p.proname, 4"
);
const PROCEDURES_SQL: &str = concat!(
    "SELECT n.nspname, p.proname, NULL::name, \
     pg_catalog.pg_get_function_identity_arguments(p.oid) \
     FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
     WHERE p.prokind = 'p' AND ",
    in_schema_scope!(),
    " ORDER BY n.nspname, p.proname, 4"
);

/// Columns of a table, view or foreign table, in table order: name, type,
/// nullable, default (not for generated columns), part of the primary key.
/// A relation without columns gives one row with a NULL name.
const COLUMNS_SQL: &str = concat!(
    "WITH rel AS (SELECT c.oid FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm') AND ",
    is_relation!(),
    ") \
     SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
            CASE WHEN a.attgenerated = '' THEN pg_catalog.pg_get_expr(d.adbin, d.adrelid) END, \
            COALESCE(a.attnum = ANY (pk.conkey), false) \
     FROM rel \
     LEFT JOIN pg_catalog.pg_attribute a \
            ON a.attrelid = rel.oid AND a.attnum > 0 AND NOT a.attisdropped \
     LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
     LEFT JOIN pg_catalog.pg_constraint pk ON pk.conrelid = rel.oid AND pk.contype = 'p' \
     ORDER BY a.attnum"
);

/// Key columns of every valid, non-partial unique index (the primary key
/// first, then by index name), in index order: index, is primary, column
/// (NULL for an expression), column is NOT NULL. INCLUDE columns are not
/// key columns.
const UNIQUE_KEYS_SQL: &str = concat!(
    "WITH rel AS (SELECT c.oid FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE ",
    is_relation!(),
    ") \
     SELECT ic.relname, i.indisprimary, a.attname, a.attnotnull \
     FROM rel \
     JOIN pg_catalog.pg_index i ON i.indrelid = rel.oid \
     JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
     CROSS JOIN LATERAL pg_catalog.unnest(i.indkey::pg_catalog.int2[]) WITH ORDINALITY AS k(attnum, ord) \
     LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = rel.oid AND a.attnum = k.attnum \
     WHERE i.indisunique AND i.indisvalid AND i.indpred IS NULL AND k.ord <= i.indnkeyatts \
     ORDER BY i.indisprimary DESC, ic.relname, k.ord"
);

/// Whether a plain table (not a partitioned one: partitions do not count)
/// has inheritance children.
const INHERITANCE_CHILDREN_SQL: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits h \
         JOIN pg_catalog.pg_class c ON c.oid = h.inhparent \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind <> 'p' AND ",
    is_relation!(),
    ")"
);

/// Tables and views of the scope (at most `$2`, by schema and name) and
/// their columns in table order. A relation without columns gives one row
/// with a NULL column.
const COMPLETION_SQL: &str = concat!(
    "SELECT t.nspname, t.relname, a.attname \
     FROM (SELECT c.oid, n.nspname, c.relname \
           FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
           WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm') AND ",
    in_schema_scope!(),
    " ORDER BY n.nspname, c.relname LIMIT $2) t \
     LEFT JOIN pg_catalog.pg_attribute a \
            ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped \
     ORDER BY t.nspname, t.relname, a.attnum"
);

// ------------------------------------------------------------- DDL queries

/// The table to rebuild: oid, schema, name, relkind, persistence, partition
/// key.
const DDL_TABLE_SQL: &str = concat!(
    "SELECT c.oid, n.nspname, c.relname, c.relkind::text, c.relpersistence::text, \
            CASE WHEN c.relkind = 'p' THEN pg_catalog.pg_get_partkeydef(c.oid) END \
     FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('r', 'p', 'f') AND ",
    is_relation!()
);
/// Column definitions: name, type, NOT NULL, default or generation
/// expression, identity kind, generated kind, collation when not the type's.
const DDL_COLUMNS_SQL: &str = "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), \
            a.attnotnull, pg_catalog.pg_get_expr(d.adbin, d.adrelid), \
            a.attidentity::text, a.attgenerated::text, \
            CASE WHEN a.attcollation <> t.typcollation \
                 THEN pg_catalog.quote_ident(cn.nspname) || '.' || pg_catalog.quote_ident(co.collname) END \
     FROM pg_catalog.pg_attribute a \
     JOIN pg_catalog.pg_type t ON t.oid = a.atttypid \
     LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
     LEFT JOIN pg_catalog.pg_collation co ON co.oid = a.attcollation \
     LEFT JOIN pg_catalog.pg_namespace cn ON cn.oid = co.collnamespace \
     WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped \
     ORDER BY a.attnum";
/// The table's own constraints (not inherited ones, not PG 18's NOT NULL
/// constraints, which the column definitions carry): primary key, unique,
/// exclusion, check, foreign key; then by name.
const DDL_CONSTRAINTS_SQL: &str = "SELECT conname, pg_catalog.pg_get_constraintdef(oid) \
     FROM pg_catalog.pg_constraint \
     WHERE conrelid = $1 AND conislocal AND contype IN ('p', 'u', 'x', 'c', 'f') \
     ORDER BY CASE contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'x' THEN 2 \
                           WHEN 'c' THEN 3 ELSE 4 END, conname";
/// Indexes that do not belong to a constraint, by name.
const DDL_INDEXES_SQL: &str = "SELECT pg_catalog.pg_get_indexdef(i.indexrelid) \
     FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
     WHERE i.indrelid = $1 AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint k \
         WHERE k.conindid = i.indexrelid AND k.conrelid = i.indrelid \
           AND k.contype IN ('p', 'u', 'x')) \
     ORDER BY ic.relname";
const DDL_VIEW_SQL: &str = concat!(
    "SELECT n.nspname, c.relname, c.relkind::text, pg_catalog.pg_get_viewdef(c.oid, true) \
     FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('v', 'm') AND ",
    is_relation!()
);
/// Every overload of a function or procedure (`$3` is the `prokind`).
const DDL_ROUTINE_SQL: &str = "SELECT pg_catalog.pg_get_functiondef(p.oid) \
     FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
     WHERE p.proname = $2::text AND p.prokind::text = $3::text \
       AND (CASE WHEN $1::text IS NULL THEN pg_catalog.pg_function_is_visible(p.oid) \
                 ELSE n.nspname = $1::text END) \
     ORDER BY pg_catalog.pg_get_function_identity_arguments(p.oid)";
/// One overload: `$1` is `"schema"."name"(types)` for the server to resolve
/// (`to_regprocedure`), `$2` the `prokind`.
const DDL_OVERLOAD_SQL: &str = "SELECT pg_catalog.pg_get_functiondef(p.oid) \
     FROM pg_catalog.pg_proc p \
     WHERE p.oid = pg_catalog.to_regprocedure($1::text) AND p.prokind::text = $2::text";
/// Triggers named `$2`, on table `$3` (any table when NULL).
const DDL_TRIGGER_SQL: &str = "SELECT pg_catalog.pg_get_triggerdef(t.oid) \
     FROM pg_catalog.pg_trigger t \
     JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE NOT t.tgisinternal AND t.tgname = $2::text \
       AND ($3::text IS NULL OR c.relname = $3::text) \
       AND (CASE WHEN $1::text IS NULL THEN pg_catalog.pg_table_is_visible(c.oid) \
                 ELSE n.nspname = $1::text END) \
     ORDER BY c.relname";
const DDL_INDEX_SQL: &str = concat!(
    "SELECT pg_catalog.pg_get_indexdef(c.oid) \
     FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('i', 'I') AND ",
    is_relation!()
);
const DDL_SEQUENCE_SQL: &str = concat!(
    "SELECT n.nspname, c.relname, pg_catalog.format_type(s.seqtypid, NULL), \
            s.seqincrement, s.seqmin, s.seqmax, s.seqstart, s.seqcache, s.seqcycle \
     FROM pg_catalog.pg_class c \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_catalog.pg_sequence s ON s.seqrelid = c.oid \
     WHERE c.relkind = 'S' AND ",
    is_relation!()
);
const DDL_SCHEMA_SQL: &str = "SELECT nspname, pg_catalog.pg_get_userbyid(nspowner) \
     FROM pg_catalog.pg_namespace WHERE nspname = $1::text";
const DDL_DATABASE_SQL: &str = "SELECT datname, pg_catalog.pg_get_userbyid(datdba), \
            pg_catalog.pg_encoding_to_char(encoding), datcollate::text, datctype::text \
     FROM pg_catalog.pg_database WHERE datname = $1::text";

/// Reads schema metadata through the connection's metadata pools.
pub struct PgIntrospector {
    pools: Arc<MetadataPools>,
}

impl std::fmt::Debug for PgIntrospector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgIntrospector")
            .field("pools", &self.pools)
            .finish()
    }
}

type Params<'a> = [&'a (dyn ToSql + Sync)];

impl PgIntrospector {
    pub(crate) fn new(pools: Arc<MetadataPools>) -> Self {
        Self { pools }
    }

    /// Runs one prepared (and per-connection cached) statement on a
    /// connection to `database`, bounded by [`QUERY_TIMEOUT`]. On timeout the
    /// connection is closed instead of going back to the pool with the query
    /// still running.
    async fn rows(&self, database: &str, sql: &str, params: &Params<'_>) -> NcResult<Vec<Row>> {
        let client = self.pools.client(database).await?;
        let run = async {
            let stmt = client.prepare_cached(sql).await?;
            client.query(&stmt, params).await
        };
        let res = tokio::time::timeout(QUERY_TIMEOUT, run).await;
        match res {
            Ok(Ok(rows)) => Ok(rows),
            Ok(Err(e)) => Err(meta_error(&e)),
            Err(_) => {
                drop(deadpool_postgres::Object::take(client));
                Err(timeout_error(QUERY_TIMEOUT))
            }
        }
    }

    async fn named_objects(&self, sql: &str, scope: &ObjectScope) -> NcResult<Vec<ObjectRef>> {
        let schema = schema_name(scope.schema.as_deref());
        let rows = self.rows(&scope.database, sql, &[&schema]).await?;
        rows.iter()
            .map(|r| {
                Ok(ObjectRef {
                    kind: scope.kind,
                    database: scope.database.clone(),
                    schema: Some(get(r, 0)?),
                    name: get(r, 1)?,
                    parent: get(r, 2)?,
                    // Functions and procedures add their overload's identity.
                    signature: if r.len() > 3 { get(r, 3)? } else { None },
                })
            })
            .collect()
    }

    async fn completion_tables(
        &self,
        db: &str,
        schema: Option<&str>,
        limit: i64,
    ) -> NcResult<Vec<CompletionTable>> {
        let rows = self.rows(db, COMPLETION_SQL, &[&schema, &limit]).await?;
        let rows = rows
            .iter()
            .map(|r| Ok((get(r, 0)?, get(r, 1)?, get(r, 2)?)))
            .collect::<NcResult<Vec<_>>>()?;
        Ok(group_completion(rows))
    }

    async fn table_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        let schema = schema_name(obj.schema.as_deref());
        let db = obj.database.as_str();
        let rows = self.rows(db, DDL_TABLE_SQL, &[&schema, &obj.name]).await?;
        let row = rows.first().ok_or_else(|| not_found(obj))?;
        let oid: u32 = get(row, 0)?;
        let table = TableRef {
            database: obj.database.clone(),
            schema: Some(get(row, 1)?),
            name: get(row, 2)?,
        };
        let relkind: String = get(row, 3)?;
        if relkind == "f" {
            return Err(NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("kind", "foreign_table"));
        }
        let shape = TableShape {
            unlogged: get::<String>(row, 4)? == "u",
            partition_key: get(row, 5)?,
        };
        let columns = self
            .rows(db, DDL_COLUMNS_SQL, &[&oid])
            .await?
            .iter()
            .map(|r| {
                Ok(ColumnDef {
                    name: get(r, 0)?,
                    db_type: get(r, 1)?,
                    not_null: get(r, 2)?,
                    expr: get(r, 3)?,
                    identity: get(r, 4)?,
                    generated: get(r, 5)?,
                    collation: get(r, 6)?,
                })
            })
            .collect::<NcResult<Vec<_>>>()?;
        let constraints = self
            .rows(db, DDL_CONSTRAINTS_SQL, &[&oid])
            .await?
            .iter()
            .map(|r| Ok((get(r, 0)?, get(r, 1)?)))
            .collect::<NcResult<Vec<(String, String)>>>()?;
        let indexes = self
            .rows(db, DDL_INDEXES_SQL, &[&oid])
            .await?
            .iter()
            .map(|r| get(r, 0))
            .collect::<NcResult<Vec<String>>>()?;
        Ok(create_table(
            &table,
            &shape,
            &columns,
            &constraints,
            &indexes,
        ))
    }

    async fn view_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        let schema = schema_name(obj.schema.as_deref());
        let rows = self
            .rows(&obj.database, DDL_VIEW_SQL, &[&schema, &obj.name])
            .await?;
        let row = rows.first().ok_or_else(|| not_found(obj))?;
        let name = PgDialect.qualified(&TableRef {
            database: obj.database.clone(),
            schema: Some(get(row, 0)?),
            name: get(row, 1)?,
        });
        let head = if get::<String>(row, 2)? == "m" {
            "CREATE MATERIALIZED VIEW"
        } else {
            "CREATE OR REPLACE VIEW"
        };
        let def: String = get(row, 3)?;
        Ok(statement(&format!("{head} {name} AS\n{}", def.trim_end())))
    }

    /// Every DDL text in the first column, as `;`-terminated statements
    /// separated by a blank line; none is `db.object_not_found`.
    async fn ddl_texts(&self, obj: &ObjectRef, sql: &str, params: &Params<'_>) -> NcResult<String> {
        let rows = self.rows(&obj.database, sql, params).await?;
        if rows.is_empty() {
            return Err(not_found(obj));
        }
        let defs = rows
            .iter()
            .map(|r| get::<String>(r, 0).map(|d| statement(&d)))
            .collect::<NcResult<Vec<_>>>()?;
        Ok(defs.join("\n\n"))
    }

    async fn sequence_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        let schema = schema_name(obj.schema.as_deref());
        let rows = self
            .rows(&obj.database, DDL_SEQUENCE_SQL, &[&schema, &obj.name])
            .await?;
        let r = rows.first().ok_or_else(|| not_found(obj))?;
        let name = PgDialect.qualified(&TableRef {
            database: obj.database.clone(),
            schema: Some(get(r, 0)?),
            name: get(r, 1)?,
        });
        let data_type: String = get(r, 2)?;
        let (increment, min, max, start, cache): (i64, i64, i64, i64, i64) =
            (get(r, 3)?, get(r, 4)?, get(r, 5)?, get(r, 6)?, get(r, 7)?);
        let cycle = if get::<bool>(r, 8)? {
            "CYCLE"
        } else {
            "NO CYCLE"
        };
        Ok(format!(
            "CREATE SEQUENCE {name} AS {data_type} INCREMENT BY {increment} MINVALUE {min} \
             MAXVALUE {max} START WITH {start} CACHE {cache} {cycle};"
        ))
    }

    async fn schema_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        let rows = self
            .rows(&obj.database, DDL_SCHEMA_SQL, &[&obj.name])
            .await?;
        let r = rows.first().ok_or_else(|| not_found(obj))?;
        let d = PgDialect;
        Ok(format!(
            "CREATE SCHEMA {} AUTHORIZATION {};",
            d.quote_ident(&get::<String>(r, 0)?),
            d.quote_ident(&get::<String>(r, 1)?)
        ))
    }

    async fn database_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        let rows = self.rows("", DDL_DATABASE_SQL, &[&obj.database]).await?;
        let r = rows.first().ok_or_else(|| not_found(obj))?;
        let d = PgDialect;
        let text = |i| get::<String>(r, i);
        let lit = |s: String| d.render_literal(&Value::Text(s));
        Ok(format!(
            "CREATE DATABASE {} WITH OWNER = {} ENCODING = {} LC_COLLATE = {} LC_CTYPE = {};",
            d.quote_ident(&text(0)?),
            d.quote_ident(&text(1)?),
            lit(text(2)?),
            lit(text(3)?),
            lit(text(4)?)
        ))
    }
}

#[async_trait]
impl SchemaIntrospector for PgIntrospector {
    /// Every database but the templates.
    async fn list_databases(&self) -> NcResult<Vec<String>> {
        let rows = self.rows("", DATABASES_SQL, &[]).await?;
        rows.iter().map(|r| get(r, 0)).collect()
    }

    /// Schemas of `db`, system schemas included (hiding them is a UI
    /// option), but not `pg_toast` and the temporary `pg_temp_*` /
    /// `pg_toast_temp_*`.
    async fn list_schemas(&self, db: &str) -> NcResult<Vec<String>> {
        let rows = self.rows(db, SCHEMAS_SQL, &[]).await?;
        rows.iter().map(|r| get(r, 0)).collect()
    }

    /// Objects of `scope.kind` in `scope.database`, in `scope.schema` (all
    /// schemas of the search path when `None`). `Table` includes partitioned
    /// and foreign tables, `View` materialized views; functions and
    /// procedures are listed once per overload, with
    /// `pg_get_function_identity_arguments` as `signature`. Triggers and
    /// indexes carry their table in `parent`. `Schema` lists the schemas of
    /// the database and `Database` every database.
    async fn list_objects(&self, scope: &ObjectScope) -> NcResult<Vec<ObjectRef>> {
        let sql = match scope.kind {
            ObjectKind::Table => TABLES_SQL,
            ObjectKind::View => VIEWS_SQL,
            ObjectKind::Sequence => SEQUENCES_SQL,
            ObjectKind::Index => INDEXES_SQL,
            ObjectKind::Trigger => TRIGGERS_SQL,
            ObjectKind::Function => FUNCTIONS_SQL,
            ObjectKind::Procedure => PROCEDURES_SQL,
            ObjectKind::Schema => {
                let schemas = self.list_schemas(&scope.database).await?;
                return Ok(schemas
                    .into_iter()
                    .map(|name| ObjectRef {
                        kind: ObjectKind::Schema,
                        database: scope.database.clone(),
                        schema: None,
                        name,
                        parent: None,
                        signature: None,
                    })
                    .collect());
            }
            ObjectKind::Database => {
                let dbs = self.list_databases().await?;
                return Ok(dbs
                    .into_iter()
                    .map(|name| ObjectRef {
                        kind: ObjectKind::Database,
                        database: name.clone(),
                        schema: None,
                        name,
                        parent: None,
                        signature: None,
                    })
                    .collect());
            }
        };
        self.named_objects(sql, scope).await
    }

    /// Columns in table order (`ordinal` counts columns, skipping dropped
    /// ones). `default` is the column default; identity and generated
    /// columns have none. A missing table is `db.object_not_found`.
    async fn list_columns(&self, table: &TableRef) -> NcResult<Vec<ColumnInfo>> {
        let schema = schema_name(table.schema.as_deref());
        let rows = self
            .rows(&table.database, COLUMNS_SQL, &[&schema, &table.name])
            .await?;
        if rows.is_empty() {
            return Err(not_found_table(table));
        }
        let mut cols = Vec::with_capacity(rows.len());
        for r in &rows {
            let Some(name) = get::<Option<String>>(r, 0)? else {
                continue; // a table without columns
            };
            cols.push(ColumnInfo {
                name,
                db_type: get(r, 1)?,
                nullable: get(r, 2)?,
                default: get(r, 3)?,
                is_primary_key: get(r, 4)?,
                ordinal: u32::try_from(cols.len() + 1).unwrap_or(u32::MAX),
            });
        }
        Ok(cols)
    }

    /// The primary key, and the key columns of every valid, non-partial
    /// unique index without expressions whose columns are all NOT NULL
    /// (ordered by index name). A missing table has no keys.
    async fn table_keys(&self, table: &TableRef) -> NcResult<TableKeys> {
        let schema = schema_name(table.schema.as_deref());
        let rows = self
            .rows(&table.database, UNIQUE_KEYS_SQL, &[&schema, &table.name])
            .await?;
        let parts = rows
            .iter()
            .map(|r| {
                Ok(KeyPart {
                    index: get(r, 0)?,
                    primary: get(r, 1)?,
                    column: get(r, 2)?,
                    not_null: get::<Option<bool>>(r, 3)?.unwrap_or(false),
                })
            })
            .collect::<NcResult<Vec<_>>>()?;
        Ok(group_keys(parts))
    }

    /// `true` when other tables inherit from this plain table. Partitions of
    /// a partitioned table do not count: its unique keys hold across them.
    async fn has_inheritance_children(&self, table: &TableRef) -> NcResult<bool> {
        let schema = schema_name(table.schema.as_deref());
        let rows = self
            .rows(
                &table.database,
                INHERITANCE_CHILDREN_SQL,
                &[&schema, &table.name],
            )
            .await?;
        rows.first().map_or(Ok(false), |r| get(r, 0))
    }

    /// DDL of `obj` (in `obj.schema`; without one, as found on the search
    /// path):
    /// * `Table`: assembled `CREATE TABLE` plus its other indexes (see the
    ///   module docs); a foreign table is `db.not_implemented`.
    /// * `View`: `CREATE OR REPLACE VIEW` / `CREATE MATERIALIZED VIEW` with
    ///   `pg_get_viewdef`.
    /// * `Function`, `Procedure`: `pg_get_functiondef` of the overload
    ///   `obj.signature` names (resolved by the server with
    ///   `to_regprocedure`; one that matches nothing is
    ///   `db.object_not_found`), or of every overload without one.
    /// * `Trigger`: `pg_get_triggerdef` (of the trigger on `obj.parent`, or
    ///   on every table when `parent` is `None`).
    /// * `Index`: `pg_get_indexdef`. `Sequence`: `CREATE SEQUENCE` with its
    ///   settings. `Schema`: `CREATE SCHEMA .. AUTHORIZATION`. `Database`
    ///   (named by `obj.database`): `CREATE DATABASE` with owner, encoding and
    ///   locale.
    ///
    /// Each statement ends with `;`. A missing object is
    /// `db.object_not_found`.
    async fn object_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        let schema = schema_name(obj.schema.as_deref());
        match obj.kind {
            ObjectKind::Table => self.table_ddl(obj).await,
            ObjectKind::View => self.view_ddl(obj).await,
            ObjectKind::Function | ObjectKind::Procedure => {
                let kind = if obj.kind == ObjectKind::Function {
                    "f"
                } else {
                    "p"
                };
                let Some(sig) = &obj.signature else {
                    return self
                        .ddl_texts(obj, DDL_ROUTINE_SQL, &[&schema, &obj.name, &kind])
                        .await;
                };
                // The server resolves the overload from its quoted name and
                // identity types, sent as a value; definition text is never
                // matched.
                let types = crate::objects::signature(sig).ok_or_else(|| not_found(obj))?;
                let types: Vec<&str> = types
                    .iter()
                    .map(|t| t.strip_prefix("VARIADIC ").unwrap_or(t))
                    .collect();
                let target = format!(
                    "{}({})",
                    PgDialect.qualified(&TableRef {
                        database: obj.database.clone(),
                        schema: schema.map(str::to_owned),
                        name: obj.name.clone(),
                    }),
                    types.join(", ")
                );
                self.ddl_texts(obj, DDL_OVERLOAD_SQL, &[&target, &kind])
                    .await
                    .map_err(|e| {
                        // A type or schema that does not exist matches nothing.
                        if e.code == codes::OBJECT_NOT_FOUND {
                            not_found(obj)
                        } else {
                            e
                        }
                    })
            }
            ObjectKind::Trigger => {
                let parent = obj.parent.as_deref();
                self.ddl_texts(obj, DDL_TRIGGER_SQL, &[&schema, &obj.name, &parent])
                    .await
            }
            ObjectKind::Index => {
                self.ddl_texts(obj, DDL_INDEX_SQL, &[&schema, &obj.name])
                    .await
            }
            ObjectKind::Sequence => self.sequence_ddl(obj).await,
            ObjectKind::Schema => self.schema_ddl(obj).await,
            ObjectKind::Database => self.database_ddl(obj).await,
        }
    }

    /// Tables and views of `schema` (the search path's schemas when `None`)
    /// in `db` with their columns, in one query, for at most 5,000 tables.
    /// Ordered by schema and table name, then column position.
    async fn completion_schema(
        &self,
        db: &str,
        schema: Option<&str>,
    ) -> NcResult<Vec<CompletionTable>> {
        self.completion_tables(db, schema_name(schema), COMPLETION_TABLE_LIMIT)
            .await
    }

    /// Plain and partitioned tables of `scope.schema` (the search path when
    /// `None`) in `scope.database`, see [`crate::model`]. A name that is no
    /// such table is left out; an unknown database is `db.unknown_database`.
    async fn load_model(&self, scope: &ModelScope) -> NcResult<SchemaModel> {
        let client = self.pools.client(&scope.database).await?;
        crate::model::load_model(client, scope).await
    }

    /// Roles (but `pg_*`), the current user, the server encodings, the
    /// template databases and the libc locales, read in the profile's
    /// database.
    async fn database_options(&self) -> NcResult<DatabaseOptions> {
        use crate::objects::{
            CURRENT_USER_SQL, ENCODINGS_SQL, LOCALES_SQL, ROLES_SQL, TEMPLATES_SQL,
        };
        let list = async |sql: &str| -> NcResult<Vec<String>> {
            let rows = self.rows("", sql, &[]).await?;
            rows.iter().map(|r| get(r, 0)).collect()
        };
        Ok(DatabaseOptions::Postgres {
            roles: list(ROLES_SQL).await?,
            current_user: list(CURRENT_USER_SQL)
                .await?
                .into_iter()
                .next()
                .unwrap_or_default(),
            encodings: list(ENCODINGS_SQL).await?,
            templates: list(TEMPLATES_SQL).await?,
            locales: list(LOCALES_SQL).await?,
        })
    }
}

/// Maps a metadata query error by SQLSTATE. Connection-level failures keep
/// the connect codes (the pool reconnects on the next call).
pub(crate) fn meta_error(e: &tokio_postgres::Error) -> NcError {
    match e.as_db_error() {
        Some(db) => db_error(meta_code(db.code().code()), db),
        None => connect_error(e),
    }
}

fn meta_code(sqlstate: &str) -> &'static str {
    match sqlstate {
        "3D000" => codes::DB_UNKNOWN_DATABASE,
        "57014" => codes::QUERY_CANCELED,
        // undefined_table, undefined_object, undefined_function, invalid_schema_name
        "42P01" | "42704" | "42883" | "3F000" => codes::OBJECT_NOT_FOUND,
        _ => codes::DB_SERVER_ERROR,
    }
}

fn not_found(obj: &ObjectRef) -> NcError {
    let mut e = NcError::new(codes::OBJECT_NOT_FOUND)
        .with_param("database", &obj.database)
        .with_param("name", &obj.name);
    if let Some(s) = &obj.schema {
        e = e.with_param("schema", s);
    }
    e
}

fn not_found_table(t: &TableRef) -> NcError {
    not_found(&ObjectRef {
        kind: ObjectKind::Table,
        database: t.database.clone(),
        schema: t.schema.clone(),
        name: t.name.clone(),
        parent: None,
        signature: None,
    })
}

/// The schema an entry point was asked about: an empty name means none
/// (the search path), like `None`, so it never matches no schema at all.
pub(crate) fn schema_name(schema: Option<&str>) -> Option<&str> {
    schema.filter(|s| !s.is_empty())
}

/// Column `i` of `row`; a type mismatch (a bug in a query here) is a server
/// error rather than a panic.
pub(crate) fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    i: usize,
) -> NcResult<T> {
    row.try_get(i).map_err(|e| {
        NcError::new(codes::DB_SERVER_ERROR)
            .with_param("reason", "unexpected_catalog_row")
            .with_detail(e.to_string())
    })
}

/// `s` trimmed, ending with exactly one `;`.
fn statement(s: &str) -> String {
    format!("{};", s.trim().trim_end_matches(';').trim_end())
}

/// One row of [`UNIQUE_KEYS_SQL`].
struct KeyPart {
    index: String,
    primary: bool,
    column: Option<String>,
    not_null: bool,
}

/// Groups unique-index key columns (consecutive per index) into
/// [`TableKeys`]. A secondary index qualifies only when every part is a NOT
/// NULL column.
fn group_keys(parts: impl IntoIterator<Item = KeyPart>) -> TableKeys {
    /// (index name, primary, columns, every part a NOT NULL column)
    type Index = (String, bool, Vec<String>, bool);
    fn finish(keys: &mut TableKeys, idx: Option<Index>) {
        if let Some((_, primary, cols, usable)) = idx {
            if primary {
                keys.primary = cols;
            } else if usable {
                keys.unique_not_null.push(cols);
            }
        }
    }
    let mut keys = TableKeys::default();
    let mut current: Option<Index> = None;
    for p in parts {
        if current.as_ref().is_none_or(|(name, ..)| *name != p.index) {
            finish(&mut keys, current.take());
            current = Some((p.index.clone(), p.primary, Vec::new(), true));
        }
        let (_, _, cols, usable) = current.as_mut().expect("set above");
        match p.column {
            Some(c) if p.not_null => cols.push(c),
            _ => *usable = false,
        }
    }
    finish(&mut keys, current);
    keys
}

/// Groups `(schema, table, column)` rows (consecutive per table) into
/// tables; a `None` column is a table without columns.
fn group_completion(
    rows: impl IntoIterator<Item = (String, String, Option<String>)>,
) -> Vec<CompletionTable> {
    let mut out: Vec<CompletionTable> = Vec::new();
    for (schema, table, column) in rows {
        let same = out
            .last()
            .is_some_and(|t| t.name == table && t.schema.as_deref() == Some(schema.as_str()));
        if !same {
            out.push(CompletionTable {
                schema: Some(schema),
                name: table,
                columns: Vec::new(),
            });
        }
        if let (Some(c), Some(t)) = (column, out.last_mut()) {
            t.columns.push(c);
        }
    }
    out
}

/// Table-level options of a rebuilt `CREATE TABLE`.
struct TableShape {
    unlogged: bool,
    /// `pg_get_partkeydef` of a partitioned table.
    partition_key: Option<String>,
}

/// One row of [`DDL_COLUMNS_SQL`].
struct ColumnDef {
    name: String,
    db_type: String,
    not_null: bool,
    /// Default, or generation expression when `generated` is set.
    expr: Option<String>,
    /// `a` (ALWAYS), `d` (BY DEFAULT) or empty.
    identity: String,
    /// `s` (STORED), `v` (VIRTUAL, PG 18) or empty.
    generated: String,
    /// Qualified, quoted collation when it is not the type's default.
    collation: Option<String>,
}

fn column_sql(c: &ColumnDef) -> String {
    let mut out = format!("{} {}", PgDialect.quote_ident(&c.name), c.db_type);
    if let Some(coll) = &c.collation {
        out.push_str(" COLLATE ");
        out.push_str(coll);
    }
    match c.identity.as_str() {
        "a" => out.push_str(" GENERATED ALWAYS AS IDENTITY"),
        "d" => out.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
        _ => {}
    }
    match (c.generated.as_str(), &c.expr) {
        ("", Some(default)) => {
            out.push_str(" DEFAULT ");
            out.push_str(default);
        }
        ("", None) => {}
        (kind, Some(expr)) => {
            let storage = if kind == "v" { "VIRTUAL" } else { "STORED" };
            out.push_str(&format!(" GENERATED ALWAYS AS ({expr}) {storage}"));
        }
        (_, None) => {}
    }
    if c.not_null {
        out.push_str(" NOT NULL");
    }
    out
}

/// `CREATE TABLE` from the catalog parts, then the other indexes.
fn create_table(
    table: &TableRef,
    shape: &TableShape,
    columns: &[ColumnDef],
    constraints: &[(String, String)],
    indexes: &[String],
) -> String {
    let d = PgDialect;
    let mut items: Vec<String> = columns.iter().map(column_sql).collect();
    items.extend(
        constraints
            .iter()
            .map(|(name, def)| format!("CONSTRAINT {} {def}", d.quote_ident(name))),
    );
    let mut out = format!(
        "CREATE {}TABLE {} (\n",
        if shape.unlogged { "UNLOGGED " } else { "" },
        d.qualified(table)
    );
    for (i, item) in items.iter().enumerate() {
        out.push_str("    ");
        out.push_str(item);
        if i + 1 < items.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push(')');
    if let Some(key) = &shape.partition_key {
        out.push_str(" PARTITION BY ");
        out.push_str(key);
    }
    out.push(';');
    for index in indexes {
        out.push_str("\n\n");
        out.push_str(&statement(index));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_schema_means_the_search_path() {
        assert_eq!(schema_name(Some("")), None);
        assert_eq!(schema_name(None), None);
        assert_eq!(schema_name(Some("public")), Some("public"));
    }

    fn part(index: &str, primary: bool, column: Option<&str>, not_null: bool) -> KeyPart {
        KeyPart {
            index: index.into(),
            primary,
            column: column.map(Into::into),
            not_null,
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn group_keys_keeps_primary_and_not_null_uniques() {
        let keys = group_keys([
            part("order_pkey", true, Some("id"), true),
            part("order_pkey", true, Some("tenant"), true),
            part("uq_code", false, Some("code"), true),
            part("uq_code_email", false, Some("code"), true),
            part("uq_code_email", false, Some("email"), false),
            // Expression key part: no column to identify a row by.
            part("uq_expr", false, None, false),
            part("uq_mycol_code", false, Some("my-col"), true),
            part("uq_mycol_code", false, Some("code"), true),
        ]);
        assert_eq!(
            keys,
            TableKeys {
                primary: strings(&["id", "tenant"]),
                unique_not_null: vec![strings(&["code"]), strings(&["my-col", "code"])],
            }
        );
        assert_eq!(group_keys([]), TableKeys::default());
    }

    #[test]
    fn group_completion_groups_by_schema_and_table() {
        let row =
            |s: &str, t: &str, c: Option<&str>| (s.to_owned(), t.to_owned(), c.map(Into::into));
        assert_eq!(
            group_completion([
                row("a", "t", Some("x")),
                row("a", "t", Some("y")),
                row("a", "empty", None),
                row("b", "t", Some("z")),
            ]),
            vec![
                CompletionTable {
                    schema: Some("a".into()),
                    name: "t".into(),
                    columns: strings(&["x", "y"]),
                },
                CompletionTable {
                    schema: Some("a".into()),
                    name: "empty".into(),
                    columns: vec![],
                },
                CompletionTable {
                    schema: Some("b".into()),
                    name: "t".into(),
                    columns: strings(&["z"]),
                },
            ]
        );
    }

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            db_type: ty.into(),
            not_null: false,
            expr: None,
            identity: String::new(),
            generated: String::new(),
            collation: None,
        }
    }

    #[test]
    fn create_table_assembles_columns_constraints_and_indexes() {
        let table = TableRef {
            database: "shop".into(),
            schema: Some("my schema".into()),
            name: "or\"der".into(),
        };
        let columns = [
            ColumnDef {
                identity: "a".into(),
                not_null: true,
                ..col("id", "bigint")
            },
            ColumnDef {
                collation: Some("pg_catalog.\"C\"".into()),
                expr: Some("'x'::text".into()),
                not_null: true,
                ..col("tên", "text")
            },
            ColumnDef {
                generated: "s".into(),
                expr: Some("(id * 2)".into()),
                ..col("twice", "bigint")
            },
            ColumnDef {
                identity: "d".into(),
                not_null: true,
                ..col("n", "integer")
            },
        ];
        let constraints = [("t_pkey".to_owned(), "PRIMARY KEY (id)".to_owned())];
        let indexes = ["CREATE INDEX ix ON \"my schema\".\"or\"\"der\" USING btree (n)".to_owned()];
        let shape = TableShape {
            unlogged: true,
            partition_key: None,
        };
        assert_eq!(
            create_table(&table, &shape, &columns, &constraints, &indexes),
            "CREATE UNLOGGED TABLE \"my schema\".\"or\"\"der\" (\n\
             \x20   \"id\" bigint GENERATED ALWAYS AS IDENTITY NOT NULL,\n\
             \x20   \"tên\" text COLLATE pg_catalog.\"C\" DEFAULT 'x'::text NOT NULL,\n\
             \x20   \"twice\" bigint GENERATED ALWAYS AS ((id * 2)) STORED,\n\
             \x20   \"n\" integer GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n\
             \x20   CONSTRAINT \"t_pkey\" PRIMARY KEY (id)\n\
             );\n\n\
             CREATE INDEX ix ON \"my schema\".\"or\"\"der\" USING btree (n);"
        );
        let partitioned = TableShape {
            unlogged: false,
            partition_key: Some("RANGE (id)".into()),
        };
        assert_eq!(
            create_table(&table, &partitioned, &columns[..1], &[], &[]),
            "CREATE TABLE \"my schema\".\"or\"\"der\" (\n\
             \x20   \"id\" bigint GENERATED ALWAYS AS IDENTITY NOT NULL\n\
             ) PARTITION BY RANGE (id);"
        );
        assert_eq!(
            create_table(&table, &partitioned, &[], &[], &[]),
            "CREATE TABLE \"my schema\".\"or\"\"der\" (\n) PARTITION BY RANGE (id);"
        );
    }

    #[test]
    fn statement_ends_with_one_semicolon() {
        assert_eq!(statement(" SELECT 1;\n"), "SELECT 1;");
        assert_eq!(
            statement("CREATE INDEX i ON t (a)"),
            "CREATE INDEX i ON t (a);"
        );
        assert_eq!(statement("x;;"), "x;");
    }

    #[test]
    fn meta_sqlstates_map_to_codes() {
        assert_eq!(meta_code("3D000"), codes::DB_UNKNOWN_DATABASE);
        assert_eq!(meta_code("57014"), codes::QUERY_CANCELED);
        for s in ["42P01", "42704", "42883", "3F000"] {
            assert_eq!(meta_code(s), codes::OBJECT_NOT_FOUND, "{s}");
        }
        assert_eq!(meta_code("42501"), codes::DB_SERVER_ERROR);
    }

    /// Needs a server (Docker).
    #[cfg(feature = "integration")]
    #[tokio::test(flavor = "multi_thread")]
    async fn completion_schema_is_capped() {
        use nc_core::Connection;
        let db = nc_testkit::containers::postgres("16").await;
        let conn = crate::PgConnection::connect(test_params(&db))
            .await
            .unwrap();
        let mut s = conn
            .open_pg_session(nc_core::SessionOptions::default())
            .await
            .unwrap();
        for t in ["t3", "t1", "t2"] {
            let mut sink = Discard;
            nc_core::SqlSession::execute(
                &mut s,
                &format!("CREATE TABLE {t} (id int, v int)"),
                &nc_core::ExecOptions::default(),
                &mut sink,
            )
            .await
            .unwrap();
        }
        let i = conn.introspector.clone();
        let tables = i.completion_tables("", Some("public"), 2).await.unwrap();
        let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["t1", "t2"]);
        assert!(tables.iter().all(|t| t.columns == strings(&["id", "v"])));
        conn.close().await;
    }

    #[cfg(feature = "integration")]
    struct Discard;

    #[cfg(feature = "integration")]
    impl nc_core::ExecSink for Discard {
        fn on_event(&mut self, _ev: nc_core::ExecEvent) -> std::ops::ControlFlow<()> {
            std::ops::ControlFlow::Continue(())
        }
    }

    #[cfg(feature = "integration")]
    fn test_params(db: &nc_testkit::containers::TestDb) -> nc_core::ConnectParams {
        use nc_core::*;
        ConnectParams {
            config: ConnectionConfig {
                id: ConnectionId::new(),
                name: "it".into(),
                kind: DataSourceKind::Postgres,
                group_id: None,
                environment: Environment::Dev,
                read_only: false,
                endpoint: Endpoint::Tcp {
                    host: db.host.clone(),
                    port: db.port,
                },
                auth: AuthConfig {
                    username: Some(db.user.clone()),
                    method: AuthMethod::Password,
                },
                default_database: Some(db.database.clone()),
                tls: TlsConfig {
                    mode: TlsMode::Disable,
                    ..TlsConfig::default()
                },
                ssh: None,
                timeouts: Timeouts::default(),
                options: std::collections::BTreeMap::new(),
            },
            tcp_override: None,
            secrets: ResolvedSecrets {
                db_password: Some(secrecy::SecretString::from(db.password.clone())),
                ..ResolvedSecrets::default()
            },
            tls: None,
        }
    }
}
