//! Column types: what a type is, and what a type change does to the rows.

use crate::model::normalize_pg_type;

/// A normalized type, split: `character varying(10)[]` is the base
/// `character varying`, the modifiers `[10]` and an array.
#[derive(Debug, PartialEq)]
pub(super) struct PgType {
    pub(super) base: String,
    pub(super) mods: Vec<u32>,
    pub(super) array: bool,
}

impl PgType {
    pub(super) fn parse(t: &str) -> PgType {
        let mut s = t.trim();
        let mut array = false;
        while let Some(rest) = s.strip_suffix("[]") {
            s = rest.trim_end();
            array = true;
        }
        let mut base = s.to_owned();
        let mut mods = Vec::new();
        if let Some((open, close)) = paren_group(s) {
            let numbers: Option<Vec<u32>> = s[open + 1..close]
                .split(',')
                .map(|m| m.trim().parse().ok())
                .collect();
            if let Some(numbers) = numbers {
                mods = numbers;
                base = format!("{} {}", &s[..open], &s[close + 1..]);
            }
        }
        PgType {
            base: base.split_whitespace().collect::<Vec<_>>().join(" "),
            mods,
            array,
        }
    }

    /// Fractional-second digits (6 when unset).
    pub(super) fn precision(&self) -> u32 {
        self.mods.first().copied().unwrap_or(6)
    }
}

/// Byte offsets of the first `(` outside double quotes and of the `)` after
/// it.
pub(super) fn paren_group(s: &str) -> Option<(usize, usize)> {
    let mut quoted = false;
    let mut open = None;
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted && open.is_none() => open = Some(i),
            ')' if !quoted => return open.map(|o| (o, i)),
            _ => {}
        }
    }
    None
}

/// Built-in names of several words, as `format_type` prints them.
pub(super) const MULTI_WORD_TYPES: &[&str] = &[
    "character varying",
    "bit varying",
    "double precision",
    "timestamp without time zone",
    "timestamp with time zone",
    "time without time zone",
    "time with time zone",
];

pub(super) const INTERVAL_FIELDS: &[&str] = &[
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "year to month",
    "day to hour",
    "day to minute",
    "day to second",
    "hour to minute",
    "hour to second",
    "minute to second",
];

/// Built-in types without constraints of their own, by base name.
pub(super) const BUILT_IN_TYPES: &[&str] = &[
    "smallint",
    "integer",
    "bigint",
    "numeric",
    "real",
    "double precision",
    "boolean",
    "text",
    "character varying",
    "character",
    "bpchar",
    "\"char\"",
    "name",
    "bytea",
    "date",
    "time without time zone",
    "time with time zone",
    "timestamp without time zone",
    "timestamp with time zone",
    "interval",
    "uuid",
    "json",
    "jsonb",
    "xml",
    "inet",
    "cidr",
    "macaddr",
    "macaddr8",
    "money",
    "bit",
    "bit varying",
    "point",
    "line",
    "lseg",
    "box",
    "path",
    "polygon",
    "circle",
    "tsvector",
    "tsquery",
    "oid",
    "int4range",
    "int8range",
    "numrange",
    "tsrange",
    "tstzrange",
    "daterange",
    "pg_lsn",
];

pub(super) const SERIAL_TYPES: [&str; 6] = [
    "serial",
    "serial4",
    "bigserial",
    "serial8",
    "smallserial",
    "serial2",
];

/// Whether `t` (normalized) is one type and nothing more, so that it cannot
/// carry a clause into the statement: one name, possibly schema-qualified
/// or quoted, or a built-in name of several words; at most one list of
/// numbers as modifiers; array brackets.
pub(super) fn is_type(t: &str) -> bool {
    let parsed = PgType::parse(t);
    let base = parsed.base.as_str();
    let interval = base
        .strip_prefix("interval ")
        .is_some_and(|fields| INTERVAL_FIELDS.contains(&fields));
    MULTI_WORD_TYPES.contains(&base) || interval || is_name_chain(base)
}

/// `name(.name)*`, each bare or double-quoted.
pub(super) fn is_name_chain(s: &str) -> bool {
    let mut rest = s;
    loop {
        let after = if let Some(quoted) = rest.strip_prefix('"') {
            let mut end = None;
            let mut chars = quoted.char_indices().peekable();
            while let Some((i, c)) = chars.next() {
                if c == '"' {
                    if chars.peek().is_some_and(|(_, n)| *n == '"') {
                        chars.next();
                    } else {
                        end = Some(i);
                        break;
                    }
                }
            }
            match end {
                Some(0) | None => return false,
                Some(i) if quoted[..i].contains('\0') => return false,
                Some(i) => &quoted[i + 1..],
            }
        } else {
            let len = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                .unwrap_or(rest.len());
            let first = rest.chars().next();
            if len == 0 || first.is_some_and(|c| c.is_ascii_digit() || c == '$') {
                return false;
            }
            &rest[len..]
        };
        match after.strip_prefix('.') {
            Some(next) => rest = next,
            None => return after.is_empty(),
        }
    }
}

/// `serial` and its kin, as typed (`normalize_pg_type` reads them as the
/// integer type underneath).
pub(super) fn is_serial(t: &str) -> bool {
    let parsed = PgType::parse(t);
    !parsed.array && SERIAL_TYPES.contains(&parsed.base.to_ascii_lowercase().as_str())
}

pub(super) fn is_builtin(t: &str) -> bool {
    let base = PgType::parse(&normalize_pg_type(t)).base;
    BUILT_IN_TYPES.contains(&base.as_str()) || base.starts_with("interval ")
}

/// Types that take a collation; one the app does not know may.
pub(super) fn collatable(t: &str) -> bool {
    let base = PgType::parse(t).base;
    matches!(
        base.as_str(),
        "text" | "character varying" | "character" | "bpchar" | "name" | "citext"
    ) || !is_builtin(t)
}

/// Whether Postgres changes `from` to `to` without touching the rows
/// (probed: no rewrite, no new `relfilenode`): a longer or unbounded
/// `varchar` or `varbit`, `varchar` to `text` and `text` to unbounded
/// `varchar`, `numeric(p,s)` to unbounded or a larger precision with the
/// same scale, more fractional digits for `timestamp`, `timestamptz` and
/// `time`, or the same type (a collation change).
pub(super) fn relabels(from: &PgType, to: &PgType) -> bool {
    if from.array || to.array {
        return from == to;
    }
    let grows = to.mods.is_empty() || (!from.mods.is_empty() && to.mods[0] >= from.mods[0]);
    match (from.base.as_str(), to.base.as_str()) {
        (a, b) if a == b && from.mods == to.mods => true,
        ("character varying", "character varying") | ("bit varying", "bit varying") => grows,
        ("character varying", "text") => true,
        ("text", "character varying") => to.mods.is_empty(),
        ("numeric", "numeric") => {
            to.mods.is_empty()
                || (from.mods.len() == 2
                    && to.mods.len() == 2
                    && to.mods[0] >= from.mods[0]
                    && to.mods[1] == from.mods[1])
        }
        (
            a @ ("timestamp without time zone"
            | "timestamp with time zone"
            | "time without time zone"),
            b,
        ) if a == b => to.precision() >= from.precision(),
        _ => false,
    }
}

/// Whether a rewriting type change keeps every value: a wider integer or
/// float, an integer to unbounded `numeric`, a `numeric` with room for as
/// many digits on both sides of the point, a `date` to `timestamp`, or a
/// value with a fixed text form to `text` or unbounded `varchar` (dates
/// print in the pinned `ISO` style).
pub(super) fn keeps_values(from: &PgType, to: &PgType) -> bool {
    if relabels(from, to) {
        return true;
    }
    if from.array || to.array {
        return false;
    }
    let rank = |t: &str| {
        ["smallint", "integer", "bigint"]
            .iter()
            .position(|i| *i == t)
    };
    let textual = [
        "smallint",
        "integer",
        "bigint",
        "numeric",
        "real",
        "double precision",
        "boolean",
        "uuid",
        "date",
        "text",
        "character varying",
    ];
    match (from.base.as_str(), to.base.as_str()) {
        (a, b) if rank(a).is_some() && rank(b).is_some() => rank(b) >= rank(a),
        (a, "numeric") if rank(a).is_some() => to.mods.is_empty(),
        ("real", "double precision") => true,
        ("numeric", "numeric") => {
            let (f, t) = (&from.mods, &to.mods);
            let whole = |m: &[u32]| i64::from(m[0]) - i64::from(m[1]);
            f.len() == 2 && t.len() == 2 && t[1] >= f[1] && whole(t) >= whole(f)
        }
        ("date", "timestamp without time zone") => true,
        (a, "text") => textual.contains(&a),
        (a, "character varying") => textual.contains(&a) && to.mods.is_empty(),
        _ => false,
    }
}
