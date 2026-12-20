//! Column types taken apart: which are valid, which lose data, and which
//! changes leave the stored values as they are.

use crate::model::{base_type, normalize_mysql_type, skip_quoted, type_tokens, unquote};

const INTEGERS: [&str; 5] = ["tinyint", "smallint", "mediumint", "int", "bigint"];
pub(super) const GEOMETRIES: [&str; 8] = [
    "geometry",
    "point",
    "linestring",
    "polygon",
    "multipoint",
    "multilinestring",
    "multipolygon",
    "geometrycollection",
];

/// A type of the MySQL type list, taken apart.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ColumnType {
    base: String,
    /// The length, precision and scale.
    numbers: Vec<u32>,
    /// Of `enum` and `set`, unescaped.
    labels: Vec<Vec<u8>>,
    unsigned: bool,
}

impl ColumnType {
    /// The length of a `CHAR`, `VARCHAR`, `BINARY` or `VARBINARY` column.
    pub(super) fn fixed_length(&self) -> Option<u32> {
        let sized = matches!(
            self.base.as_str(),
            "char" | "varchar" | "binary" | "varbinary"
        );
        self.numbers.first().copied().filter(|_| sized)
    }

    /// `None` for an unknown or malformed type, and for anything after it: the
    /// text goes into the statement, where `int, DROP COLUMN b` would hide a
    /// second change.
    pub(super) fn parse(data_type: &str) -> Option<Self> {
        // Normalizing joins what is in the parentheses, so the commas are
        // checked before.
        let written = type_tokens(data_type);
        if let Some(open) = written.iter().position(|t| t == "(") {
            let close = written.iter().position(|t| t == ")")?;
            let mut inside = written.get(open + 1..close)?.iter().enumerate();
            if !inside.all(|(i, t)| (t == ",") == (i % 2 == 1)) {
                return None;
            }
        }
        let mut tokens = type_tokens(&normalize_mysql_type(data_type)).into_iter();
        let base = tokens.next()?;
        let mut rest: Vec<String> = tokens.collect();
        let mut args = Vec::new();
        if rest.first().is_some_and(|t| t == "(") {
            let close = rest.iter().position(|t| t == ")")?;
            args = rest.drain(..=close).filter(|t| t != ",").collect();
            args.remove(0);
            args.pop();
        }
        let is_list = matches!(base.as_str(), "enum" | "set");
        let is_number = INTEGERS.contains(&base.as_str())
            || matches!(base.as_str(), "decimal" | "float" | "double");
        let mut labels = Vec::new();
        let mut numbers = Vec::new();
        for arg in &args {
            if is_list {
                labels.push(label(arg)?);
            } else {
                numbers.push(arg.parse().ok()?);
            }
        }
        let count_fits = match base.as_str() {
            "decimal" => args.len() == 2,
            "float" | "double" => matches!(args.len(), 0 | 2),
            "bit" | "char" | "varchar" | "binary" | "varbinary" => args.len() == 1,
            "time" | "datetime" | "timestamp" => args.len() <= 1,
            "enum" | "set" => !args.is_empty(),
            b if INTEGERS.contains(&b) => args.len() <= 1,
            b if text_capacity(b).is_some() || GEOMETRIES.contains(&b) => args.is_empty(),
            "date" | "year" | "json" => args.is_empty(),
            _ => false,
        };
        let attributes: Vec<&str> = rest.iter().map(String::as_str).collect();
        let attributes_fit = match attributes[..] {
            [] => true,
            ["unsigned"] | ["zerofill"] | ["unsigned", "zerofill"] => is_number,
            _ => false,
        };
        (count_fits && attributes_fit).then_some(Self {
            unsigned: !attributes.is_empty(),
            base,
            numbers,
            labels,
        })
    }

    /// The length of a string, binary or bit type, or the precision of a
    /// time.
    fn length(&self) -> u32 {
        self.numbers.first().copied().unwrap_or(0)
    }

    /// The least and the greatest value of an integer type.
    fn range(&self) -> Option<(i128, i128)> {
        let bits = match self.base.as_str() {
            "tinyint" => 8,
            "smallint" => 16,
            "mediumint" => 24,
            "int" => 32,
            "bigint" => 64,
            _ => return None,
        };
        Some(if self.unsigned {
            (0, (1 << bits) - 1)
        } else {
            (-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
        })
    }

    /// How many bytes a value of `enum` or `set` takes.
    fn label_bytes(&self) -> usize {
        match (self.base.as_str(), self.labels.len()) {
            ("enum", ..=255) => 1,
            ("enum", _) => 2,
            (_, n @ ..=32) => n.div_ceil(8),
            _ => 8,
        }
    }
}

/// The text of the quoted string `sql`; `None` when it is none or does not
/// end.
pub(super) fn label(sql: &str) -> Option<Vec<u8>> {
    let closed = skip_quoted(format!("{sql} ").as_bytes(), 0) == sql.len();
    (sql.starts_with('\'') && closed).then(|| unquote(sql.as_bytes()))
}

/// The first word of a type, with aliases resolved: what the user typed may be
/// `character varying(20)`.
pub(super) fn base_of(data_type: &str) -> String {
    base_type(&normalize_mysql_type(data_type))
}

/// Whether columns of the type have a character set and a collation.
pub(super) fn has_charset(data_type: &str) -> bool {
    let base = base_of(data_type);
    matches!(base.as_str(), "char" | "varchar" | "enum" | "set") || base.ends_with("text")
}

/// How many bytes a `text` or `blob` type holds.
pub(super) fn text_capacity(base: &str) -> Option<u64> {
    Some(match base {
        "tinytext" | "tinyblob" => 0xFF,
        "text" | "blob" => 0xFFFF,
        "mediumtext" | "mediumblob" => 0xFF_FFFF,
        "longtext" | "longblob" => 0xFFFF_FFFF,
        _ => return None,
    })
}

/// Whether values that fit `from` may not fit `to`, or may come out changed.
/// Another family of types counts as that, even where every value would fit.
pub(super) fn is_narrowing(from: &str, to: &str) -> bool {
    if normalize_mysql_type(from) == normalize_mysql_type(to) {
        return false;
    }
    let (Some(from), Some(to)) = (ColumnType::parse(from), ColumnType::parse(to)) else {
        return true;
    };
    if let (Some(from), Some(to)) = (from.range(), to.range()) {
        return to.0 > from.0 || to.1 < from.1;
    }
    let (a, b) = (from.base.as_str(), to.base.as_str());
    let loses_sign = to.unsigned && !from.unsigned;
    // Display digits limit what `float(m,d)` stores.
    let digits = |t: &ColumnType| match t.numbers[..] {
        [precision, scale] => Some((precision.saturating_sub(scale), scale)),
        _ => None,
    };
    let fewer_digits = match (digits(&from), digits(&to)) {
        (Some(from), Some(to)) => to.0 < from.0 || to.1 < from.1,
        (None, Some(_)) => true,
        _ => false,
    };
    match (a, b) {
        ("decimal", "decimal") | ("float", "float" | "double") | ("double", "double") => {
            loses_sign || fewer_digits
        }
        // A `char` column drops the spaces a value ends with, and a `binary`
        // one pads it.
        ("char", "char" | "varchar")
        | ("varchar", "varchar")
        | ("binary", "binary" | "varbinary")
        | ("varbinary", "varbinary")
        | ("bit", "bit")
        | ("time", "time")
        | ("datetime", "datetime")
        | ("timestamp", "timestamp") => to.length() < from.length(),
        ("enum", "enum") | ("set", "set") => {
            let mut kept = to.labels.iter();
            !from.labels.iter().all(|l| kept.any(|k| k == l))
        }
        _ if GEOMETRIES.contains(&a) => b != "geometry",
        _ => {
            let bytes = |t: &ColumnType, per_char: u64| match t.base.as_str() {
                "char" | "varchar" => Some(u64::from(t.length()) * per_char),
                "binary" | "varbinary" => Some(u64::from(t.length())),
                base => text_capacity(base),
            };
            let is_text = |base: &str| base.ends_with("char") || base.ends_with("text");
            match (bytes(&from, 4), text_capacity(b)) {
                (Some(needs), Some(holds)) => is_text(a) != is_text(b) || holds < needs,
                _ => true,
            }
        }
    }
}

/// The bytes a character takes at most. A single-byte charset is one the
/// list does not name.
fn bytes_per_char(charset: &str) -> u32 {
    match charset {
        "utf8mb4" | "utf16" | "utf16le" | "utf32" | "gb18030" => 4,
        "utf8mb3" | "ujis" | "eucjpms" => 3,
        "ucs2" | "big5" | "gbk" | "gb2312" | "sjis" | "cp932" | "euckr" => 2,
        _ => 1,
    }
}

/// Whether `from` to `to` only makes a `varchar` longer, with its length
/// still stored in as many bytes (one up to 255 bytes of text, else two). With
/// `None` the charset is not known, and it must hold for every one.
pub(super) fn grows_in_place(from: &ColumnType, to: &ColumnType, charset: Option<&str>) -> bool {
    let widths = match (from.base.as_str(), charset) {
        ("varchar", Some(charset)) => {
            let n = bytes_per_char(&normalize_mysql_type(charset));
            n..=n
        }
        ("varchar", None) => 1..=4,
        ("varbinary", _) => 1..=1,
        _ => return false,
    };
    let (short, long) = (from.length(), to.length());
    let is_short = |length: u32, width: u32| length.saturating_mul(width) <= 255;
    from.base == to.base
        && short <= long
        && widths
            .into_iter()
            .all(|w| is_short(short, w) == is_short(long, w))
}

/// Whether `to` only has more labels at the end, stored in as many bytes.
pub(super) fn appends_labels(from: &ColumnType, to: &ColumnType) -> bool {
    !from.labels.is_empty()
        && from.base == to.base
        && to.labels.starts_with(&from.labels)
        && from.label_bytes() == to.label_bytes()
}
