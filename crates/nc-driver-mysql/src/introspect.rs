//! Schema introspection over the metadata pool: `information_schema` for
//! lists, `SHOW CREATE ...` for DDL.
//!
//! Names are never spliced into `information_schema` queries: they are bound
//! as parameters of prepared statements. `SHOW CREATE` cannot take
//! parameters, so it quotes names with [`MySqlDialect::quote_ident`]; it is
//! still sent as a prepared statement (see [`query`]).
//!
//! MySQL has no schema level: `ObjectRef::schema` is always `None`,
//! `list_schemas` is empty and the `schema` argument of `completion_schema`
//! is ignored.

use std::time::Duration;

use async_trait::async_trait;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Pool, Row};
use nc_core::ddl::{DatabaseOptions, ServerVersion};
use nc_core::model::{ModelScope, SchemaModel};
use nc_core::{
    ColumnInfo, CompletionTable, NcError, NcResult, ObjectKind, ObjectRef, ObjectScope,
    SchemaIntrospector, SqlDialect, TableKeys, TableRef, codes,
};

use crate::connect::{connect_error, pool_conn, server_error, timeout_error};
use crate::dialect::MySqlDialect;

/// Upper bound for one metadata query (getting a pool connection is bounded
/// by the connect timeout on top of this).
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
/// At most this many tables (and views) are returned by `completion_schema`.
const COMPLETION_TABLE_LIMIT: u32 = 5000;

const ER_BAD_DB: u16 = 1049;
const ER_NO_SUCH_TABLE: u16 = 1146;
const ER_SP_DOES_NOT_EXIST: u16 = 1305;
const ER_TRG_DOES_NOT_EXIST: u16 = 1360;

const DATABASES_SQL: &str =
    "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME";

/// `SYSTEM VERSIONED` is MariaDB's type for system-versioned tables.
const TABLES_SQL: &str = "SELECT TABLE_NAME, NULL FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED') \
     ORDER BY TABLE_NAME";
/// `SYSTEM VIEW`: the tables of `information_schema` itself.
const VIEWS_SQL: &str = "SELECT TABLE_NAME, NULL FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = ? AND TABLE_TYPE IN ('VIEW', 'SYSTEM VIEW') \
     ORDER BY TABLE_NAME";
const ROUTINES_SQL: &str = "SELECT ROUTINE_NAME, NULL FROM information_schema.ROUTINES \
     WHERE ROUTINE_SCHEMA = ? AND ROUTINE_TYPE = ? \
     ORDER BY ROUTINE_NAME";
const TRIGGERS_SQL: &str = "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS \
     WHERE TRIGGER_SCHEMA = ? \
     ORDER BY EVENT_OBJECT_TABLE, TRIGGER_NAME";
const INDEXES_SQL: &str = "SELECT DISTINCT INDEX_NAME, TABLE_NAME FROM information_schema.STATISTICS \
     WHERE TABLE_SCHEMA = ? \
     ORDER BY TABLE_NAME, INDEX_NAME";

const COLUMNS_SQL: &str = "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, ORDINAL_POSITION \
     FROM information_schema.COLUMNS \
     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
     ORDER BY ORDINAL_POSITION";

/// Columns of every unique index (the primary key first), in index order.
/// `NULLABLE` is `YES` for a column that may hold NULL; `COLUMN_NAME` is NULL
/// for a functional key part.
const UNIQUE_KEYS_SQL: &str = "SELECT INDEX_NAME, COLUMN_NAME, NULLABLE \
     FROM information_schema.STATISTICS \
     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND NON_UNIQUE = 0 \
     ORDER BY INDEX_NAME = 'PRIMARY' DESC, INDEX_NAME, SEQ_IN_INDEX";

/// Columns of the first `?` tables and views (binary name order), grouped by
/// table in column order. Names are compared as bytes: on a case-sensitive
/// file system `Foo` and `foo` are different tables, while MySQL 5.7's
/// `information_schema` collation is case-insensitive.
const COMPLETION_SQL: &str = "SELECT c.TABLE_NAME, c.COLUMN_NAME \
     FROM information_schema.COLUMNS c \
     JOIN (SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? \
           ORDER BY CAST(TABLE_NAME AS BINARY) LIMIT ?) t \
       ON CAST(t.TABLE_NAME AS BINARY) = CAST(c.TABLE_NAME AS BINARY) \
     WHERE c.TABLE_SCHEMA = ? \
     ORDER BY CAST(c.TABLE_NAME AS BINARY), c.ORDINAL_POSITION";

/// Reads schema metadata through the connection's metadata pool.
pub struct MySqlIntrospector {
    pool: Pool,
    connect_timeout: Duration,
    /// `None` when the server's version string could not be read.
    server: Option<ServerVersion>,
}

impl std::fmt::Debug for MySqlIntrospector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MySqlIntrospector").finish_non_exhaustive()
    }
}

impl MySqlIntrospector {
    /// A `server` of `None` (an unreadable version) fails only
    /// [`SchemaIntrospector::load_model`].
    pub(crate) fn new(
        pool: Pool,
        connect_timeout: Duration,
        server: Option<ServerVersion>,
    ) -> Self {
        Self {
            pool,
            connect_timeout,
            server,
        }
    }

    /// Runs `sql` on a pooled connection (see [`query`]).
    async fn rows(&self, sql: &str, params: Vec<mysql_async::Value>) -> NcResult<Vec<Row>> {
        let mut conn = pool_conn(&self.pool, self.connect_timeout).await?;
        query(&mut conn, sql, params).await
    }

    async fn named_objects(
        &self,
        sql: &str,
        params: Vec<mysql_async::Value>,
        scope: &ObjectScope,
    ) -> NcResult<Vec<ObjectRef>> {
        let rows = self.rows(sql, params).await?;
        Ok(rows
            .iter()
            .map(|r| ObjectRef {
                kind: scope.kind,
                database: scope.database.clone(),
                schema: None,
                name: text(r, 0).unwrap_or_default(),
                parent: text(r, 1),
                signature: None,
            })
            .collect())
    }

    async fn completion_tables(&self, db: &str, limit: u32) -> NcResult<Vec<CompletionTable>> {
        let rows = self
            .rows(COMPLETION_SQL, vec![db.into(), limit.into(), db.into()])
            .await?;
        Ok(group_completion(rows.iter().map(|r| {
            (
                text(r, 0).unwrap_or_default(),
                text(r, 1).unwrap_or_default(),
            )
        })))
    }
}

#[async_trait]
impl SchemaIntrospector for MySqlIntrospector {
    /// Every database the user can see, system schemas included (hiding them
    /// is a UI option).
    async fn list_databases(&self) -> NcResult<Vec<String>> {
        let rows = self.rows(DATABASES_SQL, vec![]).await?;
        Ok(rows.iter().filter_map(|r| text(r, 0)).collect())
    }

    async fn list_schemas(&self, _db: &str) -> NcResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// Objects of `scope.kind` in `scope.database`. Triggers and indexes carry
    /// their table in `parent`. `Database` lists every database; `Schema` and
    /// `Sequence` do not exist in MySQL and are empty.
    async fn list_objects(&self, scope: &ObjectScope) -> NcResult<Vec<ObjectRef>> {
        let db = || vec![mysql_async::Value::from(scope.database.as_str())];
        match scope.kind {
            ObjectKind::Table => self.named_objects(TABLES_SQL, db(), scope).await,
            ObjectKind::View => self.named_objects(VIEWS_SQL, db(), scope).await,
            ObjectKind::Procedure | ObjectKind::Function => {
                let routine_type = if scope.kind == ObjectKind::Procedure {
                    "PROCEDURE"
                } else {
                    "FUNCTION"
                };
                let params = vec![scope.database.as_str().into(), routine_type.into()];
                self.named_objects(ROUTINES_SQL, params, scope).await
            }
            ObjectKind::Trigger => self.named_objects(TRIGGERS_SQL, db(), scope).await,
            ObjectKind::Index => self.named_objects(INDEXES_SQL, db(), scope).await,
            ObjectKind::Database => Ok(self
                .list_databases()
                .await?
                .into_iter()
                .map(|name| ObjectRef {
                    kind: ObjectKind::Database,
                    database: name.clone(),
                    schema: None,
                    name,
                    parent: None,
                    signature: None,
                })
                .collect()),
            ObjectKind::Schema | ObjectKind::Sequence => Ok(Vec::new()),
        }
    }

    /// Columns in table order. `is_primary_key` comes from the `PRIMARY`
    /// index (not `COLUMN_KEY`, which also says `PRI` for a NOT NULL unique
    /// key on a table without primary key). A missing table is
    /// `db.object_not_found`.
    async fn list_columns(&self, table: &TableRef) -> NcResult<Vec<ColumnInfo>> {
        let params = || {
            vec![
                mysql_async::Value::from(table.database.as_str()),
                table.name.as_str().into(),
            ]
        };
        let rows = self.rows(COLUMNS_SQL, params()).await?;
        if rows.is_empty() {
            return Err(not_found(&table.database, &table.name));
        }
        let keys = self.rows(UNIQUE_KEYS_SQL, params()).await?;
        let primary = group_keys(keys.iter().map(key_part)).primary;
        Ok(rows
            .iter()
            .map(|r| {
                let name = text(r, 0).unwrap_or_default();
                ColumnInfo {
                    is_primary_key: primary.contains(&name),
                    name,
                    db_type: text(r, 1).unwrap_or_default(),
                    nullable: text(r, 2).as_deref() == Some("YES"),
                    default: text(r, 3),
                    ordinal: u32::try_from(uint(r, 4)).unwrap_or(u32::MAX),
                }
            })
            .collect())
    }

    /// The primary key, and every UNIQUE index whose columns are all NOT NULL
    /// (ordered by index name). A missing table has no keys.
    async fn table_keys(&self, table: &TableRef) -> NcResult<TableKeys> {
        let params = vec![table.database.as_str().into(), table.name.as_str().into()];
        let rows = self.rows(UNIQUE_KEYS_SQL, params).await?;
        Ok(group_keys(rows.iter().map(key_part)))
    }

    /// `SHOW CREATE TABLE | VIEW | PROCEDURE | FUNCTION | TRIGGER | DATABASE`
    /// (a database's name is taken from `obj.database`). Indexes have no DDL
    /// of their own (`db.not_implemented`; it is part of the table's). A
    /// missing object is `db.object_not_found`; a routine whose body the user
    /// may not see is `db.server_error` with `reason = ddl_hidden`.
    async fn object_ddl(&self, obj: &ObjectRef) -> NcResult<String> {
        let d = MySqlDialect;
        let name = || {
            d.qualified(&TableRef {
                database: obj.database.clone(),
                schema: None,
                name: obj.name.clone(),
            })
        };
        // Column of the DDL text in the SHOW result.
        let (sql, column) = match obj.kind {
            ObjectKind::Table => (format!("SHOW CREATE TABLE {}", name()), 1),
            ObjectKind::View => (format!("SHOW CREATE VIEW {}", name()), 1),
            ObjectKind::Procedure => (format!("SHOW CREATE PROCEDURE {}", name()), 2),
            ObjectKind::Function => (format!("SHOW CREATE FUNCTION {}", name()), 2),
            ObjectKind::Trigger => (format!("SHOW CREATE TRIGGER {}", name()), 2),
            ObjectKind::Database => (
                format!("SHOW CREATE DATABASE {}", d.quote_ident(&obj.database)),
                1,
            ),
            ObjectKind::Index | ObjectKind::Schema | ObjectKind::Sequence => {
                return Err(NcError::new(codes::DB_NOT_IMPLEMENTED)
                    .with_param("kind", format!("{:?}", obj.kind)));
            }
        };
        let rows = self.rows(&sql, vec![]).await?;
        let row = rows
            .first()
            .ok_or_else(|| not_found(&obj.database, &obj.name))?;
        text(row, column)
            .ok_or_else(|| NcError::new(codes::DB_SERVER_ERROR).with_param("reason", "ddl_hidden"))
    }

    /// Tables and views of `db` with their columns, in one query, for at most
    /// 5,000 tables. Ordered by table name (bytewise), then column position.
    async fn completion_schema(
        &self,
        db: &str,
        _schema: Option<&str>,
    ) -> NcResult<Vec<CompletionTable>> {
        self.completion_tables(db, COMPLETION_TABLE_LIMIT).await
    }

    /// The base tables in `scope` (see [`crate::model`]). A name that is no
    /// base table (missing, or a view) is left out; an unknown database is
    /// `db.unknown_database`; an unreadable server version is
    /// `db.server_error` with `reason = version`.
    async fn load_model(&self, scope: &ModelScope) -> NcResult<SchemaModel> {
        let server = self
            .server
            .as_ref()
            .ok_or_else(|| NcError::new(codes::DB_SERVER_ERROR).with_param("reason", "version"))?;
        let conn = pool_conn(&self.pool, self.connect_timeout).await?;
        crate::model::load_model(conn, server, scope).await
    }

    /// Every charset with its collations (`information_schema.COLLATIONS`),
    /// and the server's defaults (`@@character_set_server`,
    /// `@@collation_server`).
    async fn database_options(&self) -> NcResult<DatabaseOptions> {
        use crate::model::normalize_charset;
        use crate::objects::{COLLATIONS_SQL, SERVER_CHARSET_SQL, charsets};
        let rows = self.rows(COLLATIONS_SQL, vec![]).await?;
        let charsets = charsets(rows.iter().map(|r| {
            (
                text(r, 0).unwrap_or_default(),
                text(r, 1).unwrap_or_default(),
                text(r, 2).is_some_and(|d| d.eq_ignore_ascii_case("yes")),
            )
        }));
        let server = self.rows(SERVER_CHARSET_SQL, vec![]).await?;
        let row = server.first();
        Ok(DatabaseOptions::MySql {
            charsets,
            default_charset: normalize_charset(&row.and_then(|r| text(r, 0)).unwrap_or_default()),
            default_collation: normalize_charset(&row.and_then(|r| text(r, 1)).unwrap_or_default()),
        })
    }

    /// `true` for `CURRENT_USER`, for the connection's own account
    /// (`CURRENT_USER()`, quotes ignored, see [`same_definer`]), and when
    /// `SHOW GRANTS` holds `SUPER`, `SET_USER_ID`, `SET_ANY_DEFINER` or
    /// `ALL PRIVILEGES` on `*.*` (for the session, `SHOW GRANTS` lists the
    /// privileges of its active roles too; checked on 8.0).
    async fn definer_allowed(&self, definer: &str) -> NcResult<bool> {
        use crate::objects::{grants_allow_any_definer, is_current_user, same_definer};
        if is_current_user(definer) {
            return Ok(true);
        }
        let me = self.rows("SELECT CURRENT_USER()", vec![]).await?;
        if me
            .first()
            .and_then(|r| text(r, 0))
            .is_some_and(|me| same_definer(definer, &me))
        {
            return Ok(true);
        }
        let grants = self.rows("SHOW GRANTS", vec![]).await?;
        Ok(grants_allow_any_definer(
            grants.iter().filter_map(|r| text(r, 0)),
        ))
    }
}

/// Runs `sql`, always as a prepared statement (`SHOW CREATE` included): a
/// prepared statement is exactly one statement, so nothing can ever reach the
/// server as a second one, even though `mysql_async` enables multi-statements
/// for the text protocol.
pub(crate) async fn query(
    conn: &mut Conn,
    sql: &str,
    params: Vec<mysql_async::Value>,
) -> NcResult<Vec<Row>> {
    let run = conn.exec(sql, params);
    match tokio::time::timeout(QUERY_TIMEOUT, run).await {
        Ok(Ok(rows)) => Ok(rows),
        Ok(Err(e)) => Err(meta_error(&e)),
        Err(_) => Err(timeout_error(QUERY_TIMEOUT)),
    }
}

/// Maps a metadata query error. Connection-level failures keep the connect
/// codes (the pool reconnects on the next call).
fn meta_error(e: &mysql_async::Error) -> NcError {
    match e {
        mysql_async::Error::Server(s) => {
            let code = match s.code {
                ER_NO_SUCH_TABLE | ER_SP_DOES_NOT_EXIST | ER_TRG_DOES_NOT_EXIST => {
                    codes::OBJECT_NOT_FOUND
                }
                ER_BAD_DB => codes::DB_UNKNOWN_DATABASE,
                _ => codes::DB_SERVER_ERROR,
            };
            server_error(code, s)
        }
        other => connect_error(other),
    }
}

fn not_found(database: &str, name: &str) -> NcError {
    NcError::new(codes::OBJECT_NOT_FOUND)
        .with_param("database", database)
        .with_param("name", name)
}

/// Text of column `i`; NULL is `None`. `information_schema` and `SHOW` return
/// strings as bytes; invalid UTF-8 is replaced rather than failing the call.
pub(crate) fn text(row: &Row, i: usize) -> Option<String> {
    match row.as_ref(i)? {
        mysql_async::Value::NULL => None,
        mysql_async::Value::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
        mysql_async::Value::Int(n) => Some(n.to_string()),
        mysql_async::Value::UInt(n) => Some(n.to_string()),
        other => Some(other.as_sql(true)),
    }
}

pub(crate) fn uint(row: &Row, i: usize) -> u64 {
    match row.as_ref(i) {
        Some(mysql_async::Value::UInt(n)) => *n,
        Some(mysql_async::Value::Int(n)) => u64::try_from(*n).unwrap_or(0),
        _ => text(row, i).and_then(|s| s.parse().ok()).unwrap_or(0),
    }
}

/// One row of [`UNIQUE_KEYS_SQL`].
struct KeyPart {
    index: String,
    column: Option<String>,
    nullable: bool,
}

fn key_part(r: &Row) -> KeyPart {
    KeyPart {
        index: text(r, 0).unwrap_or_default(),
        column: text(r, 1),
        nullable: text(r, 2).as_deref() == Some("YES"),
    }
}

/// Groups unique-index columns (consecutive per index) into [`TableKeys`].
/// A secondary index qualifies only when every part is a NOT NULL column.
fn group_keys(parts: impl IntoIterator<Item = KeyPart>) -> TableKeys {
    /// (index name, columns, every part a NOT NULL column)
    type Index = (String, Vec<String>, bool);
    fn finish(keys: &mut TableKeys, idx: Option<Index>) {
        if let Some((name, cols, usable)) = idx {
            if name == "PRIMARY" {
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
            current = Some((p.index.clone(), Vec::new(), true));
        }
        let (_, cols, usable) = current.as_mut().expect("set above");
        match p.column {
            Some(c) if !p.nullable => cols.push(c),
            _ => *usable = false,
        }
    }
    finish(&mut keys, current);
    keys
}

/// Groups `(table, column)` rows (consecutive per table) into tables.
fn group_completion(rows: impl IntoIterator<Item = (String, String)>) -> Vec<CompletionTable> {
    let mut out: Vec<CompletionTable> = Vec::new();
    for (table, column) in rows {
        match out.last_mut() {
            Some(t) if t.name == table => t.columns.push(column),
            _ => out.push(CompletionTable {
                schema: None,
                name: table,
                columns: vec![column],
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(index: &str, column: Option<&str>, nullable: bool) -> KeyPart {
        KeyPart {
            index: index.into(),
            column: column.map(Into::into),
            nullable,
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn group_keys_keeps_primary_and_not_null_uniques() {
        let keys = group_keys([
            part("PRIMARY", Some("id"), false),
            part("PRIMARY", Some("tenant"), false),
            part("uq_code", Some("code"), false),
            part("uq_code_email", Some("code"), false),
            part("uq_code_email", Some("email"), true),
            part("uq_email", Some("email"), true),
            // Functional key part (8.0.13+): no column to identify a row by.
            part("uq_expr", None, false),
            part("uq_mycol_code", Some("my-col"), false),
            part("uq_mycol_code", Some("code"), false),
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
    fn group_completion_groups_consecutive_rows() {
        let rows = [("a", "x"), ("a", "y"), ("b", "z"), ("B", "w")]
            .map(|(t, c)| (t.to_owned(), c.to_owned()));
        assert_eq!(
            group_completion(rows),
            vec![
                CompletionTable {
                    schema: None,
                    name: "a".into(),
                    columns: strings(&["x", "y"]),
                },
                CompletionTable {
                    schema: None,
                    name: "b".into(),
                    columns: strings(&["z"]),
                },
                CompletionTable {
                    schema: None,
                    name: "B".into(),
                    columns: strings(&["w"]),
                },
            ]
        );
    }

    #[test]
    fn meta_errors_map_to_codes() {
        let server = |code: u16| {
            mysql_async::Error::Server(mysql_async::ServerError {
                code,
                message: format!("message {code}"),
                state: "42S02".into(),
            })
        };
        for code in [1146, 1305, 1360] {
            assert_eq!(meta_error(&server(code)).code, codes::OBJECT_NOT_FOUND);
        }
        assert_eq!(meta_error(&server(1049)).code, codes::DB_UNKNOWN_DATABASE);
        let e = meta_error(&server(1142));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["server_code"], "1142");
        assert_eq!(e.detail.as_deref(), Some("message 1142"));
        let io = mysql_async::Error::Io(mysql_async::IoError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "reset",
        )));
        assert_eq!(meta_error(&io).code, codes::DB_CONNECT_FAILED);
    }

    /// Fails before anything is sent: no server listens here.
    #[tokio::test]
    async fn load_model_needs_a_readable_version() {
        let pool = Pool::new("mysql://u:p@127.0.0.1:1/db");
        let i = MySqlIntrospector::new(pool, Duration::from_secs(1), None);
        let scope = ModelScope {
            database: "db".into(),
            schema: None,
            tables: None,
            lock_timeout_secs: None,
        };
        let e = i.load_model(&scope).await.unwrap_err();
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["reason"], "version");
    }

    /// Needs a server (Docker or `NC_TEST_MYSQL_URL`).
    #[cfg(feature = "integration")]
    #[tokio::test(flavor = "multi_thread")]
    async fn completion_schema_is_capped() {
        let db = nc_testkit::containers::mysql("8.0").await;
        let opts = mysql_async::OptsBuilder::default()
            .ip_or_hostname(db.host.clone())
            .tcp_port(db.port)
            .user(Some(db.user.clone()))
            .pass(Some(db.password.clone()))
            .db_name(Some(db.database.clone()));
        let pool = Pool::new(opts);
        let mut conn = pool.get_conn().await.unwrap();
        for t in ["t3", "t1", "t2"] {
            conn.query_drop(format!("CREATE TABLE {t} (id INT, v INT)"))
                .await
                .unwrap();
        }
        drop(conn);
        let server = ServerVersion::parse(&nc_core::ServerInfo {
            product: "MySQL".into(),
            version: "8.0.36".into(),
        });
        let i = MySqlIntrospector::new(pool.clone(), Duration::from_secs(10), server.ok());
        let tables = i.completion_tables(&db.database, 2).await.unwrap();
        let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["t1", "t2"]);
        assert!(tables.iter().all(|t| t.columns == strings(&["id", "v"])));
        pool.disconnect().await.unwrap();
        db.cleanup().await;
    }
}
