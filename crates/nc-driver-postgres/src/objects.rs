//! Database, schema and object operations outside the table designer:
//! create and drop a database or schema, drop a table, view, routine or
//! trigger, and rename a table. Postgres cannot change a database's
//! encoding, so `AlterDatabase` is `db.not_implemented`.
//!
//! Names go through [`PgDialect::quote_ident`] (the template and owner too),
//! the encoding and locale through [`PgDialect::render_literal`]; the engine
//! has already checked them against
//! [`database_options`](crate::introspect). `CREATE` / `DROP DATABASE`
//! cannot run in a transaction (`non_transactional`). Dropping a system
//! database (`template0`, `template1`) or schema (`information_schema` and
//! every `pg_*` one, which the server reserves), or an object in such a
//! schema, is `ddl.system_object`. A new name over 63 bytes, which the
//! server would cut short without an error, is `ddl.name_too_long`.

use nc_core::ddl::{DdlStatement, Impact, ObjectOp, explain};
use nc_core::{NcError, NcResult, ObjectKind, SqlDialect, TableRef, Value, codes};

use crate::dialect::PgDialect;

/// Roles but the predefined `pg_*` ones.
pub(crate) const ROLES_SQL: &str =
    "SELECT rolname::text FROM pg_catalog.pg_roles WHERE rolname !~ '^pg_' ORDER BY 1";
pub(crate) const CURRENT_USER_SQL: &str = "SELECT current_user::text";
/// The encodings a database may use: every known one but the client-only
/// ones (the same on 12 to 17; SQL has no server-encoding test).
pub(crate) const ENCODINGS_SQL: &str = "SELECT e FROM (SELECT pg_catalog.pg_encoding_to_char(i)::text AS e \
     FROM generate_series(0, 255) AS i) AS t WHERE e <> '' \
     AND e NOT IN ('SJIS', 'BIG5', 'GBK', 'UHC', 'GB18030', 'JOHAB', 'SHIFT_JIS_2004') ORDER BY 1";
pub(crate) const TEMPLATES_SQL: &str =
    "SELECT datname::text FROM pg_catalog.pg_database WHERE datistemplate ORDER BY 1";
/// The libc locales the server knows (ICU collations name no `LC_COLLATE`),
/// and the current database's own.
pub(crate) const LOCALES_SQL: &str = "SELECT collcollate::text FROM pg_catalog.pg_collation \
     WHERE collprovider = 'c' AND collcollate <> '' \
     UNION SELECT datcollate::text FROM pg_catalog.pg_database WHERE datname = current_database() \
     UNION SELECT datctype::text FROM pg_catalog.pg_database WHERE datname = current_database() \
     ORDER BY 1";

const SYSTEM_DATABASES: [&str; 2] = ["template0", "template1"];
/// Longest name the server keeps (`NAMEDATALEN - 1`), in bytes.
const MAX_NAME_BYTES: usize = 63;
/// The template `CREATE DATABASE` copies when it names none.
pub(crate) const DEFAULT_TEMPLATE: &str = "template1";

/// The one statement of `op` (see the module docs).
pub(crate) fn render(op: &ObjectOp) -> NcResult<Vec<DdlStatement>> {
    let d = PgDialect;
    let q = |s: &str| d.quote_ident(s);
    let lit = |s: &str| d.render_literal(&Value::Text(s.to_owned()));
    let statement = |sql: String, key: &str| DdlStatement::new(sql, Impact::Instant, key);
    let s = match op {
        ObjectOp::CreateDatabase {
            name,
            owner,
            encoding,
            locale,
            template,
            ..
        } => {
            fits(name)?;
            let mut sql = format!("CREATE DATABASE {}", q(name));
            if let Some(owner) = owner {
                sql.push_str(&format!(" OWNER {}", q(owner)));
            }
            if let Some(encoding) = encoding {
                sql.push_str(&format!(" ENCODING {}", lit(encoding)));
            }
            if let Some(locale) = locale {
                let l = lit(locale);
                sql.push_str(&format!(" LC_COLLATE {l} LC_CTYPE {l}"));
            }
            if let Some(template) = template {
                sql.push_str(&format!(" TEMPLATE {}", q(template)));
            }
            statement(sql, explain::PG_CREATE_DATABASE)
                .non_transactional()
                .param("database", name)
        }
        ObjectOp::DropDatabase { name } => {
            if SYSTEM_DATABASES.contains(&name.as_str()) {
                return Err(system(name));
            }
            statement(
                format!("DROP DATABASE {}", q(name)),
                explain::PG_DROP_DATABASE,
            )
            .non_transactional()
            .data_loss()
            .param("database", name)
        }
        ObjectOp::CreateSchema { name, .. } => {
            fits(name)?;
            statement(
                format!("CREATE SCHEMA {}", q(name)),
                explain::PG_CREATE_SCHEMA,
            )
            .param("schema", name)
        }
        ObjectOp::DropSchema { name, cascade, .. } => {
            not_system_schema(Some(name))?;
            let sql = format!("DROP SCHEMA {}", q(name));
            let s = if *cascade {
                statement(format!("{sql} CASCADE"), explain::PG_DROP_SCHEMA_CASCADE).data_loss()
            } else {
                statement(sql, explain::PG_DROP_SCHEMA)
            };
            s.param("schema", name)
        }
        ObjectOp::DropObject { object } => {
            not_system_schema(object.schema.as_deref())?;
            let in_schema = |name: &str| {
                d.qualified(&TableRef {
                    database: object.database.clone(),
                    schema: object.schema.clone(),
                    name: name.to_owned(),
                })
            };
            let name = &object.name;
            match object.kind {
                ObjectKind::Table => statement(
                    format!("DROP TABLE {}", in_schema(name)),
                    explain::PG_DROP_TABLE,
                )
                .data_loss()
                .param("table", name),
                ObjectKind::Trigger => {
                    let table = object.parent.as_deref().ok_or_else(|| {
                        NcError::new(codes::APP_INTERNAL).with_detail("trigger without its table")
                    })?;
                    statement(
                        format!("DROP TRIGGER {} ON {}", q(name), in_schema(table)),
                        explain::PG_DROP_TRIGGER,
                    )
                    .param("name", name)
                    .param("table", table)
                }
                // shortcut: a materialized view is listed as a view and
                // `DROP VIEW` refuses it, and an overloaded routine needs
                // its signature (Task 12); both get the server's error.
                kind => {
                    let (word, key) = match kind {
                        ObjectKind::View => ("VIEW", explain::PG_DROP_VIEW),
                        ObjectKind::Function => ("FUNCTION", explain::PG_DROP_FUNCTION),
                        ObjectKind::Procedure => ("PROCEDURE", explain::PG_DROP_PROCEDURE),
                        _ => return Err(not_implemented()),
                    };
                    statement(format!("DROP {word} {}", in_schema(name)), key).param("name", name)
                }
            }
        }
        ObjectOp::RenameTable { table, new_name } => {
            not_system_schema(table.schema.as_deref())?;
            fits(new_name)?;
            statement(
                format!(
                    "ALTER TABLE {} RENAME TO {}",
                    d.qualified(table),
                    q(new_name)
                ),
                explain::PG_RENAME_TABLE,
            )
            .param("from", &table.name)
            .param("table", new_name)
        }
        ObjectOp::AlterDatabase { .. } => return Err(not_implemented()),
    };
    Ok(vec![s])
}

/// `ddl.system_object` for `information_schema` and every `pg_*` schema
/// (`pg_catalog`, `pg_toast`, `pg_temp_N`, `pg_toast_temp_N`).
fn not_system_schema(schema: Option<&str>) -> NcResult<()> {
    match schema {
        Some(s) if s == "information_schema" || s.starts_with("pg_") => Err(system(s)),
        _ => Ok(()),
    }
}

/// `ddl.name_too_long` for a new name the server would cut short.
fn fits(name: &str) -> NcResult<()> {
    if name.len() > MAX_NAME_BYTES {
        return Err(NcError::new(codes::DDL_NAME_TOO_LONG)
            .with_param("name", name)
            .with_param("max", MAX_NAME_BYTES));
    }
    Ok(())
}

fn system(name: &str) -> NcError {
    NcError::new(codes::DDL_SYSTEM_OBJECT).with_param("name", name)
}

fn not_implemented() -> NcError {
    NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "render_object_op")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::ObjectRef;

    fn one(op: &ObjectOp) -> DdlStatement {
        let mut s = render(op).unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        let s = s.remove(0);
        assert_eq!(s.impact, Impact::Instant);
        assert!(!s.requires_lock && !s.no_lock_timeout);
        s
    }

    fn code(op: &ObjectOp) -> String {
        render(op).unwrap_err().code
    }

    fn object(kind: ObjectKind, schema: &str, name: &str, parent: Option<&str>) -> ObjectOp {
        ObjectOp::DropObject {
            object: ObjectRef {
                kind,
                database: "shop".into(),
                schema: Some(schema.into()),
                name: name.into(),
                parent: parent.map(str::to_owned),
            },
        }
    }

    fn create(name: &str, opts: [Option<&str>; 4]) -> ObjectOp {
        let [owner, encoding, locale, template] = opts.map(|o| o.map(str::to_owned));
        ObjectOp::CreateDatabase {
            name: name.into(),
            charset: None,
            collation: None,
            owner,
            encoding,
            locale,
            template,
        }
    }

    #[test]
    fn pg_create_database_owner_encoding_template_non_transactional() {
        let s = one(&create(
            "x",
            [
                Some("r"),
                Some("UTF8"),
                Some("en_US.utf8"),
                Some("template0"),
            ],
        ));
        assert_eq!(
            s.sql,
            "CREATE DATABASE \"x\" OWNER \"r\" ENCODING 'UTF8' LC_COLLATE 'en_US.utf8' \
             LC_CTYPE 'en_US.utf8' TEMPLATE \"template0\""
        );
        assert!(!s.transactional && !s.data_loss);
        assert_eq!(s.explain_key, explain::PG_CREATE_DATABASE);
        assert_eq!(s.params["database"], "x");
        assert_eq!(one(&create("x", [None; 4])).sql, "CREATE DATABASE \"x\"");
        // Quotes, backticks, semicolons and Vietnamese text stay inside one
        // identifier or one literal.
        let s = one(&create(
            "q'\"`;Việt",
            [Some("a\"b"), None, Some("x'; DROP DATABASE y; --"), None],
        ));
        assert_eq!(
            s.sql,
            "CREATE DATABASE \"q'\"\"`;Việt\" OWNER \"a\"\"b\" \
             LC_COLLATE 'x''; DROP DATABASE y; --' LC_CTYPE 'x''; DROP DATABASE y; --'"
        );
    }

    #[test]
    fn pg_drop_database_and_alter_database() {
        let s = one(&ObjectOp::DropDatabase {
            name: "a\"b".into(),
        });
        assert_eq!(s.sql, "DROP DATABASE \"a\"\"b\"");
        assert!(s.data_loss && !s.transactional);
        assert_eq!(s.explain_key, explain::PG_DROP_DATABASE);
        let alter = ObjectOp::AlterDatabase {
            name: "shop".into(),
            charset: "UTF8".into(),
            collation: None,
        };
        assert_eq!(code(&alter), codes::DB_NOT_IMPLEMENTED);
    }

    #[test]
    fn pg_drop_schema_cascade_is_data_loss() {
        let drop = |cascade| ObjectOp::DropSchema {
            database: "shop".into(),
            name: "s;x".into(),
            cascade,
        };
        let s = one(&drop(true));
        assert_eq!(s.sql, "DROP SCHEMA \"s;x\" CASCADE");
        assert!(s.data_loss && s.transactional);
        assert_eq!(s.explain_key, explain::PG_DROP_SCHEMA_CASCADE);
        assert_eq!(s.params["schema"], "s;x");
        // Without CASCADE the server refuses a schema that holds anything.
        let s = one(&drop(false));
        assert_eq!(s.sql, "DROP SCHEMA \"s;x\"");
        assert!(!s.data_loss);
        assert_eq!(s.explain_key, explain::PG_DROP_SCHEMA);
        let s = one(&ObjectOp::CreateSchema {
            database: "shop".into(),
            name: "Việt".into(),
        });
        assert_eq!(s.sql, "CREATE SCHEMA \"Việt\"");
        assert!(s.transactional && !s.data_loss);
        assert_eq!(s.explain_key, explain::PG_CREATE_SCHEMA);
    }

    #[test]
    fn drop_object_renders_per_kind() {
        let cases = [
            (
                ObjectKind::Table,
                "DROP TABLE \"s\".\"or\"\"ders\"",
                explain::PG_DROP_TABLE,
            ),
            (
                ObjectKind::View,
                "DROP VIEW \"s\".\"or\"\"ders\"",
                explain::PG_DROP_VIEW,
            ),
            (
                ObjectKind::Function,
                "DROP FUNCTION \"s\".\"or\"\"ders\"",
                explain::PG_DROP_FUNCTION,
            ),
            (
                ObjectKind::Procedure,
                "DROP PROCEDURE \"s\".\"or\"\"ders\"",
                explain::PG_DROP_PROCEDURE,
            ),
        ];
        for (kind, sql, key) in cases {
            let s = one(&object(kind, "s", "or\"ders", None));
            assert_eq!((s.sql.as_str(), s.explain_key.as_str()), (sql, key));
            assert!(s.transactional);
            assert_eq!(s.data_loss, kind == ObjectKind::Table, "{kind:?}");
            let name = if kind == ObjectKind::Table {
                "table"
            } else {
                "name"
            };
            assert_eq!(s.params[name], "or\"ders");
        }
        let s = one(&object(ObjectKind::Trigger, "s", "t`g", Some("or;ders")));
        assert_eq!(s.sql, "DROP TRIGGER \"t`g\" ON \"s\".\"or;ders\"");
        assert_eq!(s.explain_key, explain::PG_DROP_TRIGGER);
        assert_eq!(
            (s.params["name"].as_str(), s.params["table"].as_str()),
            ("t`g", "or;ders")
        );
        // A trigger without its table is a caller bug.
        assert_eq!(
            code(&object(ObjectKind::Trigger, "s", "tg", None)),
            codes::APP_INTERNAL
        );
        for kind in [
            ObjectKind::Index,
            ObjectKind::Sequence,
            ObjectKind::Database,
        ] {
            assert_eq!(
                code(&object(kind, "s", "x", None)),
                codes::DB_NOT_IMPLEMENTED
            );
        }
    }

    #[test]
    fn rename_table_in_its_schema() {
        let s = one(&ObjectOp::RenameTable {
            table: TableRef {
                database: "shop".into(),
                schema: Some("s".into()),
                name: "a".into(),
            },
            new_name: "b\"c".into(),
        });
        assert_eq!(s.sql, "ALTER TABLE \"s\".\"a\" RENAME TO \"b\"\"c\"");
        assert_eq!(s.explain_key, explain::PG_RENAME_TABLE);
        assert_eq!(
            (s.params["from"].as_str(), s.params["table"].as_str()),
            ("a", "b\"c")
        );
    }

    #[test]
    fn new_names_over_63_bytes_are_refused() {
        // 21 three-byte letters are 63 bytes and fit; one more byte does not.
        let fits = "ệ".repeat(21);
        assert_eq!(fits.len(), 63);
        let long = format!("{fits}a");
        one(&create(&fits, [None; 4]));
        let e = render(&create(&long, [None; 4])).unwrap_err();
        assert_eq!(e.code, codes::DDL_NAME_TOO_LONG);
        assert_eq!(
            (e.params["name"].as_str(), e.params["max"].as_str()),
            (long.as_str(), "63")
        );
        let schema = |name: &str| ObjectOp::CreateSchema {
            database: "shop".into(),
            name: name.into(),
        };
        one(&schema(&fits));
        assert_eq!(code(&schema(&long)), codes::DDL_NAME_TOO_LONG);
        let rename = |new_name: &str| ObjectOp::RenameTable {
            table: TableRef {
                database: "shop".into(),
                schema: Some("s".into()),
                name: "a".into(),
            },
            new_name: new_name.into(),
        };
        one(&rename(&fits));
        assert_eq!(code(&rename(&long)), codes::DDL_NAME_TOO_LONG);
    }

    #[test]
    fn system_databases_and_schemas_are_refused() {
        for name in ["template0", "template1"] {
            let e = render(&ObjectOp::DropDatabase { name: name.into() }).unwrap_err();
            assert_eq!(e.code, codes::DDL_SYSTEM_OBJECT);
            assert_eq!(e.params["name"], name);
        }
        for schema in [
            "pg_catalog",
            "information_schema",
            "pg_toast",
            "pg_toast_temp_1",
        ] {
            let drop = ObjectOp::DropSchema {
                database: "shop".into(),
                name: schema.into(),
                cascade: false,
            };
            assert_eq!(code(&drop), codes::DDL_SYSTEM_OBJECT, "{schema}");
            assert_eq!(
                code(&object(ObjectKind::Table, schema, "t", None)),
                codes::DDL_SYSTEM_OBJECT
            );
            let rename = ObjectOp::RenameTable {
                table: TableRef {
                    database: "shop".into(),
                    schema: Some(schema.into()),
                    name: "t".into(),
                },
                new_name: "u".into(),
            };
            assert_eq!(code(&rename), codes::DDL_SYSTEM_OBJECT);
        }
        one(&ObjectOp::DropDatabase {
            name: "template_app".into(),
        });
        one(&ObjectOp::DropSchema {
            database: "shop".into(),
            name: "public".into(),
            cascade: false,
        });
    }
}
