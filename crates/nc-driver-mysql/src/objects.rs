//! Database and object operations outside the table designer: create,
//! alter and drop a database, drop a table, view, routine or trigger, and
//! rename a table. MySQL has no schemas, so schema operations are
//! `db.not_implemented`.
//!
//! Names go through [`MySqlDialect::quote_ident`]; a charset or collation is
//! written as a plain word when it is one and quoted otherwise (the engine
//! has already checked it against [`database_options`](crate::introspect)).
//! Dropping or changing a system database (`mysql`, `information_schema`,
//! `performance_schema`, `sys`), or an object in one, is
//! `ddl.system_object`.
//!
//! `RENAME TABLE` leaves views, triggers and routines that name the table
//! by text pointing at the old name; its explanation says so.

use std::collections::BTreeMap;

use nc_core::ddl::{CharsetInfo, DdlStatement, Impact, ObjectOp, explain};
use nc_core::{NcError, NcResult, ObjectKind, SqlDialect, TableRef, codes};

use crate::ddl::word;
use crate::dialect::MySqlDialect;

/// Every collation with its charset, for [`charsets`]. MariaDB 10.10+ lists
/// collations without a charset too (UCA 14.0.0 families): left out.
pub(crate) const COLLATIONS_SQL: &str = "SELECT CHARACTER_SET_NAME, COLLATION_NAME, IS_DEFAULT FROM information_schema.COLLATIONS \
     WHERE CHARACTER_SET_NAME IS NOT NULL ORDER BY CHARACTER_SET_NAME, COLLATION_NAME";
pub(crate) const SERVER_CHARSET_SQL: &str = "SELECT @@character_set_server, @@collation_server";

const SYSTEM_DATABASES: [&str; 4] = ["mysql", "information_schema", "performance_schema", "sys"];

/// The one statement of `op` (see the module docs).
pub(crate) fn render(op: &ObjectOp) -> NcResult<Vec<DdlStatement>> {
    let d = MySqlDialect;
    let statement =
        |sql: String, key: &str| DdlStatement::new(sql, Impact::Instant, key).non_transactional();
    let s = match op {
        ObjectOp::CreateDatabase {
            name,
            charset,
            collation,
            ..
        } => statement(
            format!(
                "CREATE DATABASE {}{}",
                d.quote_ident(name),
                charset_clause(charset.as_deref(), collation.as_deref())
            ),
            explain::MYSQL_CREATE_DATABASE,
        )
        .param("database", name),
        ObjectOp::AlterDatabase {
            name,
            charset,
            collation,
        } => {
            not_system(name)?;
            statement(
                format!(
                    "ALTER DATABASE {}{}",
                    d.quote_ident(name),
                    charset_clause(Some(charset), collation.as_deref())
                ),
                explain::MYSQL_ALTER_DATABASE,
            )
            .param("database", name)
            .param("charset", charset)
        }
        ObjectOp::DropDatabase { name } => {
            not_system(name)?;
            statement(
                format!("DROP DATABASE {}", d.quote_ident(name)),
                explain::MYSQL_DROP_DATABASE,
            )
            .data_loss()
            .param("database", name)
        }
        ObjectOp::DropObject { object } => {
            not_system(&object.database)?;
            let (kind, key) = match object.kind {
                ObjectKind::Table => ("TABLE", explain::MYSQL_DROP_TABLE),
                ObjectKind::View => ("VIEW", explain::MYSQL_DROP_VIEW),
                ObjectKind::Procedure => ("PROCEDURE", explain::MYSQL_DROP_PROCEDURE),
                ObjectKind::Function => ("FUNCTION", explain::MYSQL_DROP_FUNCTION),
                ObjectKind::Trigger => ("TRIGGER", explain::MYSQL_DROP_TRIGGER),
                _ => return Err(not_implemented()),
            };
            let target = TableRef {
                database: object.database.clone(),
                schema: None,
                name: object.name.clone(),
            };
            let s = statement(format!("DROP {kind} {}", d.qualified(&target)), key);
            if object.kind == ObjectKind::Table {
                s.data_loss().param("table", &object.name)
            } else {
                s.param("name", &object.name)
            }
        }
        ObjectOp::RenameTable { table, new_name } => {
            not_system(&table.database)?;
            let target = TableRef {
                name: new_name.clone(),
                ..table.clone()
            };
            statement(
                format!(
                    "RENAME TABLE {} TO {}",
                    d.qualified(table),
                    d.qualified(&target)
                ),
                explain::MYSQL_RENAME_TABLE,
            )
            .param("from", &table.name)
            .param("table", new_name)
        }
        ObjectOp::CreateSchema { .. } | ObjectOp::DropSchema { .. } => {
            return Err(not_implemented());
        }
    };
    Ok(vec![s])
}

/// ` CHARACTER SET c COLLATE l`, each part when given.
fn charset_clause(charset: Option<&str>, collation: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(c) = charset {
        out.push_str(&format!(" CHARACTER SET {}", word(c)));
    }
    if let Some(c) = collation {
        out.push_str(&format!(" COLLATE {}", word(c)));
    }
    out
}

/// `ddl.system_object` for a system database (names compared without case,
/// as `information_schema` is).
fn not_system(database: &str) -> NcResult<()> {
    if SYSTEM_DATABASES
        .iter()
        .any(|s| s.eq_ignore_ascii_case(database))
    {
        return Err(NcError::new(codes::DDL_SYSTEM_OBJECT).with_param("name", database));
    }
    Ok(())
}

fn not_implemented() -> NcError {
    NcError::new(codes::DB_NOT_IMPLEMENTED).with_param("what", "render_object_op")
}

/// Groups `(charset, collation, is_default)` rows by charset, in name order.
/// A charset without a default collation row takes its first.
pub(crate) fn charsets(rows: impl IntoIterator<Item = (String, String, bool)>) -> Vec<CharsetInfo> {
    let mut sets: BTreeMap<String, CharsetInfo> = BTreeMap::new();
    for (charset, collation, is_default) in rows {
        let set = sets.entry(charset.clone()).or_insert_with(|| CharsetInfo {
            name: charset,
            default_collation: String::new(),
            collations: Vec::new(),
        });
        if is_default || set.default_collation.is_empty() {
            set.default_collation = collation.clone();
        }
        set.collations.push(collation);
    }
    sets.into_values().collect()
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
        assert!(!s.transactional && !s.requires_lock);
        s
    }

    fn create(name: &str, charset: Option<&str>, collation: Option<&str>) -> ObjectOp {
        ObjectOp::CreateDatabase {
            name: name.into(),
            charset: charset.map(str::to_owned),
            collation: collation.map(str::to_owned),
            owner: None,
            encoding: None,
            locale: None,
            template: None,
        }
    }

    fn object(kind: ObjectKind, database: &str, name: &str) -> ObjectOp {
        ObjectOp::DropObject {
            object: ObjectRef {
                kind,
                database: database.into(),
                schema: None,
                name: name.into(),
                parent: Some("orders".into()),
            },
        }
    }

    fn code(op: &ObjectOp) -> String {
        render(op).unwrap_err().code
    }

    #[test]
    fn mysql_create_database_with_charset_and_collation() {
        let s = one(&create("x", Some("utf8mb4"), Some("utf8mb4_unicode_ci")));
        assert_eq!(
            s.sql,
            "CREATE DATABASE `x` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
        );
        assert_eq!(s.explain_key, explain::MYSQL_CREATE_DATABASE);
        assert_eq!(s.params["database"], "x");
        assert!(!s.data_loss);
        assert_eq!(one(&create("x", None, None)).sql, "CREATE DATABASE `x`");
        assert_eq!(
            one(&create("x", None, Some("latin1_bin"))).sql,
            "CREATE DATABASE `x` COLLATE latin1_bin"
        );
        // Quotes, backticks, semicolons and Vietnamese text stay inside one
        // identifier; a charset that is no plain word is quoted.
        let s = one(&create(
            "q'\"`;Việt",
            Some("utf8mb4`; DROP DATABASE x; --"),
            None,
        ));
        assert_eq!(
            s.sql,
            "CREATE DATABASE `q'\"``;Việt` CHARACTER SET `utf8mb4``; DROP DATABASE x; --`"
        );
    }

    #[test]
    fn mysql_alter_and_drop_database() {
        let alter = |collation: Option<&str>| ObjectOp::AlterDatabase {
            name: "shop".into(),
            charset: "latin1".into(),
            collation: collation.map(str::to_owned),
        };
        let s = one(&alter(Some("latin1_swedish_ci")));
        assert_eq!(
            s.sql,
            "ALTER DATABASE `shop` CHARACTER SET latin1 COLLATE latin1_swedish_ci"
        );
        assert_eq!(s.explain_key, explain::MYSQL_ALTER_DATABASE);
        assert_eq!(
            (s.params["database"].as_str(), s.params["charset"].as_str()),
            ("shop", "latin1")
        );
        assert_eq!(
            one(&alter(None)).sql,
            "ALTER DATABASE `shop` CHARACTER SET latin1"
        );
        let s = one(&ObjectOp::DropDatabase { name: "a`b".into() });
        assert_eq!(s.sql, "DROP DATABASE `a``b`");
        assert!(s.data_loss);
        assert_eq!(s.explain_key, explain::MYSQL_DROP_DATABASE);
        assert_eq!(s.params["database"], "a`b");
    }

    #[test]
    fn drop_object_renders_per_kind() {
        let cases = [
            (
                ObjectKind::Table,
                "DROP TABLE `shop`.`or``ders`",
                explain::MYSQL_DROP_TABLE,
            ),
            (
                ObjectKind::View,
                "DROP VIEW `shop`.`or``ders`",
                explain::MYSQL_DROP_VIEW,
            ),
            (
                ObjectKind::Procedure,
                "DROP PROCEDURE `shop`.`or``ders`",
                explain::MYSQL_DROP_PROCEDURE,
            ),
            (
                ObjectKind::Function,
                "DROP FUNCTION `shop`.`or``ders`",
                explain::MYSQL_DROP_FUNCTION,
            ),
            (
                ObjectKind::Trigger,
                "DROP TRIGGER `shop`.`or``ders`",
                explain::MYSQL_DROP_TRIGGER,
            ),
        ];
        for (kind, sql, key) in cases {
            let s = one(&object(kind, "shop", "or`ders"));
            assert_eq!((s.sql.as_str(), s.explain_key.as_str()), (sql, key));
            // Only a table holds rows.
            assert_eq!(s.data_loss, kind == ObjectKind::Table, "{kind:?}");
            let name = if kind == ObjectKind::Table {
                "table"
            } else {
                "name"
            };
            assert_eq!(s.params[name], "or`ders");
        }
        for kind in [ObjectKind::Index, ObjectKind::Sequence, ObjectKind::Schema] {
            assert_eq!(code(&object(kind, "shop", "x")), codes::DB_NOT_IMPLEMENTED);
        }
    }

    #[test]
    fn rename_table_keeps_the_database() {
        let table = TableRef {
            database: "shop".into(),
            schema: None,
            name: "a".into(),
        };
        let s = one(&ObjectOp::RenameTable {
            table,
            new_name: "b;`c".into(),
        });
        assert_eq!(s.sql, "RENAME TABLE `shop`.`a` TO `shop`.`b;``c`");
        assert_eq!(s.explain_key, explain::MYSQL_RENAME_TABLE);
        assert_eq!(
            (s.params["from"].as_str(), s.params["table"].as_str()),
            ("a", "b;`c")
        );
    }

    #[test]
    fn system_databases_and_schemas_are_refused() {
        for name in ["mysql", "information_schema", "PERFORMANCE_SCHEMA", "sys"] {
            let e = render(&ObjectOp::DropDatabase { name: name.into() }).unwrap_err();
            assert_eq!(e.code, codes::DDL_SYSTEM_OBJECT, "{name}");
            assert_eq!(e.params["name"], name);
            let alter = ObjectOp::AlterDatabase {
                name: name.into(),
                charset: "utf8mb4".into(),
                collation: None,
            };
            assert_eq!(code(&alter), codes::DDL_SYSTEM_OBJECT);
            assert_eq!(
                code(&object(ObjectKind::Table, name, "user")),
                codes::DDL_SYSTEM_OBJECT
            );
            let rename = ObjectOp::RenameTable {
                table: TableRef {
                    database: name.into(),
                    schema: None,
                    name: "user".into(),
                },
                new_name: "u".into(),
            };
            assert_eq!(code(&rename), codes::DDL_SYSTEM_OBJECT);
        }
        // Not a system database, only a similar name.
        one(&ObjectOp::DropDatabase {
            name: "mysql_app".into(),
        });
        let schema = ObjectOp::CreateSchema {
            database: "shop".into(),
            name: "s".into(),
        };
        assert_eq!(code(&schema), codes::DB_NOT_IMPLEMENTED);
        let drop_schema = ObjectOp::DropSchema {
            database: "shop".into(),
            name: "s".into(),
            cascade: true,
        };
        assert_eq!(code(&drop_schema), codes::DB_NOT_IMPLEMENTED);
    }

    #[test]
    fn charsets_group_collations_with_their_default() {
        let row = |c: &str, l: &str, d: bool| (c.to_owned(), l.to_owned(), d);
        let got = charsets([
            row("latin1", "latin1_bin", false),
            row("latin1", "latin1_swedish_ci", true),
            row("utf8mb4", "utf8mb4_0900_ai_ci", true),
            row("utf8mb4", "utf8mb4_unicode_ci", false),
        ]);
        assert_eq!(
            got,
            [
                CharsetInfo {
                    name: "latin1".into(),
                    default_collation: "latin1_swedish_ci".into(),
                    collations: vec!["latin1_bin".into(), "latin1_swedish_ci".into()],
                },
                CharsetInfo {
                    name: "utf8mb4".into(),
                    default_collation: "utf8mb4_0900_ai_ci".into(),
                    collations: vec!["utf8mb4_0900_ai_ci".into(), "utf8mb4_unicode_ci".into()],
                },
            ]
        );
    }
}
