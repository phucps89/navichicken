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

use nc_core::ddl::{
    CharsetInfo, DdlStatement, Impact, ObjectEdit, ObjectHeader, ObjectOp, ObjectPlan, ObjectStep,
    ServerVersion, check_plan_statements, check_trailing_statements, explain, splice,
    unquote_ident,
};
use nc_core::sql::lexer::{Token, TokenKind, tokenize};
use nc_core::{
    LexerMode, NcError, NcResult, ObjectKind, ObjectRef, SqlDialect, SqlFlavor, TableRef, codes,
};

use crate::ddl::charset_name;
use crate::dialect::MySqlDialect;
use crate::model::normalize_charset;

/// Every collation with its charset, for [`charsets`]. MariaDB 10.10+ lists
/// collations without a charset too (UCA 14.0.0 families): left out.
pub(crate) const COLLATIONS_SQL: &str = "SELECT CHARACTER_SET_NAME, COLLATION_NAME, IS_DEFAULT FROM information_schema.COLLATIONS \
     WHERE CHARACTER_SET_NAME IS NOT NULL ORDER BY CHARACTER_SET_NAME, COLLATION_NAME";
pub(crate) const SERVER_CHARSET_SQL: &str = "SELECT @@character_set_server, @@collation_server";

/// Longest database or table name, in characters.
const MAX_NAME_CHARS: usize = 64;

/// The one statement of `op` (see the module docs).
pub(crate) fn render(op: &ObjectOp, server: &ServerVersion) -> NcResult<Vec<DdlStatement>> {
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
                    charset_clause(charset.as_deref(), collation.as_deref(), server)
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
                    charset_clause(Some(charset), collation.as_deref(), server)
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
fn charset_clause(
    charset: Option<&str>,
    collation: Option<&str>,
    server: &ServerVersion,
) -> String {
    let mut out = String::new();
    if let Some(c) = charset {
        out.push_str(&format!(" CHARACTER SET {}", charset_name(c, server)));
    }
    if let Some(c) = collation {
        out.push_str(&format!(" COLLATE {}", charset_name(c, server)));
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
/// A charset without a default collation row takes its first. Names are in
/// the model's form (`utf8mb3`), whatever the server calls them.
pub(crate) fn charsets(rows: impl IntoIterator<Item = (String, String, bool)>) -> Vec<CharsetInfo> {
    let mut sets: BTreeMap<String, CharsetInfo> = BTreeMap::new();
    for (charset, collation, is_default) in rows {
        let (charset, collation) = (normalize_charset(&charset), normalize_charset(&collation));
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

impl<'a> Cursor<'a> {
    fn new(src: &'a str) -> Self {
        let tokens = tokenize(src, SqlFlavor::MySql)
            .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
            .collect();
        Self { src, tokens, at: 0 }
    }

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
        TokenKind::QuotedIdent => unquote_ident(text, '`')?,
        TokenKind::StringLit if text.starts_with('"') && !text.contains('\\') => {
            unquote_ident(text, '"')?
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
        TokenKind::QuotedIdent => unquote_ident(text, '`').map(drop),
        TokenKind::StringLit if !text.contains('\\') => {
            let q = text.chars().next()?;
            unquote_ident(text, q).map(drop)
        }
        _ => None,
    }
}

/// The `DEFINER` user, as written, of `ALTER [ALGORITHM = ..] DEFINER = ..
/// VIEW ..` (a trailing statement the allow-list passed); `None` without
/// one, `ddl.object_header_unrecognized` when it cannot be read.
fn alter_view_definer(stmt: &str) -> NcResult<Option<String>> {
    let mut c = Cursor::new(stmt);
    if !c.eat("alter") || (c.eat("algorithm") && !(c.eat_any(&[], &["="]) && c.bump().is_some())) {
        return Ok(None);
    }
    if !c.eat("definer") {
        return Ok(None);
    }
    c.eat_any(&[], &["="])
        .then(|| c.definer())
        .flatten()
        .map(Some)
        .ok_or_else(|| NcError::new(codes::DDL_OBJECT_HEADER_UNRECOGNIZED))
}

fn read_header(stmt: &str) -> Option<ObjectHeader> {
    let mut c = Cursor::new(stmt);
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
    let (mut table, mut table_span) = (None, None);
    let follows = match kind {
        ObjectKind::View => c.next_is(&["as"], &["("]),
        ObjectKind::Trigger => {
            let timed = c.eat_any(&["before", "after"], &[])
                && c.eat_any(&["insert", "update", "delete"], &[])
                && c.eat("on");
            if !timed {
                return None;
            }
            let (table_schema, t, span) = c.name()?;
            table_span = Some(span);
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
        table_span,
    })
}

/// How an object edit is applied (see [`SqlDialect::plan_object_apply`]).
/// MySQL DDL commits on its own, so every statement is non-transactional.
///
/// - New object: the statements as written.
/// - View: `CREATE OR REPLACE VIEW` (` OR REPLACE` inserted after
///   `CREATE`, the `ALGORITHM`, `DEFINER` and `SQL SECURITY` clauses kept
///   where they are), after a `RequireDefiner` step when the `DEFINER` is
///   another user than `CURRENT_USER`.
/// - Procedure or function: a `Probe` copy of the new text under
///   `<name>__nc_probe_<8 hex>` (the name at the header's `name_span`
///   replaced, same body and `DEFINER`), then `DROP` and `CREATE`.
/// - Trigger: `RequireDefiner` (the header's `DEFINER`, or
///   `CURRENT_USER`), then `DROP` and `CREATE`; no probe, which would fire
///   on real rows.
///
/// When editing, every real `CREATE` gets the original's `` `db`.`name` ``
/// at the header's `name_span`, so the session's default database does
/// not decide where it lands (a trigger's unqualified table then resolves
/// in that database, checked on 8.0). The probe drops `IF NOT EXISTS`, so
/// a leftover probe fails the trial instead of skipping it.
///
/// Statements after the `CREATE` must be on the allow-list of
/// [`check_trailing_statements`] and run as written; a trailing `ALTER ..
/// DEFINER = .. VIEW` with another user than `CURRENT_USER` adds a
/// `RequireDefiner` step first. A step that the
/// object splitter does not read as one balanced statement is refused
/// ([`check_plan_statements`]).
pub(crate) fn plan(
    edit: &ObjectEdit,
    statements: &[String],
    server: &ServerVersion,
    mode: LexerMode,
) -> NcResult<ObjectPlan> {
    let d = MySqlDialect;
    let (create, rest) = statements
        .split_first()
        .ok_or_else(|| NcError::new(codes::DDL_OBJECT_HEADER_UNRECOGNIZED))?;
    let h = header(create)?;
    // Where an unqualified name resolves: the database the apply runs in.
    let database = edit
        .original
        .as_ref()
        .map_or(&edit.database, |o| &o.database);
    check_trailing_statements(&h, Some(database), rest, SqlFlavor::MySql, mode)?;
    let identity = match &edit.original {
        Some(original) => ObjectRef {
            name: h.name.clone(),
            ..original.clone()
        },
        None => ObjectRef {
            kind: h.kind,
            database: h.schema.clone().unwrap_or_else(|| edit.database.clone()),
            schema: None,
            name: h.name.clone(),
            parent: h.table.clone(),
            signature: None,
        },
    };
    // A trailing `ALTER .. DEFINER = .. VIEW` is checked like the CREATE's.
    let mut steps = Vec::new();
    for sql in rest {
        if let Some(definer) = alter_view_definer(sql)?.filter(|d| !is_current_user(d)) {
            steps.push(ObjectStep::RequireDefiner { definer });
        }
    }
    let statement = |sql: String, key: &str| {
        DdlStatement::new(sql, Impact::Instant, key)
            .non_transactional()
            .param("name", &h.name)
    };
    let run = |sql: String, key: &str, recreates: bool| ObjectStep::Run {
        statement: statement(sql, key),
        recreates,
    };
    match &edit.original {
        None => steps.push(run(create.clone(), explain::MYSQL_CREATE_OBJECT, false)),
        Some(original) => {
            let routine = matches!(h.kind, ObjectKind::Procedure | ObjectKind::Function);
            h.check_identity(original, Some(&original.database), routine)?;
            let in_database = |name: &str| {
                d.qualified(&TableRef {
                    database: original.database.clone(),
                    schema: None,
                    name: name.to_owned(),
                })
            };
            // The original's qualified name, whatever the session's database.
            let qualified = splice(create, vec![(h.name_span, in_database(&h.name))]);
            let drop = || {
                let op = ObjectOp::DropObject {
                    object: original.clone(),
                };
                render(&op, server).map(|mut s| s.remove(0).sql)
            };
            match h.kind {
                ObjectKind::View => {
                    if let Some(definer) = h.definer.as_ref().filter(|d| !is_current_user(d)) {
                        steps.push(ObjectStep::RequireDefiner {
                            definer: definer.clone(),
                        });
                    }
                    let sql = if h.or_replace {
                        qualified
                    } else {
                        nc_core::ddl::insert_or_replace(&qualified, SqlFlavor::MySql)
                    };
                    steps.push(run(sql, explain::MYSQL_REPLACE_VIEW, false));
                }
                ObjectKind::Procedure | ObjectKind::Function => {
                    let probe = probe_name(&h.name, &edit.text);
                    let target = in_database(&probe);
                    // Without `IF NOT EXISTS`, a leftover probe fails the
                    // trial instead of skipping it.
                    let start = if_not_exists_start(create, h.name_span.0);
                    let word = if h.kind == ObjectKind::Procedure {
                        "PROCEDURE"
                    } else {
                        "FUNCTION"
                    };
                    steps.push(ObjectStep::Probe {
                        create: splice(create, vec![((start, h.name_span.1), target.clone())]),
                        drop: format!("DROP {word} {target}"),
                        object: probe,
                    });
                    steps.push(run(drop()?, explain::MYSQL_ROUTINE_RECREATE, true));
                    steps.push(run(qualified, explain::MYSQL_ROUTINE_RECREATE, true));
                }
                _ => {
                    steps.push(ObjectStep::RequireDefiner {
                        definer: h.definer.clone().unwrap_or_else(|| "CURRENT_USER".into()),
                    });
                    let table = h.table.clone().unwrap_or_default();
                    for sql in [drop()?, qualified] {
                        steps.push(ObjectStep::Run {
                            statement: statement(sql, explain::MYSQL_TRIGGER_RECREATE)
                                .param("table", &table),
                            recreates: true,
                        });
                    }
                }
            }
        }
    }
    for sql in rest {
        steps.push(run(sql.clone(), explain::MYSQL_OBJECT_STATEMENT, false));
    }
    let plan = ObjectPlan::new(steps, identity);
    check_plan_statements(&plan, SqlFlavor::MySql, mode)?;
    Ok(plan)
}

/// Where `IF NOT EXISTS` starts when it comes right before the name at
/// `name_start`, else `name_start`.
fn if_not_exists_start(stmt: &str, name_start: usize) -> usize {
    let tokens: Vec<Token> = tokenize(&stmt[..name_start], SqlFlavor::MySql)
        .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
        .collect();
    match tokens.as_slice() {
        [.., i, n, e]
            if [(i, "if"), (n, "not"), (e, "exists")].iter().all(|(t, w)| {
                t.kind == TokenKind::Word && t.text(stmt).eq_ignore_ascii_case(w)
            }) =>
        {
            i.start
        }
        _ => name_start,
    }
}

/// `<name>__nc_probe_<8 hex>`, the name cut (at a character) so that the
/// whole fits [`MAX_NAME_CHARS`].
fn probe_name(name: &str, text: &str) -> String {
    const SUFFIX: &str = "__nc_probe_";
    let keep = MAX_NAME_CHARS - SUFFIX.len() - 8;
    let base: String = name.chars().take(keep).collect();
    format!("{base}{SUFFIX}{}", nc_core::ddl::probe_suffix(text))
}

/// `CURRENT_USER` or `CURRENT_USER()` (blanks allowed), any case.
pub(crate) fn is_current_user(definer: &str) -> bool {
    let d: String = definer.split_whitespace().collect();
    let d = d.strip_suffix("()").unwrap_or(&d);
    d.eq_ignore_ascii_case("current_user")
}

/// Whether two `DEFINER` users name the same account: quotes (`` ` ``,
/// `'`, `"`) removed, the host compared without case, a missing host read
/// as `%`. `CURRENT_USER()` returns `user@host` unquoted, split at the last
/// `@`.
pub(crate) fn same_definer(a: &str, b: &str) -> bool {
    let (a, b) = (account(a), account(b));
    a.is_some() && a == b
}

/// `(user, lower-case host)` of a `DEFINER` user (see [`same_definer`]).
fn account(definer: &str) -> Option<(String, String)> {
    /// One part: quoted (doubled quote inside) or bare up to `stop`; the
    /// part and what follows it.
    fn part(s: &str, stop: impl Fn(&str) -> Option<usize>) -> Option<(String, &str)> {
        match s.chars().next() {
            Some(q @ ('`' | '\'' | '"')) => {
                let mut out = String::new();
                let mut chars = s[1..].char_indices();
                while let Some((i, c)) = chars.next() {
                    if c != q {
                        out.push(c);
                    } else if s[1 + i + 1..].starts_with(q) {
                        chars.next();
                        out.push(q);
                    } else {
                        return Some((out, &s[1 + i + 1..]));
                    }
                }
                None
            }
            _ => {
                let end = stop(s).unwrap_or(s.len());
                Some((s[..end].to_owned(), &s[end..]))
            }
        }
    }
    let (user, rest) = part(definer.trim(), |s| s.rfind('@'))?;
    let host = match rest.strip_prefix('@') {
        Some(rest) => {
            let (host, rest) = part(rest, |_| None)?;
            if !rest.is_empty() {
                return None;
            }
            host
        }
        None if rest.is_empty() => "%".to_owned(),
        None => return None,
    };
    Some((user, host.to_lowercase()))
}

/// Whether `SHOW GRANTS` lines hold a global privilege that lets the user
/// create objects with any `DEFINER`: `SUPER`, `SET_USER_ID`,
/// `SET_ANY_DEFINER` (8.2+) or `ALL [PRIVILEGES]`, `ON *.*`.
pub(crate) fn grants_allow_any_definer<S: AsRef<str>>(lines: impl IntoIterator<Item = S>) -> bool {
    lines.into_iter().any(|line| {
        let line = line.as_ref();
        let Some((privileges, target)) = line
            .get(..6)
            .filter(|g| g.eq_ignore_ascii_case("grant "))
            .and_then(|_| line[6..].split_once(" ON "))
        else {
            return false;
        };
        target.starts_with("*.* ")
            && privileges.split(',').any(|p| {
                [
                    "SUPER",
                    "SET_USER_ID",
                    "SET_ANY_DEFINER",
                    "ALL",
                    "ALL PRIVILEGES",
                ]
                .iter()
                .any(|w| p.trim().eq_ignore_ascii_case(w))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::ddl::{DatabaseOptions, SqlProduct};

    fn server(major: u16, minor: u16, patch: u16) -> ServerVersion {
        ServerVersion {
            product: SqlProduct::MySql,
            major,
            minor,
            patch,
        }
    }

    fn one(op: &ObjectOp) -> DdlStatement {
        one_on(op, &server(8, 0, 36))
    }

    fn one_on(op: &ObjectOp, server: &ServerVersion) -> DdlStatement {
        let mut s = render(op, server).unwrap();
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
        render(op, &server(8, 0, 36)).unwrap_err().code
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
            let e = render(
                &ObjectOp::DropDatabase { name: name.into() },
                &server(8, 0, 36),
            )
            .unwrap_err();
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
        let e = render(&create(&long, None, None), &server(8, 0, 36)).unwrap_err();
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

    #[test]
    fn utf8_is_offered_as_utf8mb3_and_written_as_the_server_knows_it() {
        let row = |c: &str, l: &str| (c.to_owned(), l.to_owned(), true);
        let charsets = charsets([row("utf8", "utf8_general_ci")]);
        assert_eq!(charsets[0].name, "utf8mb3");
        assert_eq!(charsets[0].default_collation, "utf8mb3_general_ci");
        assert_eq!(charsets[0].collations, ["utf8mb3_general_ci"]);
        let options = DatabaseOptions::MySql {
            charsets,
            default_charset: "utf8mb3".into(),
            default_collation: "utf8mb3_general_ci".into(),
        };
        let op = create("x", Some("utf8mb3"), Some("utf8mb3_general_ci"));
        options.check(&op).unwrap();
        assert_eq!(
            one_on(&op, &server(5, 7, 44)).sql,
            "CREATE DATABASE `x` CHARACTER SET utf8 COLLATE utf8_general_ci"
        );
        assert_eq!(
            one(&op).sql,
            "CREATE DATABASE `x` CHARACTER SET utf8mb3 COLLATE utf8mb3_general_ci"
        );
        let alter = ObjectOp::AlterDatabase {
            name: "x".into(),
            charset: "utf8mb3".into(),
            collation: None,
        };
        assert_eq!(
            one_on(&alter, &server(8, 0, 29)).sql,
            "ALTER DATABASE `x` CHARACTER SET utf8"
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
                table_span: None,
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

    fn routine(kind: ObjectKind, name: &str) -> ObjectRef {
        ObjectRef {
            kind,
            database: "shop".into(),
            schema: None,
            name: name.into(),
            parent: None,
            signature: None,
        }
    }

    fn edit(original: Option<ObjectRef>, text: &str) -> ObjectEdit {
        ObjectEdit {
            kind: original.as_ref().map_or(ObjectKind::View, |o| o.kind),
            original,
            database: "shop".into(),
            schema: None,
            text: text.into(),
            original_fingerprint: None,
        }
    }

    const DEFAULT_MODE: LexerMode = LexerMode {
        backslash_escapes: true,
        ansi_quotes: false,
    };

    /// The plan of `text` split with `split_object_statements` in `mode`.
    fn plan_in(original: Option<ObjectRef>, text: &str, mode: LexerMode) -> NcResult<ObjectPlan> {
        let statements: Vec<String> =
            nc_core::sql::split_object_statements(text, SqlFlavor::MySql, mode)
                .into_iter()
                .map(|s| s.text)
                .collect();
        plan(&edit(original, text), &statements, &server(8, 0, 36), mode)
    }

    fn plan_of(original: Option<ObjectRef>, text: &str) -> NcResult<ObjectPlan> {
        plan_in(original, text, DEFAULT_MODE)
    }

    /// `(sql, recreates, explain_key)` of a `Run` step.
    fn run(step: &ObjectStep) -> (&str, bool, &str) {
        match step {
            ObjectStep::Run {
                statement,
                recreates,
            } => {
                assert!(!statement.transactional, "MySQL DDL commits on its own");
                (&statement.sql, *recreates, &statement.explain_key)
            }
            other => panic!("not a Run step: {other:?}"),
        }
    }

    #[test]
    fn mysql_view_edit_uses_or_replace() {
        let view = routine(ObjectKind::View, "v");
        let text = "CREATE /* or */ ALGORITHM=MERGE DEFINER=CURRENT_USER SQL SECURITY INVOKER VIEW `v` AS SELECT 'CREATE VIEW' AS a";
        let p = plan_of(Some(view.clone()), text).unwrap();
        assert!(!p.recreates);
        assert_eq!(p.steps.len(), 1);
        assert_eq!(
            run(&p.steps[0]),
            (
                "CREATE OR REPLACE /* or */ ALGORITHM=MERGE DEFINER=CURRENT_USER SQL SECURITY INVOKER VIEW `shop`.`v` AS SELECT 'CREATE VIEW' AS a",
                false,
                explain::MYSQL_REPLACE_VIEW
            )
        );
        // A comment before CREATE (the splitter drops it, a caller may not).
        let stmt = "/* CREATE */ create VIEW v AS SELECT 1".to_owned();
        let p = plan(
            &edit(Some(view.clone()), &stmt),
            std::slice::from_ref(&stmt),
            &server(8, 0, 36),
            DEFAULT_MODE,
        )
        .unwrap();
        assert_eq!(
            run(&p.steps[0]).0,
            "/* CREATE */ create OR REPLACE VIEW `shop`.`v` AS SELECT 1"
        );
        // Already OR REPLACE: as written. Another user's DEFINER is checked
        // first.
        let text = "CREATE OR REPLACE DEFINER=`root`@`%` VIEW v AS SELECT 1";
        let p = plan_of(Some(view), text).unwrap();
        assert_eq!(
            p.steps[0],
            ObjectStep::RequireDefiner {
                definer: "`root`@`%`".into()
            }
        );
        assert_eq!(
            run(&p.steps[1]).0,
            "CREATE OR REPLACE DEFINER=`root`@`%` VIEW `shop`.`v` AS SELECT 1"
        );
    }

    #[test]
    fn mysql_routine_edit_probes_then_recreates() {
        let text = "CREATE DEFINER=`root`@`%` PROCEDURE `shop`.`p`(IN a INT)\nBEGIN\n  SELECT 'p';\n  SELECT a;\nEND";
        let p = plan_of(Some(routine(ObjectKind::Procedure, "p")), text).unwrap();
        assert!(p.recreates);
        assert_eq!(p.steps.len(), 3, "{:?}", p.steps);
        let probe = format!("p__nc_probe_{}", nc_core::ddl::probe_suffix(text));
        let ObjectStep::Probe {
            create,
            drop,
            object,
        } = &p.steps[0]
        else {
            panic!("{:?}", p.steps[0]);
        };
        assert_eq!(object, &probe);
        assert_eq!(
            create,
            &format!(
                "CREATE DEFINER=`root`@`%` PROCEDURE `shop`.`{probe}`(IN a INT)\nBEGIN\n  SELECT 'p';\n  SELECT a;\nEND"
            )
        );
        assert_eq!(drop, &format!("DROP PROCEDURE `shop`.`{probe}`"));
        assert_eq!(
            run(&p.steps[1]),
            (
                "DROP PROCEDURE `shop`.`p`",
                true,
                explain::MYSQL_ROUTINE_RECREATE
            )
        );
        assert_eq!(
            run(&p.steps[2]),
            (text, true, explain::MYSQL_ROUTINE_RECREATE)
        );
        // A function, unqualified, with a backtick in its name: the probe is
        // qualified with the database and quoted.
        let text = "CREATE FUNCTION `f``x`() RETURNS INT DETERMINISTIC RETURN 1";
        let p = plan_of(Some(routine(ObjectKind::Function, "f`x")), text).unwrap();
        let probe = format!("f`x__nc_probe_{}", nc_core::ddl::probe_suffix(text));
        let ObjectStep::Probe { create, drop, .. } = &p.steps[0] else {
            panic!()
        };
        let quoted = format!("`shop`.`{}`", probe.replace('`', "``"));
        assert_eq!(
            create,
            &format!("CREATE FUNCTION {quoted}() RETURNS INT DETERMINISTIC RETURN 1")
        );
        assert_eq!(drop, &format!("DROP FUNCTION {quoted}"));
        assert_eq!(run(&p.steps[1]).0, "DROP FUNCTION `shop`.`f``x`");
    }

    #[test]
    fn probe_name_fits_64_characters() {
        let long = "đ".repeat(64);
        let text = format!("CREATE PROCEDURE `{long}`() SELECT 1");
        let p = plan_of(Some(routine(ObjectKind::Procedure, &long)), &text).unwrap();
        let ObjectStep::Probe { object, .. } = &p.steps[0] else {
            panic!()
        };
        assert_eq!(object.chars().count(), 64);
        assert_eq!(
            object,
            &format!(
                "{}__nc_probe_{}",
                "đ".repeat(45),
                nc_core::ddl::probe_suffix(&text)
            )
        );
    }

    #[test]
    fn mysql_trigger_edit_requires_definer_without_probe() {
        let trigger = ObjectRef {
            parent: Some("orders".into()),
            ..routine(ObjectKind::Trigger, "trg")
        };
        let text = "CREATE DEFINER=`app`@`%` TRIGGER trg BEFORE INSERT ON orders FOR EACH ROW BEGIN SET NEW.a = 1; SET NEW.b = 2; END";
        let p = plan_of(Some(trigger.clone()), text).unwrap();
        assert!(p.recreates);
        assert_eq!(
            p.steps[0],
            ObjectStep::RequireDefiner {
                definer: "`app`@`%`".into()
            }
        );
        assert_eq!(
            run(&p.steps[1]),
            (
                "DROP TRIGGER `shop`.`trg`",
                true,
                explain::MYSQL_TRIGGER_RECREATE
            )
        );
        assert_eq!(
            run(&p.steps[2]),
            (
                text.replacen("TRIGGER trg", "TRIGGER `shop`.`trg`", 1)
                    .as_str(),
                true,
                explain::MYSQL_TRIGGER_RECREATE
            )
        );
        assert_eq!(p.steps.len(), 3);
        assert!(
            !p.steps
                .iter()
                .any(|s| matches!(s, ObjectStep::Probe { .. }))
        );
        // Without DEFINER: the connection's user.
        let text = "CREATE TRIGGER trg BEFORE INSERT ON orders FOR EACH ROW SET NEW.a = 1";
        let p = plan_of(Some(trigger), text).unwrap();
        assert_eq!(
            p.steps[0],
            ObjectStep::RequireDefiner {
                definer: "CURRENT_USER".into()
            }
        );
    }

    #[test]
    fn edit_rename_is_refused() {
        let e = plan_of(
            Some(routine(ObjectKind::Function, "f")),
            "CREATE FUNCTION g() RETURNS INT RETURN 1",
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_RENAMED);
        assert_eq!(
            (e.params["expected"].as_str(), e.params["found"].as_str()),
            ("f", "g")
        );
        // Another database, or another table for a trigger.
        let e = plan_of(
            Some(routine(ObjectKind::Function, "f")),
            "CREATE FUNCTION other.f() RETURNS INT RETURN 1",
        )
        .unwrap_err();
        assert_eq!(
            (e.params["expected"].as_str(), e.params["found"].as_str()),
            ("shop.f", "other.f")
        );
        let trigger = ObjectRef {
            parent: Some("orders".into()),
            ..routine(ObjectKind::Trigger, "trg")
        };
        let e = plan_of(
            Some(trigger),
            "CREATE TRIGGER trg BEFORE INSERT ON items FOR EACH ROW SET NEW.a = 1",
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_RENAMED);
    }

    #[test]
    fn edit_kind_change_is_refused() {
        let e = plan_of(
            Some(routine(ObjectKind::Procedure, "p")),
            "CREATE FUNCTION p() RETURNS INT RETURN 1",
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_KIND_MISMATCH);
        assert_eq!(
            (e.params["expected"].as_str(), e.params["found"].as_str()),
            ("procedure", "function")
        );
        // Text without a readable header.
        for text in ["SELECT 1", ""] {
            let e = plan_of(Some(routine(ObjectKind::Procedure, "p")), text).unwrap_err();
            assert_eq!(e.code, codes::DDL_OBJECT_HEADER_UNRECOGNIZED, "{text}");
        }
    }

    #[test]
    fn trailing_statements_become_run_steps() {
        let text = "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END;\nGRANT EXECUTE ON PROCEDURE shop.p TO 'u'@'%';\nALTER PROCEDURE `shop`.`p` COMMENT 'x'";
        let p = plan_of(Some(routine(ObjectKind::Procedure, "p")), text).unwrap();
        assert_eq!(p.steps.len(), 5);
        assert_eq!(
            run(&p.steps[2]).0,
            "CREATE PROCEDURE `shop`.`p`() BEGIN SELECT 1; SELECT 2; END"
        );
        assert_eq!(
            run(&p.steps[3]),
            (
                "GRANT EXECUTE ON PROCEDURE shop.p TO 'u'@'%'",
                false,
                explain::MYSQL_OBJECT_STATEMENT
            )
        );
        assert_eq!(run(&p.steps[4]).0, "ALTER PROCEDURE `shop`.`p` COMMENT 'x'");
        // New: every statement as written.
        let p = plan_of(None, text).unwrap();
        assert!(!p.recreates);
        let sql: Vec<_> = p.steps.iter().map(|s| run(s).0).collect();
        assert_eq!(
            sql,
            [
                "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
                "GRANT EXECUTE ON PROCEDURE shop.p TO 'u'@'%'",
                "ALTER PROCEDURE `shop`.`p` COMMENT 'x'"
            ]
        );
        assert_eq!(run(&p.steps[0]).2, explain::MYSQL_CREATE_OBJECT);
        let ObjectStep::Run { statement, .. } = &p.steps[0] else {
            panic!()
        };
        assert_eq!(statement.params["name"], "p");
    }

    #[test]
    fn definer_matching_normalizes_quotes() {
        for (a, b) in [
            ("`app`@`%`", "'app'@'%'"),
            ("'app'@'%'", "app@%"),
            ("`app`@`%`", "app@%"),
            ("\"app\"@\"%\"", "app@%"),
            ("app", "app@%"),
            ("`a``b`@`LocalHost`", "a`b@localhost"),
            ("'nc low'@'%'", "nc low@%"),
            ("`x@y`@`h`", "x@y@h"),
        ] {
            assert!(same_definer(a, b), "{a} == {b}");
            assert!(same_definer(b, a), "{b} == {a}");
        }
        for d in ["CURRENT_USER", "current_user()", "CURRENT_USER ( )"] {
            assert!(is_current_user(d), "{d}");
        }
        assert!(!is_current_user("`current_user`@`%`"));
        for (a, b) in [
            ("`app`@`%`", "App@%"),
            ("`app`@`%`", "app@localhost"),
            ("'app'@'%'", "app2@%"),
            ("'app@%", "app@%"),
        ] {
            assert!(!same_definer(a, b), "{a} != {b}");
        }
    }

    #[test]
    fn grants_that_allow_any_definer() {
        let any = [
            "GRANT SELECT, SUPER, EXECUTE ON *.* TO `root`@`localhost` WITH GRANT OPTION",
            "GRANT APPLICATION_PASSWORD_ADMIN,SET_USER_ID,XA_RECOVER_ADMIN ON *.* TO `root`@`%`",
            "GRANT SET_ANY_DEFINER ON *.* TO `a`@`%`",
            "GRANT ALL PRIVILEGES ON *.* TO 'a'@'%'",
        ];
        for line in any {
            assert!(grants_allow_any_definer([line]), "{line}");
            assert!(grants_allow_any_definer([
                "GRANT USAGE ON *.* TO `a`@`%`",
                line
            ]));
        }
        for line in [
            "GRANT USAGE ON *.* TO `nc low`@`%`",
            "GRANT ALL PRIVILEGES ON `shop`.* TO `a`@`%`",
            "GRANT EXECUTE, CREATE ROUTINE, ALTER ROUTINE ON `d`.* TO `nc low`@`%`",
            "GRANT PROXY ON ``@`` TO `root`@`localhost` WITH GRANT OPTION",
            "GRANT `super`@`%` TO `a`@`%`",
            "GRANT SELECT (SUPER) ON `d`.`t` TO `a`@`%`",
        ] {
            assert!(!grants_allow_any_definer([line]), "{line}");
        }
    }

    /// Review I1: a body the splitter cannot balance, or a step that holds
    /// several statements, is refused before anything runs.
    #[test]
    fn unbalanced_body_is_refused() {
        for text in [
            "CREATE PROCEDURE p() BEGIN SELECT 1; END CASE; GRANT EXECUTE ON PROCEDURE p TO u",
            "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2",
            // The server runs an executable comment's text, unseen.
            "CREATE PROCEDURE p() BEGIN /*!50000 SELECT 1; */ SELECT 2; END",
            // `AS begin` opens nothing, so the END starts a statement.
            "CREATE PROCEDURE p() SELECT 1 AS begin;\nDROP TABLE t;\nEND",
        ] {
            for original in [None, Some(routine(ObjectKind::Procedure, "p"))] {
                let e = plan_of(original, text).unwrap_err();
                assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{text}");
            }
        }
        // A caller that did not split: two statements in one step.
        let stmt = "CREATE PROCEDURE p() SELECT 1; DROP TABLE t".to_owned();
        let e = plan(
            &edit(None, &stmt),
            std::slice::from_ref(&stmt),
            &server(8, 0, 36),
            DEFAULT_MODE,
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED);
        // DELIMITER pieces get the same check.
        let text =
            "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT begin FROM t; END$$\nDELIMITER ;";
        let p = plan_of(None, text).unwrap();
        assert_eq!(
            run(&p.steps[0]).0,
            "CREATE PROCEDURE p() BEGIN SELECT begin FROM t; END"
        );
        for text in [
            "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END; DROP TABLE t$$\nDELIMITER ;",
            "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END IF; END$$\nDELIMITER ;",
        ] {
            assert_eq!(
                plan_of(None, text).unwrap_err().code,
                codes::DDL_OBJECT_BODY_UNBALANCED,
                "{text}"
            );
        }
    }

    /// Review I2: an edit writes the original's qualified name into every
    /// CREATE, so the session's default database does not decide where it
    /// lands; a new object keeps its text.
    #[test]
    fn edit_qualifies_the_original_name() {
        let p = plan_of(
            Some(routine(ObjectKind::View, "v")),
            "CREATE VIEW v AS SELECT 'v' AS v",
        )
        .unwrap();
        assert_eq!(
            run(&p.steps[0]).0,
            "CREATE OR REPLACE VIEW `shop`.`v` AS SELECT 'v' AS v"
        );
        let text = "CREATE PROCEDURE p() SELECT 1";
        let p = plan_of(Some(routine(ObjectKind::Procedure, "p")), text).unwrap();
        assert_eq!(run(&p.steps[2]).0, "CREATE PROCEDURE `shop`.`p`() SELECT 1");
        let trigger = ObjectRef {
            parent: Some("orders".into()),
            ..routine(ObjectKind::Trigger, "trg")
        };
        let p = plan_of(
            Some(trigger),
            "CREATE TRIGGER trg BEFORE INSERT ON orders FOR EACH ROW SET NEW.trg = 1",
        )
        .unwrap();
        assert_eq!(
            run(&p.steps[2]).0,
            "CREATE TRIGGER `shop`.`trg` BEFORE INSERT ON orders FOR EACH ROW SET NEW.trg = 1"
        );
        assert_eq!(run(&plan_of(None, text).unwrap().steps[0]).0, text);
    }

    /// A leftover probe makes the trial fail loudly instead of being
    /// skipped: the probe has no `IF NOT EXISTS`.
    #[test]
    fn probe_drops_if_not_exists() {
        let text = "CREATE PROCEDURE IF NOT EXISTS p() SELECT 1";
        let p = plan_of(Some(routine(ObjectKind::Procedure, "p")), text).unwrap();
        let ObjectStep::Probe { create, object, .. } = &p.steps[0] else {
            panic!()
        };
        assert_eq!(
            create,
            &format!("CREATE PROCEDURE `shop`.`{object}`() SELECT 1")
        );
        assert_eq!(
            run(&p.steps[2]).0,
            "CREATE PROCEDURE IF NOT EXISTS `shop`.`p`() SELECT 1"
        );
    }

    /// MySQL routine names ignore case, so a changed spelling is the same
    /// routine (ruling, round 4); a view's case change is still a rename.
    #[test]
    fn edit_case_change_of_a_routine_is_the_same_routine() {
        let p = plan_of(
            Some(routine(ObjectKind::Procedure, "p")),
            "CREATE PROCEDURE P() SELECT 1",
        )
        .unwrap();
        assert_eq!(run(&p.steps[1]).0, "DROP PROCEDURE `shop`.`p`");
        assert_eq!(run(&p.steps[2]).0, "CREATE PROCEDURE `shop`.`P`() SELECT 1");
        let e = plan_of(
            Some(routine(ObjectKind::View, "v")),
            "CREATE VIEW V AS SELECT 1",
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_RENAMED);
    }

    /// Re-review 3: an unterminated quoted name that ends in a multibyte
    /// character is refused, not a panic.
    #[test]
    fn unterminated_multibyte_name_is_refused() {
        for original in [None, Some(routine(ObjectKind::View, "v"))] {
            for tail in ["`é", "`vé", "`v``é"] {
                let text = format!("CREATE VIEW v AS SELECT 1;\nALTER VIEW {tail}");
                let e = plan_of(original.clone(), &text).unwrap_err();
                assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{text}");
            }
        }
    }

    /// Ruling round 5: the plan names the object it leaves in place.
    #[test]
    fn plan_carries_the_identity() {
        let identity = |original, text| plan_of(original, text).unwrap().identity;
        let view = routine(ObjectKind::View, "v");
        assert_eq!(identity(None, "CREATE VIEW v AS SELECT 1"), view);
        assert_eq!(
            identity(Some(view.clone()), "CREATE VIEW v AS SELECT 2"),
            view
        );
        let p = routine(ObjectKind::Procedure, "p");
        assert_eq!(
            identity(Some(p.clone()), "CREATE PROCEDURE p() SELECT 2"),
            p
        );
        // The created spelling of a routine name.
        assert_eq!(
            identity(Some(p.clone()), "CREATE PROCEDURE P() SELECT 2").name,
            "P"
        );
        let trigger = ObjectRef {
            database: "o".into(),
            parent: Some("t".into()),
            ..routine(ObjectKind::Trigger, "trg")
        };
        assert_eq!(
            identity(
                None,
                "CREATE TRIGGER trg BEFORE INSERT ON o.t FOR EACH ROW SET NEW.a = 1"
            ),
            trigger
        );
    }

    /// Re-review 4: a DEFINER in a trailing `ALTER .. VIEW` is checked
    /// before anything runs, like the CREATE's.
    #[test]
    fn trailing_alter_view_definer_is_required() {
        let view = routine(ObjectKind::View, "v");
        for original in [None, Some(view)] {
            let p = plan_of(
                original.clone(),
                "CREATE VIEW v AS SELECT 1;\nALTER ALGORITHM=MERGE DEFINER = `app`@`%` VIEW v AS SELECT 2;",
            )
            .unwrap();
            assert_eq!(
                p.steps[0],
                ObjectStep::RequireDefiner {
                    definer: "`app`@`%`".into()
                }
            );
            let p = plan_of(
                original,
                "CREATE VIEW v AS SELECT 1;\nALTER DEFINER = CURRENT_USER VIEW v AS SELECT 2;",
            )
            .unwrap();
            assert!(
                !p.steps
                    .iter()
                    .any(|s| matches!(s, ObjectStep::RequireDefiner { .. }))
            );
        }
    }

    /// Ruling round 4: a trailing ALTER names the object with its database
    /// (the edit's when unqualified); routine names ignore case; a view's
    /// ALGORITHM, DEFINER and SQL SECURITY may come before VIEW.
    #[test]
    fn trailing_alter_names_the_same_object() {
        let cases = [
            (ObjectKind::Procedure, "CREATE PROCEDURE p() SELECT 1"),
            (ObjectKind::View, "CREATE VIEW v AS SELECT 1"),
        ];
        for (kind, create) in cases {
            let name = if kind == ObjectKind::View { "v" } else { "p" };
            for original in [None, Some(routine(kind, name))] {
                let plan = |tail: &str| plan_of(original.clone(), &format!("{create};\n{tail};"));
                let allowed: &[&str] = match kind {
                    ObjectKind::View => &[
                        "ALTER VIEW shop.v AS SELECT 2",
                        "ALTER ALGORITHM=MERGE VIEW v AS SELECT 2",
                        "ALTER DEFINER=`root`@`%` SQL SECURITY INVOKER VIEW `shop`.`v` AS SELECT 2",
                        "alter definer = current_user() view v as select 2",
                        "ALTER SQL SECURITY INVOKER VIEW v AS SELECT 2",
                    ],
                    _ => &[
                        "ALTER PROCEDURE P COMMENT 'x'",
                        "ALTER PROCEDURE shop.`P` COMMENT 'x'",
                    ],
                };
                for tail in allowed {
                    let p = plan(tail).unwrap_or_else(|e| panic!("{tail}: {e:?}"));
                    assert_eq!(run(p.steps.last().unwrap()).0, *tail);
                }
                let refused: &[&str] = match kind {
                    ObjectKind::View => &[
                        "ALTER VIEW otherdb.v AS SELECT 2",
                        "ALTER VIEW V AS SELECT 2",
                        "ALTER ALGORITHM=MERGE VIEW w AS SELECT 2",
                        "ALTER DEFINER=CURRENT_USER VIEW otherdb.v AS SELECT 2",
                        "ALTER ALGORITHM=MERGE PROCEDURE v COMMENT 'x'",
                    ],
                    _ => &[
                        "ALTER PROCEDURE otherdb.p SQL SECURITY INVOKER",
                        "ALTER PROCEDURE SHOP2.P COMMENT 'x'",
                    ],
                };
                for tail in refused {
                    let e = plan(tail).unwrap_err();
                    assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{tail}");
                }
            }
        }
        // A create in another database takes its ALTERs there.
        let p = plan_of(
            None,
            "CREATE PROCEDURE `o`.p() SELECT 1; ALTER PROCEDURE o.P COMMENT 'x'",
        )
        .unwrap();
        assert_eq!(p.steps.len(), 2);
        let e = plan_of(
            None,
            "CREATE PROCEDURE `o`.p() SELECT 1; ALTER PROCEDURE P COMMENT 'x'",
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED);
    }

    /// Re-review 2: only GRANT, REVOKE and ALTER of the same object may
    /// follow the CREATE; anything else (a cut body's tail, another
    /// statement) refuses the plan before anything runs.
    #[test]
    fn statements_after_the_create_are_allow_listed() {
        let p = routine(ObjectKind::Procedure, "p");
        for tail in [
            "SELECT 1",
            "SET NEW.y = 7",
            "UNTIL 1 END REPEAT",
            "END",
            "DROP TABLE t",
            "CREATE PROCEDURE q() SELECT 1",
            "ALTER PROCEDURE q COMMENT 'x'",
            "ALTER FUNCTION p COMMENT 'x'",
            "ALTER TABLE t ADD c INT",
        ] {
            for original in [None, Some(p.clone())] {
                let e = plan_of(
                    original,
                    &format!("CREATE PROCEDURE p() SELECT 1;\n{tail};"),
                )
                .unwrap_err();
                assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{tail}");
            }
        }
        for tail in [
            "GRANT EXECUTE ON PROCEDURE shop.p TO u",
            "REVOKE EXECUTE ON PROCEDURE shop.p FROM u",
            "ALTER PROCEDURE p SQL SECURITY INVOKER",
            "alter procedure shop.`p` COMMENT 'x'",
        ] {
            let p = plan_of(
                Some(p.clone()),
                &format!("CREATE PROCEDURE p() SELECT 1;\n{tail};"),
            )
            .unwrap();
            assert_eq!(run(p.steps.last().unwrap()).0, tail);
        }
        // A trigger has no ALTER in MySQL.
        let trigger = ObjectRef {
            parent: Some("t".into()),
            ..routine(ObjectKind::Trigger, "trg")
        };
        let e = plan_of(
            Some(trigger),
            "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1; ALTER TRIGGER trg",
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED);
    }

    /// The re-review's REPEAT body with a digit label (SHOW CREATE TRIGGER
    /// output on 8.0.46) plans as one CREATE; an ANSI_QUOTES label is read
    /// and checked in the split's mode.
    #[test]
    fn unusual_labels_plan_whole() {
        let trigger = ObjectRef {
            parent: Some("t".into()),
            ..routine(ObjectKind::Trigger, "trg")
        };
        let body = "REPEAT\n  1a: REPEAT SET NEW.x = NEW.x + 1; UNTIL NEW.x > 2 END REPEAT 1a;\n  SET NEW.y = 7;\nUNTIL 1 END REPEAT";
        let text = format!(
            "CREATE DEFINER=`root`@`%` TRIGGER `trg` BEFORE INSERT ON `t` FOR EACH ROW {body}"
        );
        let p = plan_of(Some(trigger.clone()), &text).unwrap();
        assert_eq!(p.steps.len(), 3);
        assert!(run(&p.steps[2]).0.ends_with(body));
        let ansi = LexerMode {
            backslash_escapes: true,
            ansi_quotes: true,
        };
        let text = "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW BEGIN \"l1\": BEGIN SET @z = 1; END \"l1\"; SET NEW.x = 2; END";
        let p = plan_in(Some(trigger), text, ansi).unwrap();
        assert_eq!(p.steps.len(), 3);
    }

    #[test]
    fn probe_name_is_deterministic() {
        let text = "CREATE PROCEDURE p() SELECT 1";
        let probe_of = |text: &str| {
            let p = plan_of(Some(routine(ObjectKind::Procedure, "p")), text).unwrap();
            p.steps[0].clone()
        };
        assert_eq!(probe_of(text), probe_of(text));
        let suffix = nc_core::ddl::probe_suffix(text);
        assert_eq!(suffix.len(), 8);
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(
            suffix,
            nc_core::ddl::probe_suffix("CREATE PROCEDURE p() SELECT 2")
        );
        assert_ne!(probe_of(text), probe_of("CREATE PROCEDURE p() SELECT 2"));
    }

    proptest::proptest! {
        #[test]
        fn header_parser_never_panics(s in ".*") {
            let _ = MySqlDialect.object_header(&s);
        }

        /// Split and plan never panic (re-review 3): any text, or a valid
        /// CREATE then soup with unterminated quotes and multibyte
        /// characters; new and edit mode, every kind, every lexer mode.
        #[test]
        fn split_and_plan_never_panic(
            head in proptest::prop_oneof![
                proptest::strategy::Just(""),
                proptest::strategy::Just("CREATE VIEW v AS SELECT 1;\nALTER VIEW "),
                proptest::strategy::Just("CREATE PROCEDURE v() SELECT 1;\nALTER PROCEDURE "),
                proptest::strategy::Just("CREATE TRIGGER v BEFORE INSERT ON t FOR EACH ROW BEGIN "),
            ],
            tail in proptest::prop_oneof![
                ".*",
                "[`\"]?(ALTER |(ALGORITHM=MERGE |DEFINER=`a`@`%` )?(VIEW|PROCEDURE) |RENAME |BEGIN |END \
                 |UNTIL |[a-zA-Zé1$]{1,4}|`[^`]{0,3}`?|\"[^\"]{0,3}\"?|'[^']{0,3}'?|[ .,();:=@\\n]|é|ệ){0,24}[éệ]?",
            ],
            mode in (proptest::bool::ANY, proptest::bool::ANY),
        ) {
            let text = format!("{head}{tail}");
            let mode = LexerMode { backslash_escapes: mode.0, ansi_quotes: mode.1 };
            for kind in [ObjectKind::View, ObjectKind::Procedure, ObjectKind::Function, ObjectKind::Trigger] {
                let original = ObjectRef { parent: Some("t".into()), ..routine(kind, "v") };
                for original in [None, Some(original)] {
                    let _ = plan_in(original, &text, mode);
                }
            }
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

    /// Guard: the editor's "New…" templates pass the checks an apply runs.
    /// The texts are a copy of what `ui/src/features/object-editor/objectTemplates.ts`
    /// produces (a vitest keeps the two equal).
    #[test]
    fn editor_templates_pass_the_new_object_checks() {
        let fixtures: serde_json::Value = serde_json::from_str(include_str!(
            "../../../ui/src/features/object-editor/objectTemplates.fixtures.json"
        ))
        .unwrap();
        for (kind, name, parent) in [
            (ObjectKind::View, "new_view", None),
            (ObjectKind::Procedure, "new_procedure", None),
            (ObjectKind::Function, "new_function", None),
            (ObjectKind::Trigger, "new_trigger", Some("table_name")),
        ] {
            let text = fixtures["MySql"][format!("{kind:?}")].as_str().unwrap();
            let mode = LexerMode::for_flavor(SqlFlavor::MySql);
            let statements: Vec<String> =
                nc_core::sql::split_object_statements(text, SqlFlavor::MySql, mode)
                    .into_iter()
                    .map(|s| s.text)
                    .collect();
            assert_eq!(statements.len(), 1, "{statements:?}");
            let edit = ObjectEdit {
                original: None,
                kind,
                database: "shop".into(),
                schema: None,
                text: text.into(),
                original_fingerprint: None,
            };
            let p = plan(&edit, &statements, &server(8, 0, 36), mode).unwrap();
            let id = &p.identity;
            assert_eq!(
                (
                    id.kind,
                    id.database.as_str(),
                    id.name.as_str(),
                    id.parent.as_deref()
                ),
                (kind, "shop", name, parent)
            );
        }
    }
}
