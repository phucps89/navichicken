//! `load_model`: reads tables into the normalized model the designer edits,
//! and the normalization that makes equal tables compare equal on every
//! server version.
//!
//! The structure comes from `information_schema`. Two kinds of text do not,
//! because the server mangles them there:
//!
//! * expressions (generated columns, checks, expression defaults, functional
//!   key parts): MySQL 8.0 escapes them like a string literal and decodes
//!   their UTF-8 as Latin-1. They are cut out of `SHOW CREATE TABLE`, read
//!   with `character_set_results = NULL` so that nothing is converted;
//! * defaults that are binary or hold a character outside utf8mb3: 8.0 cuts
//!   the former at a NUL and 5.7 may leave them out, and the latter show as
//!   `?`. The DDL has them all, except that 5.7 prints `?` there too; then the
//!   server is asked with `DEFAULT(column)`.
//!
//! `SHOW CREATE TABLE` is also the only place that tells about attributes such
//! as a full-text parser or a column format. Everything the model has no field
//! for is named in the element's `unsupported` list. The table comment is read
//! there too: `TABLES.TABLE_COMMENT` may hold an error message instead, on 8.0
//! even one about another table.

use std::collections::{BTreeMap, HashMap};

use mysql_async::{Conn, Row};
use nc_core::ddl::{ServerVersion, SqlProduct};
use nc_core::model::{
    Check, Column, ColumnDefault, ElementId, FkAction, ForeignKey, GeneratedColumn,
    InboundForeignKey, Index, IndexPart, ModelDefaults, ModelScope, PrimaryKey, SchemaModel, Table,
    TableOptions,
};
use nc_core::{NcError, NcResult, SqlDialect, TableRef, codes};

use crate::dialect::{MySqlDialect, upper_hex};
use crate::introspect::{query, text, uint};

// ------------------------------------------------------- normalization

/// The canonical spelling of a column type: lower case, single spaces,
/// aliases resolved, implied lengths written out, and integer display widths
/// dropped (8.0.19+ no longer reports them). The width stays for
/// `tinyint(1)`, the conventional boolean, and with `ZEROFILL`, where it
/// decides what is displayed. `enum` / `set` labels and comments are kept as
/// they are.
pub(crate) fn normalize_mysql_type(t: &str) -> String {
    let mut tokens = type_tokens(t);
    let words = |tokens: &[String], w: &[&str]| tokens.iter().take(w.len()).eq(w.iter());
    if words(&tokens, &["double", "precision"]) {
        tokens.remove(1);
    } else if words(&tokens, &["character", "varying"]) || words(&tokens, &["char", "varying"]) {
        tokens.splice(..2, ["varchar".to_owned()]);
    }
    let Some(base) = tokens.first_mut() else {
        return String::new();
    };
    let canonical = match base.as_str() {
        "integer" | "int4" => "int",
        "int1" => "tinyint",
        "int2" => "smallint",
        "int3" | "middleint" => "mediumint",
        "int8" => "bigint",
        "bool" | "boolean" => return "tinyint(1)".to_owned(),
        "dec" | "numeric" | "fixed" => "decimal",
        "real" => "double",
        "character" => "char",
        // 8.0's name, which 5.7 does not accept.
        "geomcollection" => "geometrycollection",
        other => other,
    }
    .to_owned();
    *base = canonical;
    let base = tokens[0].clone();

    // The `( .. )` right after the base name, without the parentheses.
    let args_end = match tokens.get(1).map(String::as_str) {
        Some("(") => tokens.iter().position(|t| t == ")"),
        _ => None,
    };
    let mut args: Vec<String> = args_end.map_or(Vec::new(), |end| {
        let mut inner: Vec<String> = tokens.drain(1..=end).skip(1).collect();
        inner.pop();
        inner
    });
    let zerofill = tokens.iter().any(|t| t == "zerofill");
    let one = |args: &[String], v: &str| args.len() == 1 && args[0] == v;
    match base.as_str() {
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" => {
            tokens.retain(|t| t != "signed");
            if !(zerofill || base == "tinyint" && one(&args, "1")) {
                args.clear();
            }
        }
        "decimal" if args.is_empty() => args = vec!["10".into(), ",".into(), "0".into()],
        "decimal" if args.len() == 1 => args.extend([",".into(), "0".into()]),
        "char" | "binary" | "bit" if args.is_empty() => args.push("1".into()),
        "year" => args.clear(),
        "datetime" | "timestamp" | "time" if one(&args, "0") => args.clear(),
        _ => {}
    }
    if !args.is_empty() {
        tokens.splice(1..1, [format!("({})", args.concat())]);
    }
    let mut out = String::new();
    for (i, token) in tokens.iter().enumerate() {
        if i > 0 && !(i == 1 && token.starts_with('(')) {
            out.push(' ');
        }
        out.push_str(token);
    }
    out
}

/// The words (lower case, `utf8` names resolved), quoted strings, comments
/// and punctuation of a type.
pub(crate) fn type_tokens(t: &str) -> Vec<String> {
    let bytes = t.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        i = match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            b'\'' | b'"' | b'`' => skip_quoted(bytes, i),
            b'/' if t[i..].starts_with("/*") => {
                t[i..].find("*/").map_or(bytes.len(), |end| i + end + 2)
            }
            b'(' | b')' | b',' => i + 1,
            _ => bytes[i..]
                .iter()
                .position(|b| b" \t\r\n'\"`(),".contains(b))
                .map_or(bytes.len(), |n| i + n),
        };
        let token = &t[start..i];
        tokens.push(if token.starts_with(['\'', '"', '`', '/']) {
            token.to_owned()
        } else {
            normalize_charset(&token.to_lowercase())
        });
    }
    tokens
}

/// `utf8` in a character set or collation name is `utf8mb3`, as 8.0.30+
/// reports it. Servers before 8.0.30 know the collations by the old name
/// only.
pub(crate) fn normalize_charset(name: &str) -> String {
    match name.strip_prefix("utf8") {
        Some(rest) if rest.is_empty() || rest.starts_with('_') => format!("utf8mb3{rest}"),
        _ => name.to_owned(),
    }
}

/// The character set a collation belongs to, which starts its name.
pub(crate) fn charset_of(collation: &str) -> String {
    let charset = collation.split('_').next().unwrap_or(collation);
    normalize_charset(charset)
}

/// The default of a column of type `data_type` whose `EXTRA` is `extra`.
///
/// `raw` is `COLUMN_DEFAULT`: the bare value on MySQL (the bare expression
/// with `DEFAULT_GENERATED`), an SQL literal or expression on MariaDB. A
/// `bit` or binary default is an expression (`b'1'`, `0xFF`), since a string
/// literal would mean something else.
pub(crate) fn normalize_default(
    raw: Option<&str>,
    extra: &str,
    data_type: &str,
    product: SqlProduct,
) -> Option<ColumnDefault> {
    let raw = raw?;
    let literal = |value: String| Some(ColumnDefault::Literal { value });
    let expression = |sql: String| Some(ColumnDefault::Expression { sql });
    if matches!(base_type(data_type).as_str(), "timestamp" | "datetime")
        && let Some(now) = current_timestamp(raw)
    {
        return expression(now);
    }
    if product == SqlProduct::MariaDb {
        return match raw {
            "NULL" => None,
            _ if raw.starts_with('\'') => {
                literal(String::from_utf8_lossy(&unquote(raw.as_bytes())).into_owned())
            }
            _ if raw.parse::<f64>().is_ok() => literal(raw.to_owned()),
            _ => expression(raw.to_owned()),
        };
    }
    if is_expression_default(extra) {
        return expression(format!("({raw})"));
    }
    match base_type(data_type).as_str() {
        "bit" => expression(raw.to_owned()),
        "binary" | "varbinary" if raw.starts_with("0x") => expression(raw.to_owned()),
        _ => literal(raw.to_owned()),
    }
}

fn is_expression_default(extra: &str) -> bool {
    extra.to_ascii_uppercase().contains("DEFAULT_GENERATED")
}

/// `CURRENT_TIMESTAMP[(n)]` for any spelling the servers report.
fn current_timestamp(sql: &str) -> Option<String> {
    let lower = sql.to_ascii_lowercase();
    let precision = lower.strip_prefix("current_timestamp")?;
    if precision.is_empty() {
        return Some("CURRENT_TIMESTAMP".to_owned());
    }
    let digits = precision.strip_prefix('(')?.strip_suffix(')')?;
    match digits {
        "" | "0" => Some("CURRENT_TIMESTAMP".to_owned()),
        _ if digits.bytes().all(|b| b.is_ascii_digit()) => {
            Some(format!("CURRENT_TIMESTAMP({digits})"))
        }
        _ => None,
    }
}

/// The first word of a type, lower case.
pub(crate) fn base_type(data_type: &str) -> String {
    type_tokens(data_type)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// The bytes of a quoted SQL string: doubled quotes and backslash escapes
/// resolved.
pub(crate) fn unquote(sql: &[u8]) -> Vec<u8> {
    let body = sql.strip_prefix(b"'").unwrap_or(sql);
    let body = body.strip_suffix(b"'").unwrap_or(body);
    let mut out = Vec::with_capacity(body.len());
    let mut bytes = body.iter().copied();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'\'' => bytes.next().unwrap_or(b),
            b'\\' => match bytes.next() {
                Some(b'0') => 0,
                Some(b'n') => b'\n',
                Some(b'r') => b'\r',
                Some(b't') => b'\t',
                Some(b'b') => 8,
                Some(b'Z') => 0x1a,
                Some(other) => other,
                None => b,
            },
            _ => b,
        });
    }
    out
}

/// What `COLUMNS.EXTRA` says, apart from `DEFAULT_GENERATED`.
#[derive(Debug, Default)]
struct ColumnExtra {
    auto_increment: bool,
    on_update: Option<String>,
    /// A generated column, and whether it is stored.
    stored: Option<bool>,
    unsupported: Vec<String>,
}

fn parse_extra(extra: &str) -> ColumnExtra {
    let words: Vec<&str> = extra.split([' ', ',']).filter(|w| !w.is_empty()).collect();
    let upper: Vec<String> = words.iter().map(|w| w.to_ascii_uppercase()).collect();
    let mut out = ColumnExtra::default();
    let mut unknown: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let next = upper.get(i + 1).map(String::as_str);
        i += match (upper[i].as_str(), next) {
            ("AUTO_INCREMENT", _) => {
                out.auto_increment = true;
                1
            }
            ("DEFAULT_GENERATED", _) => 1,
            ("ON", Some("UPDATE")) if i + 2 < words.len() => {
                let sql = words[i + 2];
                out.on_update = Some(current_timestamp(sql).unwrap_or_else(|| sql.to_owned()));
                3
            }
            (kind @ ("STORED" | "PERSISTENT" | "VIRTUAL"), Some("GENERATED")) => {
                out.stored = Some(kind != "VIRTUAL");
                2
            }
            ("INVISIBLE", _) => {
                out.unsupported.push("invisible".to_owned());
                1
            }
            _ => {
                unknown.push(upper[i].to_ascii_lowercase());
                1
            }
        };
    }
    if !unknown.is_empty() {
        out.unsupported.push(unknown.join("_"));
    }
    out
}

/// `TABLES.CREATE_OPTIONS` as written there (`row_format=COMPRESSED`, ..),
/// without `partitioned` when the partitioning clause itself was read.
fn create_options(options: &str, has_partition: bool) -> Vec<String> {
    split_unquoted(options.as_bytes(), b' ')
        .into_iter()
        .map(|o| String::from_utf8_lossy(o).into_owned())
        .filter(|o| !o.is_empty() && !(has_partition && o == "partitioned"))
        .collect()
}

fn fk_action(rule: &str) -> Option<FkAction> {
    Some(match rule {
        "NO ACTION" => FkAction::NoAction,
        "RESTRICT" => FkAction::Restrict,
        "CASCADE" => FkAction::Cascade,
        "SET NULL" => FkAction::SetNull,
        "SET DEFAULT" => FkAction::SetDefault,
        _ => return None,
    })
}

// ------------------------------------------------- SHOW CREATE TABLE

/// The position after the quoted string or identifier that starts at `i`.
/// A doubled quote does not end it, nor (except in backticks) an escaped one.
pub(crate) fn skip_quoted(s: &[u8], mut i: usize) -> usize {
    let quote = s[i];
    i += 1;
    while i < s.len() {
        if s[i] == b'\\' && quote != b'`' {
            i += 2;
        } else if s[i] != quote {
            i += 1;
        } else if s.get(i + 1) == Some(&quote) {
            i += 2;
        } else {
            return i + 1;
        }
    }
    s.len()
}

/// Positions outside quotes, each with the number of parentheses around it.
/// A quoted part counts as its opening quote, and a parenthesis belongs to
/// the text around it.
pub(crate) fn unquoted(s: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < s.len() {
        if s[i] == b')' {
            depth = depth.saturating_sub(1);
        }
        out.push((i, depth));
        match s[i] {
            b'\'' | b'"' | b'`' => {
                i = skip_quoted(s, i);
                continue;
            }
            b'(' => depth += 1,
            _ => {}
        }
        i += 1;
    }
    out
}

fn split_at(s: &[u8], positions: impl Iterator<Item = usize>) -> Vec<&[u8]> {
    let mut start = 0;
    let mut out: Vec<&[u8]> = positions
        .map(|p| {
            let part = &s[start..p];
            start = p + 1;
            part
        })
        .collect();
    out.push(&s[start..]);
    out
}

fn split_unquoted(s: &[u8], separator: u8) -> Vec<&[u8]> {
    let at = unquoted(s).into_iter().map(|(p, _)| p);
    split_at(s, at.filter(|&p| s[p] == separator))
}

/// The parts of a list, whose items may hold commas in parentheses.
fn split_list(s: &[u8]) -> Vec<&[u8]> {
    let at = unquoted(s)
        .into_iter()
        .filter(|&(p, depth)| depth == 0 && s[p] == b',');
    split_at(s, at.map(|(p, _)| p))
}

/// What follows `keyword` outside quotes and parentheses.
fn after<'a>(s: &'a [u8], keyword: &str) -> Option<&'a [u8]> {
    unquoted(s)
        .into_iter()
        .filter(|&(_, depth)| depth == 0)
        .find(|&(p, _)| s[p..].starts_with(keyword.as_bytes()))
        .map(|(p, _)| &s[p + keyword.len()..])
}

/// The inside of the parentheses `s` starts with.
pub(crate) fn inside(s: &[u8]) -> Option<&[u8]> {
    if s.first() != Some(&b'(') {
        return None;
    }
    let mut outer = unquoted(s).into_iter().filter(|&(_, depth)| depth == 0);
    outer.next();
    outer.next().map(|(close, _)| &s[1..close])
}

/// The identifier in backticks `s` starts with, and what follows it.
fn identifier(s: &[u8]) -> Option<(String, &[u8])> {
    if s.first() != Some(&b'`') {
        return None;
    }
    let end = skip_quoted(s, 0);
    let name = String::from_utf8_lossy(&s[1..end.max(2) - 1]).replace("``", "`");
    Some((name, &s[end..]))
}

/// `names` whose keyword appears outside quotes and parentheses.
fn attributes(s: &[u8], names: &[(&str, &str)]) -> Vec<String> {
    let bare: Vec<u8> = unquoted(s)
        .into_iter()
        .filter(|&(_, depth)| depth == 0)
        .map(|(p, _)| s[p])
        .collect();
    let bare = String::from_utf8_lossy(&bare);
    let words: Vec<&str> = bare
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .collect();
    names
        .iter()
        .filter(|(keyword, _)| words.contains(keyword))
        .map(|(_, name)| (*name).to_owned())
        .collect()
}

/// Text of an expression; bytes that are not UTF-8 cannot be kept, which
/// `unsupported` then says.
fn decode(s: &[u8], unsupported: &mut Vec<String>) -> String {
    let text = String::from_utf8_lossy(s);
    if matches!(text, std::borrow::Cow::Owned(_)) {
        unsupported.push("non_utf8_text".to_owned());
    }
    text.into_owned()
}

const COLUMN_ATTRIBUTES: &[(&str, &str)] = &[
    ("COLUMN_FORMAT", "column_format"),
    ("STORAGE", "storage"),
    ("ENGINE_ATTRIBUTE", "engine_attribute"),
    ("SECONDARY_ENGINE_ATTRIBUTE", "secondary_engine_attribute"),
    // MariaDB: the SRID, and a check that only exists on its column.
    ("REF_SYSTEM_ID", "srid"),
    ("CHECK", "column_check"),
];
const KEY_ATTRIBUTES: &[(&str, &str)] = &[
    ("PARSER", "fulltext_parser"),
    ("KEY_BLOCK_SIZE", "key_block_size"),
    ("ENGINE_ATTRIBUTE", "engine_attribute"),
    ("SECONDARY_ENGINE_ATTRIBUTE", "secondary_engine_attribute"),
];
/// Options missing from `TABLES.CREATE_OPTIONS`. Names only: `CONNECTION`
/// may hold a password.
const TABLE_ATTRIBUTES: &[(&str, &str)] = &[
    ("TABLESPACE", "tablespace"),
    ("DIRECTORY", "directory"),
    ("CONNECTION", "connection"),
    ("UNION", "union"),
    ("INSERT_METHOD", "insert_method"),
    ("AUTOEXTEND_SIZE", "autoextend_size"),
    ("ENGINE_ATTRIBUTE", "engine_attribute"),
    ("SECONDARY_ENGINE_ATTRIBUTE", "secondary_engine_attribute"),
];

/// The default clause of a column line.
#[derive(Debug, Default, PartialEq, Eq)]
enum DdlDefault {
    /// No clause, or `DEFAULT NULL`.
    #[default]
    None,
    /// The bytes of `'..'`.
    Text(Vec<u8>),
    /// The bytes of `0x..`, printed for what is no text in utf8mb3.
    Hex(Vec<u8>),
    /// `b'1'`, `CURRENT_TIMESTAMP`, ..
    Other,
    /// The inside of `DEFAULT (..)`.
    Expression(String),
}

#[derive(Debug, Default)]
struct ColumnDdl {
    default: DdlDefault,
    /// The inside of `GENERATED ALWAYS AS (..)`.
    generated: Option<String>,
    unsupported: Vec<String>,
}

#[derive(Debug, Default)]
struct KeyDdl {
    /// Per key part, its expression if it is one.
    expressions: Vec<Option<String>>,
    unsupported: Vec<String>,
}

#[derive(Debug)]
struct CheckDdl {
    /// The inside of `CHECK (..)`.
    expression: String,
    unsupported: Vec<String>,
}

/// What `SHOW CREATE TABLE` (with backticks and backslash escapes, see
/// [`Reader::prepare`]) says beyond `information_schema`.
#[derive(Debug, Default)]
struct TableDdl {
    columns: HashMap<String, ColumnDdl>,
    /// By name; the primary key as `PRIMARY`.
    keys: HashMap<String, KeyDdl>,
    /// By constraint name.
    checks: HashMap<String, CheckDdl>,
    /// How many foreign keys it defines.
    foreign_keys: usize,
    comment: Option<String>,
    partition: Option<String>,
    /// Table attributes the model has no field for.
    options: Vec<String>,
}

impl TableDdl {
    /// Each column, key and constraint has a line of its own; newlines inside
    /// names and strings are within quotes.
    fn parse(ddl: &[u8]) -> Self {
        let mut out = Self::default();
        let mut lines = split_unquoted(ddl, b'\n').into_iter().skip(1);
        for line in lines.by_ref() {
            let line = line.trim_ascii();
            if line.first() == Some(&b')') {
                out.options = attributes(line, TABLE_ATTRIBUTES);
                out.comment = after(line, " COMMENT=")
                    .filter(|c| c.starts_with(b"'"))
                    .map(|c| unquote(&c[..skip_quoted(c, 0)]))
                    .map(|c| decode(&c, &mut out.options));
                break;
            }
            if let Some((name, rest)) = identifier(line) {
                out.columns.insert(name, ColumnDdl::parse(rest));
            } else if let Some((name, rest)) = key_name(line) {
                out.keys.insert(name, KeyDdl::parse(rest));
            } else if let Some((name, rest)) =
                line.strip_prefix(b"CONSTRAINT ").and_then(identifier)
            {
                if rest.starts_with(b" FOREIGN KEY ") {
                    out.foreign_keys += 1;
                } else if let Some(check) = after(rest, "CHECK ").and_then(inside) {
                    let mut unsupported = Vec::new();
                    let expression = decode(check, &mut unsupported);
                    let check = CheckDdl {
                        expression,
                        unsupported,
                    };
                    out.checks.insert(name, check);
                }
            }
        }
        // `/*!50100 PARTITION BY .. */`, or bare on MariaDB.
        let rest = lines.collect::<Vec<_>>().join(&b'\n');
        if let Some(clause) = after(&rest, "PARTITION BY ") {
            let clause = clause.trim_ascii_end();
            let clause = clause
                .strip_suffix(b"*/")
                .unwrap_or(clause)
                .trim_ascii_end();
            let clause = decode(clause, &mut out.options);
            out.partition = Some(format!("PARTITION BY {clause}"));
        }
        out
    }
}

impl ColumnDdl {
    /// `line` follows the column name.
    fn parse(line: &[u8]) -> Self {
        let mut unsupported = attributes(line, COLUMN_ATTRIBUTES);
        let generated = after(line, "GENERATED ALWAYS AS ")
            .and_then(inside)
            .map(|e| decode(e, &mut unsupported));
        let default = match after(line, " DEFAULT ") {
            None => DdlDefault::None,
            Some(value) if value.starts_with(b"NULL") => DdlDefault::None,
            Some(value) if value.starts_with(b"'") => {
                DdlDefault::Text(unquote(&value[..skip_quoted(value, 0)]))
            }
            Some(value) => match (inside(value), hex(value)) {
                (Some(e), _) => DdlDefault::Expression(decode(e, &mut unsupported)),
                (None, Some(bytes)) => DdlDefault::Hex(bytes),
                (None, None) => DdlDefault::Other,
            },
        };
        Self {
            default,
            generated,
            unsupported,
        }
    }
}

impl KeyDdl {
    /// `line` follows the key name.
    fn parse(line: &[u8]) -> Self {
        let mut unsupported = attributes(line, KEY_ATTRIBUTES);
        let parts = inside(line.trim_ascii_start()).unwrap_or_default();
        let expressions = split_list(parts)
            .into_iter()
            .map(|part| inside(part.trim_ascii()).map(|e| decode(e, &mut unsupported)))
            .collect();
        Self {
            expressions,
            unsupported,
        }
    }
}

/// The bytes of the `0x..` literal `s` starts with.
fn hex(s: &[u8]) -> Option<Vec<u8>> {
    let digits = s.strip_prefix(b"0x")?;
    let end = digits.iter().position(|b| !b.is_ascii_hexdigit());
    let digits = std::str::from_utf8(&digits[..end.unwrap_or(digits.len())]).ok()?;
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(digits.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The name of the key a line defines, and what follows it.
fn key_name(line: &[u8]) -> Option<(String, &[u8])> {
    if let Some(rest) = line.strip_prefix(b"PRIMARY KEY") {
        return Some((PRIMARY.to_owned(), rest));
    }
    let kind = line.iter().position(|&b| b == b' ')?;
    let rest = match &line[..kind] {
        b"KEY" => line,
        _ => &line[kind + 1..],
    };
    rest.strip_prefix(b"KEY ").and_then(identifier)
}

// ------------------------------------------------------ model elements

/// `information_schema` and the DDL disagree about `what` (a column, a key,
/// ..) of a table, most likely because it was altered between the two reads.
/// The table itself is named by the caller, see [`Reader::tables`].
fn metadata_changed(what: &str) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("reason", "metadata_changed")
        .with_detail(format!(
            "information_schema and SHOW CREATE TABLE do not agree about {what}"
        ))
}

/// Groups `items` by `key`, keeping their order within a group. The server's
/// own order will not do: it may ignore accents and case, which mixes the
/// parts of two keys named alike.
fn grouped<T, K: Ord>(
    items: impl IntoIterator<Item = T>,
    key: impl Fn(&T) -> K,
) -> BTreeMap<K, Vec<T>> {
    let mut out = BTreeMap::<K, Vec<T>>::new();
    for item in items {
        out.entry(key(&item)).or_default().push(item);
    }
    out
}

/// One row of `information_schema.COLUMNS`.
#[derive(Debug, Clone)]
struct ColumnRow {
    name: String,
    column_type: String,
    nullable: bool,
    default: Option<String>,
    extra: String,
    comment: Option<String>,
    charset: Option<String>,
    collation: Option<String>,
    srid: bool,
}

impl ColumnRow {
    fn is_binary(&self) -> bool {
        matches!(
            base_type(&self.column_type).as_str(),
            "binary" | "varbinary"
        )
    }

    /// Whether the column may hold characters outside utf8mb3, the character
    /// set of the server's metadata.
    fn is_wide(&self) -> bool {
        let wide = ["utf8mb4", "utf16", "utf16le", "utf32", "gb18030"];
        self.charset.as_deref().is_some_and(|c| wide.contains(&c))
    }

    /// Whether a `?` in the default may stand for another character.
    fn default_is_inexact(&self, ddl: &ColumnDdl) -> bool {
        let question = matches!(&ddl.default, DdlDefault::Text(t) if t.contains(&b'?'));
        question && self.is_wide()
    }

    /// Whether a `?` in an `enum` / `set` label may stand for another
    /// character, which no server tells.
    fn labels_are_inexact(&self) -> bool {
        matches!(base_type(&self.column_type).as_str(), "enum" | "set")
            && self.column_type.contains('?')
            && self.is_wide()
    }

    /// The default as the DDL has it, where `information_schema` does not
    /// show it exactly.
    fn ddl_default(&self, ddl: &ColumnDdl, product: SqlProduct) -> Option<ColumnDefault> {
        let literal = |value: String| Some(ColumnDefault::Literal { value });
        let hex = |bytes: &[u8]| {
            let sql = format!("0x{}", upper_hex(bytes));
            Some(ColumnDefault::Expression { sql })
        };
        match &ddl.default {
            DdlDefault::Text(t) if self.is_binary() && t.is_empty() => literal(String::new()),
            DdlDefault::Text(b) | DdlDefault::Hex(b) if self.is_binary() => hex(b),
            // In the column's own character set.
            DdlDefault::Hex(b) if product == SqlProduct::MySql => {
                let utf8 = self
                    .charset
                    .as_deref()
                    .is_some_and(|c| c.starts_with("utf8"));
                match std::str::from_utf8(b) {
                    Ok(t) if utf8 => literal(t.to_owned()),
                    _ => hex(b),
                }
            }
            _ => None,
        }
    }
}

/// `exact` is the default the server gave when asked for it.
fn build_column(
    row: ColumnRow,
    ddl: &ColumnDdl,
    exact: Option<String>,
    table: &TableOptions,
    product: SqlProduct,
) -> NcResult<Column> {
    let mut extra = parse_extra(&row.extra);
    let mut unsupported = std::mem::take(&mut extra.unsupported);
    if row.srid {
        unsupported.push("srid".to_owned());
    }
    if row.labels_are_inexact() {
        unsupported.push("unreadable_labels".to_owned());
    }
    for attribute in &ddl.unsupported {
        if !unsupported.contains(attribute) {
            unsupported.push(attribute.clone());
        }
    }
    let generated = match extra.stored {
        Some(stored) => Some(GeneratedColumn {
            expression: ddl
                .generated
                .clone()
                .ok_or_else(|| metadata_changed(&format!("column `{}`", row.name)))?,
            stored,
        }),
        None => None,
    };
    let ddl_default = row.ddl_default(ddl, product);
    let mut raw = exact.or(row.default);
    if is_expression_default(&row.extra) {
        match &ddl.default {
            DdlDefault::Expression(e) => raw = Some(e.clone()),
            // `CURRENT_TIMESTAMP`
            DdlDefault::Other => {}
            _ => return Err(metadata_changed(&format!("column `{}`", row.name))),
        }
    }
    let data_type = normalize_mysql_type(&row.column_type);
    let differs = |own: Option<String>, default: &Option<String>| {
        own.map(|v| normalize_charset(&v))
            .filter(|v| Some(v) != default.as_ref())
    };
    Ok(Column {
        id: ElementId::new(),
        default: ddl_default
            .or_else(|| normalize_default(raw.as_deref(), &row.extra, &data_type, product)),
        data_type,
        name: row.name,
        nullable: row.nullable,
        auto_increment: extra.auto_increment,
        identity: None,
        comment: row.comment,
        charset: differs(row.charset, &table.charset),
        collation: differs(row.collation, &table.collation),
        generated,
        on_update: extra.on_update,
        unsupported,
    })
}

const PRIMARY: &str = "PRIMARY";

/// One row of `information_schema.STATISTICS`: a key part.
#[derive(Debug, Clone)]
struct IndexRow {
    index: String,
    unique: bool,
    /// `None` for an expression.
    column: Option<String>,
    descending: bool,
    length: Option<u32>,
    index_type: String,
    comment: Option<String>,
    /// `invisible` (MySQL) or `ignored` (MariaDB).
    hidden: Option<String>,
}

/// Builds the primary key and the indexes, by name, from their parts. The
/// parts of one index are in order; those of several may be mixed.
fn build_indexes(
    rows: Vec<IndexRow>,
    ddl: &TableDdl,
    engine: Option<&str>,
) -> NcResult<(Option<PrimaryKey>, Vec<Index>)> {
    let mut primary = None;
    let mut indexes = Vec::new();
    for group in grouped(rows, |r| r.index.clone()).into_values() {
        let first = &group[0];
        let key = ddl
            .keys
            .get(&first.index)
            .ok_or_else(|| metadata_changed(&format!("index `{}`", first.index)))?;
        let mut unsupported = Vec::new();
        if first.comment.is_some() {
            unsupported.push("comment".to_owned());
        }
        unsupported.extend(first.hidden.clone());
        unsupported.extend(key.unsupported.iter().cloned());
        if first.index == PRIMARY {
            let any = |test: fn(&IndexRow) -> bool| group.iter().any(test);
            if any(|r| r.length.is_some()) {
                unsupported.push("prefix".to_owned());
            }
            if any(|r| r.descending) {
                unsupported.push("descending".to_owned());
            }
            // Only MEMORY has a choice, and its default is HASH.
            if engine == Some("MEMORY") && first.index_type != "HASH" {
                unsupported.push("index_type".to_owned());
            }
            let columns = group.iter().filter_map(|r| r.column.clone()).collect();
            primary = Some(PrimaryKey {
                id: ElementId::new(),
                // Always `PRIMARY`: not a name a user can give.
                name: None,
                columns,
                unsupported,
            });
            continue;
        }
        let mut parts = Vec::with_capacity(group.len());
        for (i, row) in group.iter().enumerate() {
            let expression = match row.column {
                Some(_) => None,
                None => Some(
                    key.expressions
                        .get(i)
                        .cloned()
                        .flatten()
                        .ok_or_else(|| metadata_changed(&format!("index `{}`", first.index)))?,
                ),
            };
            parts.push(IndexPart {
                column: row.column.clone(),
                expression,
                // A spatial index reports 32, which `CREATE INDEX` refuses.
                length: row.length.filter(|_| first.index_type != "SPATIAL"),
                descending: row.descending,
            });
        }
        if parts.iter().any(|p| p.expression.is_some()) {
            unsupported.push("expression".to_owned());
        }
        indexes.push(Index {
            id: ElementId::new(),
            name: first.index.clone(),
            parts,
            unique: first.unique,
            method: Some(first.index_type.clone()),
            is_constraint: false,
            predicate: None,
            unsupported,
        });
    }
    Ok((primary, indexes))
}

// ------------------------------------------------------------- reading

const SCHEMA_SQL: &str = "SELECT SCHEMA_NAME, DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME \
     FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = ?";

// `{in}` restricts a query to the tables in scope (see `Reader::by_table`);
// the first column is that table's name. The rows are ordered only within a
// table and key: see `grouped`.
const TABLES_SQL: &str = "SELECT TABLE_NAME, TABLE_TYPE, ENGINE, TABLE_COLLATION, \
         AUTO_INCREMENT, CREATE_OPTIONS \
     FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = ?{in} AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED')";
const COLUMNS_SQL: &str = "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, \
         COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT, CHARACTER_SET_NAME, COLLATION_NAME, {srid} \
     FROM information_schema.COLUMNS \
     WHERE TABLE_SCHEMA = ?{in} \
     ORDER BY ORDINAL_POSITION";
const COLUMN_NAMES_SQL: &str = "SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS \
     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?";
const STATISTICS_SQL: &str = "SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, COLUMN_NAME, COLLATION, \
         SUB_PART, INDEX_TYPE, INDEX_COMMENT, {hidden} \
     FROM information_schema.STATISTICS \
     WHERE TABLE_SCHEMA = ?{in} \
     ORDER BY SEQ_IN_INDEX";
const FOREIGN_KEYS_SQL: &str = "SELECT TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, \
         REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
     FROM information_schema.KEY_COLUMN_USAGE \
     WHERE TABLE_SCHEMA = ?{in} AND REFERENCED_TABLE_NAME IS NOT NULL \
     ORDER BY ORDINAL_POSITION";
const FOREIGN_KEY_RULES_SQL: &str = "SELECT TABLE_NAME, CONSTRAINT_NAME, MATCH_OPTION, \
         UPDATE_RULE, DELETE_RULE \
     FROM information_schema.REFERENTIAL_CONSTRAINTS \
     WHERE CONSTRAINT_SCHEMA = ?{in}";
const INBOUND_SQL: &str = "SELECT REFERENCED_TABLE_NAME, CONSTRAINT_NAME, TABLE_SCHEMA, \
         TABLE_NAME, COLUMN_NAME, REFERENCED_COLUMN_NAME \
     FROM information_schema.KEY_COLUMN_USAGE \
     WHERE REFERENCED_TABLE_SCHEMA = ?{in} \
     ORDER BY ORDINAL_POSITION";
/// MySQL's `CHECK_CONSTRAINTS` has no table name and mangles the expression
/// (see the module docs), so the list comes from here and the expression from
/// the DDL.
const CHECKS_SQL: &str = "SELECT TABLE_NAME, CONSTRAINT_NAME, ENFORCED, NULL, NULL \
     FROM information_schema.TABLE_CONSTRAINTS \
     WHERE TABLE_SCHEMA = ?{in} AND CONSTRAINT_TYPE = 'CHECK' \
     ORDER BY TABLE_NAME, CONSTRAINT_NAME";
const MARIADB_CHECKS_SQL: &str = "SELECT TABLE_NAME, CONSTRAINT_NAME, 'YES', {level}, CHECK_CLAUSE \
     FROM information_schema.CHECK_CONSTRAINTS \
     WHERE CONSTRAINT_SCHEMA = ?{in} \
     ORDER BY TABLE_NAME, CONSTRAINT_NAME";

/// Whether the server answered the query with an error, so that the next one
/// may still work: not when it gave up waiting or closed the connection.
fn is_refused(e: &NcError) -> bool {
    match e.params.get("server_code").map(String::as_str) {
        // Lock wait and statement timeouts (3024 MySQL, 1969 MariaDB).
        Some("1205" | "3024" | "1969") => false,
        // Shutdown, killed or idle connection.
        Some("1053" | "1927" | "4031") => false,
        Some(_) => true,
        None => false,
    }
}

/// Rows by the table they belong to ([`Reader::key`]).
type ByTable = BTreeMap<String, Vec<Row>>;

/// Reads one model on one connection.
struct Reader<'a> {
    conn: Conn,
    server: &'a ServerVersion,
    scope: &'a ModelScope,
    /// Table and database names differ in case only for the same object.
    ignore_case: bool,
}

/// The normalized model of the base tables in `scope`, in name order (or in
/// the order asked for). A name that is no base table is left out; an unknown
/// database is `db.unknown_database`. A table whose structure cannot be read
/// fails the whole call, so that it is never taken for a missing one; the
/// error names it in `params.table`.
///
/// With `scope.lock_timeout_secs`, the reading session's `lock_wait_timeout`
/// is that (the pool resets the session afterwards): a lock wait past it
/// makes `has_rows` `None` and any other read fail with `ddl.table_busy
/// {secs}`.
pub(crate) async fn load_model(
    conn: Conn,
    server: &ServerVersion,
    scope: &ModelScope,
) -> NcResult<SchemaModel> {
    let mut reader = Reader {
        conn,
        server,
        scope,
        ignore_case: false,
    };
    let busy = |e| table_busy(e, scope.lock_timeout_secs);
    reader.prepare().await.map_err(busy)?;
    let defaults = reader.defaults().await.map_err(busy)?;
    let tables = reader.tables().await.map_err(busy)?;
    Ok(SchemaModel {
        tables,
        defaults,
        ..SchemaModel::default()
    })
}

/// `ER_LOCK_WAIT_TIMEOUT`: a lock wait went past `lock_wait_timeout`.
const LOCK_WAIT_TIMEOUT: &str = "1205";

fn lock_wait(e: &NcError) -> bool {
    e.params.get("server_code").map(String::as_str) == Some(LOCK_WAIT_TIMEOUT)
}

/// A read that waited past the scope's lock timeout (`secs`) is
/// `ddl.table_busy {secs}` (keeping `table` and the server's detail); any
/// other error is kept.
fn table_busy(e: NcError, secs: Option<u32>) -> NcError {
    match secs {
        Some(secs) if lock_wait(&e) => {
            let mut busy = NcError::new(codes::DDL_TABLE_BUSY).with_param("secs", secs);
            if let Some(table) = e.params.get("table") {
                busy = busy.with_param("table", table);
            }
            busy.detail = e.detail;
            busy
        }
        _ => e,
    }
}

impl Reader<'_> {
    fn is_mysql(&self) -> bool {
        self.server.product == SqlProduct::MySql
    }

    fn mysql_at_least(&self, major: u16, minor: u16, patch: u16) -> bool {
        self.is_mysql() && self.server.at_least(major, minor, patch)
    }

    fn mariadb_at_least(&self, major: u16, minor: u16, patch: u16) -> bool {
        self.server.product == SqlProduct::MariaDb && self.server.at_least(major, minor, patch)
    }

    async fn rows(&mut self, sql: &str, params: Vec<mysql_async::Value>) -> NcResult<Vec<Row>> {
        query(&mut self.conn, sql, params).await
    }

    /// Makes what the server prints independent of its configuration. The
    /// pool resets the connection before anyone else uses it.
    async fn prepare(&mut self) -> NcResult<()> {
        let mut sql = "SET SESSION sql_mode = '', sql_quote_show_create = 1, \
                       character_set_results = NULL"
            .to_owned();
        if self.mysql_at_least(8, 0, 3) {
            // `TABLES.AUTO_INCREMENT` may otherwise be a day old.
            sql.push_str(", information_schema_stats_expiry = 0");
        }
        if self.mysql_at_least(8, 0, 30) {
            // A generated invisible primary key is part of the table.
            sql.push_str(", show_gipk_in_create_table_and_information_schema = 1");
        }
        if let Some(secs) = self.scope.lock_timeout_secs {
            // Every read waits for a table lock this long at most.
            sql.push_str(&format!(", lock_wait_timeout = {secs}"));
        }
        self.rows(&sql, vec![]).await?;
        let rows = self.rows("SELECT @@lower_case_table_names", vec![]).await?;
        self.ignore_case = rows.first().is_some_and(|r| uint(r, 0) != 0);
        Ok(())
    }

    /// `name` of a table or database as it compares on this server.
    fn key(&self, name: &str) -> String {
        if self.ignore_case {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    /// A table the server names; the database in scope keeps the spelling the
    /// caller used.
    fn table_ref(&self, database: &str, name: &str) -> TableRef {
        let database = if self.key(database) == self.key(&self.scope.database) {
            &self.scope.database
        } else {
            database
        };
        TableRef {
            database: database.to_owned(),
            schema: None,
            name: name.to_owned(),
        }
    }

    async fn defaults(&mut self) -> NcResult<ModelDefaults> {
        let database = self.scope.database.as_str();
        let rows = self.rows(SCHEMA_SQL, vec![database.into()]).await?;
        // 5.7 compares `information_schema` names without case.
        let row = rows
            .iter()
            .find(|r| text(r, 0).is_some_and(|n| self.key(&n) == self.key(database)))
            .ok_or_else(|| {
                NcError::new(codes::DB_UNKNOWN_DATABASE).with_param("database", database)
            })?;
        let name = |i| text(row, i).map(|n| normalize_charset(&n));
        Ok(ModelDefaults {
            charset: name(1),
            collation: name(2),
        })
    }

    /// Runs a query with `{in}` filled in by a condition on `column`, and
    /// groups its rows by the table named first.
    async fn by_table(&mut self, sql: &str, column: &str) -> NcResult<ByTable> {
        let mut params = vec![mysql_async::Value::from(self.scope.database.as_str())];
        let mut condition = String::new();
        if let Some(names) = &self.scope.tables {
            let marks = vec!["?"; names.len()].join(", ");
            condition = format!(" AND {column} IN ({marks})");
            params.extend(names.iter().map(|n| n.as_str().into()));
        }
        let rows = self.rows(&sql.replace("{in}", &condition), params).await?;
        Ok(grouped(rows, |row| {
            self.key(&text(row, 0).unwrap_or_default())
        }))
    }

    async fn tables(&mut self) -> NcResult<Vec<Table>> {
        if self.scope.tables.as_ref().is_some_and(Vec::is_empty) {
            return Ok(Vec::new());
        }
        let mut tables = self.by_table(TABLES_SQL, "TABLE_NAME").await?;
        let srid = if self.mysql_at_least(8, 0, 3) {
            "SRS_ID"
        } else {
            "NULL"
        };
        let hidden = if self.mysql_at_least(8, 0, 0) {
            "IF(IS_VISIBLE = 'NO', 'invisible', NULL)"
        } else if self.mariadb_at_least(10, 6, 0) {
            "IF(IGNORED = 'YES', 'ignored', NULL)"
        } else {
            "NULL"
        };
        let columns = COLUMNS_SQL.replace("{srid}", srid);
        let statistics = STATISTICS_SQL.replace("{hidden}", hidden);
        let mut columns = self.by_table(&columns, "TABLE_NAME").await?;
        let mut statistics = self.by_table(&statistics, "TABLE_NAME").await?;
        let mut foreign_keys = self.by_table(FOREIGN_KEYS_SQL, "TABLE_NAME").await?;
        let mut rules = self.by_table(FOREIGN_KEY_RULES_SQL, "TABLE_NAME").await?;
        let mut inbound = self.by_table(INBOUND_SQL, "REFERENCED_TABLE_NAME").await?;
        let mut checks = if self.mysql_at_least(8, 0, 16) {
            self.by_table(CHECKS_SQL, "TABLE_NAME").await?
        } else if self.is_mysql() {
            ByTable::new()
        } else {
            let level = if self.mariadb_at_least(10, 5, 10) {
                "LEVEL"
            } else {
                "NULL"
            };
            let sql = MARIADB_CHECKS_SQL.replace("{level}", level);
            self.by_table(&sql, "TABLE_NAME").await?
        };

        let keys: Vec<String> = match &self.scope.tables {
            Some(names) => names.iter().map(|n| self.key(n)).collect(),
            None => tables.keys().cloned().collect(),
        };
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            // Asked for twice, or no base table.
            let Some(row) = tables.remove(&key).and_then(|mut rows| rows.pop()) else {
                continue;
            };
            let rows_of = |by_table: &mut ByTable| by_table.remove(&key).unwrap_or_default();
            let rows = TableRows {
                columns: rows_of(&mut columns),
                statistics: rows_of(&mut statistics),
                foreign_keys: rows_of(&mut foreign_keys),
                rules: rows_of(&mut rules),
                inbound: rows_of(&mut inbound),
                checks: rows_of(&mut checks),
            };
            let table = self
                .table(&row, rows)
                .await
                .map_err(|e| e.with_param("table", text(&row, 0).unwrap_or_default()))?;
            out.push(table);
        }
        Ok(out)
    }

    async fn table(&mut self, row: &Row, rows: TableRows) -> NcResult<Table> {
        let name = text(row, 0).unwrap_or_default();
        let table = self.table_ref(&self.scope.database, &name);
        let ddl = self.table_ddl(&table).await?;

        let collation = text(row, 3).map(|c| normalize_charset(&c));
        let options = TableOptions {
            engine: text(row, 2),
            charset: collation.as_deref().map(charset_of),
            collation,
            comment: non_empty(ddl.comment.clone()),
            auto_increment: text(row, 4).and_then(|v| v.parse().ok()),
            tablespace: None,
            partition: ddl.partition.clone(),
        };
        let mut unsupported = create_options(
            &text(row, 5).unwrap_or_default(),
            options.partition.is_some(),
        );
        unsupported.extend(ddl.options.iter().cloned());
        if text(row, 1).as_deref() == Some("SYSTEM VERSIONED") {
            unsupported.push("system_versioned".to_owned());
        }

        let columns = self.columns(&table, rows.columns, &ddl, &options).await?;
        let indexes = rows.statistics.iter().map(index_row).collect();
        let (primary_key, indexes) = build_indexes(indexes, &ddl, options.engine.as_deref())?;
        if ddl.keys.len() != indexes.len() + usize::from(primary_key.is_some()) {
            return Err(metadata_changed("its indexes"));
        }
        let foreign_keys = self.foreign_keys(&rows.foreign_keys, &rows.rules)?;
        if ddl.foreign_keys != foreign_keys.len() {
            return Err(metadata_changed("its foreign keys"));
        }
        let referenced_by = self.referenced_by(&table, &rows.inbound);
        let checks = checks(&rows.checks, &ddl)?;
        let has_rows = self.has_rows(&table).await?;
        Ok(Table {
            id: ElementId::new(),
            table,
            columns,
            primary_key,
            indexes,
            foreign_keys,
            checks,
            options,
            referenced_by,
            has_rows,
            unsupported,
        })
    }

    async fn table_ddl(&mut self, table: &TableRef) -> NcResult<TableDdl> {
        let sql = format!("SHOW CREATE TABLE {}", MySqlDialect.qualified(table));
        let rows = self.rows(&sql, vec![]).await?;
        match rows.first().and_then(|r| r.as_ref(1)) {
            Some(mysql_async::Value::Bytes(ddl)) => Ok(TableDdl::parse(ddl)),
            _ => Err(metadata_changed("its definition")),
        }
    }

    async fn columns(
        &mut self,
        table: &TableRef,
        rows: Vec<Row>,
        ddl: &TableDdl,
        options: &TableOptions,
    ) -> NcResult<Vec<Column>> {
        let rows: Vec<ColumnRow> = rows.iter().map(column_row).collect();
        if rows.len() != ddl.columns.len()
            || rows.iter().any(|r| !ddl.columns.contains_key(&r.name))
        {
            return Err(self.columns_differ(table, ddl).await?);
        }
        let columns: Vec<(ColumnRow, &ColumnDdl)> = rows
            .into_iter()
            .map(|row| {
                let ddl = &ddl.columns[&row.name];
                (row, ddl)
            })
            .collect();
        let inexact: Vec<&ColumnRow> = columns
            .iter()
            .filter(|(row, ddl)| self.is_mysql() && row.default_is_inexact(ddl))
            .map(|(row, _)| row)
            .collect();
        let asked: Vec<String> = inexact.iter().map(|row| row.name.clone()).collect();
        let mut exact = self.exact_defaults(table, &asked).await?;
        columns
            .into_iter()
            .map(|(row, ddl)| {
                let exact = exact.remove(&row.name);
                let unreadable = exact.is_none() && asked.contains(&row.name);
                let mut column = build_column(row, ddl, exact, options, self.server.product)?;
                if unreadable {
                    column.unsupported.push("unreadable_default".to_owned());
                }
                Ok(column)
            })
            .collect()
    }

    /// Why `information_schema` does not show the columns in `ddl`. They are
    /// looked up again and the DDL is read once more after that: if it still
    /// has the same columns, the table did not change, and those missing are
    /// hidden from this user (`reason = columns_hidden`), who can alter the
    /// table but has no privilege on them. Trying again would not help.
    async fn columns_differ(&mut self, table: &TableRef, ddl: &TableDdl) -> NcResult<NcError> {
        let params = vec![table.database.as_str().into(), table.name.as_str().into()];
        let rows = self.rows(COLUMN_NAMES_SQL, params).await?;
        let shown: Vec<String> = rows
            .iter()
            .filter(|r| text(r, 0).is_some_and(|t| self.key(&t) == self.key(&table.name)))
            .filter_map(|r| text(r, 1))
            .collect();
        let again = self.table_ddl(table).await?;
        let unchanged = again.columns.len() == ddl.columns.len()
            && again.columns.keys().all(|c| ddl.columns.contains_key(c));
        let mut hidden: Vec<String> = ddl
            .columns
            .keys()
            .filter(|c| !shown.contains(c))
            .map(|c| format!("`{c}`"))
            .collect();
        hidden.sort();
        if !unchanged || hidden.is_empty() {
            return Ok(metadata_changed("its columns"));
        }
        Ok(NcError::new(codes::DB_SERVER_ERROR)
            .with_param("reason", "columns_hidden")
            .with_detail(format!(
                "information_schema does not show this user {}",
                hidden.join(", ")
            )))
    }

    /// The defaults of the text columns `names` as the server inserts them.
    /// One is missing when the server does not say: the table cannot be read
    /// (see [`Self::has_rows`]), or (5.7) the column is NOT NULL and the table
    /// is empty.
    async fn exact_defaults(
        &mut self,
        table: &TableRef,
        names: &[String],
    ) -> NcResult<HashMap<String, String>> {
        if names.is_empty() {
            return Ok(HashMap::new());
        }
        let values: Vec<String> = names
            .iter()
            .map(|n| {
                let column = MySqlDialect.quote_ident(n);
                format!("CONVERT(DEFAULT(t.{column}) USING utf8mb4)")
            })
            .collect();
        let (values, table) = (values.join(", "), MySqlDialect.qualified(table));
        // `DEFAULT()` needs a row: one of the table, or else the one an
        // aggregate gives for an empty table.
        for sql in [
            format!("SELECT 1, {values} FROM {table} AS t LIMIT 1"),
            format!("SELECT COUNT(*), {values} FROM {table} AS t"),
        ] {
            match self.rows(&sql, vec![]).await {
                Ok(rows) => {
                    if let Some(row) = rows.first() {
                        let value = |i: usize| text(row, i + 1);
                        let named = names.iter().enumerate();
                        return Ok(named
                            .filter_map(|(i, n)| Some((n.clone(), value(i)?)))
                            .collect());
                    }
                }
                Err(e) if is_refused(&e) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(HashMap::new())
    }

    fn foreign_keys(&self, rows: &[Row], rules: &[Row]) -> NcResult<Vec<ForeignKey>> {
        grouped(rows, |row| text(row, 1).unwrap_or_default())
            .into_iter()
            .map(|(name, group)| {
                let first = group[0];
                let rule = rules
                    .iter()
                    .find(|r| text(r, 1).as_deref() == Some(&name))
                    .ok_or_else(|| metadata_changed(&format!("foreign key `{name}`")))?;
                let mut unsupported = Vec::new();
                // Not enforced, but stored (8.0) and part of the key.
                match text(rule, 2).unwrap_or_default().as_str() {
                    "FULL" => unsupported.push("match_full".to_owned()),
                    "PARTIAL" => unsupported.push("match_partial".to_owned()),
                    _ => {}
                }
                let mut action = |i: usize, attribute: &str| {
                    fk_action(&text(rule, i).unwrap_or_default()).unwrap_or_else(|| {
                        unsupported.push(attribute.to_owned());
                        FkAction::NoAction
                    })
                };
                let on_update = action(3, "on_update");
                let on_delete = action(4, "on_delete");
                Ok(ForeignKey {
                    id: ElementId::new(),
                    columns: names(&group, 2),
                    ref_table: self.table_ref(
                        &text(first, 3).unwrap_or_default(),
                        &text(first, 4).unwrap_or_default(),
                    ),
                    ref_columns: names(&group, 5),
                    name,
                    on_delete,
                    on_update,
                    unsupported,
                })
            })
            .collect()
    }

    /// Foreign keys of other tables to `table`, as far as the user may see
    /// those tables.
    fn referenced_by(&self, table: &TableRef, rows: &[Row]) -> Vec<InboundForeignKey> {
        let id = |row: &Row| (text(row, 2), text(row, 3), text(row, 1));
        grouped(rows, |row| id(row))
            .into_iter()
            .map(|((database, name, constraint), group)| InboundForeignKey {
                name: constraint.unwrap_or_default(),
                table: self.table_ref(&database.unwrap_or_default(), &name.unwrap_or_default()),
                columns: names(&group, 4),
                ref_columns: names(&group, 5),
            })
            .filter(|fk| {
                fk.table.database != table.database
                    || self.key(&fk.table.name) != self.key(&table.name)
            })
            .collect()
    }

    /// Whether the table holds a row. `None` means unknown, never empty:
    /// callers must treat it as "may have rows". It is the answer when the
    /// server refuses the query (no `SELECT` privilege, a discarded
    /// tablespace, ..), which says nothing against the structure. Timeouts and
    /// lost connections are errors. So is a lock wait, unless the scope bounds
    /// it (`lock_timeout_secs`): then the table is busy, and may have rows.
    async fn has_rows(&mut self, table: &TableRef) -> NcResult<Option<bool>> {
        let sql = format!("SELECT 1 FROM {} LIMIT 1", MySqlDialect.qualified(table));
        match self.rows(&sql, vec![]).await {
            Ok(rows) => Ok(Some(!rows.is_empty())),
            Err(e) if self.scope.lock_timeout_secs.is_some() && lock_wait(&e) => Ok(None),
            Err(e) if is_refused(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// The metadata rows of one table.
struct TableRows {
    columns: Vec<Row>,
    statistics: Vec<Row>,
    foreign_keys: Vec<Row>,
    rules: Vec<Row>,
    inbound: Vec<Row>,
    checks: Vec<Row>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

/// Column `i` of every row.
fn names(rows: &[&Row], i: usize) -> Vec<String> {
    rows.iter().filter_map(|r| text(r, i)).collect()
}

/// A row of [`COLUMNS_SQL`].
fn column_row(r: &Row) -> ColumnRow {
    ColumnRow {
        name: text(r, 1).unwrap_or_default(),
        column_type: text(r, 2).unwrap_or_default(),
        nullable: text(r, 3).as_deref() == Some("YES"),
        default: text(r, 4),
        extra: text(r, 5).unwrap_or_default(),
        comment: non_empty(text(r, 6)),
        charset: text(r, 7),
        collation: text(r, 8),
        srid: text(r, 9).is_some(),
    }
}

/// A row of [`STATISTICS_SQL`].
fn index_row(r: &Row) -> IndexRow {
    IndexRow {
        index: text(r, 1).unwrap_or_default(),
        unique: uint(r, 2) == 0,
        column: text(r, 3),
        descending: text(r, 4).as_deref() == Some("D"),
        length: text(r, 5).and_then(|n| n.parse().ok()),
        index_type: text(r, 6).unwrap_or_default(),
        comment: non_empty(text(r, 7)),
        hidden: text(r, 8),
    }
}

/// Rows of [`CHECKS_SQL`] or [`MARIADB_CHECKS_SQL`].
fn checks(rows: &[Row], ddl: &TableDdl) -> NcResult<Vec<Check>> {
    rows.iter()
        .map(|r| {
            let name = text(r, 1).unwrap_or_default();
            let mut unsupported = Vec::new();
            if text(r, 2).as_deref() == Some("NO") {
                unsupported.push("not_enforced".to_owned());
            }
            // MariaDB: part of the column's definition, not a constraint of
            // the table; its expression is printed on the column's line.
            let expression = if text(r, 3).as_deref() == Some("Column") {
                unsupported.push("column_check".to_owned());
                text(r, 4).unwrap_or_default()
            } else {
                let check = ddl
                    .checks
                    .get(&name)
                    .ok_or_else(|| metadata_changed(&format!("check `{name}`")))?;
                unsupported.extend(check.unsupported.iter().cloned());
                check.expression.clone()
            };
            Ok(Check {
                id: ElementId::new(),
                name,
                expression,
                unsupported,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_wait_is_table_busy_only_when_bounded() {
        let wait = || {
            NcError::new(codes::DB_SERVER_ERROR)
                .with_param("server_code", "1205")
                .with_param("table", "t")
                .with_detail("lock wait")
        };
        let busy = table_busy(wait(), Some(3));
        assert_eq!(busy.code, codes::DDL_TABLE_BUSY);
        assert_eq!(busy.params["secs"], "3");
        assert_eq!(busy.params["table"], "t");
        assert!(!busy.params.contains_key("statement"));
        assert_eq!(busy.detail.as_deref(), Some("lock wait"));
        // Unbounded reads, and other errors, keep theirs.
        assert_eq!(table_busy(wait(), None).code, codes::DB_SERVER_ERROR);
        let other = NcError::new(codes::DB_SERVER_ERROR).with_param("server_code", "1");
        assert_eq!(table_busy(other, Some(3)).code, codes::DB_SERVER_ERROR);
    }

    fn lit(v: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Literal { value: v.into() })
    }

    fn expr(sql: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Expression { sql: sql.into() })
    }

    #[test]
    fn normalize_types_across_versions() {
        for (raw, want) in [
            ("int(11)", "int"),
            ("INT", "int"),
            ("integer", "int"),
            ("bigint(20) unsigned", "bigint unsigned"),
            ("tinyint(1)", "tinyint(1)"),
            ("tinyint(4)", "tinyint"),
            ("boolean", "tinyint(1)"),
            ("BOOL", "tinyint(1)"),
            ("varchar(255)", "varchar(255)"),
            ("decimal(10,2)", "decimal(10,2)"),
            // 5.7 and 8.0 spell these differently.
            ("year(4)", "year"),
            ("geomcollection", "geometrycollection"),
            // Aliases and spacing a user may type.
            ("  Decimal ( 10 , 2 )  unsigned ", "decimal(10,2) unsigned"),
            ("numeric(5)", "decimal(5,0)"),
            ("dec", "decimal(10,0)"),
            ("double precision", "double"),
            ("character varying (20)", "varchar(20)"),
            ("int signed", "int"),
            ("char", "char(1)"),
            ("bit", "bit(1)"),
            ("datetime(0)", "datetime"),
            ("datetime(3)", "datetime(3)"),
            (
                "varchar(9) CHARACTER SET utf8",
                "varchar(9) character set utf8mb3",
            ),
        ] {
            assert_eq!(normalize_mysql_type(raw), want, "{raw}");
            assert_eq!(normalize_mysql_type(want), want, "stable: {want}");
        }
    }

    /// With ZEROFILL the width decides what is displayed, and 8.0 still
    /// reports it: dropping it would change the column.
    #[test]
    fn normalize_type_keeps_zerofill_width() {
        assert_eq!(
            normalize_mysql_type("int(5) unsigned zerofill"),
            "int(5) unsigned zerofill"
        );
    }

    #[test]
    fn normalize_type_keeps_enum_labels() {
        for (raw, want) in [
            (
                r"enum('A','b c','it''s','a\\b','x,Y (int)')",
                r"enum('A','b c','it''s','a\\b','x,Y (int)')",
            ),
            (r"SET( 'Đỏ' , 'UTF8 ' )", r"set('Đỏ','UTF8 ')"),
            (r"enum('it\'S','B')", r"enum('it\'S','B')"),
            (
                "varchar(10) /*M!100301 COMPRESSED*/",
                "varchar(10) /*M!100301 COMPRESSED*/",
            ),
        ] {
            assert_eq!(normalize_mysql_type(raw), want, "{raw}");
        }
    }

    #[test]
    fn normalize_defaults_across_versions() {
        use SqlProduct::{MariaDb, MySql};
        let n = normalize_default;
        assert_eq!(n(Some("it's"), "", "varchar(10)", MySql), lit("it's"));
        assert_eq!(n(Some("'it''s'"), "", "varchar(10)", MariaDb), lit("it's"));
        assert_eq!(n(Some("NULL"), "", "varchar(10)", MariaDb), None);
        assert_eq!(
            n(
                Some("CURRENT_TIMESTAMP(3)"),
                "DEFAULT_GENERATED",
                "datetime(3)",
                MySql
            ),
            expr("CURRENT_TIMESTAMP(3)")
        );
        assert_eq!(
            n(Some("current_timestamp()"), "", "timestamp", MariaDb),
            expr("CURRENT_TIMESTAMP")
        );
        assert_eq!(
            n(Some("uuid()"), "DEFAULT_GENERATED", "char(36)", MySql),
            expr("(uuid())")
        );
        assert_eq!(n(None, "", "int", MySql), None);
        assert_eq!(n(Some(""), "", "varchar(10)", MySql), lit(""));
        // MySQL does not quote: this is the text NULL.
        assert_eq!(n(Some("NULL"), "", "varchar(10)", MySql), lit("NULL"));
        assert_eq!(
            n(
                Some("now()"),
                "DEFAULT_GENERATED on update CURRENT_TIMESTAMP",
                "datetime",
                MySql
            ),
            expr("(now())")
        );
        assert_eq!(
            n(Some("current_timestamp(6)"), "", "datetime(6)", MariaDb),
            expr("CURRENT_TIMESTAMP(6)")
        );
        assert_eq!(n(Some("0"), "", "int", MariaDb), lit("0"));
        assert_eq!(n(Some("-1.50"), "", "decimal(5,2)", MariaDb), lit("-1.50"));
        assert_eq!(n(Some("uuid()"), "", "char(36)", MariaDb), expr("uuid()"));
        assert_eq!(
            n(Some(r"'C:\\p\n'''"), "", "varchar(10)", MariaDb),
            lit("C:\\p\n'")
        );
    }

    /// 5.7 reports no `DEFAULT_GENERATED`, so only the data type tells the
    /// function from a text default spelled the same.
    #[test]
    fn current_timestamp_is_a_literal_on_text_columns() {
        let n = |ty| normalize_default(Some("CURRENT_TIMESTAMP"), "", ty, SqlProduct::MySql);
        assert_eq!(n("timestamp"), expr("CURRENT_TIMESTAMP"));
        assert_eq!(n("datetime"), expr("CURRENT_TIMESTAMP"));
        assert_eq!(n("varchar(50)"), lit("CURRENT_TIMESTAMP"));
    }

    /// As string literals these would be refused or store other bytes.
    #[test]
    fn bit_and_binary_defaults_are_expressions() {
        let n = |raw, ty| normalize_default(Some(raw), "", ty, SqlProduct::MySql);
        assert_eq!(n("b'101'", "bit(3)"), expr("b'101'"));
        assert_eq!(n("0xFF00", "varbinary(10)"), expr("0xFF00"));
        assert_eq!(n("", "varbinary(10)"), lit(""));
        assert_eq!(n("0x61", "varchar(10)"), lit("0x61"));
    }

    #[test]
    fn extra_maps_on_update_generated_invisible() {
        let e = parse_extra("auto_increment");
        assert!(e.auto_increment);
        assert_eq!((e.on_update, e.stored), (None, None));
        assert!(e.unsupported.is_empty());

        let e = parse_extra("DEFAULT_GENERATED on update CURRENT_TIMESTAMP(3)");
        assert_eq!(e.on_update.as_deref(), Some("CURRENT_TIMESTAMP(3)"));
        assert!(!e.auto_increment && e.unsupported.is_empty());
        let e = parse_extra("on update current_timestamp()");
        assert_eq!(e.on_update.as_deref(), Some("CURRENT_TIMESTAMP"));

        assert_eq!(parse_extra("STORED GENERATED").stored, Some(true));
        let e = parse_extra("VIRTUAL GENERATED INVISIBLE");
        assert_eq!(e.stored, Some(false));
        assert_eq!(e.unsupported, ["invisible"]);

        // MariaDB separates with commas.
        let e = parse_extra("auto_increment, INVISIBLE");
        assert!(e.auto_increment);
        assert_eq!(e.unsupported, ["invisible"]);
        // Anything else is kept by name, never dropped.
        assert_eq!(parse_extra("NOT SECONDARY").unsupported, ["not_secondary"]);
        assert_eq!(
            parse_extra("WITHOUT SYSTEM VERSIONING").unsupported,
            ["without_system_versioning"]
        );
    }

    #[test]
    fn charset_utf8_is_utf8mb3() {
        assert_eq!(
            normalize_charset("utf8_general_ci"),
            normalize_charset("utf8mb3_general_ci")
        );
        assert_eq!(normalize_charset("utf8"), "utf8mb3");
        assert_eq!(normalize_charset("utf8mb4"), "utf8mb4");
        assert_eq!(
            normalize_charset("utf8mb4_0900_ai_ci"),
            "utf8mb4_0900_ai_ci"
        );
        assert_eq!(charset_of("utf8_general_ci"), "utf8mb3");
        assert_eq!(charset_of("utf8mb4_bin"), "utf8mb4");
        assert_eq!(charset_of("binary"), "binary");
    }

    /// Captured from MySQL 8.0.46 (shortened).
    const DDL_8_0: &str = r#"CREATE TABLE `t` (
  `id` int NOT NULL AUTO_INCREMENT COMMENT 'DEFAULT (1), STORAGE',
  `u` char(36) DEFAULT (uuid()),
  `bl` text DEFAULT (concat(_utf8mb4'a\'b)',_utf8mb4'\\',_utf8mb4'😀')),
  `n` int DEFAULT NULL,
  `s` varchar(50) DEFAULT 'it''s) DEFAULT (',
  `cf` varchar(10) /*!50606 COLUMN_FORMAT FIXED */ DEFAULT NULL,
  `cs` varchar(10) /*!50606 STORAGE MEMORY */ DEFAULT NULL,
  `tên` varchar(60) GENERATED ALWAYS AS (concat(`s`,_utf8mb4' \'đường\\z')) VIRTUAL COMMENT 'x',
  `g2` int GENERATED ALWAYS AS ((`n` + 1)) STORED NOT NULL,
  `a``b
c` int DEFAULT NULL,
  PRIMARY KEY (`id` DESC),
  UNIQUE KEY `ux` (`s`(5),`n`),
  KEY `fx2` (`n`,(concat(`s`,_utf8mb4'),(')),`cf`),
  KEY `kbs` (`n`) KEY_BLOCK_SIZE=4,
  KEY `WITH PARSER` (`n`) COMMENT 'WITH PARSER x',
  FULLTEXT KEY `ftx` (`s`) /*!50100 WITH PARSER `ngram` */ ,
  CONSTRAINT `fk` FOREIGN KEY (`n`) REFERENCES `o` (`id`),
  CONSTRAINT `ck` CHECK ((`n` > 0)),
  CONSTRAINT `ck2` CHECK (((`s` <> _utf8mb4'a\')') and (`n` < 9))) /*!80016 NOT ENFORCED */
) /*!50100 TABLESPACE `ts` */ ENGINE=InnoDB AUTO_INCREMENT=50 DEFAULT CHARSET=utf8mb4 COMMENT='DATA DIRECTORY='
/*!50100 PARTITION BY RANGE (`id`)
(PARTITION p0 VALUES LESS THAN (10) ENGINE = InnoDB,
 PARTITION p1 VALUES LESS THAN MAXVALUE ENGINE = InnoDB) */"#;

    #[test]
    fn ddl_text_is_read_around_quotes_and_comments() {
        let d = TableDdl::parse(DDL_8_0.as_bytes());
        assert_eq!(d.columns.len(), 10);
        let c = |name: &str| &d.columns[name];
        assert_eq!(c("id").default, DdlDefault::None);
        assert!(c("id").unsupported.is_empty());
        assert_eq!(c("u").default, DdlDefault::Expression("uuid()".into()));
        assert_eq!(
            c("bl").default,
            DdlDefault::Expression(r"concat(_utf8mb4'a\'b)',_utf8mb4'\\',_utf8mb4'😀')".into())
        );
        assert_eq!(c("n").default, DdlDefault::None);
        assert_eq!(
            c("s").default,
            DdlDefault::Text(b"it's) DEFAULT (".to_vec())
        );
        assert_eq!(c("cf").unsupported, ["column_format"]);
        assert_eq!(c("cs").unsupported, ["storage"]);
        assert_eq!(
            c("tên").generated.as_deref(),
            Some(r"concat(`s`,_utf8mb4' \'đường\\z')")
        );
        assert_eq!(c("g2").generated.as_deref(), Some("(`n` + 1)"));
        assert_eq!(c("a`b\nc").generated, None);

        assert_eq!(d.keys.len(), 6);
        let k = |name: &str| &d.keys[name];
        assert_eq!(k("ux").expressions, [None, None]);
        assert_eq!(
            k("fx2").expressions,
            [None, Some("concat(`s`,_utf8mb4'),(')".to_owned()), None]
        );
        assert_eq!(k("kbs").unsupported, ["key_block_size"]);
        assert!(k("WITH PARSER").unsupported.is_empty());
        assert_eq!(k("ftx").unsupported, ["fulltext_parser"]);
        assert!(k("PRIMARY").unsupported.is_empty());

        assert_eq!(d.checks["ck"].expression, "(`n` > 0)");
        assert_eq!(
            d.checks["ck2"].expression,
            r"((`s` <> _utf8mb4'a\')') and (`n` < 9))"
        );
        assert_eq!(d.options, ["tablespace"]);
        assert_eq!(d.foreign_keys, 1);
        assert_eq!(d.comment.as_deref(), Some("DATA DIRECTORY="));
        assert_eq!(
            d.partition.as_deref(),
            Some(
                "PARTITION BY RANGE (`id`)\n(PARTITION p0 VALUES LESS THAN (10) ENGINE = InnoDB,\n PARTITION p1 VALUES LESS THAN MAXVALUE ENGINE = InnoDB)"
            )
        );
    }

    #[test]
    fn ddl_without_extras_has_none() {
        let d = TableDdl::parse(
            b"CREATE TABLE `t` (\n  `a` int(11) DEFAULT NULL\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
        );
        assert_eq!(d.partition, None);
        assert!(d.options.is_empty() && d.keys.is_empty() && d.checks.is_empty());
        // MariaDB prints the clause without a version comment.
        let d = TableDdl::parse(
            b"CREATE TABLE `t` (\n  `a` int(11) DEFAULT NULL\n) ENGINE=InnoDB\n PARTITION BY HASH (`a`)\nPARTITIONS 4",
        );
        assert_eq!(
            d.partition.as_deref(),
            Some("PARTITION BY HASH (`a`)\nPARTITIONS 4")
        );
    }

    fn column_row(name: &str, column_type: &str) -> ColumnRow {
        ColumnRow {
            name: name.into(),
            column_type: column_type.into(),
            nullable: true,
            default: None,
            extra: String::new(),
            comment: None,
            charset: None,
            collation: None,
            srid: false,
        }
    }

    fn table_options() -> TableOptions {
        TableOptions {
            charset: Some("utf8mb4".into()),
            collation: Some("utf8mb4_general_ci".into()),
            ..TableOptions::default()
        }
    }

    fn build(row: ColumnRow, ddl: ColumnDdl) -> NcResult<Column> {
        build_column(row, &ddl, None, &table_options(), SqlProduct::MySql)
    }

    #[test]
    fn column_charset_is_set_only_when_it_differs() {
        let with = |cs: &str, co: &str| {
            let mut row = column_row("c", "varchar(10)");
            row.charset = Some(cs.into());
            row.collation = Some(co.into());
            let c = build(row, ColumnDdl::default()).unwrap();
            (c.charset, c.collation)
        };
        assert_eq!(with("utf8mb4", "utf8mb4_general_ci"), (None, None));
        assert_eq!(
            with("utf8mb4", "utf8mb4_bin"),
            (None, Some("utf8mb4_bin".into()))
        );
        assert_eq!(
            with("utf8", "utf8_general_ci"),
            (Some("utf8mb3".into()), Some("utf8mb3_general_ci".into()))
        );
    }

    /// 8.0 escapes and mis-decodes expression text in `information_schema`,
    /// so it comes from the DDL; a row without it means the table changed
    /// between the two reads.
    #[test]
    fn column_expressions_come_from_the_ddl() {
        let mut row = column_row("c", "text");
        row.default = Some(r"concat(_utf8mb4\'Ã©\')".into());
        row.extra = "DEFAULT_GENERATED".into();
        let ddl = ColumnDdl {
            default: DdlDefault::Expression("concat(_utf8mb4'é')".into()),
            ..ColumnDdl::default()
        };
        assert_eq!(
            build(row.clone(), ddl).unwrap().default,
            expr("(concat(_utf8mb4'é'))")
        );
        let e = build(row, ColumnDdl::default()).unwrap_err();
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["reason"], "metadata_changed");

        let mut row = column_row("g", "int(11)");
        row.extra = "STORED GENERATED".into();
        let ddl = ColumnDdl {
            generated: Some("(`a` + 1)".into()),
            ..ColumnDdl::default()
        };
        let c = build(row.clone(), ddl).unwrap();
        assert_eq!(
            c.generated,
            Some(GeneratedColumn {
                expression: "(`a` + 1)".into(),
                stored: true
            })
        );
        assert!(build(row, ColumnDdl::default()).is_err());
    }

    /// `information_schema` shows `0xFF` (8.0) or nothing (5.7) for the first,
    /// and `?x` for the last two.
    #[test]
    fn inexact_defaults_come_from_the_ddl() {
        let with = |ty: &str, charset: Option<&str>, shown: Option<&str>, line: &[u8]| {
            let mut row = column_row("c", ty);
            row.charset = charset.map(Into::into);
            row.default = shown.map(Into::into);
            let ddl = ColumnDdl::parse(line);
            let asks = row.default_is_inexact(&ddl);
            (build(row, ddl).unwrap().default, asks)
        };
        let vb = |shown, line| with("varbinary(10)", None, shown, line);
        let want = (expr("0xFF00"), false);
        assert_eq!(vb(Some("0xFF"), b" varbinary(10) DEFAULT 0xFF00"), want);
        assert_eq!(vb(None, b" varbinary(10) DEFAULT '\xFF\\0'"), want);
        assert_eq!(vb(Some(""), b" varbinary(10) DEFAULT ''"), (lit(""), false));
        assert_eq!(vb(None, b" varbinary(10) DEFAULT NULL"), (None, false));

        let shown = Some("?x");
        assert_eq!(
            with(
                "varchar(5)",
                Some("utf8mb4"),
                shown,
                b" varchar(5) DEFAULT 0xF09F988078"
            ),
            (lit("\u{1F600}x"), false)
        );
        assert_eq!(
            with(
                "varchar(5)",
                Some("utf16"),
                shown,
                b" varchar(5) DEFAULT 0xD83DDE000078"
            ),
            (expr("0xD83DDE000078"), false)
        );
        // 5.7 loses the character in the DDL too: the server is asked.
        let ddl = b" varchar(5) DEFAULT '?x'";
        assert!(with("varchar(5)", Some("utf8mb4"), shown, ddl).1);
        assert!(!with("varchar(5)", Some("latin1"), shown, ddl).1);
    }

    #[test]
    fn column_attributes_without_a_field_are_unsupported() {
        let mut row = column_row("c", "geometry");
        row.srid = true;
        row.extra = "INVISIBLE".into();
        let ddl = ColumnDdl {
            unsupported: vec!["column_format".into()],
            ..ColumnDdl::default()
        };
        assert_eq!(
            build(row, ddl).unwrap().unsupported,
            ["invisible", "srid", "column_format"]
        );
        // The server prints a label it cannot show in utf8mb3 as `?`.
        let labels = |ty: &str, charset: &str| {
            let mut row = column_row("e", ty);
            row.charset = Some(charset.into());
            build(row, ColumnDdl::default()).unwrap().unsupported
        };
        assert_eq!(labels("enum('?','q')", "utf8mb4"), ["unreadable_labels"]);
        assert!(labels("enum('?','q')", "latin1").is_empty());
        assert!(labels("enum('a','đỏ')", "utf8mb4").is_empty());
    }

    fn key_row(index: &str, column: Option<&str>) -> IndexRow {
        IndexRow {
            index: index.into(),
            unique: false,
            column: column.map(Into::into),
            descending: false,
            length: None,
            index_type: "BTREE".into(),
            comment: None,
            hidden: None,
        }
    }

    #[test]
    fn index_attributes_without_a_field_are_unsupported() {
        let ddl = TableDdl::parse(
            b"CREATE TABLE `t` (\n  `a` int,\n  PRIMARY KEY (`a`),\n  KEY `plain` (`a`,`b`(5)),\n  KEY `hid` (`a`),\n  KEY `note` (`a`),\n  KEY `fx` ((lower(`a`))),\n  SPATIAL KEY `sp` (`g`),\n  FULLTEXT KEY `ft` (`a`) /*!50100 WITH PARSER `ngram` */ \n) ENGINE=InnoDB",
        );
        let spatial = IndexRow {
            index_type: "SPATIAL".into(),
            // Reported by 5.7 and 8.0, refused in DDL.
            length: Some(32),
            ..key_row("sp", Some("g"))
        };
        let rows = vec![
            key_row("PRIMARY", Some("a")),
            IndexRow {
                index_type: "FULLTEXT".into(),
                ..key_row("ft", Some("a"))
            },
            key_row("fx", None),
            IndexRow {
                hidden: Some("invisible".into()),
                ..key_row("hid", Some("a"))
            },
            IndexRow {
                comment: Some("n".into()),
                ..key_row("note", Some("a"))
            },
            IndexRow {
                descending: true,
                unique: true,
                ..key_row("plain", Some("a"))
            },
            IndexRow {
                length: Some(5),
                unique: true,
                ..key_row("plain", Some("b"))
            },
            spatial,
        ];
        let (pk, indexes) = build_indexes(rows, &ddl, Some("InnoDB")).unwrap();
        let pk = pk.unwrap();
        assert_eq!((pk.name, pk.columns), (None, vec!["a".to_owned()]));
        assert!(pk.unsupported.is_empty());
        let ix = |name: &str| indexes.iter().find(|i| i.name == name).unwrap();
        assert_eq!(indexes.len(), 6);
        assert_eq!(ix("ft").method.as_deref(), Some("FULLTEXT"));
        assert_eq!(ix("ft").unsupported, ["fulltext_parser"]);
        assert_eq!(ix("fx").unsupported, ["expression"]);
        assert_eq!(ix("fx").parts[0].expression.as_deref(), Some("lower(`a`)"));
        assert_eq!(ix("hid").unsupported, ["invisible"]);
        assert_eq!(ix("note").unsupported, ["comment"]);
        let plain = ix("plain");
        assert!(plain.unique && plain.unsupported.is_empty() && !plain.is_constraint);
        assert_eq!(plain.parts.len(), 2);
        assert!(plain.parts[0].descending && !plain.parts[1].descending);
        assert_eq!(plain.parts[1].length, Some(5));
        assert_eq!(ix("sp").parts[0].length, None);
    }

    /// 5.7 sorts names without regard to accents, which mixes these parts.
    #[test]
    fn index_parts_are_grouped_by_exact_name() {
        let ddl = TableDdl::parse(
            "CREATE TABLE `t` (\n  KEY `ix_gia` (`a`,`b`),\n  KEY `ix_giá` (`c`,`d`)\n) ENGINE=InnoDB"
                .as_bytes(),
        );
        let rows = [
            ("ix_gia", "a"),
            ("ix_giá", "c"),
            ("ix_giá", "d"),
            ("ix_gia", "b"),
        ]
        .map(|(index, column)| key_row(index, Some(column)));
        let (_, indexes) = build_indexes(rows.into(), &ddl, None).unwrap();
        let got: Vec<(&str, Vec<&str>)> = indexes
            .iter()
            .map(|i| {
                let parts = i.parts.iter().filter_map(|p| p.column.as_deref());
                (i.name.as_str(), parts.collect())
            })
            .collect();
        assert_eq!(
            got,
            [("ix_gia", vec!["a", "b"]), ("ix_giá", vec!["c", "d"])]
        );
    }

    #[test]
    fn disagreement_names_the_element_not_a_table() {
        let ddl = TableDdl::default();
        let e = build_indexes(vec![key_row("ix", Some("a"))], &ddl, None).unwrap_err();
        assert_eq!(e.params["reason"], "metadata_changed");
        assert!(e.detail.unwrap().ends_with("about index `ix`"));
        assert!(!e.params.contains_key("table"));
    }

    #[test]
    fn only_an_answered_query_counts_as_refused() {
        let server =
            |code: &str| NcError::new(codes::DB_SERVER_ERROR).with_param("server_code", code);
        for code in ["1142", "1168", "1814"] {
            assert!(is_refused(&server(code)), "{code}");
        }
        for code in ["1205", "3024", "1053"] {
            assert!(!is_refused(&server(code)), "{code}");
        }
        assert!(!is_refused(&NcError::new(codes::DB_TIMEOUT)));
        assert!(!is_refused(&NcError::new(codes::DB_CONNECT_FAILED)));
    }

    /// A primary key has a column list only.
    #[test]
    fn primary_key_attributes_are_unsupported() {
        let ddl = TableDdl::parse(b"CREATE TABLE `t` (\n  PRIMARY KEY (`a`)\n) ENGINE=MEMORY");
        let pk = |row: IndexRow, engine: &str| {
            let (pk, _) = build_indexes(vec![row], &ddl, Some(engine)).unwrap();
            pk.unwrap().unsupported
        };
        let row = || key_row("PRIMARY", Some("a"));
        assert!(pk(row(), "InnoDB").is_empty());
        let prefix = IndexRow {
            length: Some(10),
            ..row()
        };
        assert_eq!(pk(prefix, "InnoDB"), ["prefix"]);
        let descending = IndexRow {
            descending: true,
            comment: Some("c".into()),
            ..row()
        };
        assert_eq!(pk(descending, "InnoDB"), ["comment", "descending"]);
        assert_eq!(pk(row(), "MEMORY"), ["index_type"]);
        let hash = IndexRow {
            index_type: "HASH".into(),
            ..row()
        };
        assert!(pk(hash, "MEMORY").is_empty());
    }

    #[test]
    fn create_options_are_kept_as_unsupported() {
        assert_eq!(create_options("", false), Vec::<String>::new());
        assert_eq!(create_options("partitioned", true), Vec::<String>::new());
        assert_eq!(create_options("partitioned", false), ["partitioned"]);
        assert_eq!(
            create_options(
                r#"row_format=COMPRESSED KEY_BLOCK_SIZE=8 COMPRESSION="z b" partitioned"#,
                true
            ),
            [
                "row_format=COMPRESSED",
                "KEY_BLOCK_SIZE=8",
                r#"COMPRESSION="z b""#
            ]
        );
    }

    #[test]
    fn foreign_key_rules_map() {
        assert_eq!(fk_action("NO ACTION"), Some(FkAction::NoAction));
        assert_eq!(fk_action("RESTRICT"), Some(FkAction::Restrict));
        assert_eq!(fk_action("CASCADE"), Some(FkAction::Cascade));
        assert_eq!(fk_action("SET NULL"), Some(FkAction::SetNull));
        assert_eq!(fk_action("SET DEFAULT"), Some(FkAction::SetDefault));
        assert_eq!(fk_action("?"), None);
    }
}
