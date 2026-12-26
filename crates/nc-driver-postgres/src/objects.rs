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

use nc_core::ddl::{
    DdlStatement, Impact, ObjectEdit, ObjectHeader, ObjectOp, ObjectPlan, ObjectStep,
    ServerVersion, check_plan_statements, check_trailing_statements, explain, splice,
    unquote_ident,
};
use nc_core::sql::lexer::{Token, TokenKind, tokenize};
use nc_core::{
    LexerMode, NcError, NcResult, ObjectKind, ObjectRef, SqlDialect, SqlFlavor, TableRef, Value,
    codes,
};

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
                // `DROP VIEW` refuses it; it gets the server's error.
                kind => {
                    let (word, key) = match kind {
                        ObjectKind::View => ("VIEW", explain::PG_DROP_VIEW),
                        ObjectKind::Function => ("FUNCTION", explain::PG_DROP_FUNCTION),
                        ObjectKind::Procedure => ("PROCEDURE", explain::PG_DROP_PROCEDURE),
                        _ => return Err(not_implemented()),
                    };
                    // One overload: its types are rendered from the tokens
                    // `signature` read (names, numbers, quoted names and
                    // `. ( ) , [ ]` only), never copied as text. The
                    // explanation names the overload too.
                    let mut args = String::new();
                    if let (ObjectKind::Function | ObjectKind::Procedure, Some(sig)) =
                        (kind, &object.signature)
                    {
                        let types = signature(sig).ok_or_else(|| {
                            NcError::new(codes::APP_INTERNAL)
                                .with_detail("unreadable routine signature")
                        })?;
                        args = format!("({})", types.join(", "));
                    }
                    statement(format!("DROP {word} {}{args}", in_schema(name)), key)
                        .param("name", format!("{name}{args}"))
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

/// The `CREATE ..` header of a view, routine or trigger (see
/// [`SqlDialect::object_header`]):
///
/// - `CREATE [OR REPLACE] [RECURSIVE] VIEW name`, followed
///   by `(`, `AS` or `WITH`;
/// - `CREATE [OR REPLACE] FUNCTION|PROCEDURE name(args)`, with the
///   argument list read into [`pg_signature_types`];
/// - `CREATE [OR REPLACE] [CONSTRAINT] TRIGGER name {BEFORE|AFTER|INSTEAD
///   OF} events ON table`, the table followed by one of the clauses that may
///   come next. The trigger takes its table's schema.
///
/// A name is one or two parts (`schema.name`), each a plain word (ASCII
/// letters folded to lower case) or a `".."` identifier. Anything else is
/// `ddl.object_header_unrecognized`: a materialized or temporary view, a
/// catalog-qualified or `U&".."` name, a name over 63 bytes (the server
/// would cut it short), an argument it cannot read (`%TYPE`, a multi-word
/// type PG does not have), or a string
/// with a backslash in the arguments (it reads differently when
/// `standard_conforming_strings` is off).
pub(crate) fn header(stmt: &str) -> NcResult<ObjectHeader> {
    read_header(stmt).ok_or_else(|| NcError::new(codes::DDL_OBJECT_HEADER_UNRECOGNIZED))
}

/// The normalized identity types of a routine's argument list, as editor
/// text or [`ObjectRef::signature`](nc_core::ObjectRef) writes it: one per
/// argument but `OUT` ones, without argument names, modes (`VARIADIC` is
/// kept as a prefix) or defaults, each type through
/// [`normalize_pg_type`](crate::model::normalize_pg_type) without its typmod
/// and with one `[]` for any array (a routine's identity has neither), and
/// `bpchar` spelt `character`. Two spellings of one overload give the same
/// list.
///
/// Text it cannot read (unbalanced parentheses, an empty argument, `%TYPE`,
/// a character no type name has) gives the trimmed text as the only item,
/// which no readable list equals.
pub fn pg_signature_types(args: &str) -> Vec<String> {
    signature(args).unwrap_or_else(|| vec![args.trim().to_owned()])
}

/// [`pg_signature_types`], `None` for text it cannot read.
pub(crate) fn signature(args: &str) -> Option<Vec<String>> {
    let c = Cursor::new(args);
    signature_of(&c.tokens, args)
}

/// Words that start a type and so are never an argument name before one
/// (the server's column-name keywords of the type grammar).
const TYPE_KEYWORDS: &[&str] = &[
    "bigint",
    "bit",
    "boolean",
    "char",
    "character",
    "dec",
    "decimal",
    "float",
    "int",
    "integer",
    "interval",
    "national",
    "nchar",
    "numeric",
    "real",
    "setof",
    "smallint",
    "time",
    "timestamp",
    "varchar",
];
const ARG_MODES: &[&str] = &["in", "out", "inout", "variadic"];

/// The statement's tokens the server reads (no whitespace or comments).
struct Cursor<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(src: &'a str) -> Self {
        let tokens = tokenize(src, SqlFlavor::Postgres)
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

    /// Consumes the next token when it is the keyword `kw` (lower case).
    fn eat(&mut self, kw: &str) -> bool {
        let hit = self.peek().is_some_and(|t| is_word(self.src, t, kw));
        self.at += usize::from(hit);
        hit
    }

    fn expect(&mut self, kw: &str) -> Option<()> {
        self.eat(kw).then_some(())
    }

    fn next_is(&self, words: &[&str], puncts: &[&str]) -> bool {
        self.peek().is_some_and(|t| {
            words.iter().any(|w| is_word(self.src, t, w))
                || (t.kind == TokenKind::Punct && puncts.contains(&t.text(self.src)))
        })
    }

    /// A one- or two-part name: the parts and the byte range they span.
    fn name(&mut self, max_parts: usize) -> Option<(Option<String>, String, (usize, usize))> {
        let first = self.peek()?;
        let mut parts = Vec::new();
        let mut end;
        loop {
            let t = self.bump()?;
            parts.push(self.ident(t)?);
            end = t.end;
            if !self.next_is(&[], &["."]) {
                break;
            }
            self.at += 1;
        }
        if parts.len() > max_parts {
            return None;
        }
        let name = parts.pop()?;
        Some((parts.pop(), name, (first.start, end)))
    }

    /// One identifier as the server stores it.
    fn ident(&self, t: Token) -> Option<String> {
        let text = t.text(self.src);
        let name = match t.kind {
            // `U&".."` (a Unicode-escaped name) is not read.
            TokenKind::Word if self.next_is(&[], &["&"]) && text.eq_ignore_ascii_case("u") => {
                return None;
            }
            TokenKind::Word => text.to_ascii_lowercase(),
            TokenKind::QuotedIdent => unquote_ident(text, '"')?,
            _ => return None,
        };
        (!name.is_empty() && name.len() <= MAX_NAME_BYTES).then_some(name)
    }
}

fn is_word(src: &str, t: Token, kw: &str) -> bool {
    t.kind == TokenKind::Word && t.text(src).eq_ignore_ascii_case(kw)
}

fn is_punct(src: &str, t: Token, p: &str) -> bool {
    t.kind == TokenKind::Punct && t.text(src) == p
}

fn read_header(stmt: &str) -> Option<ObjectHeader> {
    let mut c = Cursor::new(stmt);
    c.expect("create")?;
    let or_replace = c.eat("or");
    if or_replace {
        c.expect("replace")?;
    }
    // A temporary view goes to the session's `pg_temp_N`, which no
    // unqualified name resolves to before it exists: not read.
    if c.next_is(&["temp", "temporary"], &[]) {
        return None;
    }
    let view_only = c.eat("recursive");
    let constraint = !view_only && c.eat("constraint");
    let kind = match c
        .bump()
        .map(|t| t.text(stmt).to_ascii_lowercase())
        .as_deref()
    {
        Some("view") if !constraint => ObjectKind::View,
        Some("function") if !view_only && !constraint => ObjectKind::Function,
        Some("procedure") if !view_only && !constraint => ObjectKind::Procedure,
        Some("trigger") if !view_only => ObjectKind::Trigger,
        _ => return None,
    };
    // A trigger's name is never qualified: it lives in its table's schema.
    let max_parts = if kind == ObjectKind::Trigger { 1 } else { 2 };
    let (mut schema, name, name_span) = c.name(max_parts)?;
    let (mut table, mut table_span, mut signature) = (None, None, None);
    let follows = match kind {
        ObjectKind::View => c.next_is(&["as", "with"], &["("]),
        ObjectKind::Trigger => {
            if !(c.eat("before") || c.eat("after") || (c.eat("instead") && c.eat("of"))) {
                return None;
            }
            // Events (`INSERT OR UPDATE OF a, b`) up to `ON`, a reserved
            // word no unquoted column name can be.
            let mut events = 0;
            loop {
                let t = c.bump()?;
                if is_word(stmt, t, "on") {
                    if events == 0 {
                        return None;
                    }
                    break;
                }
                match t.kind {
                    TokenKind::Word | TokenKind::QuotedIdent => {}
                    TokenKind::Punct if is_punct(stmt, t, ",") => {}
                    _ => return None,
                }
                events += 1;
            }
            let (table_schema, t, span) = c.name(2)?;
            table_span = Some(span);
            schema = table_schema;
            table = Some(t);
            const NEXT: &[&str] = &[
                "from",
                "not",
                "deferrable",
                "initially",
                "referencing",
                "for",
                "when",
                "execute",
            ];
            c.next_is(NEXT, &[])
        }
        _ => {
            if !c.next_is(&[], &["("]) {
                return None;
            }
            let open = c.at + 1;
            let close = closing_paren(&c.tokens, stmt, open)?;
            signature = Some(signature_of(&c.tokens[open..close], stmt)?);
            // Routine options (`RETURNS`, `LANGUAGE`, `AS`, ..) are words.
            c.tokens
                .get(close + 1)
                .is_none_or(|t| matches!(t.kind, TokenKind::Word | TokenKind::Terminator))
        }
    };
    follows.then_some(ObjectHeader {
        kind,
        schema,
        name,
        signature,
        definer: None,
        or_replace,
        name_span,
        table,
        table_span,
    })
}

/// Index of the `)` that closes the parenthesis opened before `from`.
fn closing_paren(tokens: &[Token], src: &str, from: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, t) in tokens.iter().enumerate().skip(from) {
        if t.kind == TokenKind::Terminator {
            return None;
        }
        if is_punct(src, *t, "(") {
            depth += 1;
        } else if is_punct(src, *t, ")") {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
    }
    None
}

/// The identity types of the arguments in `tokens` (an argument list
/// without its parentheses).
fn signature_of(tokens: &[Token], src: &str) -> Option<Vec<String>> {
    let mut args: Vec<&[Token]> = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (i, t) in tokens.iter().enumerate() {
        match t.kind {
            TokenKind::Terminator => return None,
            // A backslash reads differently with `standard_conforming_strings`.
            TokenKind::StringLit if t.text(src).contains('\\') => return None,
            TokenKind::Punct => match t.text(src) {
                "(" | "[" => depth += 1,
                ")" | "]" => depth = depth.checked_sub(1)?,
                "," if depth == 0 => {
                    args.push(&tokens[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    if tokens.is_empty() {
        return Some(Vec::new());
    }
    args.push(&tokens[start..]);
    let types = args
        .into_iter()
        .map(|a| arg_type(a, src))
        .collect::<Option<Vec<_>>>()?;
    Some(types.into_iter().flatten().collect())
}

/// One argument's identity type; `Some(None)` for an `OUT` argument.
fn arg_type(arg: &[Token], src: &str) -> Option<Option<String>> {
    let mut a = arg;
    // `DEFAULT expr` / `= expr` ends the type.
    let mut depth = 0usize;
    for (i, t) in a.iter().enumerate() {
        match t.text(src) {
            "(" | "[" if t.kind == TokenKind::Punct => depth += 1,
            ")" | "]" if t.kind == TokenKind::Punct => depth = depth.saturating_sub(1),
            _ if depth == 0 && (is_word(src, *t, "default") || is_punct(src, *t, "=")) => {
                if i + 1 == a.len() {
                    return None;
                }
                a = &a[..i];
                break;
            }
            _ => {}
        }
    }
    let word = |t: Option<&Token>| {
        t.filter(|t| t.kind == TokenKind::Word)
            .map(|t| t.text(src).to_ascii_lowercase())
    };
    let mode_at =
        |a: &[Token], i: usize| word(a.get(i)).filter(|w| ARG_MODES.contains(&w.as_str()));
    // `[mode] [name] type` or `name mode type`.
    let mode = if let Some(m) = mode_at(a, 0) {
        a = &a[1..];
        if starts_with_name(a, src) {
            a = &a[1..];
        }
        Some(m)
    } else if let Some(m) = mode_at(a, 1).filter(|_| is_name_token(a[0], src)) {
        a = &a[2..];
        Some(m)
    } else {
        if starts_with_name(a, src) {
            a = &a[1..];
        }
        None
    };
    let ty = identity_type(&type_text(a, src)?)?;
    Some(match mode.as_deref() {
        Some("out") => None,
        Some("variadic") => Some(format!("VARIADIC {ty}")),
        _ => Some(ty),
    })
}

/// Whether `t` may be an argument name.
fn is_name_token(t: Token, src: &str) -> bool {
    match t.kind {
        TokenKind::QuotedIdent => true,
        TokenKind::Word => !TYPE_KEYWORDS.contains(&t.text(src).to_ascii_lowercase().as_str()),
        _ => false,
    }
}

/// Whether `a` is `name type..`: a name followed by a word or quoted name
/// that starts a type (`double precision` and `t ARRAY` are types).
fn starts_with_name(a: &[Token], src: &str) -> bool {
    let [first, second, ..] = a else {
        return false;
    };
    is_name_token(*first, src)
        && matches!(second.kind, TokenKind::Word | TokenKind::QuotedIdent)
        && !is_word(src, *second, "array")
        && !(is_word(src, *first, "double") && is_word(src, *second, "precision"))
}

/// The type in `a` as text: words lower case, a quoted name the server
/// would print bare unquoted, single spaces. Only names, numbers and
/// `. ( ) , [ ]` (commas inside parentheses) may appear.
fn type_text(a: &[Token], src: &str) -> Option<String> {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut prev: Option<&str> = None;
    for t in a {
        let text = t.text(src);
        let piece = match t.kind {
            TokenKind::Word => text.to_ascii_lowercase(),
            TokenKind::QuotedIdent => {
                let name = unquote_ident(text, '"').filter(|n| !n.is_empty())?;
                if crate::model::is_bare_identifier(&name) {
                    name
                } else {
                    text.to_owned()
                }
            }
            TokenKind::Number => text.to_owned(),
            TokenKind::Punct => {
                match text {
                    "(" | "[" => depth += 1,
                    ")" | "]" => depth = depth.checked_sub(1)?,
                    "," if depth > 0 => {}
                    "." => {}
                    _ => return None,
                }
                text.to_owned()
            }
            _ => return None,
        };
        let glued = prev.is_none_or(|p| matches!(p, "." | "(" | "["))
            || matches!(text, "." | "(" | ")" | "[" | "]" | ",");
        if !glued {
            out.push(' ');
        }
        out.push_str(&piece);
        prev = Some(text);
    }
    (depth == 0 && !out.is_empty()).then_some(out)
}

/// The multi-word type spellings `pg_get_function_identity_arguments`
/// prints.
const MULTI_WORD_TYPES: &[&str] = &[
    "double precision",
    "character varying",
    "bit varying",
    "timestamp with time zone",
    "timestamp without time zone",
    "time with time zone",
    "time without time zone",
];
const INTERVAL_FIELDS: &[&str] = &["year", "month", "day", "hour", "minute", "second", "to"];

/// `normalize_pg_type` as a routine's identity prints it: without the
/// typmod or interval fields, at most one `[]`, `nchar` / `national ..` /
/// `bpchar` as `character [varying]`. `None` for an empty type or words
/// outside a quoted name that make no type PG has.
fn identity_type(t: &str) -> Option<String> {
    let normalized = crate::model::normalize_pg_type(t);
    let mut out = String::with_capacity(normalized.len());
    let (mut quoted, mut depth) = (false, 0usize);
    let mut unquoted_space = false;
    for c in normalized.chars() {
        if c == '"' && depth == 0 {
            quoted = !quoted;
        } else if !quoted && c == '(' {
            depth += 1;
            continue;
        } else if !quoted && c == ')' {
            depth = depth.saturating_sub(1);
            continue;
        }
        if depth == 0 {
            unquoted_space |= !quoted && c == ' ';
            out.push(c);
        }
    }
    let mut base = out.as_str();
    let mut array = false;
    while let Some(rest) = base.strip_suffix("[]") {
        base = rest;
        array = true;
    }
    let base = match base.trim_end() {
        "" => return None,
        "bpchar" | "nchar" | "national char" | "national character" => "character",
        "nchar varying" | "national char varying" | "national character varying" => {
            "character varying"
        }
        b if b
            .strip_prefix("interval ")
            .is_some_and(|fields| fields.split(' ').all(|f| INTERVAL_FIELDS.contains(&f))) =>
        {
            "interval"
        }
        b if unquoted_space && !MULTI_WORD_TYPES.contains(&b) => return None,
        b => b,
    };
    Some(if array {
        format!("{base}[]")
    } else {
        base.to_owned()
    })
}

/// How an object edit is applied (see [`SqlDialect::plan_object_apply`]).
/// Every statement runs in the apply transaction.
///
/// - New object: the statements as written.
/// - View, or a routine with the same identity types (`pg_signature_types`
///   of `original.signature`; an original without a signature counts as
///   the same): `CREATE OR REPLACE` (inserted after `CREATE` when
///   missing). A change of a view's columns or a function's result type is
///   refused by the server, whose message the apply shows.
/// - Routine with other identity types: `DROP` of the original overload,
///   then the `CREATE`.
/// - Trigger: `CREATE OR REPLACE TRIGGER` from PG 14; before 14, and for a
///   constraint trigger (which PG never replaces), `DROP TRIGGER .. ON` its
///   table, then the `CREATE`.
///
/// When editing, the `CREATE` gets the original's `"schema"."name"` at the
/// header's `name_span` (a trigger: its table's, at the table's span), so
/// the session's `search_path` does not pick the object.
///
/// Statements after the `CREATE` must be on the allow-list of
/// [`check_trailing_statements`] and run as written, in the same
/// transaction. A step that is not one statement is refused
/// ([`check_plan_statements`]).
///
/// A trailing `ALTER FUNCTION|PROCEDURE` with an argument list must name
/// the header's overload (`ddl.object_body_unbalanced`).
///
/// A new trigger (an editor tab of kind `Trigger`) may start with plain
/// `CREATE FUNCTION` statements, its trigger function, before the `CREATE
/// TRIGGER` (`OR REPLACE` there is refused: the tab never replaces an
/// existing function): each is a step of the same transaction, and the
/// rest of the plan (header, allow-list, identity) is the trigger's.
pub(crate) fn plan(
    edit: &ObjectEdit,
    statements: &[String],
    server: &ServerVersion,
    mode: LexerMode,
) -> NcResult<ObjectPlan> {
    let mut functions = 0;
    if edit.original.is_none() && edit.kind == ObjectKind::Trigger {
        // Plain `CREATE FUNCTION`: the trigger's tab never replaces one.
        let n = statements
            .iter()
            .take_while(|s| {
                header(s).is_ok_and(|h| h.kind == ObjectKind::Function && !h.or_replace)
            })
            .count();
        // Only before a trigger: a function alone is a new function.
        if statements
            .get(n)
            .is_some_and(|s| header(s).is_ok_and(|h| h.kind == ObjectKind::Trigger))
        {
            functions = n;
        }
    }
    let (functions, statements) = statements.split_at(functions);
    let (create, rest) = statements
        .split_first()
        .ok_or_else(|| NcError::new(codes::DDL_OBJECT_HEADER_UNRECOGNIZED))?;
    let h = header(create)?;
    // Where an unqualified name resolves (Task 14 sets the search_path).
    let schema = match &edit.original {
        Some(original) => original.schema.as_deref(),
        None => edit.schema.as_deref(),
    };
    check_trailing_statements(&h, schema, rest, SqlFlavor::Postgres, mode)?;
    if let Some(types) = &h.signature
        && rest.iter().any(|sql| !same_overload(sql, types))
    {
        return Err(NcError::new(codes::DDL_OBJECT_BODY_UNBALANCED));
    }
    let signature = h.signature.as_ref().map(|types| types.join(", "));
    let identity = match &edit.original {
        // The original's signature text, unless the overload changed.
        Some(original) => ObjectRef {
            name: h.name.clone(),
            signature: match &original.signature {
                Some(s) if h.signature.as_ref() == Some(&pg_signature_types(s)) => Some(s.clone()),
                _ => signature,
            },
            ..original.clone()
        },
        None => ObjectRef {
            kind: h.kind,
            database: edit.database.clone(),
            schema: h.schema.clone().or_else(|| edit.schema.clone()),
            name: h.name.clone(),
            parent: h.table.clone(),
            signature,
        },
    };
    let name_of = |h: &ObjectHeader| match &h.signature {
        Some(types) => format!("{}({})", h.name, types.join(", ")),
        None => h.name.clone(),
    };
    let name = name_of(&h);
    let statement =
        |sql: String, key: &str| DdlStatement::new(sql, Impact::Instant, key).param("name", &name);
    let run = |sql: String, key: &str, recreates: bool| ObjectStep::Run {
        statement: statement(sql, key),
        recreates,
    };
    let mut steps = Vec::new();
    for sql in functions {
        let statement = DdlStatement::new(sql.clone(), Impact::Instant, explain::PG_CREATE_OBJECT)
            .param("name", name_of(&header(sql)?));
        steps.push(ObjectStep::Run {
            statement,
            recreates: false,
        });
    }
    match &edit.original {
        None => steps.push(run(create.clone(), explain::PG_CREATE_OBJECT, false)),
        Some(original) => {
            h.check_identity(original, original.schema.as_deref(), false)?;
            // The original's qualified name (a trigger's: its table's), so
            // the session's `search_path` does not pick the object.
            let in_schema = |name: &str| {
                PgDialect.qualified(&TableRef {
                    database: original.database.clone(),
                    schema: original.schema.clone(),
                    name: name.to_owned(),
                })
            };
            let edits = match (&h.table, h.table_span) {
                (Some(table), Some(span)) => vec![(span, in_schema(table))],
                _ => vec![(h.name_span, in_schema(&h.name))],
            };
            let create = &splice(create, edits);
            let drop = || {
                render(&ObjectOp::DropObject {
                    object: original.clone(),
                })
                .map(|mut s| s.remove(0))
            };
            let signature_changed = original
                .signature
                .as_deref()
                .is_some_and(|s| h.signature.as_ref() != Some(&pg_signature_types(s)));
            let trigger_recreated = h.kind == ObjectKind::Trigger
                && (!server.at_least(14, 0, 0) || is_constraint_trigger(create));
            if signature_changed {
                // The DROP keeps its explanation's `name`: the old overload.
                let mut statement = drop()?;
                statement.explain_key = explain::PG_SIGNATURE_CHANGED.into();
                steps.push(ObjectStep::Run {
                    statement,
                    recreates: true,
                });
                steps.push(run(create.clone(), explain::PG_SIGNATURE_CHANGED, true));
            } else if trigger_recreated {
                let table = original.parent.clone().unwrap_or_default();
                for sql in [drop()?.sql, create.clone()] {
                    steps.push(ObjectStep::Run {
                        statement: statement(sql, explain::PG_TRIGGER_RECREATE)
                            .param("table", &table),
                        recreates: true,
                    });
                }
            } else {
                let sql = if h.or_replace {
                    create.clone()
                } else {
                    nc_core::ddl::insert_or_replace(create, SqlFlavor::Postgres)
                };
                steps.push(run(sql, explain::PG_REPLACE_OBJECT, false));
            }
        }
    }
    for sql in rest {
        steps.push(run(sql.clone(), explain::PG_OBJECT_STATEMENT, false));
    }
    let plan = ObjectPlan::new(steps, identity);
    check_plan_statements(&plan, SqlFlavor::Postgres, mode)?;
    Ok(plan)
}

/// Whether `stmt`, when it is `ALTER FUNCTION|PROCEDURE [s.]name(args)`
/// (a trailing statement the allow-list passed), names the overload with
/// identity `types`. Without an argument list, or another statement: true.
fn same_overload(stmt: &str, types: &[String]) -> bool {
    let t = Cursor::new(stmt).tokens;
    let routine = t.first().is_some_and(|&a| is_word(stmt, a, "alter"))
        && t.get(1)
            .is_some_and(|&k| is_word(stmt, k, "function") || is_word(stmt, k, "procedure"));
    let open = if t.get(3).is_some_and(|&d| is_punct(stmt, d, ".")) {
        5
    } else {
        3
    };
    if !routine || !t.get(open).is_some_and(|&p| is_punct(stmt, p, "(")) {
        return true;
    }
    closing_paren(&t, stmt, open + 1)
        .and_then(|close| signature_of(&t[open + 1..close], stmt))
        .is_some_and(|found| found == types)
}

/// `CREATE [OR REPLACE] CONSTRAINT TRIGGER ..`.
fn is_constraint_trigger(stmt: &str) -> bool {
    let mut c = Cursor::new(stmt);
    c.eat("create") && (!c.eat("or") || c.eat("replace")) && c.eat("constraint")
}

#[cfg(test)]
mod tests {
    use super::*;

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
                signature: None,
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
    fn drop_routine_overload_by_signature() {
        let routine = |kind, signature: &str| ObjectOp::DropObject {
            object: ObjectRef {
                signature: Some(signature.into()),
                ..match object(kind, "s", "f\"x", None) {
                    ObjectOp::DropObject { object } => object,
                    _ => unreachable!(),
                }
            },
        };
        let s = one(&routine(
            ObjectKind::Function,
            "a integer, OUT b text, VARIADIC c integer[]",
        ));
        assert_eq!(
            s.sql,
            "DROP FUNCTION \"s\".\"f\"\"x\"(integer, VARIADIC integer[])"
        );
        assert_eq!(s.explain_key, explain::PG_DROP_FUNCTION);
        // The explanation names the overload.
        assert_eq!(s.params["name"], "f\"x(integer, VARIADIC integer[])");
        let s = one(&routine(
            ObjectKind::Procedure,
            "IN a s.\"My \"\"T\"\"\", b timestamp with time zone",
        ));
        assert_eq!(
            s.sql,
            "DROP PROCEDURE \"s\".\"f\"\"x\"(s.\"My \"\"T\"\"\", timestamp with time zone)"
        );
        assert_eq!(
            one(&routine(ObjectKind::Function, "")).sql,
            "DROP FUNCTION \"s\".\"f\"\"x\"()"
        );
        // A signature that could carry more SQL is refused, never rendered.
        for bad in [
            "integer); DROP TABLE t; --",
            "integer) CASCADE",
            "integer, text) --",
            "integer; DROP TABLE t",
            "U&\"\\0061\"",
            "a tbl.col%TYPE",
            "\"unterminated",
            "$1",
            // An empty type would name the zero-argument overload.
            "(integer)",
            "integer, ()",
        ] {
            let e = render(&routine(ObjectKind::Function, bad)).unwrap_err();
            assert_eq!(e.code, codes::APP_INTERNAL, "{bad}");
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

    fn header_of(stmt: &str) -> ObjectHeader {
        PgDialect
            .object_header(stmt)
            .unwrap_or_else(|e| panic!("{stmt}: {e:?}"))
    }

    fn name_text(stmt: &str) -> &str {
        let (start, end) = header_of(stmt).name_span;
        &stmt[start..end]
    }

    fn types(v: &[&str]) -> Option<Vec<String>> {
        Some(v.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn header_parses_quoted_and_qualified_names() {
        let stmt = "CREATE VIEW \"My \"\"S\"\"\".\"vüe\" AS SELECT 1";
        assert_eq!(
            header_of(stmt),
            ObjectHeader {
                kind: ObjectKind::View,
                schema: Some("My \"S\"".into()),
                name: "vüe".into(),
                signature: None,
                definer: None,
                or_replace: false,
                name_span: (12, 29),
                table: None,
                table_span: None,
            }
        );
        assert_eq!(name_text(stmt), "\"My \"\"S\"\"\".\"vüe\"");
        // Unquoted names fold ASCII letters only, as the server does.
        let h = header_of("create view Shop . ÀView as select 1");
        assert_eq!(
            (h.schema.as_deref(), h.name.as_str()),
            (Some("shop"), "Àview")
        );
        assert_eq!(
            name_text("create view Shop . ÀView as select 1"),
            "Shop . ÀView"
        );
        // Vietnamese names: spans stay on char boundaries.
        let stmt = "CREATE FUNCTION \"Việt\".tên_hàm() RETURNS int LANGUAGE sql AS 'SELECT 1'";
        let h = header_of(stmt);
        assert_eq!(h.kind, ObjectKind::Function);
        assert_eq!(
            (h.schema.as_deref(), h.name.as_str()),
            (Some("Việt"), "tên_hàm")
        );
        assert_eq!(name_text(stmt), "\"Việt\".tên_hàm");
        assert_eq!(h.signature, types(&[]));
        // Without a schema.
        let h = header_of("CREATE VIEW v (a, b) AS SELECT 1, 2");
        assert_eq!((h.schema, h.name.as_str()), (None, "v"));
        // 63 bytes fit; the server would cut a longer name short.
        let fits = "ệ".repeat(21);
        assert_eq!(
            header_of(&format!("CREATE VIEW \"{fits}\" AS SELECT 1")).name,
            fits
        );
    }

    #[test]
    fn header_skips_comments_and_or_replace() {
        let h = header_of("/* x */ CREATE OR REPLACE VIEW v AS SELECT 1");
        assert!(h.or_replace);
        assert_eq!(h.name, "v");
        assert!(!header_of("CREATE VIEW v AS SELECT 1").or_replace);
        // Nested block comments and line comments, also between words.
        let stmt = "/* a /* nested */ CREATE VIEW no */ -- CREATE VIEW no\n\
                    CREATE /* x */ OR -- y\n REPLACE RECURSIVE VIEW \"r\" (n) AS SELECT 1";
        let h = header_of(stmt);
        assert!(h.or_replace);
        assert_eq!((h.kind, h.name.as_str()), (ObjectKind::View, "r"));
        assert_eq!(name_text(stmt), "\"r\"");
        let h = header_of("CREATE VIEW v WITH (security_barrier) AS SELECT 1");
        assert_eq!(h.name, "v");
        // A dollar-quoted body may hold anything.
        let h = header_of(
            "CREATE PROCEDURE p() LANGUAGE sql AS $body$ CREATE VIEW x AS SELECT 1; $body$",
        );
        assert_eq!((h.kind, h.name.as_str()), (ObjectKind::Procedure, "p"));
        assert_eq!(h.signature, types(&[]));
    }

    #[test]
    fn pg_header_reads_signature_and_trigger_table() {
        let h = header_of(
            "CREATE FUNCTION s.f(a int, OUT b text, VARIADIC c int[]) RETURNS text \
             LANGUAGE sql AS $$ SELECT 'x' $$",
        );
        assert_eq!(h.kind, ObjectKind::Function);
        assert_eq!((h.schema.as_deref(), h.name.as_str()), (Some("s"), "f"));
        assert_eq!(h.signature, types(&["integer", "VARIADIC integer[]"]));
        let h = header_of(
            "CREATE TRIGGER trg BEFORE INSERT ON s.t FOR EACH ROW EXECUTE FUNCTION s.fn()",
        );
        assert_eq!(h.kind, ObjectKind::Trigger);
        assert_eq!(h.name, "trg");
        assert_eq!(h.schema.as_deref(), Some("s"));
        assert_eq!(h.table.as_deref(), Some("t"));
        assert_eq!(h.signature, None);

        // Modes, names, defaults (with commas and parentheses), quoted and
        // multi-word types.
        let h = header_of(
            "CREATE OR REPLACE FUNCTION \"S\".\"F\"(INOUT a text, x character varying(10) \
             DEFAULT 'y, (z', \"b\" \"My T\"[] = ARRAY[(1), 2], IN c s.\"T\", d OUT int, \
             double precision, double double precision, e int ARRAY, mytype ARRAY, \
             timestamp(3) with time zone, \"Mixed\" numeric(10,2)) RETURNS int AS $f$ $f$",
        );
        assert!(h.or_replace);
        assert_eq!((h.schema.as_deref(), h.name.as_str()), (Some("S"), "F"));
        assert_eq!(
            h.signature,
            types(&[
                "text",
                "character varying",
                "\"My T\"[]",
                "s.\"T\"",
                "double precision",
                "double precision",
                "integer[]",
                "mytype[]",
                "timestamp with time zone",
                "numeric",
            ])
        );
        // Comments inside the argument list.
        let h = header_of("CREATE PROCEDURE p(/* (, */ a int -- ), x\n, b text) AS $$ $$");
        assert_eq!(h.signature, types(&["integer", "text"]));

        let stmt = "CREATE OR REPLACE CONSTRAINT TRIGGER \"T g\" AFTER UPDATE OF a, \"on\" \
                    OR DELETE ON \"S\".\"t2\" DEFERRABLE INITIALLY DEFERRED \
                    FOR EACH ROW EXECUTE PROCEDURE f()";
        let h = header_of(stmt);
        assert!(h.or_replace);
        assert_eq!(h.name, "T g");
        assert_eq!(name_text(stmt), "\"T g\"");
        assert_eq!(
            (h.schema.as_deref(), h.table.as_deref()),
            (Some("S"), Some("t2"))
        );
        let h = header_of(
            "CREATE TRIGGER trg INSTEAD OF INSERT ON v FOR EACH ROW EXECUTE FUNCTION f()",
        );
        assert_eq!((h.schema, h.table.as_deref()), (None, Some("v")));
    }

    #[test]
    fn pg_signature_types_normalize() {
        assert_eq!(
            pg_signature_types("a integer, b character varying"),
            pg_signature_types("int4, varchar")
        );
        assert_eq!(
            pg_signature_types("x int DEFAULT 1, OUT y text"),
            vec!["integer"]
        );
        assert!(pg_signature_types("").is_empty());
        assert!(pg_signature_types("  ").is_empty());
        // What `pg_get_function_identity_arguments` prints equals the
        // spellings an editor may use (typmods and array dimensions are not
        // part of a routine's identity).
        let cases = [
            ("IN a integer", "int"),
            ("INOUT a text, x character varying", "text, varchar(10)"),
            (
                "x s.\"My T\", y timestamp with time zone, z numeric[]",
                "\"s\".\"My T\", timestamptz, numeric(10,2)[][]",
            ),
            (
                "\"Mixed\" integer, double precision",
                "pg_catalog.int4, float8",
            ),
            (
                "a character, b bit, c \"char\"",
                "char(5), bit(3), \"char\"",
            ),
            ("a character", "bpchar"),
            ("VARIADIC c integer[]", "VARIADIC int ARRAY"),
            ("a time without time zone, b real", "time(3), float(24)"),
            (
                "a interval, b interval, c interval, d interval",
                "interval day to second, interval YEAR TO MONTH, interval second(2), interval(3)",
            ),
            (
                "a character, b character varying, c character, d character varying",
                "nchar(3), national character varying(4), national char, nchar varying(2)",
            ),
            (
                "a character varying, b bit varying",
                "char varying(3), bit varying(5)",
            ),
        ];
        for (identity, editor) in cases {
            assert_eq!(
                pg_signature_types(identity),
                pg_signature_types(editor),
                "{identity} / {editor}"
            );
        }
        assert_eq!(pg_signature_types("IN a integer"), vec!["integer"]);
        assert_ne!(
            pg_signature_types("\"MyType\""),
            pg_signature_types("mytype"),
            "quoted names keep their case"
        );
        // Text it cannot read never matches a readable list.
        for garbage in [
            "a tbl.col%TYPE",
            "integer)",
            "int,",
            "a int DEFAULT",
            "a int4 range",
            "interval day foo",
            "(integer)",
            "()",
            "integer, (text)",
        ] {
            let t = pg_signature_types(garbage);
            assert_eq!(t, vec![garbage.trim().to_owned()], "{garbage}");
        }
    }

    #[test]
    fn header_unrecognized_errors() {
        let unreadable = [
            "SELECT 1",
            "",
            "-- CREATE VIEW v AS SELECT 1",
            "/* CREATE VIEW v */",
            "/* unterminated CREATE VIEW v AS SELECT 1",
            "CREATE TABLE t (a int)",
            "CREATE MATERIALIZED VIEW m AS SELECT 1",
            "CREATE TEMP FUNCTION f() RETURNS int AS $$ $$",
            // A temporary view goes to the session's own schema.
            "CREATE TEMP VIEW v AS SELECT 1",
            "CREATE OR REPLACE TEMPORARY VIEW v AS SELECT 1",
            "CREATE TEMP RECURSIVE VIEW r (n) AS SELECT 1",
            "CREATE TEMP VIEW s.v AS SELECT 1",
            // A type PG has no multi-word spelling for.
            "CREATE FUNCTION f(a int4 range) RETURNS int AS $$ $$",
            "CREATE FUNCTION f(a interval day foo) RETURNS int AS $$ $$",
            "CREATE FUNCTION f((integer)) RETURNS int AS $$ $$",
            "CREATE OR VIEW v AS SELECT 1",
            // Unicode-escaped names are not read.
            "CREATE VIEW U&\"d\\0061t\" AS SELECT 1",
            "CREATE VIEW s.U&\"x\" AS SELECT 1",
            "CREATE FUNCTION u&\"f\"() RETURNS int AS $$ $$",
            // A catalog-qualified name, an empty or unterminated name.
            "CREATE VIEW a.b.c AS SELECT 1",
            "CREATE VIEW \"\" AS SELECT 1",
            "CREATE VIEW \"v AS SELECT 1",
            "CREATE VIEW s. AS SELECT 1",
            "CREATE VIEW 'v' AS SELECT 1",
            "CREATE VIEW 1v AS SELECT 1",
            "CREATE VIEW v",
            "CREATE VIEW v; DROP TABLE t; AS SELECT 1",
            "CREATE VIEW AS SELECT 1",
            // Arguments it cannot read with certainty.
            "CREATE FUNCTION f(a tbl.col%TYPE) RETURNS int AS $$ $$",
            "CREATE FUNCTION f(a int DEFAULT 'x\\') RETURNS int AS $$ $$",
            "CREATE FUNCTION f(a int",
            "CREATE FUNCTION f(a int,) RETURNS int AS $$ $$",
            "CREATE FUNCTION f(a int DEFAULT) RETURNS int AS $$ $$",
            "CREATE FUNCTION f(a $1) RETURNS int AS $$ $$",
            "CREATE FUNCTION f(a int; DROP TABLE t) RETURNS int AS $$ $$",
            "CREATE FUNCTION f(a int)) RETURNS int AS $$ $$",
            "CREATE FUNCTION f RETURNS int AS $$ $$",
            // Trigger names are not qualified; the table must follow ON.
            "CREATE TRIGGER s.trg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
            "CREATE TRIGGER trg BEFORE INSERT ON t",
            "CREATE TRIGGER trg BEFORE INSERT FOR EACH ROW EXECUTE FUNCTION f()",
            "CREATE TRIGGER trg ON t FOR EACH ROW EXECUTE FUNCTION f()",
            "CREATE TRIGGER trg BEFORE ON ON t FOR EACH ROW EXECUTE FUNCTION f()",
        ];
        for stmt in unreadable {
            let e = PgDialect.object_header(stmt).unwrap_err();
            assert_eq!(e.code, codes::DDL_OBJECT_HEADER_UNRECOGNIZED, "{stmt}");
        }
        // The server would cut a name over 63 bytes short.
        let long = format!("CREATE VIEW \"{}a\" AS SELECT 1", "ệ".repeat(21));
        let e = PgDialect.object_header(&long).unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_HEADER_UNRECOGNIZED);
    }

    fn pg(major: u16) -> ServerVersion {
        ServerVersion {
            product: nc_core::ddl::SqlProduct::Postgres,
            major,
            minor: 0,
            patch: 0,
        }
    }

    fn original(kind: ObjectKind, name: &str, signature: Option<&str>) -> ObjectRef {
        ObjectRef {
            kind,
            database: "app".into(),
            schema: Some("s".into()),
            name: name.into(),
            parent: (kind == ObjectKind::Trigger).then(|| "t".into()),
            signature: signature.map(str::to_owned),
        }
    }

    fn plan_of(original: Option<ObjectRef>, text: &str, major: u16) -> NcResult<ObjectPlan> {
        let kind = original.as_ref().map_or(ObjectKind::Function, |o| o.kind);
        plan_with(kind, original, text, major)
    }

    /// The plan of `text` in an editor tab of `kind`.
    fn plan_with(
        kind: ObjectKind,
        original: Option<ObjectRef>,
        text: &str,
        major: u16,
    ) -> NcResult<ObjectPlan> {
        let statements: Vec<String> = nc_core::sql::split_object_statements(
            text,
            SqlFlavor::Postgres,
            nc_core::LexerMode::for_flavor(SqlFlavor::Postgres),
        )
        .into_iter()
        .map(|s| s.text)
        .collect();
        let edit = ObjectEdit {
            kind,
            original,
            database: "app".into(),
            schema: Some("s".into()),
            text: text.into(),
            original_fingerprint: None,
        };
        plan(
            &edit,
            &statements,
            &pg(major),
            nc_core::LexerMode::for_flavor(SqlFlavor::Postgres),
        )
    }

    /// Task 21's PG "New… trigger" template: the trigger function, then
    /// `CREATE TRIGGER … EXECUTE FUNCTION` (plan, Task 21 `objectTemplates`).
    const TRIGGER_TEMPLATE: &str = "CREATE FUNCTION s.new_trigger_fn()\n\
        RETURNS trigger\n\
        LANGUAGE plpgsql\n\
        AS $$\n\
        BEGIN\n\
        \x20 RETURN NEW;\n\
        END;\n\
        $$;\n\
        \n\
        CREATE TRIGGER new_trigger\n\
        BEFORE INSERT ON s.t\n\
        FOR EACH ROW\n\
        EXECUTE FUNCTION s.new_trigger_fn();\n";

    /// Ruling round 4: in a new trigger's tab, `CREATE FUNCTION` statements
    /// (round 5: not `OR REPLACE`) may come before the `CREATE TRIGGER`;
    /// each is a step of the one transaction, and the allow-list follows
    /// the trigger.
    #[test]
    fn pg_new_trigger_template_creates_its_function_first() {
        let (function, trigger) = TRIGGER_TEMPLATE.split_once(";\n\n").unwrap();
        let trigger = trigger.trim_end().trim_end_matches(';');
        let p = plan_with(ObjectKind::Trigger, None, TRIGGER_TEMPLATE, 16).unwrap();
        assert!(!p.recreates);
        assert_eq!(
            runs(&p),
            vec![
                step(
                    function,
                    false,
                    explain::PG_CREATE_OBJECT,
                    "new_trigger_fn()"
                ),
                step(trigger, false, explain::PG_CREATE_OBJECT, "new_trigger"),
            ]
        );
        // Two functions, then the trigger and its allow-listed tail.
        let text = format!(
            "CREATE FUNCTION s.g() RETURNS int LANGUAGE sql AS 'SELECT 1';\n{TRIGGER_TEMPLATE}\
             COMMENT ON TRIGGER new_trigger ON s.t IS 'x';"
        );
        let r = runs(&plan_with(ObjectKind::Trigger, None, &text, 12).unwrap());
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].3, "g()");
        assert_eq!(r[2].3, "new_trigger");
        assert_eq!(r[3].0, "COMMENT ON TRIGGER new_trigger ON s.t IS 'x'");
        // The function alone (applied before the trigger) is a new function.
        let r = runs(&plan_with(ObjectKind::Trigger, None, function, 16).unwrap());
        assert_eq!(
            r,
            vec![step(
                function,
                false,
                explain::PG_CREATE_OBJECT,
                "new_trigger_fn()"
            )]
        );
        // Refused: an edit, another tab kind, a function after the trigger,
        // two functions with no trigger, a procedure before it, and (round
        // 5) a function that would replace an existing one.
        let two =
            format!("{function};\nCREATE FUNCTION s.h() RETURNS int LANGUAGE sql AS 'SELECT 1';");
        let replacing =
            TRIGGER_TEMPLATE.replacen("CREATE FUNCTION", "CREATE OR REPLACE FUNCTION", 1);
        let refused = [
            (
                Some(original(ObjectKind::Trigger, "new_trigger", None)),
                ObjectKind::Trigger,
                TRIGGER_TEMPLATE.to_owned(),
            ),
            (None, ObjectKind::Function, TRIGGER_TEMPLATE.to_owned()),
            (
                None,
                ObjectKind::Trigger,
                format!(
                    "{TRIGGER_TEMPLATE}CREATE FUNCTION s.h() RETURNS int LANGUAGE sql AS 'SELECT 1';"
                ),
            ),
            (None, ObjectKind::Trigger, two),
            (
                None,
                ObjectKind::Trigger,
                format!("CREATE PROCEDURE s.q() LANGUAGE sql AS 'SELECT 1';\n{TRIGGER_TEMPLATE}"),
            ),
            (None, ObjectKind::Trigger, replacing.clone()),
            (
                None,
                ObjectKind::Trigger,
                format!(
                    "CREATE FUNCTION s.g() RETURNS int LANGUAGE sql AS 'SELECT 1';\n{replacing}"
                ),
            ),
        ];
        for (original, kind, text) in refused {
            let e = plan_with(kind, original, &text, 16).unwrap_err();
            assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{text}");
        }
    }

    /// Ruling round 5: the plan names the object it leaves in place; for
    /// the trigger template that is the trigger, not its function.
    #[test]
    fn plan_carries_the_identity() {
        let p = plan_with(ObjectKind::Trigger, None, TRIGGER_TEMPLATE, 16).unwrap();
        assert_eq!(
            p.identity,
            original(ObjectKind::Trigger, "new_trigger", None)
        );
        let view = original(ObjectKind::View, "v", None);
        let p = plan_of(Some(view.clone()), "CREATE VIEW v AS SELECT 2", 16).unwrap();
        assert_eq!(p.identity, view);
        let f = original(ObjectKind::Function, "f", Some("a integer"));
        let text = "CREATE FUNCTION s.f(b int4) RETURNS int LANGUAGE sql AS 'SELECT 1'";
        assert_eq!(plan_of(Some(f.clone()), text, 16).unwrap().identity, f);
        // A changed overload: the new one.
        let text = "CREATE FUNCTION s.f(b text, c int) RETURNS int LANGUAGE sql AS 'SELECT 1'";
        let identity = plan_of(Some(f.clone()), text, 16).unwrap().identity;
        assert_eq!(identity.signature.as_deref(), Some("text, integer"));
        // New: the header's name in the tab's schema, or its own.
        let identity = plan_of(
            None,
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
            16,
        )
        .unwrap()
        .identity;
        assert_eq!(identity, original(ObjectKind::Function, "f", Some("")));
        let identity = plan_with(
            ObjectKind::View,
            None,
            "CREATE VIEW o.\"V\" AS SELECT 1",
            16,
        )
        .unwrap()
        .identity;
        assert_eq!(
            (identity.schema.as_deref(), identity.name.as_str()),
            (Some("o"), "V")
        );
    }

    /// Re-review 4: a trailing ALTER FUNCTION|PROCEDURE with an argument
    /// list names the same overload.
    #[test]
    fn trailing_alter_routine_names_the_same_overload() {
        let f = original(ObjectKind::Function, "f", Some("integer"));
        let create = "CREATE FUNCTION s.f(a int4) RETURNS int LANGUAGE sql AS 'SELECT 1'";
        for original in [None, Some(f)] {
            let plan = |tail: &str| plan_of(original.clone(), &format!("{create};\n{tail};"), 16);
            for tail in [
                "ALTER FUNCTION s.f(integer) SECURITY DEFINER",
                "ALTER FUNCTION f(x int) OWNER TO app",
                "ALTER FUNCTION s.f OWNER TO app",
            ] {
                plan(tail).unwrap_or_else(|e| panic!("{tail}: {e:?}"));
            }
            for tail in [
                "ALTER FUNCTION s.f() SECURITY DEFINER",
                "ALTER FUNCTION s.f(text) OWNER TO app",
                "ALTER FUNCTION f(int, int) OWNER TO app",
                "ALTER FUNCTION f(int OWNER TO app",
            ] {
                let e = plan(tail).unwrap_err();
                assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{tail}");
            }
        }
        let e = plan_with(
            ObjectKind::Procedure,
            None,
            "CREATE PROCEDURE s.p() LANGUAGE sql AS 'SELECT 1';\nALTER PROCEDURE s.p(int) SECURITY DEFINER;",
            16,
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED);
    }

    /// Re-review 3: an unterminated quoted name that ends in a multibyte
    /// character is refused, not a panic.
    #[test]
    fn unterminated_multibyte_name_is_refused() {
        for original in [None, Some(original(ObjectKind::View, "v", None))] {
            for tail in ["\"é", "\"vé", "s.\"é", "\"s\"é"] {
                let text = format!("CREATE VIEW s.v AS SELECT 1;\nALTER VIEW {tail}");
                let e = plan_with(ObjectKind::View, original.clone(), &text, 16).unwrap_err();
                assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{text}");
            }
        }
    }

    /// Ruling round 4: a trailing ALTER names the object with its schema
    /// (the edit's when unqualified), never renames or moves it, and may
    /// say `IF EXISTS`.
    #[test]
    fn trailing_alter_names_the_same_object() {
        let create = "CREATE VIEW v AS SELECT 1";
        for original in [None, Some(original(ObjectKind::View, "v", None))] {
            let plan = |tail: &str| {
                plan_with(
                    ObjectKind::View,
                    original.clone(),
                    &format!("{create};\n{tail};"),
                    16,
                )
            };
            for tail in [
                "ALTER VIEW s.v OWNER TO app",
                "ALTER VIEW IF EXISTS v OWNER TO app",
                "alter view if exists \"s\".\"v\" alter column a set default 1",
            ] {
                let p = plan(tail).unwrap_or_else(|e| panic!("{tail}: {e:?}"));
                assert_eq!(runs(&p).last().unwrap().0, tail);
            }
            for tail in [
                "ALTER VIEW s.v RENAME TO w",
                "ALTER VIEW v RENAME TO w",
                "ALTER VIEW IF EXISTS s.v RENAME COLUMN a TO b",
                "ALTER VIEW s.v SET SCHEMA t",
                "ALTER VIEW other.v OWNER TO app",
                "ALTER VIEW IF v OWNER TO app",
            ] {
                let e = plan(tail).unwrap_err();
                assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{tail}");
            }
        }
        let f = original(ObjectKind::Function, "f", Some(""));
        let create = "CREATE FUNCTION s.f() RETURNS int LANGUAGE sql AS 'SELECT 1'";
        for tail in [
            "ALTER FUNCTION s.f() RENAME TO g",
            "ALTER FUNCTION f() SET SCHEMA t",
            "ALTER FUNCTION t.f() OWNER TO app",
        ] {
            let e = plan_of(Some(f.clone()), &format!("{create};\n{tail};"), 16).unwrap_err();
            assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{tail}");
        }
        let trg = original(ObjectKind::Trigger, "trg", None);
        let create = "CREATE TRIGGER trg BEFORE INSERT ON s.t FOR EACH ROW EXECUTE FUNCTION s.fn()";
        for tail in [
            "ALTER TRIGGER trg ON s.t RENAME TO u",
            "ALTER TRIGGER trg ON other.t DEPENDS ON EXTENSION e",
            "ALTER TRIGGER trg ON s.u DEPENDS ON EXTENSION e",
            "ALTER TRIGGER trg DEPENDS ON EXTENSION e",
            "ALTER TRIGGER s.trg ON s.t DEPENDS ON EXTENSION e",
        ] {
            let e = plan_of(Some(trg.clone()), &format!("{create};\n{tail};"), 16).unwrap_err();
            assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{tail}");
        }
        let p = plan_of(
            Some(trg),
            &format!("{create};\nALTER TRIGGER trg ON t DEPENDS ON EXTENSION e;"),
            16,
        )
        .unwrap();
        assert_eq!(runs(&p).len(), 2);
        // A new trigger on a table in another schema than the tab's.
        let p = plan_with(
            ObjectKind::Trigger,
            None,
            "CREATE TRIGGER trg BEFORE INSERT ON o.t FOR EACH ROW EXECUTE FUNCTION o.fn();\n\
             ALTER TRIGGER trg ON o.t DEPENDS ON EXTENSION e;",
            16,
        )
        .unwrap();
        assert_eq!(runs(&p).len(), 2);
    }

    /// `(sql, recreates, explain_key, params.name)` of each step, all `Run`
    /// and transactional (one transaction).
    fn runs(p: &ObjectPlan) -> Vec<(String, bool, String, String)> {
        p.steps
            .iter()
            .map(|step| match step {
                ObjectStep::Run {
                    statement,
                    recreates,
                } => {
                    assert!(statement.transactional);
                    (
                        statement.sql.clone(),
                        *recreates,
                        statement.explain_key.clone(),
                        statement.params["name"].clone(),
                    )
                }
                other => panic!("not a Run step: {other:?}"),
            })
            .collect()
    }

    fn step(sql: &str, recreates: bool, key: &str, name: &str) -> (String, bool, String, String) {
        (sql.into(), recreates, key.into(), name.into())
    }

    #[test]
    fn pg_same_signature_or_replace_and_changed_signature_drop_create() {
        let f = original(ObjectKind::Function, "f", Some("a integer, b text"));
        // Same identity, other spelling: OR REPLACE inserted.
        let text = "CREATE FUNCTION \"s\".\"f\"(x int4, y text DEFAULT 'CREATE') RETURNS int LANGUAGE sql AS $$ SELECT 1 $$";
        let p = plan_of(Some(f.clone()), text, 16).unwrap();
        assert!(!p.recreates);
        assert_eq!(
            runs(&p),
            [step(
                &text.replacen("CREATE", "CREATE OR REPLACE", 1),
                false,
                explain::PG_REPLACE_OBJECT,
                "f(integer, text)"
            )]
        );
        // Already OR REPLACE: as written; a view too.
        let text = "CREATE OR REPLACE FUNCTION \"s\".\"f\"(integer, text) RETURNS int LANGUAGE sql AS 'SELECT 1'";
        assert_eq!(
            runs(&plan_of(Some(f.clone()), text, 12).unwrap())[0].0,
            text
        );
        let view = original(ObjectKind::View, "v", None);
        assert_eq!(
            runs(&plan_of(Some(view), "CREATE VIEW \"s\".\"v\" AS SELECT 1", 12).unwrap())[0].0,
            "CREATE OR REPLACE VIEW \"s\".\"v\" AS SELECT 1"
        );
        // Changed signature: DROP of the original overload, then CREATE,
        // both recreating, in one transaction.
        let text = "CREATE OR REPLACE FUNCTION \"s\".\"f\"(a bigint) RETURNS int LANGUAGE sql AS 'SELECT 1'";
        let p = plan_of(Some(f), text, 16).unwrap();
        assert!(p.recreates);
        assert_eq!(
            runs(&p),
            [
                step(
                    "DROP FUNCTION \"s\".\"f\"(integer, text)",
                    true,
                    explain::PG_SIGNATURE_CHANGED,
                    "f(integer, text)"
                ),
                step(text, true, explain::PG_SIGNATURE_CHANGED, "f(bigint)"),
            ]
        );
        // A procedure, zero arguments to one.
        let proc = original(ObjectKind::Procedure, "p", Some(""));
        let p = plan_of(
            Some(proc),
            "CREATE PROCEDURE s.p(a int) LANGUAGE sql AS 'SELECT 1'",
            16,
        )
        .unwrap();
        assert_eq!(runs(&p)[0].0, "DROP PROCEDURE \"s\".\"p\"()");
    }

    #[test]
    fn pg_trigger_or_replace_from_14() {
        let trg = original(ObjectKind::Trigger, "trg", None);
        let text =
            "CREATE TRIGGER trg BEFORE INSERT ON \"s\".\"t\" FOR EACH ROW EXECUTE FUNCTION s.fn()";
        let p = plan_of(Some(trg.clone()), text, 14).unwrap();
        assert!(!p.recreates);
        assert_eq!(
            runs(&p),
            [step(
                "CREATE OR REPLACE TRIGGER trg BEFORE INSERT ON \"s\".\"t\" FOR EACH ROW EXECUTE FUNCTION s.fn()",
                false,
                explain::PG_REPLACE_OBJECT,
                "trg"
            )]
        );
        let p = plan_of(Some(trg.clone()), text, 13).unwrap();
        assert!(p.recreates);
        assert_eq!(
            runs(&p),
            [
                step(
                    "DROP TRIGGER \"trg\" ON \"s\".\"t\"",
                    true,
                    explain::PG_TRIGGER_RECREATE,
                    "trg"
                ),
                step(text, true, explain::PG_TRIGGER_RECREATE, "trg"),
            ]
        );
        let ObjectStep::Run { statement, .. } = &p.steps[0] else {
            panic!()
        };
        assert_eq!(statement.params["table"], "t");
        // PG refuses CREATE OR REPLACE CONSTRAINT TRIGGER: DROP + CREATE.
        let text = "CREATE CONSTRAINT TRIGGER trg AFTER INSERT ON \"s\".\"t\" FOR EACH ROW EXECUTE FUNCTION s.fn()";
        let p = plan_of(Some(trg), text, 16).unwrap();
        assert_eq!(runs(&p)[1].0, text);
        assert!(p.recreates);
    }

    /// Review I2: an edit writes the original's qualified name (and a
    /// trigger's qualified table) into the CREATE, so the session's
    /// `search_path` does not decide which object it replaces.
    #[test]
    fn edit_qualifies_the_original_name() {
        let view = original(ObjectKind::View, "v", None);
        assert_eq!(
            runs(&plan_of(Some(view), "CREATE VIEW v AS SELECT 1 AS v", 16).unwrap())[0].0,
            "CREATE OR REPLACE VIEW \"s\".\"v\" AS SELECT 1 AS v"
        );
        let f = original(ObjectKind::Function, "f", Some("integer"));
        let text = "CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql AS 'SELECT f(1)'";
        assert_eq!(
            runs(&plan_of(Some(f.clone()), text, 16).unwrap())[0].0,
            "CREATE OR REPLACE FUNCTION \"s\".\"f\"(a int) RETURNS int LANGUAGE sql AS 'SELECT f(1)'"
        );
        let text = "CREATE FUNCTION f(a bigint) RETURNS int LANGUAGE sql AS 'SELECT 1'";
        assert_eq!(
            runs(&plan_of(Some(f), text, 16).unwrap())[1].0,
            "CREATE FUNCTION \"s\".\"f\"(a bigint) RETURNS int LANGUAGE sql AS 'SELECT 1'"
        );
        let trg = original(ObjectKind::Trigger, "trg", None);
        let text = "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION fn()";
        assert_eq!(
            runs(&plan_of(Some(trg.clone()), text, 16).unwrap())[0].0,
            "CREATE OR REPLACE TRIGGER trg BEFORE INSERT ON \"s\".\"t\" FOR EACH ROW EXECUTE FUNCTION fn()"
        );
        assert_eq!(
            runs(&plan_of(Some(trg), text, 12).unwrap())[1].0,
            "CREATE TRIGGER trg BEFORE INSERT ON \"s\".\"t\" FOR EACH ROW EXECUTE FUNCTION fn()"
        );
        // New: as written.
        let text = "CREATE VIEW v AS SELECT 1";
        assert_eq!(runs(&plan_of(None, text, 16).unwrap())[0].0, text);
    }

    /// Only GRANT, REVOKE, COMMENT ON and ALTER of the same object may
    /// follow the CREATE (re-review 2).
    #[test]
    fn statements_after_the_create_are_allow_listed() {
        let f = original(ObjectKind::Function, "f", Some(""));
        let create = "CREATE FUNCTION s.f() RETURNS int LANGUAGE sql AS 'SELECT 1'";
        for tail in [
            "SELECT 1",
            "DROP TABLE t",
            "ALTER FUNCTION g() OWNER TO app",
            "ALTER VIEW f RENAME TO g",
            "CREATE VIEW v AS SELECT 1",
        ] {
            let e = plan_of(Some(f.clone()), &format!("{create};\n{tail};"), 16).unwrap_err();
            assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED, "{tail}");
        }
        for tail in [
            "ALTER FUNCTION s.F() OWNER TO app",
            "ALTER FUNCTION \"f\"() SET search_path = s",
            "COMMENT ON FUNCTION s.f() IS 'x'",
            "GRANT EXECUTE ON FUNCTION s.f() TO app",
            "REVOKE ALL ON FUNCTION s.f() FROM PUBLIC",
        ] {
            let p = plan_of(Some(f.clone()), &format!("{create};\n{tail};"), 16).unwrap();
            assert_eq!(runs(&p)[1].0, tail);
        }
        let trg = original(ObjectKind::Trigger, "trg", None);
        let p = plan_of(
            Some(trg),
            "CREATE TRIGGER trg BEFORE INSERT ON s.t FOR EACH ROW EXECUTE FUNCTION s.fn();\nALTER TRIGGER trg ON s.t DEPENDS ON EXTENSION e;",
            16,
        )
        .unwrap();
        assert_eq!(runs(&p).len(), 2);
    }

    /// A step holding several statements is refused (review I1).
    #[test]
    fn several_statements_in_one_step_are_refused() {
        let stmt = "CREATE VIEW v AS SELECT 1; DROP TABLE t".to_owned();
        let edit = ObjectEdit {
            original: None,
            kind: ObjectKind::View,
            database: "app".into(),
            schema: Some("s".into()),
            text: stmt.clone(),
            original_fingerprint: None,
        };
        let e = plan(
            &edit,
            std::slice::from_ref(&stmt),
            &pg(16),
            nc_core::LexerMode::for_flavor(SqlFlavor::Postgres),
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_BODY_UNBALANCED);
    }

    #[test]
    fn edit_rename_is_refused() {
        let f = original(ObjectKind::Function, "f", Some("integer"));
        let e = plan_of(
            Some(f.clone()),
            "CREATE FUNCTION s.g(int) RETURNS int AS 'SELECT 1' LANGUAGE sql",
            16,
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_RENAMED);
        assert_eq!(
            (e.params["expected"].as_str(), e.params["found"].as_str()),
            ("f", "g")
        );
        let e = plan_of(
            Some(f),
            "CREATE FUNCTION public.f(int) RETURNS int AS 'SELECT 1' LANGUAGE sql",
            16,
        )
        .unwrap_err();
        assert_eq!(
            (e.params["expected"].as_str(), e.params["found"].as_str()),
            ("s.f", "public.f")
        );
        let trg = original(ObjectKind::Trigger, "trg", None);
        let e = plan_of(
            Some(trg),
            "CREATE TRIGGER trg BEFORE INSERT ON s.u FOR EACH ROW EXECUTE FUNCTION s.fn()",
            16,
        )
        .unwrap_err();
        assert_eq!(
            (e.params["expected"].as_str(), e.params["found"].as_str()),
            ("trg ON t", "trg ON u")
        );
    }

    #[test]
    fn edit_kind_change_is_refused() {
        let e = plan_of(
            Some(original(ObjectKind::Function, "f", Some(""))),
            "CREATE PROCEDURE s.f() LANGUAGE sql AS 'SELECT 1'",
            16,
        )
        .unwrap_err();
        assert_eq!(e.code, codes::DDL_OBJECT_KIND_MISMATCH);
        assert_eq!(
            (e.params["expected"].as_str(), e.params["found"].as_str()),
            ("function", "procedure")
        );
    }

    #[test]
    fn trailing_statements_become_run_steps() {
        let text = "CREATE FUNCTION s.f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$;\n\
                    COMMENT ON FUNCTION s.f() IS 'x';\nGRANT EXECUTE ON FUNCTION s.f() TO app;";
        let p = plan_of(
            Some(original(ObjectKind::Function, "f", Some(""))),
            text,
            16,
        )
        .unwrap();
        let r = runs(&p);
        assert_eq!(r.len(), 3);
        assert!(
            r[0].0
                .starts_with("CREATE OR REPLACE FUNCTION \"s\".\"f\"()")
        );
        assert_eq!(
            r[1],
            step(
                "COMMENT ON FUNCTION s.f() IS 'x'",
                false,
                explain::PG_OBJECT_STATEMENT,
                "f()"
            )
        );
        assert_eq!(r[2].0, "GRANT EXECUTE ON FUNCTION s.f() TO app");
        // New: as written.
        let r = runs(&plan_of(None, text, 16).unwrap());
        assert!(r[0].0.starts_with("CREATE FUNCTION s.f()"));
        assert_eq!(r[0].2, explain::PG_CREATE_OBJECT);
        assert_eq!(r.len(), 3);
    }

    proptest::proptest! {
        #[test]
        fn header_parser_never_panics(s in ".*") {
            let _ = PgDialect.object_header(&s);
        }

        /// Split and plan never panic (re-review 3): any text, or a valid
        /// CREATE then soup with unterminated quotes and multibyte
        /// characters; new and edit mode, every kind.
        #[test]
        fn split_and_plan_never_panic(
            head in proptest::prop_oneof![
                proptest::strategy::Just(""),
                proptest::strategy::Just("CREATE VIEW s.v AS SELECT 1;\nALTER VIEW "),
                proptest::strategy::Just(
                    "CREATE FUNCTION s.v() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;\n"
                ),
                proptest::strategy::Just(
                    "CREATE TRIGGER v BEFORE INSERT ON s.t FOR EACH ROW EXECUTE FUNCTION s.f();\nALTER TRIGGER v ON "
                ),
            ],
            tail in proptest::prop_oneof![
                ".*",
                "\"?(ALTER |CREATE |(VIEW|FUNCTION|TRIGGER) |IF EXISTS |RENAME |ON |[a-zA-Zé1$]{1,4}\
                 |\"[^\"]{0,3}\"?|'[^']{0,3}'?|\\$\\$|[ .,();:=&\\n]|é|ệ){0,24}[éệ]?",
            ],
        ) {
            let text = format!("{head}{tail}");
            for kind in [ObjectKind::View, ObjectKind::Procedure, ObjectKind::Function, ObjectKind::Trigger] {
                let routine = matches!(kind, ObjectKind::Function | ObjectKind::Procedure);
                let original = original(kind, "v", routine.then_some(""));
                for original in [None, Some(original)] {
                    for major in [13, 16] {
                        let _ = plan_with(kind, original.clone(), &text, major);
                    }
                }
            }
        }

        /// Past the first token: a header start, then token soup.
        #[test]
        fn header_parser_never_panics_past_create(
            head in "(?i)create (or replace )?(temp |recursive |constraint )?\
                     (view|function|procedure|trigger) ",
            tail in "([a-zA-Zệ0-9_]{1,6}|\"[^\"]{0,4}\"?|[ .,();=\\[\\]%&$'*/-]|--|/\\*|\\$\\$){0,24}",
        ) {
            let stmt = format!("{head}{tail}");
            if let Ok(h) = PgDialect.object_header(&stmt) {
                let (start, end) = h.name_span;
                proptest::prop_assert!(stmt.get(start..end).is_some_and(|t| !t.is_empty()));
                proptest::prop_assert!(!h.name.is_empty());
                proptest::prop_assert!(h.signature.iter().flatten().all(|t| !t.is_empty()));
            }
        }

        #[test]
        fn header_roundtrips_quoted_names(schema in ".{1,15}", name in ".{1,15}") {
            // `quote_ident` replaces NUL; 15 chars stay within 63 bytes.
            proptest::prop_assume!(!schema.contains('\0') && !name.contains('\0'));
            let stmt = format!(
                "CREATE VIEW {}.{} AS SELECT 1",
                PgDialect.quote_ident(&schema),
                PgDialect.quote_ident(&name)
            );
            let h = PgDialect.object_header(&stmt).unwrap();
            proptest::prop_assert_eq!(h.schema, Some(schema));
            proptest::prop_assert_eq!(h.name, name);
        }

        #[test]
        fn pg_signature_types_never_panics(s in ".*") {
            let _ = pg_signature_types(&s);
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
            let text = fixtures["Postgres"][format!("{kind:?}")].as_str().unwrap();
            for major in [12, 16] {
                let id = plan_with(kind, None, text, major).unwrap().identity;
                assert_eq!(
                    (
                        id.kind,
                        id.schema.as_deref(),
                        id.name.as_str(),
                        id.parent.as_deref()
                    ),
                    (kind, Some("s"), name, parent)
                );
            }
        }
    }
}
