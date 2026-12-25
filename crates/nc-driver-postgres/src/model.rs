//! `load_model`: reads tables from `pg_catalog` into the normalized model the
//! designer edits, and the normalization that makes equal types and defaults
//! compare equal.
//!
//! The structure is read with five catalog queries for every table at once,
//! in one `REPEATABLE READ` read-only transaction on one pooled connection,
//! so the queries see the same catalog, with the output settings pinned
//! (see [`BEGIN_SQL`]). Names and oids are bound parameters.
//! Then `has_rows` is asked per table, outside the transaction, so that a
//! refused query does not end it.
//!
//! What the model has no field for is named in the element's `unsupported`
//! list (an element with one is kept or dropped, never changed): every
//! attribute that a planned `ALTER`, or recreating an index or constraint,
//! would lose. Attributes that every planned `ALTER` keeps (column statistics
//! targets and options, table storage parameters, `UNLOGGED`, row level
//! security, replica identity `FULL`/`NOTHING`, identity sequence options) are
//! not named.

use std::collections::BTreeMap;
use std::future::Future;

use deadpool_postgres::Object;
use nc_core::model::{
    Check, Column, ColumnDefault, ElementId, FkAction, ForeignKey, GeneratedColumn, IdentityKind,
    InboundForeignKey, Index, IndexPart, ModelScope, PrimaryKey, SchemaModel, Table, TableOptions,
};
use nc_core::{NcError, NcResult, SqlDialect, TableRef, codes};
use tokio_postgres::Row;

use crate::connect::timeout_error;
use crate::dialect::PgDialect;
use crate::introspect::{QUERY_TIMEOUT, get, meta_error, schema_name};

// ------------------------------------------------------- normalization

/// Words `format_type` (through `quote_ident`) keeps in double quotes: every
/// keyword that is not unreserved, from `pg_get_keywords()` on 16 (12 lacks
/// `json_array`, `json_arrayagg`, `json_object`, `json_objectagg`,
/// `normalize` and `system_user`).
#[rustfmt::skip]
const QUOTED_KEYWORDS: &[&str] = &[
    "all", "analyse", "analyze", "and", "any", "array", "as", "asc", "asymmetric", "authorization",
    "between", "bigint", "binary", "bit", "boolean", "both", "case", "cast", "char", "character",
    "check", "coalesce", "collate", "collation", "column", "concurrently", "constraint", "create",
    "cross", "current_catalog", "current_date", "current_role", "current_schema", "current_time",
    "current_timestamp", "current_user", "dec", "decimal", "default", "deferrable", "desc",
    "distinct", "do", "else", "end", "except", "exists", "extract", "false", "fetch", "float",
    "for", "foreign", "freeze", "from", "full", "grant", "greatest", "group", "grouping", "having",
    "ilike", "in", "initially", "inner", "inout", "int", "integer", "intersect", "interval",
    "into", "is", "isnull", "join", "json_array", "json_arrayagg", "json_object", "json_objectagg",
    "lateral", "leading", "least", "left", "like", "limit", "localtime", "localtimestamp",
    "national", "natural", "nchar", "none", "normalize", "not", "notnull", "null", "nullif",
    "numeric", "offset", "on", "only", "or", "order", "out", "outer", "overlaps", "overlay",
    "placing", "position", "precision", "primary", "real", "references", "returning", "right",
    "row", "select", "session_user", "setof", "similar", "smallint", "some", "substring",
    "symmetric", "system_user", "table", "tablesample", "then", "time", "timestamp", "to",
    "trailing", "treat", "trim", "true", "union", "unique", "user", "using", "values", "varchar",
    "variadic", "verbose", "when", "where", "window", "with", "xmlattributes", "xmlconcat",
    "xmlelement", "xmlexists", "xmlforest", "xmlnamespaces", "xmlparse", "xmlpi", "xmlroot",
    "xmlserialize", "xmltable",
];

/// The canonical spelling of a column type, as `format_type` prints it: lower
/// case, single spaces, aliases resolved (`int4` is `integer`, `varchar(n)`
/// is `character varying(n)`, `timestamptz` is `timestamp with time zone`),
/// implied lengths and scales written out (`char` is `character(1)`,
/// `numeric(10)` is `numeric(10,0)`), `pg_catalog.` dropped. The `serial`
/// family gives its integer type. Array bounds and `ARRAY` are `[]`, as
/// Postgres prints them. A quoted name keeps its quotes only when
/// `format_type` would (upper case, special characters, a keyword).
///
/// Other schema-qualified names are kept as written: `format_type` leaves
/// out a schema that is on the search path, which only the server knows.
pub(crate) fn normalize_pg_type(t: &str) -> String {
    let mut t = collapse_whitespace(t);
    let mut arrays = 0;
    loop {
        if t.ends_with(']') {
            let Some(open) = t.rfind('[') else { break };
            t.truncate(open);
            // `int ARRAY[3]` is one dimension.
            if let Some(rest) = strip_suffix_ascii(t.trim_end(), " array") {
                t = rest.to_owned();
            }
        } else if let Some(rest) = strip_suffix_ascii(&t, " array") {
            t = rest.to_owned();
        } else {
            break;
        }
        t = t.trim_end().to_owned();
        arrays += 1;
    }
    let brackets = "[]".repeat(arrays);
    if let Some(rest) = strip_prefix_ascii(&t, "pg_catalog.") {
        t = rest.to_owned();
    }
    if let Some(name) = t.strip_prefix('"').and_then(|n| n.strip_suffix('"'))
        && is_bare_identifier(name)
    {
        return format!("{name}{brackets}");
    }
    if t.contains('"') {
        return t + &brackets;
    }
    // Postgres folds only ASCII letters of an unquoted name.
    let t = t.to_ascii_lowercase();
    let (name, args, rest) = match (t.find('('), t.find(')')) {
        (Some(open), Some(close)) if open < close => (
            t[..open].trim(),
            Some(t[open + 1..close].replace(' ', "")),
            t[close + 1..].trim(),
        ),
        _ => (t.as_str(), None, ""),
    };
    let with_args = |base: &str| match &args {
        Some(a) => format!("{base}({a})"),
        None => base.to_owned(),
    };
    // `timestamp(3) with time zone`: the arguments sit inside the name.
    let zoned = |base: &str, zone: &str| match &args {
        Some(a) => format!("{base}({a}) {zone}"),
        None => format!("{base} {zone}"),
    };
    let full = if rest.is_empty() {
        name.to_owned()
    } else {
        format!("{name} {rest}")
    };
    let base = match full.as_str() {
        "int" | "int4" | "integer" | "serial" | "serial4" => "integer".to_owned(),
        "int8" | "bigint" | "bigserial" | "serial8" => "bigint".to_owned(),
        "int2" | "smallint" | "smallserial" | "serial2" => "smallint".to_owned(),
        "bool" | "boolean" => "boolean".to_owned(),
        "float4" | "real" => "real".to_owned(),
        "float8" | "double precision" => "double precision".to_owned(),
        "float" => match args.as_deref().map(str::parse::<u32>) {
            Some(Ok(p)) if p <= 24 => "real".to_owned(),
            _ => "double precision".to_owned(),
        },
        "dec" | "decimal" | "numeric" => match &args {
            Some(a) if !a.contains(',') => format!("numeric({a},0)"),
            _ => with_args("numeric"),
        },
        "varchar" | "character varying" | "char varying" => with_args("character varying"),
        "char" | "character" => format!("character({})", args.as_deref().unwrap_or("1")),
        "bpchar" if args.is_some() => with_args("character"),
        "bit" => format!("bit({})", args.as_deref().unwrap_or("1")),
        "varbit" | "bit varying" => with_args("bit varying"),
        "timestamptz" | "timestamp with time zone" => zoned("timestamp", "with time zone"),
        "timestamp" | "timestamp without time zone" => zoned("timestamp", "without time zone"),
        "timetz" | "time with time zone" => zoned("time", "with time zone"),
        "time" | "time without time zone" => zoned("time", "without time zone"),
        // An unquoted name with a character `format_type` quotes: a
        // non-ASCII letter or `$` (keywords and spellings above stay bare).
        _ if args.is_none()
            && rest.is_empty()
            && !name.contains(['.', ' '])
            && name.contains(|c: char| !c.is_ascii() || c == '$') =>
        {
            format!("\"{name}\"")
        }
        _ => {
            let mut out = with_args(name);
            if !rest.is_empty() {
                out.push(' ');
                out.push_str(rest);
            }
            out
        }
    };
    base + &brackets
}

/// Whether `format_type` prints the name `name` without quotes: lower-case
/// ASCII letters, digits and `_`, not starting with a digit, and not a
/// keyword it quotes (`quote_ident`'s rule; `$` is quoted).
pub(crate) fn is_bare_identifier(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !QUOTED_KEYWORDS.contains(&name)
}

/// Single spaces between words, trimmed; text between double quotes (part of
/// a name) is kept as it is.
fn collapse_whitespace(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let (mut quoted, mut space) = (false, false);
    for c in t.trim().chars() {
        if !quoted && c.is_whitespace() {
            space = true;
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        if c == '"' {
            quoted = !quoted;
        }
        out.push(c);
    }
    out
}

/// `t` without the ASCII `suffix`, compared without case; never splits a
/// character.
fn strip_suffix_ascii<'a>(t: &'a str, suffix: &str) -> Option<&'a str> {
    let start = t.len().checked_sub(suffix.len())?;
    t.get(start..)?
        .eq_ignore_ascii_case(suffix)
        .then(|| &t[..start])
}

/// `t` without the ASCII `prefix`, compared without case; never splits a
/// character.
fn strip_prefix_ascii<'a>(t: &'a str, prefix: &str) -> Option<&'a str> {
    t.get(..prefix.len())?
        .eq_ignore_ascii_case(prefix)
        .then(|| &t[prefix.len()..])
}

/// A default as `pg_get_expr` prints it, for a column of type `column_type`
/// (as `format_type` prints it). `Literal` only where writing the bare value
/// back gives the same default:
/// * a string literal cast to exactly the column's type (`'x'::character
///   varying(3)` in `character varying(3)`), or cast without a type modifier
///   to the column's type (`'x'::character varying` in `character
///   varying(50)`, `'ab'::bpchar` in `character(3)`) or to `text` in a
///   `text` / `character varying` column, when the column's modifier cannot
///   change the value ([`fits_modifier`]);
/// * a plain number in a numeric column that holds it unchanged.
///
/// Everything else is `Expression`, verbatim: `pg_get_expr` hides implicit
/// coercions, so a cast to another type or modifier (`'ab   '::character(5)`
/// in a `text` column, which trims; `'abcdef'::character varying(3)`, which
/// truncates; `'..'::timestamp without time zone` in a `timestamptz` column,
/// read in each inserting session's time zone) is part of what the default
/// means.
pub(crate) fn normalize_pg_default(expr: &str, column_type: &str) -> ColumnDefault {
    let expression = || ColumnDefault::Expression {
        sql: expr.to_owned(),
    };
    let literal = |value: String| ColumnDefault::Literal { value };
    let column = base_type(column_type);
    if is_number(expr) {
        let fits = match column.as_str() {
            "smallint" | "integer" | "bigint" => !expr.contains(['.', 'e', 'E']),
            "real" | "double precision" => true,
            "numeric" => fits_modifier(expr, column_type),
            _ => false,
        };
        return if fits {
            literal(expr.to_owned())
        } else {
            expression()
        };
    }
    let Some(body) = expr.strip_prefix('\'') else {
        return expression();
    };
    // The literal ends at the first quote that is not doubled.
    let mut value = String::new();
    let mut chars = body.char_indices().peekable();
    let end = loop {
        match chars.next() {
            Some((_, '\'')) if chars.peek().is_some_and(|&(_, c)| c == '\'') => {
                chars.next();
                value.push('\'');
            }
            Some((i, '\'')) => break i + 1,
            Some((_, c)) => value.push(c),
            None => return expression(),
        }
    };
    let Some(cast) = body[end..].strip_prefix("::") else {
        return expression();
    };
    let redundant = if cast.contains('(') {
        // The same modifier still refuses a value that does not fit it
        // (`'abcdef'::character varying(3)` fails at every insert).
        let length_type = matches!(
            base_type(column_type).trim_end_matches("[]"),
            "character varying" | "character" | "bit" | "bit varying"
        );
        collapse_whitespace(cast) == collapse_whitespace(column_type)
            && (!length_type || fits_modifier(&value, column_type))
    } else {
        let cast = base_type(cast);
        let text_column = matches!(column.as_str(), "text" | "character varying");
        (cast == column || (cast == "text" && text_column)) && fits_modifier(&value, column_type)
    };
    if redundant {
        literal(value)
    } else {
        expression()
    }
}

/// Whether a column of type `column_type` keeps `value` as it is: always
/// without a type modifier; with one, only where that is cheap to tell
/// (lengths of `character varying(n)`, `character(n)`, `bit(n)`,
/// `bit varying(n)`, digits of `numeric(p,s)`, fractional seconds of
/// `timestamp(p)` / `time(p)`), and never for arrays or other types.
fn fits_modifier(value: &str, column_type: &str) -> bool {
    let (Some(open), Some(close)) = (column_type.find('('), column_type.find(')')) else {
        return true;
    };
    if open > close || column_type.ends_with(']') {
        return false;
    }
    let args: Vec<u32> = match column_type[open + 1..close]
        .split(',')
        .map(|a| a.trim().parse())
        .collect()
    {
        Ok(args) => args,
        Err(_) => return false,
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    match (base_type(column_type).as_str(), args.as_slice()) {
        ("character varying" | "character" | "bit varying", [n]) => {
            value.chars().count() <= *n as usize
        }
        ("bit", [n]) => value.chars().count() == *n as usize,
        ("numeric", [p, scale]) => {
            let v = value.strip_prefix('-').unwrap_or(value);
            let (int, frac) = v.split_once('.').unwrap_or((v, ""));
            let int = int.trim_start_matches('0');
            digits(int)
                && digits(frac)
                && int.len() as u32 <= p.saturating_sub(*scale)
                && frac.len() as u32 <= *scale
        }
        (
            "timestamp without time zone"
            | "timestamp with time zone"
            | "time without time zone"
            | "time with time zone",
            [precision],
        ) => {
            let fraction = value.rsplit_once('.').map_or(0, |(_, after)| {
                after.bytes().take_while(u8::is_ascii_digit).count()
            });
            fraction as u32 <= *precision
        }
        _ => false,
    }
}

/// A type name without its type modifiers (`numeric(12,2)` is `numeric`,
/// `timestamp(3) with time zone[]` is `timestamp with time zone[]`), and
/// with the spellings a cast prints for its column's type (`bpchar` for
/// `character(n)`, `"bit"` for `bit(n)`) resolved.
fn base_type(t: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in t.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            _ => out.push(c),
        }
    }
    let out = collapse_whitespace(&out).replace(" [", "[");
    match out.split_once('[') {
        Some((name, rest)) => format!("{}[{rest}", cast_alias(name)),
        None => cast_alias(&out).to_owned(),
    }
}

fn cast_alias(name: &str) -> &str {
    match name {
        "bpchar" => "character",
        "\"bit\"" => "bit",
        _ => name,
    }
}

/// `-?digits[.digits][e[+-]digits]`.
fn is_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (mantissa, exponent) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = match mantissa.split_once('.') {
        Some((int, frac)) => digits(int) && digits(frac),
        None => digits(mantissa),
    };
    let exponent_ok = exponent.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)));
    mantissa_ok && exponent_ok
}

/// Constraint attributes the model has no field for, by `pg_constraint` row:
/// `deferrable` and `initially_deferred` (primary key, unique, foreign key),
/// `match_full` / `match_partial` (foreign key; `MATCH SIMPLE` is the
/// default), `no_inherit` (check), `include` (primary key or unique
/// constraint whose index has `INCLUDE` columns).
pub(crate) fn constraint_unsupported(
    contype: char,
    deferrable: bool,
    deferred: bool,
    matchtype: char,
    noinherit: bool,
    has_include: bool,
) -> Vec<String> {
    let key = matches!(contype, 'p' | 'u');
    let flags = [
        (
            matches!(contype, 'p' | 'u' | 'f') && deferrable,
            "deferrable",
        ),
        (
            matches!(contype, 'p' | 'u' | 'f') && deferred,
            "initially_deferred",
        ),
        (contype == 'f' && matchtype == 'f', "match_full"),
        (contype == 'f' && matchtype == 'p', "match_partial"),
        (contype == 'c' && noinherit, "no_inherit"),
        (key && has_include, "include"),
    ];
    names(&flags)
}

fn names(flags: &[(bool, &str)]) -> Vec<String> {
    flags
        .iter()
        .filter(|(set, _)| *set)
        .map(|(_, name)| (*name).to_owned())
        .collect()
}

/// What recreating an index (or the index of a primary key or unique
/// constraint) would lose, since `Index` has no field for it.
#[derive(Debug, Default, Clone, Copy)]
struct IndexFlags {
    /// A part with a non-default operator class, or operator class options.
    operator_class: bool,
    /// A part with a collation other than its column's or expression's.
    collation: bool,
    /// A part with `NULLS FIRST`/`LAST` other than the direction's default.
    nulls_order: bool,
    /// `NULLS NOT DISTINCT` (PG 15+).
    nulls_not_distinct: bool,
    /// `WITH (..)`.
    storage_parameters: bool,
    tablespace: bool,
    /// On the index or on its constraint.
    comment: bool,
    /// `CLUSTER ON`.
    clustered: bool,
    /// `REPLICA IDENTITY USING INDEX`.
    replica_identity: bool,
}

impl IndexFlags {
    fn unsupported(&self) -> Vec<String> {
        names(&[
            (self.operator_class, "operator_class"),
            (self.collation, "collation"),
            (self.nulls_order, "nulls_order"),
            (self.nulls_not_distinct, "nulls_not_distinct"),
            (self.storage_parameters, "storage_parameters"),
            (self.tablespace, "tablespace"),
            (self.comment, "comment"),
            (self.clustered, "clustered"),
            (self.replica_identity, "replica_identity"),
        ])
    }
}

/// `confdeltype` / `confupdtype`.
fn fk_action(code: &str) -> Option<FkAction> {
    Some(match code {
        "a" => FkAction::NoAction,
        "r" => FkAction::Restrict,
        "c" => FkAction::Cascade,
        "n" => FkAction::SetNull,
        "d" => FkAction::SetDefault,
        _ => return None,
    })
}

/// Whether the server answered with an error after which the connection is
/// still usable and the error says nothing about the table's structure: not
/// a cancel or timeout (57014, 55P03, 25P03), a shutdown (57P*), a lost
/// connection (08*) or a transaction rollback (40*).
fn is_refused(sqlstate: Option<&str>) -> bool {
    match sqlstate {
        None => false,
        Some("57014" | "55P03" | "25P03") => false,
        Some(s) => !["57P", "08", "40"].iter().any(|p| s.starts_with(p)),
    }
}

// ------------------------------------------------------- catalog queries

/// Tables (plain and partitioned) of the scope. `$1` is the schema (NULL:
/// the search path), `$2` the names asked for (NULL: every table; without a
/// schema, a name is the table it resolves to). Oid, schema, name, partition
/// key, comment, tablespace, is a partition, takes part in inheritance (has
/// a parent or children, partitions aside), row level security applies to
/// this user; for a partitioned table, whether a partition at any depth has
/// a constraint or index of its own (not inherited from the parent: a
/// constraint with `conislocal`, an index with no parent index), and whether
/// any partition's index is invalid.
const TABLES_SQL: &str = "SELECT c.oid, n.nspname, c.relname, \
            CASE WHEN c.relkind = 'p' THEN pg_catalog.pg_get_partkeydef(c.oid) END, \
            pg_catalog.obj_description(c.oid, 'pg_class'), ts.spcname, c.relispartition, \
            (NOT c.relispartition AND EXISTS (SELECT 1 FROM pg_catalog.pg_inherits h \
                 WHERE h.inhrelid = c.oid)) \
             OR (c.relkind = 'r' AND EXISTS (SELECT 1 FROM pg_catalog.pg_inherits h \
                 WHERE h.inhparent = c.oid)), \
            pg_catalog.row_security_active(c.oid), \
            c.relkind = 'p' AND EXISTS (SELECT 1 FROM pg_catalog.pg_partition_tree(c.oid) pt \
                 WHERE pt.relid <> c.oid AND ( \
                     EXISTS (SELECT 1 FROM pg_catalog.pg_constraint pc \
                         WHERE pc.conrelid = pt.relid AND pc.conislocal) \
                     OR EXISTS (SELECT 1 FROM pg_catalog.pg_index pi \
                         WHERE pi.indrelid = pt.relid AND NOT EXISTS ( \
                             SELECT 1 FROM pg_catalog.pg_inherits h \
                             WHERE h.inhrelid = pi.indexrelid)))), \
            c.relkind = 'p' AND EXISTS (SELECT 1 FROM pg_catalog.pg_partition_tree(c.oid) pt \
                 JOIN pg_catalog.pg_index pi ON pi.indrelid = pt.relid \
                 WHERE pt.relid <> c.oid AND NOT pi.indisvalid) \
     FROM pg_catalog.pg_class c \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     LEFT JOIN pg_catalog.pg_tablespace ts ON ts.oid = c.reltablespace \
     WHERE c.relkind IN ('r', 'p') \
       AND ($2::text[] IS NULL OR c.relname = ANY ($2::text[])) \
       AND (CASE WHEN $1::text IS NOT NULL THEN n.nspname = $1::text \
                 WHEN $2::text[] IS NULL THEN n.nspname = ANY (pg_catalog.current_schemas(false)) \
                 ELSE pg_catalog.pg_table_is_visible(c.oid) END) \
     ORDER BY n.nspname, c.relname";

/// Columns in table order: table, name, type, NOT NULL, default, generation
/// expression, identity, generated kind, collation when not the type's and
/// whether its bare name finds it, comment, storage other than the type's,
/// compression (`{compression}`: PG 14+).
const COLUMNS_SQL: &str = "SELECT a.attrelid, a.attname, \
            pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull, \
            CASE WHEN a.attgenerated = '' THEN pg_catalog.pg_get_expr(d.adbin, d.adrelid) END, \
            CASE WHEN a.attgenerated <> '' THEN pg_catalog.pg_get_expr(d.adbin, d.adrelid) END, \
            a.attidentity::text, a.attgenerated::text, \
            CASE WHEN a.attcollation <> t.typcollation THEN co.collname::text END, \
            COALESCE(a.attcollation = t.typcollation \
                     OR pg_catalog.pg_collation_is_visible(a.attcollation), true), \
            pg_catalog.col_description(a.attrelid, a.attnum), \
            a.attstorage <> t.typstorage, {compression} \
     FROM pg_catalog.pg_attribute a \
     JOIN pg_catalog.pg_type t ON t.oid = a.atttypid \
     LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
     LEFT JOIN pg_catalog.pg_collation co ON co.oid = a.attcollation \
     WHERE a.attrelid = ANY ($1::oid[]) AND a.attnum > 0 AND NOT a.attisdropped \
     ORDER BY a.attrelid, a.attnum";

/// Names of the columns `$key` of table `$rel`, in key order.
macro_rules! key_columns {
    ($rel:literal, $key:literal) => {
        concat!(
            "ARRAY(SELECT a.attname::text FROM pg_catalog.unnest(",
            $key,
            ") WITH ORDINALITY AS k(attnum, ord) \
             JOIN pg_catalog.pg_attribute a ON a.attrelid = ",
            $rel,
            " AND a.attnum = k.attnum ORDER BY k.ord)"
        )
    };
}

/// A foreign key Postgres clones onto the same table for each partition of
/// the table it references: part of its parent, not a key of its own.
macro_rules! not_a_clone {
    () => {
        "NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint pc \
             WHERE pc.oid = con.conparentid AND pc.conrelid = con.conrelid)"
    };
}

/// Foreign keys, checks and exclusion constraints: table, name, type,
/// deferrable, deferred, validated, match type, no inherit, delete and update
/// actions, check expression, referenced schema and table, columns,
/// referenced columns, has a comment, `ON DELETE SET NULL/DEFAULT (cols)`
/// (`{set_columns}`: PG 15+).
const CONSTRAINTS_SQL: &str = concat!(
    "SELECT con.conrelid, con.conname, con.contype::text, con.condeferrable, con.condeferred, \
            con.convalidated, con.confmatchtype::text, con.connoinherit, \
            con.confdeltype::text, con.confupdtype::text, \
            CASE WHEN con.contype = 'c' THEN pg_catalog.pg_get_expr(con.conbin, con.conrelid) END, \
            rn.nspname, rc.relname, ",
    key_columns!("con.conrelid", "con.conkey"),
    ", ",
    key_columns!("con.confrelid", "con.confkey"),
    ", pg_catalog.obj_description(con.oid, 'pg_constraint') IS NOT NULL, {set_columns} \
     FROM pg_catalog.pg_constraint con \
     LEFT JOIN pg_catalog.pg_class rc ON rc.oid = con.confrelid \
     LEFT JOIN pg_catalog.pg_namespace rn ON rn.oid = rc.relnamespace \
     WHERE con.conrelid = ANY ($1::oid[]) AND con.contype IN ('f', 'c', 'x') AND ",
    not_a_clone!(),
    " ORDER BY con.conrelid, con.conname"
);

/// Indexes, with the primary key or unique or exclusion constraint they back:
/// table, index, name, method, unique, valid, predicate, has `INCLUDE`
/// columns, has storage parameters, has a tablespace, has a comment (index or
/// constraint), clustered, replica identity, operator class options,
/// `NULLS NOT DISTINCT` (`{nulls_not_distinct}`: PG 15+), constraint type,
/// deferrable, deferred. Some 16.x builds give every attribute a
/// `pg_attver=` option of their own, which is not an operator class option.
const INDEXES_SQL: &str = "SELECT i.indrelid, i.indexrelid, ic.relname, am.amname::text, \
            i.indisunique, i.indisvalid, pg_catalog.pg_get_expr(i.indpred, i.indrelid), \
            i.indnatts > i.indnkeyatts, ic.reloptions IS NOT NULL, ic.reltablespace <> 0, \
            pg_catalog.obj_description(i.indexrelid, 'pg_class') IS NOT NULL \
              OR COALESCE(pg_catalog.obj_description(con.oid, 'pg_constraint') IS NOT NULL, false), \
            i.indisclustered, i.indisreplident, \
            EXISTS (SELECT 1 FROM pg_catalog.pg_attribute ia \
                    CROSS JOIN LATERAL pg_catalog.unnest(ia.attoptions) AS o(opt) \
                    WHERE ia.attrelid = i.indexrelid AND o.opt NOT LIKE 'pg\\_attver=%'), \
            {nulls_not_distinct}, con.contype::text, \
            COALESCE(con.condeferrable, false), COALESCE(con.condeferred, false) \
     FROM pg_catalog.pg_index i \
     JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
     JOIN pg_catalog.pg_am am ON am.oid = ic.relam \
     LEFT JOIN pg_catalog.pg_constraint con ON con.conindid = i.indexrelid \
          AND con.conrelid = i.indrelid AND con.contype IN ('p', 'u', 'x') \
     WHERE i.indrelid = ANY ($1::oid[]) \
     ORDER BY i.indrelid, ic.relname";

/// Key parts (not `INCLUDE` columns) of the indexes, in index order: index,
/// column (NULL for an expression), expression, descending, nulls first,
/// operator class is the default, collation differs. A column part's
/// collation differs from its column's; an expression part's when the index
/// definition prints a `COLLATE` after it (it does so only when the collation
/// is not the expression's own).
const INDEX_PARTS_SQL: &str = "SELECT i.indexrelid, a.attname, \
            CASE WHEN k.attnum = 0 \
                 THEN pg_catalog.pg_get_indexdef(i.indexrelid, k.ord::int, false) END, \
            (i.indoption[k.ord::int - 1] & 1) <> 0, (i.indoption[k.ord::int - 1] & 2) <> 0, \
            COALESCE(opc.opcdefault, true), \
            CASE WHEN k.attnum <> 0 THEN i.indcollation[k.ord::int - 1] <> a.attcollation \
                 ELSE pg_catalog.strpos(pg_catalog.pg_get_indexdef(i.indexrelid), \
                          pg_catalog.pg_get_indexdef(i.indexrelid, k.ord::int, false) \
                          || ' COLLATE ') > 0 \
                   OR pg_catalog.strpos(pg_catalog.pg_get_indexdef(i.indexrelid), \
                          pg_catalog.pg_get_indexdef(i.indexrelid, k.ord::int, false) \
                          || ') COLLATE ') > 0 END \
     FROM pg_catalog.pg_index i \
     CROSS JOIN LATERAL pg_catalog.unnest(i.indkey::pg_catalog.int2[]) \
          WITH ORDINALITY AS k(attnum, ord) \
     LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum \
     LEFT JOIN pg_catalog.pg_opclass opc ON opc.oid = i.indclass[k.ord::int - 1] \
     WHERE i.indrelid = ANY ($1::oid[]) AND k.ord <= i.indnkeyatts \
     ORDER BY i.indexrelid, k.ord";

/// Foreign keys of other tables to these: referenced table, name, schema and
/// name of the referencing table, its columns, the referenced columns.
/// Self-references and the per-partition clones are left out.
const INBOUND_SQL: &str = concat!(
    "SELECT con.confrelid, con.conname, n.nspname, c.relname, ",
    key_columns!("con.conrelid", "con.conkey"),
    ", ",
    key_columns!("con.confrelid", "con.confkey"),
    " FROM pg_catalog.pg_constraint con \
     JOIN pg_catalog.pg_class c ON c.oid = con.conrelid \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE con.contype = 'f' AND con.confrelid = ANY ($1::oid[]) \
       AND con.conrelid <> con.confrelid AND con.conparentid = 0 \
     ORDER BY con.confrelid, n.nspname, c.relname, con.conname"
);

// ------------------------------------------------------------- reading

/// Opens the catalog transaction and pins the settings that decide how
/// constants in defaults and expressions print (dates, times, intervals,
/// floats, and backslashes in strings: with `standard_conforming_strings`
/// on, `pg_get_expr` prints `'a\b'`, off it prints `E'a\\b'`), so the model
/// does not depend on the server's or the role's settings. The apply session
/// pins the same values (`ddl::session_setup`). `SET LOCAL` ends with the transaction, so the pooled connection
/// goes back unchanged. `search_path` stays as the connection has it: names
/// are printed as they resolve there, and the apply session uses the same.
const BEGIN_SQL: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; \
     SET LOCAL TimeZone = 'UTC'; SET LOCAL DateStyle = 'ISO, MDY'; \
     SET LOCAL IntervalStyle = 'postgres'; SET LOCAL extra_float_digits = 3; \
     SET LOCAL standard_conforming_strings = on";

/// The normalized model of the tables (plain and partitioned) in `scope`, in
/// name order or in the order asked for, read on `client` (a connection to
/// `scope.database`). A name that is no such table is left out. Errors of the
/// per-table steps carry `params.table`; the catalog queries cover every
/// table at once and fail without it.
///
/// With `scope.lock_timeout_secs`, every read runs under that
/// `lock_timeout` (set on the session, reset at the end; after an error the
/// connection is closed, see [`Held`]): a lock wait past it makes
/// `has_rows` `None` and a catalog read fail with `ddl.table_busy {secs}`.
pub(crate) async fn load_model(client: Object, scope: &ModelScope) -> NcResult<SchemaModel> {
    let mut held = Held(Some(client));
    let tables = read(held.0.as_ref().expect("held until read ends"), scope)
        .await
        .map_err(|e| table_busy(e, scope.lock_timeout_secs))?;
    // Back to the pool only after a complete read.
    drop(held.0.take());
    Ok(SchemaModel {
        tables,
        ..SchemaModel::default()
    })
}

/// A connection that is closed instead of going back to the pool, unless
/// taken out first: after an error, or when the caller drops the
/// `load_model` future, it may still be inside the transaction (with the
/// pinned settings) or running a query, and the pool's recycling check (an
/// empty query) would not notice.
struct Held(Option<Object>);

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(client) = self.0.take() {
            drop(Object::take(client));
        }
    }
}

/// A query bounded by [`QUERY_TIMEOUT`].
async fn timed<T>(run: impl Future<Output = Result<T, tokio_postgres::Error>>) -> NcResult<T> {
    match tokio::time::timeout(QUERY_TIMEOUT, run).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(meta_error(&e)),
        Err(_) => Err(timeout_error(QUERY_TIMEOUT)),
    }
}

/// Rows grouped by the oid in their first column.
fn by_oid(rows: Vec<Row>) -> NcResult<BTreeMap<u32, Vec<Row>>> {
    let mut out: BTreeMap<u32, Vec<Row>> = BTreeMap::new();
    for row in rows {
        out.entry(get(&row, 0)?).or_default().push(row);
    }
    Ok(out)
}

async fn read(client: &Object, scope: &ModelScope) -> NcResult<Vec<Table>> {
    if scope.tables.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let bounded = scope.lock_timeout_secs.is_some();
    if let Some(secs) = scope.lock_timeout_secs {
        let set = format!("SET lock_timeout = '{secs}s'");
        timed(client.batch_execute(&set)).await?;
    }
    timed(client.batch_execute(BEGIN_SQL)).await?;
    let tables = read_catalog(client, scope).await?;
    timed(client.batch_execute("COMMIT")).await?;
    let mut out = Vec::with_capacity(tables.len());
    for (mut table, rls) in tables {
        // Row level security may hide every row from this user.
        if !rls {
            table.has_rows = has_rows(client, &table.table, bounded)
                .await
                .map_err(|e| e.with_param("table", &table.table.name))?;
        }
        out.push(table);
    }
    if bounded {
        timed(client.batch_execute("RESET lock_timeout")).await?;
    }
    Ok(out)
}

/// Whether the table (with its partitions or inheritance children, which an
/// `ALTER TABLE` reaches too) holds a row. `None` means unknown, never empty:
/// callers must treat it as "may have rows". It is the answer when the server
/// refuses the query (no `SELECT` privilege, ..). Timeouts and lost
/// connections are errors. So is a lock wait, unless the read is `bounded`
/// by the scope's lock timeout: then the table is busy, and may have rows.
async fn has_rows(client: &Object, table: &TableRef, bounded: bool) -> NcResult<Option<bool>> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM {} LIMIT 1)",
        PgDialect.qualified(table)
    );
    match timed(client.query_one(sql.as_str(), &[])).await {
        Ok(row) => Ok(Some(get(&row, 0)?)),
        Err(e) if bounded && sqlstate(&e) == Some(LOCK_NOT_AVAILABLE) => Ok(None),
        Err(e) if is_refused(sqlstate(&e)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `lock_not_available`: a lock wait went past `lock_timeout`.
const LOCK_NOT_AVAILABLE: &str = "55P03";

fn sqlstate(e: &NcError) -> Option<&str> {
    e.params.get("sqlstate").map(String::as_str)
}

/// A read that waited past the scope's lock timeout (`secs`) is
/// `ddl.table_busy {secs}` (keeping `table` and the server's detail); any
/// other error is kept.
fn table_busy(e: NcError, secs: Option<u32>) -> NcError {
    match secs {
        Some(secs) if sqlstate(&e) == Some(LOCK_NOT_AVAILABLE) => {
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

/// The tables in scope, without `has_rows`, each with whether row level
/// security applies to it.
async fn read_catalog(client: &Object, scope: &ModelScope) -> NcResult<Vec<(Table, bool)>> {
    let query = |sql: String, oids: Vec<u32>| async move {
        let stmt = timed(client.prepare_cached(&sql)).await?;
        timed(client.query(&stmt, &[&oids])).await
    };
    let version = timed(client.query_one(
        "SELECT pg_catalog.current_setting('server_version_num')::int",
        &[],
    ))
    .await?;
    let version: i32 = get(&version, 0)?;
    let since = |v: i32, sql: &'static str| if version >= v { sql } else { "false" };

    let schema = schema_name(scope.schema.as_deref());
    let stmt = timed(client.prepare_cached(TABLES_SQL)).await?;
    let table_rows = timed(client.query(&stmt, &[&schema, &scope.tables])).await?;
    let oids = table_rows
        .iter()
        .map(|r| get(r, 0))
        .collect::<NcResult<Vec<u32>>>()?;
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let columns = COLUMNS_SQL.replace("{compression}", since(140000, "a.attcompression <> ''"));
    let constraints = CONSTRAINTS_SQL.replace(
        "{set_columns}",
        since(150000, "con.confdelsetcols IS NOT NULL"),
    );
    let indexes = INDEXES_SQL.replace(
        "{nulls_not_distinct}",
        since(150000, "i.indnullsnotdistinct"),
    );
    let mut columns = by_oid(query(columns, oids.clone()).await?)?;
    let mut constraints = by_oid(query(constraints, oids.clone()).await?)?;
    let mut indexes = by_oid(query(indexes, oids.clone()).await?)?;
    let mut parts = by_oid(query(INDEX_PARTS_SQL.to_owned(), oids.clone()).await?)?;
    let mut inbound = by_oid(query(INBOUND_SQL.to_owned(), oids).await?)?;

    let mut by_name: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    let ordered: Vec<Row> = match &scope.tables {
        // Asked twice, or not a table: left out.
        Some(names) => {
            for row in table_rows {
                by_name.entry(get(&row, 2)?).or_default().push(row);
            }
            names
                .iter()
                .filter_map(|n| by_name.remove(n))
                .flatten()
                .collect()
        }
        None => table_rows,
    };
    let mut out = Vec::with_capacity(ordered.len());
    for row in &ordered {
        let oid: u32 = get(row, 0)?;
        let take = |m: &mut BTreeMap<u32, Vec<Row>>| m.remove(&oid).unwrap_or_default();
        let rows = TableRows {
            columns: take(&mut columns),
            constraints: take(&mut constraints),
            indexes: take(&mut indexes),
            inbound: take(&mut inbound),
        };
        let table = build_table(scope, row, rows, &mut parts)
            .map_err(|e| e.with_param("table", get::<String>(row, 2).unwrap_or_default()))?;
        out.push(table);
    }
    Ok(out)
}

/// The catalog rows of one table.
struct TableRows {
    columns: Vec<Row>,
    constraints: Vec<Row>,
    indexes: Vec<Row>,
    inbound: Vec<Row>,
}

fn push_once(list: &mut Vec<String>, name: &str) {
    if !list.iter().any(|n| n == name) {
        list.push(name.to_owned());
    }
}

/// A one-character catalog code (`contype`, `confmatchtype`, ..).
fn code(row: &Row, i: usize) -> NcResult<char> {
    Ok(get::<String>(row, i)?.chars().next().unwrap_or(' '))
}

fn unexpected(what: String) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("reason", "unexpected_catalog_row")
        .with_detail(what)
}

fn build_table(
    scope: &ModelScope,
    row: &Row,
    rows: TableRows,
    parts: &mut BTreeMap<u32, Vec<Row>>,
) -> NcResult<(Table, bool)> {
    let table = TableRef {
        database: scope.database.clone(),
        schema: Some(get(row, 1)?),
        name: get(row, 2)?,
    };
    let mut unsupported = Vec::new();
    if get::<bool>(row, 6)? {
        unsupported.push("partition_of".to_owned());
    }
    if get::<bool>(row, 7)? {
        unsupported.push("inheritance".to_owned());
    }
    // Invisible in the model: a type change on the parent checks or rebuilds
    // them, a dropped column drops them (probed).
    if get::<bool>(row, 9)? {
        unsupported.push("partition_objects".to_owned());
    }
    if get::<bool>(row, 10)? {
        unsupported.push("invalid_index".to_owned());
    }
    let columns = rows
        .columns
        .iter()
        .map(build_column)
        .collect::<NcResult<Vec<_>>>()?;

    let mut foreign_keys = Vec::new();
    let mut checks = Vec::new();
    for r in &rows.constraints {
        let contype = code(r, 2)?;
        let name: String = get(r, 1)?;
        if contype == 'x' {
            push_once(&mut unsupported, "exclusion");
            continue;
        }
        if !get::<bool>(r, 5)? {
            push_once(&mut unsupported, "not_valid");
        }
        let mut flags = constraint_unsupported(
            contype,
            get(r, 3)?,
            get(r, 4)?,
            code(r, 6)?,
            get(r, 7)?,
            false,
        );
        if contype == 'f' && get::<bool>(r, 16)? {
            flags.push("set_columns".to_owned());
        }
        if get::<bool>(r, 15)? {
            flags.push("comment".to_owned());
        }
        if contype == 'c' {
            checks.push(Check {
                id: ElementId::new(),
                name,
                expression: get::<Option<String>>(r, 10)?.unwrap_or_default(),
                unsupported: flags,
            });
            continue;
        }
        let action = |i| {
            let c: String = get(r, i)?;
            fk_action(&c).ok_or_else(|| unexpected(format!("foreign key action {c:?}")))
        };
        foreign_keys.push(ForeignKey {
            id: ElementId::new(),
            name,
            columns: get(r, 13)?,
            ref_table: TableRef {
                database: scope.database.clone(),
                schema: get(r, 11)?,
                name: get::<Option<String>>(r, 12)?.unwrap_or_default(),
            },
            ref_columns: get(r, 14)?,
            on_delete: action(8)?,
            on_update: action(9)?,
            unsupported: flags,
        });
    }

    let mut primary_key = None;
    let mut indexes = Vec::new();
    for r in &rows.indexes {
        let index_oid: u32 = get(r, 1)?;
        let contype: Option<String> = get(r, 15)?;
        if contype.as_deref() == Some("x") {
            continue; // the exclusion constraint, named above
        }
        if !get::<bool>(r, 5)? {
            push_once(&mut unsupported, "invalid_index");
        }
        let (index_parts, part_flags) = build_parts(&parts.remove(&index_oid).unwrap_or_default())?;
        let flags = IndexFlags {
            storage_parameters: get(r, 8)?,
            tablespace: get(r, 9)?,
            comment: get(r, 10)?,
            clustered: get(r, 11)?,
            replica_identity: get(r, 12)?,
            nulls_not_distinct: get(r, 14)?,
            operator_class: part_flags.operator_class || get::<bool>(r, 13)?,
            ..part_flags
        };
        let include: bool = get(r, 7)?;
        let name: String = get(r, 2)?;
        let key = contype.as_deref().and_then(|c| c.chars().next());
        let mut element_flags = match key {
            Some(c) => constraint_unsupported(c, get(r, 16)?, get(r, 17)?, ' ', false, include),
            None => names(&[(include, "include")]),
        };
        element_flags.extend(flags.unsupported());
        if key == Some('p') {
            primary_key = Some(PrimaryKey {
                id: ElementId::new(),
                name: Some(name),
                columns: index_parts.into_iter().filter_map(|p| p.column).collect(),
                unsupported: element_flags,
            });
            continue;
        }
        indexes.push(Index {
            id: ElementId::new(),
            name,
            parts: index_parts,
            unique: get(r, 4)?,
            method: Some(get(r, 3)?),
            is_constraint: key == Some('u'),
            predicate: get(r, 6)?,
            unsupported: element_flags,
        });
    }

    let referenced_by = rows
        .inbound
        .iter()
        .map(|r| {
            Ok(InboundForeignKey {
                name: get(r, 1)?,
                table: TableRef {
                    database: scope.database.clone(),
                    schema: Some(get(r, 2)?),
                    name: get(r, 3)?,
                },
                columns: get(r, 4)?,
                ref_columns: get(r, 5)?,
            })
        })
        .collect::<NcResult<Vec<_>>>()?;

    let table = Table {
        id: ElementId::new(),
        table,
        columns,
        primary_key,
        indexes,
        foreign_keys,
        checks,
        options: TableOptions {
            comment: get(row, 4)?,
            tablespace: get(row, 5)?,
            partition: get(row, 3)?,
            ..TableOptions::default()
        },
        referenced_by,
        has_rows: None,
        unsupported,
    };
    Ok((table, get(row, 8)?))
}

fn build_column(r: &Row) -> NcResult<Column> {
    let identity = match get::<String>(r, 6)?.as_str() {
        "a" => Some(IdentityKind::Always),
        "d" => Some(IdentityKind::ByDefault),
        _ => None,
    };
    let generated = match get::<Option<String>>(r, 5)? {
        Some(expression) => Some(GeneratedColumn {
            expression,
            // `v` is PG 18's VIRTUAL.
            stored: get::<String>(r, 7)? == "s",
        }),
        None => None,
    };
    let unsupported = names(&[
        (get(r, 11)?, "storage"),
        (get(r, 12)?, "compression"),
        (!get::<bool>(r, 9)?, "collation_schema"),
    ]);
    let data_type: String = get(r, 2)?;
    Ok(Column {
        id: ElementId::new(),
        name: get(r, 1)?,
        nullable: !get::<bool>(r, 3)?,
        default: get::<Option<String>>(r, 4)?.map(|d| normalize_pg_default(&d, &data_type)),
        data_type,
        auto_increment: false,
        identity,
        comment: get(r, 10)?,
        charset: None,
        collation: get(r, 8)?,
        generated,
        on_update: None,
        unsupported,
    })
}

/// The key parts of one index, and the per-part attributes it would lose.
fn build_parts(rows: &[Row]) -> NcResult<(Vec<IndexPart>, IndexFlags)> {
    let mut flags = IndexFlags::default();
    let mut parts = Vec::with_capacity(rows.len());
    for r in rows {
        let descending: bool = get(r, 3)?;
        let nulls_first: bool = get(r, 4)?;
        // ASC defaults to NULLS LAST, DESC to NULLS FIRST.
        flags.nulls_order |= descending != nulls_first;
        flags.operator_class |= !get::<bool>(r, 5)?;
        flags.collation |= get::<Option<bool>>(r, 6)?.unwrap_or(false);
        parts.push(IndexPart {
            column: get(r, 1)?,
            expression: get(r, 2)?,
            length: None,
            descending,
        });
    }
    Ok((parts, flags))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_wait_is_table_busy_only_when_bounded() {
        let wait = || {
            NcError::new(codes::DB_SERVER_ERROR)
                .with_param("sqlstate", "55P03")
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
        let other = NcError::new(codes::DB_SERVER_ERROR).with_param("sqlstate", "1");
        assert_eq!(table_busy(other, Some(3)).code, codes::DB_SERVER_ERROR);
    }
    use nc_core::model::ColumnDefault;

    #[test]
    fn pg_normalize_type_aliases() {
        let cases = [
            ("int", "integer"),
            ("INT4", "integer"),
            ("integer", "integer"),
            ("int8", "bigint"),
            ("int2", "smallint"),
            ("serial", "integer"),
            ("bigserial", "bigint"),
            ("smallserial", "smallint"),
            ("varchar(20)", "character varying(20)"),
            ("VARCHAR ( 20 )", "character varying(20)"),
            ("varchar", "character varying"),
            ("character varying(5)", "character varying(5)"),
            ("char(3)", "character(3)"),
            ("char", "character(1)"),
            ("character", "character(1)"),
            ("bpchar", "bpchar"),
            ("bool", "boolean"),
            ("float8", "double precision"),
            ("float", "double precision"),
            ("float(24)", "real"),
            ("float(25)", "double precision"),
            ("float4", "real"),
            ("double  precision", "double precision"),
            ("timestamptz", "timestamp with time zone"),
            ("timestamptz(3)", "timestamp(3) with time zone"),
            ("timestamp", "timestamp without time zone"),
            ("timestamp(6)", "timestamp(6) without time zone"),
            ("timestamp(3) with time zone", "timestamp(3) with time zone"),
            ("timestamp without time zone", "timestamp without time zone"),
            ("timetz", "time with time zone"),
            ("time", "time without time zone"),
            ("time(2)", "time(2) without time zone"),
            ("decimal", "numeric"),
            ("decimal(10, 2)", "numeric(10,2)"),
            ("numeric(10,2)", "numeric(10,2)"),
            ("varbit(4)", "bit varying(4)"),
            ("bit", "bit(1)"),
            ("int[]", "integer[]"),
            ("varchar(5)[][]", "character varying(5)[][]"),
            ("int4[3]", "integer[]"),
            ("Text", "text"),
            ("jsonb", "jsonb"),
            ("\"MyType\"", "\"MyType\""),
            ("  uuid ", "uuid"),
            // Fix round 1, each checked with format_type on 12.22 and 16.16.
            ("numeric(10)", "numeric(10,0)"),
            ("decimal(10)", "numeric(10,0)"),
            ("decimal", "numeric"),
            ("bpchar(5)", "character(5)"),
            ("char varying(5)", "character varying(5)"),
            ("int ARRAY", "integer[]"),
            ("int array[3]", "integer[]"),
            ("pg_catalog.int4", "integer"),
            ("pg_catalog.varchar(4)", "character varying(4)"),
            ("\"lowq\"", "lowq"),
            ("\"lowq\"[]", "lowq[]"),
            ("\"char\"", "\"char\""),
            ("\"Mood\"", "\"Mood\""),
            ("character varying[]", "character varying[]"),
            ("numeric(10,2)[]", "numeric(10,2)[]"),
            ("timestamptz(3)[]", "timestamp(3) with time zone[]"),
            ("double precision[]", "double precision[]"),
            ("interval(2)", "interval(2)"),
            ("interval day to second(2)", "interval day to second(2)"),
            ("time(2) with time zone", "time(2) with time zone"),
            // Kept as typed: whether `public` is printed depends on the search path.
            ("public.mood", "public.mood"),
            // Fix round 3: interval forms stay bare; `$` is quoted.
            ("interval", "interval"),
            ("interval[]", "interval[]"),
            ("interval day to second", "interval day to second"),
            ("interval year to month", "interval year to month"),
            ("dec(10,2)", "numeric(10,2)"),
            ("a$b", "\"a$b\""),
            ("\"a$b\"", "\"a$b\""),
            // Fix round 2, format_type on 12.22 and 16.16: only ASCII letters
            // fold, and a non-ASCII name is quoted.
            ("trạng_thái", "\"trạng_thái\""),
            ("TRạng_THái", "\"trạng_thái\""),
            ("trạng_thái[]", "\"trạng_thái\"[]"),
            ("\"trạng_thái\"", "\"trạng_thái\""),
            ("\"Ệ\"", "\"Ệ\""),
            ("\"a  b\"", "\"a  b\""),
            ("  \"a  b\"  [] ", "\"a  b\"[]"),
            ("public.\"Cửa hàng\"", "public.\"Cửa hàng\""),
            ("public.độ_ưu_tiên", "public.độ_ưu_tiên"),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_pg_type(input), expected, "{input}");
        }
    }

    /// Mixed ASCII and multi-byte text, cut at every character boundary,
    /// never makes the normalizers panic (fix round 2).
    #[test]
    fn normalizers_never_panic_on_any_text() {
        let pieces = [
            "ệ",
            "trạng_thái",
            "\"",
            "Cửa hàng",
            "[",
            "]",
            "(",
            ")",
            " array",
            "ARRAY",
            "pg_catalog.",
            "int",
            "'",
            "::",
            "numeric(5,2)",
            "  ",
            "ư",
            "😀",
            "e",
            "-",
            ".",
            "char varying",
            "timestamp(3) with time zone",
            "\"a  b\"",
            ",",
            "1",
        ];
        let mut inputs = Vec::new();
        for a in pieces {
            for b in pieces {
                for c in ["", "ệ", "\"", " array", "[]", "(3)"] {
                    inputs.push(format!("{a}{b}{c}"));
                }
            }
        }
        for input in &inputs {
            for (i, _) in input.char_indices().chain([(input.len(), ' ')]) {
                for part in [&input[..i], &input[i..]] {
                    let t = normalize_pg_type(part);
                    let _ = normalize_pg_default(part, &t);
                    let _ = normalize_pg_default(&format!("'{part}'::{part}"), part);
                }
            }
        }
    }

    #[test]
    fn pg_constraint_unsupported_flags() {
        assert_eq!(
            constraint_unsupported('f', true, true, 'f', false, false),
            ["deferrable", "initially_deferred", "match_full"]
        );
        assert_eq!(
            constraint_unsupported('f', false, false, 'p', false, false),
            ["match_partial"]
        );
        // MATCH SIMPLE is the default.
        assert_eq!(
            constraint_unsupported('f', false, false, 's', false, false),
            Vec::<String>::new()
        );
        assert_eq!(
            constraint_unsupported('p', false, false, ' ', false, true),
            ["include"]
        );
        assert_eq!(
            constraint_unsupported('u', true, false, ' ', false, true),
            ["deferrable", "include"]
        );
        assert_eq!(
            constraint_unsupported('c', false, false, ' ', true, false),
            ["no_inherit"]
        );
    }

    #[test]
    fn pg_normalize_defaults_strip_casts() {
        let lit = |v: &str| ColumnDefault::Literal { value: v.into() };
        let expr = |s: &str| ColumnDefault::Expression { sql: s.into() };
        assert_eq!(normalize_pg_default("'it''s'::text", "text"), lit("it's"));
        assert_eq!(
            normalize_pg_default("'new'::character varying", "character varying(20)"),
            lit("new")
        );
        assert_eq!(
            normalize_pg_default("nextval('t_id_seq'::regclass)", "integer"),
            expr("nextval('t_id_seq'::regclass)")
        );
        // (default as pg_get_expr prints it on 12.22 and 16.16, column type,
        // expected). The casts come from a probe.
        let cases = [
            ("'x'::character varying", "character varying(50)", lit("x")),
            ("'x'::text", "character varying(9)", lit("x")),
            ("'q'::text", "text", lit("q")),
            ("'ab'::bpchar", "character(5)", lit("ab")),
            ("'ab'::text", "character(5)", expr("'ab'::text")),
            // bpchar → text trims the padding.
            (
                "'ab   '::character(5)",
                "text",
                expr("'ab   '::character(5)"),
            ),
            // Resolved in each inserting session's time zone.
            (
                "'2020-01-01 00:00:00'::timestamp without time zone",
                "timestamp with time zone",
                expr("'2020-01-01 00:00:00'::timestamp without time zone"),
            ),
            (
                "'2020-01-01 00:00:00'::timestamp without time zone",
                "timestamp(3) without time zone",
                lit("2020-01-01 00:00:00"),
            ),
            (
                "'2019-12-31 17:00:00+00'::timestamp with time zone",
                "timestamp with time zone",
                lit("2019-12-31 17:00:00+00"),
            ),
            ("'2020-01-02'::date", "date", lit("2020-01-02")),
            ("'2020-01-02'::date", "text", expr("'2020-01-02'::date")),
            ("'1 day'::interval", "interval", lit("1 day")),
            (
                "'1 day 01:02:03.46'::interval day to second(2)",
                "interval day to second(2)",
                lit("1 day 01:02:03.46"),
            ),
            (
                "'1 day'::interval",
                "interval hour",
                expr("'1 day'::interval"),
            ),
            ("'{}'::jsonb", "jsonb", lit("{}")),
            ("'{}'::json", "jsonb", expr("'{}'::json")),
            ("'{}'::integer[]", "integer[]", lit("{}")),
            ("'{}'::integer[]", "bigint[]", expr("'{}'::integer[]")),
            // Fix round 2: a cast's type modifier must be the column's, and
            // a cast without one must leave the value unchanged by it.
            // Probed on 12.22 and 16.16 (inserted value in the comment).
            (
                "'abcdef'::character varying(3)", // abc
                "character varying(10)",
                expr("'abcdef'::character varying(3)"),
            ),
            (
                "'2020-01-01 00:00:00.999'::timestamp(0) without time zone", // 00:00:01
                "timestamp without time zone",
                expr("'2020-01-01 00:00:00.999'::timestamp(0) without time zone"),
            ),
            (
                "'{abcdef}'::character varying(3)[]", // {abc}
                "character varying(10)[]",
                expr("'{abcdef}'::character varying(3)[]"),
            ),
            (
                "'2020-01-01 00:00:00.999'::timestamp without time zone", // 00:00:01
                "timestamp(0) without time zone",
                expr("'2020-01-01 00:00:00.999'::timestamp without time zone"),
            ),
            (
                "'2020-01-01 00:00:00.5'::timestamp without time zone",
                "timestamp(2) without time zone",
                lit("2020-01-01 00:00:00.5"),
            ),
            (
                "'2019-12-31 17:00:00.123+00'::timestamp with time zone",
                "timestamp(2) with time zone",
                expr("'2019-12-31 17:00:00.123+00'::timestamp with time zone"),
            ),
            (
                "'abc  '::character varying",
                "character varying(3)",
                expr("'abc  '::character varying"),
            ), // abc
            (
                "'abc  '::text",
                "character varying(3)",
                expr("'abc  '::text"),
            ), // abc
            ("'ab'::character varying", "character varying(3)", lit("ab")),
            ("'ab'::bpchar", "character(3)", lit("ab")),
            ("'abcd'::bpchar", "character(3)", expr("'abcd'::bpchar")),
            (
                "'x'::character varying(3)",
                "character varying(3)",
                lit("x"),
            ),
            (
                "'abcdef'::character varying(3)", // value too long at every insert
                "character varying(3)",
                expr("'abcdef'::character varying(3)"),
            ),
            (
                "'abcd'::character(3)",
                "character(3)",
                expr("'abcd'::character(3)"),
            ),
            (
                "'{abcdef}'::character varying(3)[]",
                "character varying(3)[]",
                expr("'{abcdef}'::character varying(3)[]"),
            ),
            (
                "'{abc}'::character varying[]",
                "character varying(10)[]",
                expr("'{abc}'::character varying[]"),
            ),
            (
                "'00:00:01.555'::interval",
                "interval(2)",
                expr("'00:00:01.555'::interval"),
            ), // 00:00:01.56
            ("'123.4'::numeric", "numeric(5,2)", lit("123.4")),
            (
                "'1234.5'::numeric",
                "numeric(5,2)",
                expr("'1234.5'::numeric"),
            ),
            ("'NaN'::numeric", "numeric(5,2)", expr("'NaN'::numeric")),
            ("1.234", "numeric(5,2)", expr("1.234")), // 1.23
            ("1.5", "numeric(5,2)", lit("1.5")),
            ("'a'::\"a  b\"", "\"a  b\"", lit("a")),
            ("'a'::\"a b\"", "\"a  b\"", expr("'a'::\"a b\"")),
            ("'-5'::integer", "integer", lit("-5")),
            ("'-1.5'::numeric", "numeric", lit("-1.5")),
            ("'9999999999'::bigint", "bigint", lit("9999999999")),
            (
                "'9999999999'::bigint",
                "integer",
                expr("'9999999999'::bigint"),
            ),
            ("'a'::\"Mood\"", "\"Mood\"", lit("a")),
            ("'a'::mood", "mood", lit("a")),
            ("'101'::\"bit\"", "bit(3)", lit("101")),
            ("'a\\b'::text", "text", lit("a\\b")),
            ("NULL::text", "text", expr("NULL::text")),
            (
                "NULL::character varying",
                "character varying",
                expr("NULL::character varying"),
            ),
            ("E'a\\\\b'::text", "text", expr("E'a\\\\b'::text")),
            (
                "'x'::text COLLATE \"C\"",
                "text",
                expr("'x'::text COLLATE \"C\""),
            ),
            (
                "'a'::text || 'b'::text",
                "text",
                expr("'a'::text || 'b'::text"),
            ),
            ("'x'", "text", expr("'x'")),
            // Numbers without a cast.
            ("0", "numeric(12,2)", lit("0")),
            ("42", "integer", lit("42")),
            ("0.1", "double precision", lit("0.1")),
            ("1.5", "real", lit("1.5")),
            // An integer column rounds a numeric default.
            ("1.5", "integer", expr("1.5")),
            ("5", "text", expr("5")),
            ("true", "boolean", expr("true")),
            ("now()", "timestamp with time zone", expr("now()")),
            (
                "CURRENT_TIMESTAMP",
                "timestamp with time zone",
                expr("CURRENT_TIMESTAMP"),
            ),
            (
                "('5'::smallint)::integer",
                "integer",
                expr("('5'::smallint)::integer"),
            ),
            ("-", "integer", expr("-")),
            ("1e", "numeric", expr("1e")),
        ];
        for (default, column_type, expected) in cases {
            assert_eq!(
                normalize_pg_default(default, column_type),
                expected,
                "{default} in {column_type}"
            );
        }
    }

    #[test]
    fn index_attributes_without_a_field_are_unsupported() {
        let plain = IndexFlags::default();
        assert!(plain.unsupported().is_empty());
        let all = IndexFlags {
            storage_parameters: true,
            tablespace: true,
            comment: true,
            clustered: true,
            replica_identity: true,
            nulls_not_distinct: true,
            operator_class: true,
            collation: true,
            nulls_order: true,
        };
        assert_eq!(
            all.unsupported(),
            [
                "operator_class",
                "collation",
                "nulls_order",
                "nulls_not_distinct",
                "storage_parameters",
                "tablespace",
                "comment",
                "clustered",
                "replica_identity",
            ]
        );
    }

    #[test]
    fn fk_actions_map() {
        assert_eq!(fk_action("a"), Some(FkAction::NoAction));
        assert_eq!(fk_action("r"), Some(FkAction::Restrict));
        assert_eq!(fk_action("c"), Some(FkAction::Cascade));
        assert_eq!(fk_action("n"), Some(FkAction::SetNull));
        assert_eq!(fk_action("d"), Some(FkAction::SetDefault));
        assert_eq!(fk_action("?"), None);
    }

    #[test]
    fn only_an_answered_query_counts_as_refused() {
        for sqlstate in ["42501", "42P01", "58P01", "XX001"] {
            assert!(is_refused(Some(sqlstate)), "{sqlstate}");
        }
        for sqlstate in [
            "57014", "55P03", "57P01", "08006", "25P03", "40001", "40P01",
        ] {
            assert!(!is_refused(Some(sqlstate)), "{sqlstate}");
        }
        assert!(!is_refused(None));
    }
}
