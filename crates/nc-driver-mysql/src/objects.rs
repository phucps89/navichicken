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
//! `ddl.system_object`. The renderer compares `mysql` and `sys` exactly;
//! another spelling (`MySQL`) is the system database only on a server that
//! ignores case, which [`crate::connect`]'s `check_object_op` asks the
//! server about. A new name over 64 characters is `ddl.name_too_long`.
//!
//! `RENAME TABLE` leaves views, triggers and routines that name the table
//! by text pointing at the old name; its explanation says so.

use std::collections::BTreeMap;

use nc_core::ddl::{CharsetInfo, DdlStatement, Impact, ObjectHeader, ObjectOp, explain};
use nc_core::sql::lexer::{Token, TokenKind, tokenize};
use nc_core::{NcError, NcResult, ObjectKind, SqlDialect, SqlFlavor, TableRef, codes};

use crate::ddl::word;
use crate::dialect::MySqlDialect;

/// Every collation with its charset, for [`charsets`]. MariaDB 10.10+ lists
/// collations without a charset too (UCA 14.0.0 families): left out.
pub(crate) const COLLATIONS_SQL: &str = "SELECT CHARACTER_SET_NAME, COLLATION_NAME, IS_DEFAULT FROM information_schema.COLLATIONS \
     WHERE CHARACTER_SET_NAME IS NOT NULL ORDER BY CHARACTER_SET_NAME, COLLATION_NAME";
pub(crate) const SERVER_CHARSET_SQL: &str = "SELECT @@character_set_server, @@collation_server";

/// Longest database or table name, in characters.
const MAX_NAME_CHARS: usize = 64;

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
        } => {
            fits(name)?;
            statement(
                format!(
                    "CREATE DATABASE {}{}",
                    d.quote_ident(name),
                    charset_clause(charset.as_deref(), collation.as_deref())
                ),
                explain::MYSQL_CREATE_DATABASE,
            )
            .param("database", name)
        }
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
            fits(new_name)?;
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

/// `ddl.system_object` for a system database, as the renderer knows it
/// without asking the server (see the module docs).
fn not_system(database: &str) -> NcResult<()> {
    if is_system_database(database, false) {
        return Err(system(database));
    }
    Ok(())
}

/// Whether `database` is a system database: `information_schema` and
/// `performance_schema` in any case (the server treats them so), `mysql`
/// and `sys` in any case only when the server ignores the case of names
/// (`lower_case_table_names` 1 or 2).
pub(crate) fn is_system_database(database: &str, ignore_case: bool) -> bool {
    let any_case = ["information_schema", "performance_schema"];
    any_case.iter().any(|s| s.eq_ignore_ascii_case(database))
        || ["mysql", "sys"]
            .iter()
            .any(|s| *s == database || (ignore_case && s.eq_ignore_ascii_case(database)))
}

/// The databases `op` drops, changes or works in.
pub(crate) fn databases_of(op: &ObjectOp) -> Vec<&str> {
    match op {
        ObjectOp::AlterDatabase { name, .. } | ObjectOp::DropDatabase { name } => vec![name],
        ObjectOp::DropObject { object } => vec![&object.database],
        ObjectOp::RenameTable { table, .. } => vec![&table.database],
        ObjectOp::CreateDatabase { .. }
        | ObjectOp::CreateSchema { .. }
        | ObjectOp::DropSchema { .. } => Vec::new(),
    }
}

pub(crate) fn system(name: &str) -> NcError {
    NcError::new(codes::DDL_SYSTEM_OBJECT).with_param("name", name)
}

/// `ddl.name_too_long` for a new name the server would refuse.
fn fits(name: &str) -> NcResult<()> {
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(NcError::new(codes::DDL_NAME_TOO_LONG)
            .with_param("name", name)
            .with_param("max", MAX_NAME_CHARS));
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

/// The `CREATE ..` header of a view, routine or trigger (see
/// [`SqlDialect::object_header`]):
///
/// `CREATE [OR REPLACE] [ALGORITHM = ..] [DEFINER = user] [SQL SECURITY ..]
/// VIEW|PROCEDURE|FUNCTION|TRIGGER [IF NOT EXISTS] name`, the name followed
/// by `(` or `AS` (a view), `(` (a routine), or `BEFORE|AFTER
/// INSERT|UPDATE|DELETE ON table FOR` (a trigger, which takes its table's
/// database unless its name has one; two different ones are refused).
/// `ALGORITHM` and `SQL SECURITY` belong to views only.
///
/// A name is one or two parts (`db.name`), each a plain word, a
/// `` `..` `` identifier or a `".."` one (`ANSI_QUOTES`; without it the
/// server refuses the statement). The user is `CURRENT_USER[()]` or
/// `user[@host]`, as written. The session's `sql_mode` is not known here,
/// so a string or `".."` name with a backslash, which reads differently
/// under `NO_BACKSLASH_ESCAPES` or `ANSI_QUOTES`, is refused, as are
/// executable comments (`/*! .. */`, the server runs them) and anything
/// else this grammar does not cover: `ddl.object_header_unrecognized`.
pub(crate) fn header(stmt: &str) -> NcResult<ObjectHeader> {
    read_header(stmt).ok_or_else(|| NcError::new(codes::DDL_OBJECT_HEADER_UNRECOGNIZED))
}

/// The statement's tokens the server reads (no whitespace or comments;
/// executable comments stay and match nothing).
struct Cursor<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.at).copied()
    }

    fn bump(&mut self) -> Option<Token> {
        let t = self.peek()?;
        self.at += 1;
        Some(t)
    }

    /// Whether the next token is one of `words` (keywords, any case) or
    /// `puncts`.
    fn next_is(&self, words: &[&str], puncts: &[&str]) -> bool {
        self.peek().is_some_and(|t| {
            let text = t.text(self.src);
            (t.kind == TokenKind::Word && words.iter().any(|w| text.eq_ignore_ascii_case(w)))
                || (t.kind == TokenKind::Punct && puncts.contains(&text))
        })
    }

    /// Consumes the next token when [`Self::next_is`].
    fn eat_any(&mut self, words: &[&str], puncts: &[&str]) -> bool {
        let hit = self.next_is(words, puncts);
        self.at += usize::from(hit);
        hit
    }

    fn eat(&mut self, kw: &str) -> bool {
        self.eat_any(&[kw], &[])
    }

    /// A one- or two-part name and the byte range it spans.
    fn name(&mut self) -> Option<(Option<String>, String, (usize, usize))> {
        let first = self.bump()?;
        let mut name = quoted_name(self.src, first)?;
        let mut end = first.end;
        let mut schema = None;
        if self.eat_any(&[], &["."]) {
            let second = self.bump()?;
            schema = Some(std::mem::replace(&mut name, quoted_name(self.src, second)?));
            end = second.end;
        }
        Some((schema, name, (first.start, end)))
    }

    /// `CURRENT_USER[()]` or `user[@host]`, as written.
    fn definer(&mut self) -> Option<String> {
        let start = self.peek()?.start;
        if self.eat("current_user") {
            if self.eat_any(&[], &["("]) && !self.eat_any(&[], &[")"]) {
                return None;
            }
        } else {
            user_part(self.src, self.bump()?)?;
            if self.eat_any(&[], &["@"]) {
                let host = self.bump()?;
                if host.kind != TokenKind::Number {
                    user_part(self.src, host)?;
                }
            }
        }
        let end = self.tokens[self.at - 1].end;
        Some(self.src[start..end].to_owned())
    }
}

/// A name part: a word, `` `..` `` or `".."` (no backslash).
fn quoted_name(src: &str, t: Token) -> Option<String> {
    let text = t.text(src);
    let name = match t.kind {
        TokenKind::Word => text.to_owned(),
        TokenKind::QuotedIdent => unquote(text, '`')?,
        TokenKind::StringLit if text.starts_with('"') && !text.contains('\\') => {
            unquote(text, '"')?
        }
        _ => return None,
    };
    (!name.is_empty()).then_some(name)
}

/// A user or host: a word, a quoted name or a string without a backslash.
fn user_part(src: &str, t: Token) -> Option<()> {
    let text = t.text(src);
    match t.kind {
        TokenKind::Word => Some(()),
        TokenKind::QuotedIdent => unquote(text, '`').map(drop),
        TokenKind::StringLit if !text.contains('\\') => {
            let q = text.chars().next()?;
            unquote(text, q).map(drop)
        }
        _ => None,
    }
}

/// The content of a terminated `q..q` run, `qq` read as `q`.
fn unquote(text: &str, q: char) -> Option<String> {
    let mut chars = text.strip_prefix(q)?.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c != q {
            out.push(c);
        } else if chars.clone().next() == Some(q) {
            chars.next();
            out.push(q);
        } else {
            return chars.next().is_none().then_some(out);
        }
    }
    None
}

fn read_header(stmt: &str) -> Option<ObjectHeader> {
    let mut c = Cursor {
        src: stmt,
        tokens: tokenize(stmt, SqlFlavor::MySql)
            .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
            .collect(),
        at: 0,
    };
    if !c.eat("create") {
        return None;
    }
    let or_replace = c.eat("or");
    if or_replace && !c.eat("replace") {
        return None;
    }
    let algorithm = c.eat("algorithm");
    if algorithm
        && !(c.eat_any(&[], &["="]) && c.eat_any(&["undefined", "merge", "temptable"], &[]))
    {
        return None;
    }
    let definer = if c.eat("definer") {
        if !c.eat_any(&[], &["="]) {
            return None;
        }
        Some(c.definer()?)
    } else {
        None
    };
    let security = c.eat("sql");
    if security && !(c.eat("security") && c.eat_any(&["definer", "invoker"], &[])) {
        return None;
    }
    let kind = match c
        .bump()
        .map(|t| (t.kind, t.text(stmt).to_ascii_lowercase()))
    {
        Some((TokenKind::Word, w)) => match w.as_str() {
            "view" => ObjectKind::View,
            "procedure" => ObjectKind::Procedure,
            "function" => ObjectKind::Function,
            "trigger" => ObjectKind::Trigger,
            _ => return None,
        },
        _ => return None,
    };
    if (algorithm || security) && kind != ObjectKind::View {
        return None;
    }
    if c.eat("if") && !(c.eat("not") && c.eat("exists")) {
        return None;
    }
    let (mut schema, name, name_span) = c.name()?;
    let mut table = None;
    let follows = match kind {
        ObjectKind::View => c.next_is(&["as"], &["("]),
        ObjectKind::Trigger => {
            let timed = c.eat_any(&["before", "after"], &[])
                && c.eat_any(&["insert", "update", "delete"], &[])
                && c.eat("on");
            if !timed {
                return None;
            }
            let (table_schema, t, _) = c.name()?;
            match (&schema, table_schema) {
                (Some(a), Some(b)) if *a != b => return None,
                (None, b) => schema = b,
                _ => {}
            }
            table = Some(t);
            c.next_is(&["for"], &[])
        }
        _ => c.next_is(&[], &["("]),
    };
    follows.then_some(ObjectHeader {
        kind,
        schema,
        name,
        signature: None,
        definer,
        or_replace,
        name_span,
        table,
    })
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
                signature: None,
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
        for name in [
            "mysql",
            "information_schema",
            "PERFORMANCE_SCHEMA",
            "Information_Schema",
            "sys",
        ] {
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
        // Not a system database, only a similar name; `MySQL` is one only
        // where the server ignores case (`check_object_op` asks).
        for name in ["mysql_app", "MySQL", "SYS"] {
            one(&ObjectOp::DropDatabase { name: name.into() });
        }
        assert!(is_system_database("MySQL", true) && is_system_database("Sys", true));
        assert!(!is_system_database("MySQL", false) && !is_system_database("SYS", false));
        assert!(is_system_database("INFORMATION_SCHEMA", false));
        assert!(!is_system_database("shop", true));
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
    fn new_names_over_64_characters_are_refused() {
        // 64 Vietnamese characters (more than 64 bytes) fit; 65 do not.
        let fits = "ệ".repeat(64);
        one(&create(&fits, None, None));
        let long = "ệ".repeat(65);
        let e = render(&create(&long, None, None)).unwrap_err();
        assert_eq!(e.code, codes::DDL_NAME_TOO_LONG);
        assert_eq!(
            (e.params["name"].as_str(), e.params["max"].as_str()),
            (long.as_str(), "64")
        );
        let rename = |new_name: &str| ObjectOp::RenameTable {
            table: TableRef {
                database: "shop".into(),
                schema: None,
                name: "a".into(),
            },
            new_name: new_name.into(),
        };
        one(&rename(&fits));
        assert_eq!(code(&rename(&long)), codes::DDL_NAME_TOO_LONG);
    }

    #[test]
    fn databases_of_names_what_an_op_touches() {
        assert_eq!(
            databases_of(&ObjectOp::DropDatabase {
                name: "MySQL".into()
            }),
            ["MySQL"]
        );
        assert_eq!(databases_of(&object(ObjectKind::View, "Sys", "v")), ["Sys"]);
        assert!(databases_of(&create("x", None, None)).is_empty());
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

    fn header_of(stmt: &str) -> ObjectHeader {
        MySqlDialect
            .object_header(stmt)
            .unwrap_or_else(|e| panic!("{stmt}: {e:?}"))
    }

    fn name_text(stmt: &str) -> &str {
        let (start, end) = header_of(stmt).name_span;
        &stmt[start..end]
    }

    #[test]
    fn header_parses_quoted_and_qualified_names() {
        let stmt = "CREATE DEFINER=`root`@`%` PROCEDURE `shop`.`do it`()";
        assert_eq!(
            header_of(stmt),
            ObjectHeader {
                kind: ObjectKind::Procedure,
                schema: Some("shop".into()),
                name: "do it".into(),
                signature: None,
                definer: Some("`root`@`%`".into()),
                or_replace: false,
                name_span: (36, 50),
                table: None,
            }
        );
        assert_eq!(name_text(stmt), "`shop`.`do it`");
        // Doubled backticks; double-quoted names (ANSI_QUOTES) with doubled
        // quotes; names are kept as written.
        let stmt = "CREATE VIEW \"a\"\"b\" . `c``d` AS SELECT 1";
        let h = header_of(stmt);
        assert_eq!(
            (h.schema.as_deref(), h.name.as_str()),
            (Some("a\"b"), "c`d")
        );
        assert_eq!(name_text(stmt), "\"a\"\"b\" . `c``d`");
        // Vietnamese names: spans stay on char boundaries.
        let stmt = "CREATE FUNCTION Cửa_hàng.`Tên hàm`(a INT) RETURNS INT RETURN a";
        let h = header_of(stmt);
        assert_eq!(h.kind, ObjectKind::Function);
        assert_eq!(
            (h.schema.as_deref(), h.name.as_str()),
            (Some("Cửa_hàng"), "Tên hàm")
        );
        assert_eq!(name_text(stmt), "Cửa_hàng.`Tên hàm`");
        assert_eq!(h.signature, None);
        let h = header_of("CREATE PROCEDURE IF NOT EXISTS p$1 () BEGIN END");
        assert_eq!((h.schema, h.name.as_str()), (None, "p$1"));
    }

    #[test]
    fn header_skips_comments_and_or_replace() {
        let h = header_of("/* x */ CREATE OR REPLACE VIEW v AS SELECT 1");
        assert!(h.or_replace);
        assert_eq!((h.kind, h.name.as_str()), (ObjectKind::View, "v"));
        assert!(!header_of("CREATE VIEW v AS SELECT 1").or_replace);
        let stmt = "# CREATE VIEW no\n-- CREATE VIEW no\n/* CREATE VIEW no */ CREATE /* x */ OR \
                    REPLACE ALGORITHM = MERGE DEFINER = CURRENT_USER() SQL SECURITY INVOKER \
                    VIEW `v` (a) AS SELECT 1";
        let h = header_of(stmt);
        assert!(h.or_replace);
        assert_eq!(h.definer.as_deref(), Some("CURRENT_USER()"));
        assert_eq!(name_text(stmt), "`v`");
        // What SHOW CREATE VIEW prints.
        let h = header_of(
            "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`localhost` SQL SECURITY DEFINER \
             VIEW `shop`.`v` AS select 1 AS `1`",
        );
        assert_eq!(h.definer.as_deref(), Some("`root`@`localhost`"));
        assert_eq!((h.schema.as_deref(), h.name.as_str()), (Some("shop"), "v"));
        for (definer, stmt) in [
            (
                "'app'@'10.0.%'",
                "CREATE DEFINER='app'@'10.0.%' FUNCTION f() RETURNS INT RETURN 1",
            ),
            (
                "root@localhost",
                "CREATE DEFINER = root@localhost PROCEDURE p() BEGIN END",
            ),
            (
                "\"u\"@127.0.0.1",
                "CREATE DEFINER=\"u\"@127.0.0.1 PROCEDURE p() BEGIN END",
            ),
            (
                "CURRENT_USER",
                "CREATE DEFINER=CURRENT_USER TRIGGER t AFTER DELETE ON o FOR EACH ROW SET @a = 1",
            ),
        ] {
            assert_eq!(header_of(stmt).definer.as_deref(), Some(definer), "{stmt}");
        }
    }

    #[test]
    fn mysql_header_reads_trigger_table() {
        let stmt = "CREATE DEFINER=`root`@`%` TRIGGER `trg` BEFORE INSERT ON `shop`.`orders` \
                    FOR EACH ROW SET NEW.a = 1";
        let h = header_of(stmt);
        assert_eq!(h.kind, ObjectKind::Trigger);
        assert_eq!(h.name, "trg");
        assert_eq!(name_text(stmt), "`trg`");
        assert_eq!(
            (h.schema.as_deref(), h.table.as_deref()),
            (Some("shop"), Some("orders"))
        );
        let h = header_of("CREATE TRIGGER db.trg AFTER UPDATE ON t FOR EACH ROW SET @a = 1");
        assert_eq!(
            (h.schema.as_deref(), h.table.as_deref()),
            (Some("db"), Some("t"))
        );
        let h = header_of("CREATE TRIGGER db.trg AFTER UPDATE ON db.t FOR EACH ROW SET @a = 1");
        assert_eq!(
            (h.schema.as_deref(), h.table.as_deref()),
            (Some("db"), Some("t"))
        );
        let h = header_of("CREATE TRIGGER trg AFTER UPDATE ON t FOR EACH ROW SET @a = 1");
        assert_eq!((h.schema, h.table.as_deref()), (None, Some("t")));
    }

    #[test]
    fn header_unrecognized_errors() {
        let unreadable = [
            "SELECT 1",
            "",
            "# CREATE VIEW v AS SELECT 1",
            "CREATE TABLE t (a INT)",
            "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO SELECT 1",
            // mysqldump's executable comments run their content.
            "/*!50003 CREATE*/ /*!50020 DEFINER=`root`@`%`*/ /*!50003 PROCEDURE p() BEGIN END */",
            "CREATE /*!50017 DEFINER=`root`@`%`*/ TRIGGER t AFTER DELETE ON o FOR EACH ROW SET @a = 1",
            "DELIMITER $$\nCREATE PROCEDURE p() BEGIN END$$",
            // A backslash reads differently under NO_BACKSLASH_ESCAPES / ANSI_QUOTES.
            "CREATE DEFINER='ro\\'ot'@'%' VIEW v AS SELECT 1",
            "CREATE VIEW \"a\\\" AS SELECT 1",
            // Loadable and aggregate functions, other names.
            "CREATE FUNCTION f RETURNS STRING SONAME 'f.so'",
            "CREATE AGGREGATE FUNCTION f RETURNS INTEGER SONAME 'f.so'",
            "CREATE VIEW 'v' AS SELECT 1",
            "CREATE VIEW 1v AS SELECT 1",
            "CREATE VIEW a.b.c AS SELECT 1",
            "CREATE VIEW `unterminated AS SELECT 1",
            "CREATE VIEW `` AS SELECT 1",
            "CREATE VIEW v",
            "CREATE VIEW v; DROP TABLE t; AS SELECT 1",
            "CREATE VIEW AS SELECT 1",
            "CREATE ALGORITHM MERGE VIEW v AS SELECT 1",
            "CREATE DEFINER=root@my-host VIEW v AS SELECT 1",
            "CREATE DEFINER VIEW v AS SELECT 1",
            "CREATE SQL SECURITY VIEW v AS SELECT 1",
            "CREATE PROCEDURE p BEGIN END",
            // The trigger's name and table name different databases.
            "CREATE TRIGGER a.trg AFTER UPDATE ON b.t FOR EACH ROW SET @a = 1",
            "CREATE TRIGGER trg AFTER UPDATE ON t SET @a = 1",
            "CREATE TRIGGER trg ON t FOR EACH ROW SET @a = 1",
            "CREATE TRIGGER trg AFTER TRUNCATE ON t FOR EACH ROW SET @a = 1",
        ];
        for stmt in unreadable {
            let e = MySqlDialect.object_header(stmt).unwrap_err();
            assert_eq!(e.code, codes::DDL_OBJECT_HEADER_UNRECOGNIZED, "{stmt}");
        }
    }

    proptest::proptest! {
        #[test]
        fn header_parser_never_panics(s in ".*") {
            let _ = MySqlDialect.object_header(&s);
        }

        /// Past the first token: a header start, then token soup.
        #[test]
        fn header_parser_never_panics_past_create(
            head in "(?i)create (or replace )?(algorithm = merge )?(definer = `a`@`%` )?\
                     (sql security invoker )?(view|function|procedure|trigger) ",
            tail in "([a-zA-Zệ0-9_$]{1,6}|`[^`]{0,4}`?|\"[^\"]{0,4}\"?|'[^']{0,4}'?|[ .,();=@#\\\\*/-]|-- |/\\*!){0,24}",
        ) {
            let stmt = format!("{head}{tail}");
            if let Ok(h) = MySqlDialect.object_header(&stmt) {
                let (start, end) = h.name_span;
                proptest::prop_assert!(stmt.get(start..end).is_some_and(|t| !t.is_empty()));
                proptest::prop_assert!(!h.name.is_empty());
            }
        }

        #[test]
        fn header_roundtrips_quoted_names(schema in ".{1,15}", name in ".{1,15}") {
            // `quote_ident` replaces NUL.
            proptest::prop_assume!(!schema.contains('\0') && !name.contains('\0'));
            let stmt = format!(
                "CREATE VIEW {}.{} AS SELECT 1",
                MySqlDialect.quote_ident(&schema),
                MySqlDialect.quote_ident(&name)
            );
            let h = MySqlDialect.object_header(&stmt).unwrap();
            proptest::prop_assert_eq!(h.schema, Some(schema));
            proptest::prop_assert_eq!(h.name, name);
        }
    }
}
