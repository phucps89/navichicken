//! Text-format cell values → [`nc_core::Value`], by column type.
//!
//! The session runs statements over the simple query protocol, so every cell
//! arrives as the server's text output; the column types come from preparing
//! the statement first (see [`crate::session`]). Parsing never fails and never
//! loses data: whatever cannot be represented exactly becomes
//! [`Value::Other`] with the server's text.
//!
//! | Postgres type | Value |
//! |---|---|
//! | `bool` | `Bool` |
//! | `int2`, `int4`, `int8`, `oid` | `Int` |
//! | `numeric` | `Decimal` (`NaN`, `±Infinity` → `Other`) |
//! | `float4`, `float8` | `Float` (`NaN`, `±Infinity` → `Other`, shown verbatim) |
//! | `text`, `varchar`, `bpchar`, `name`, `"char"`, `unknown` | `Text` |
//! | `json` | `Other` with the server text verbatim (it keeps duplicate keys, key order, spacing) |
//! | `jsonb` | `Json` (`Other` if a number would not survive as an f64: too many digits, overflow, underflow) |
//! | `uuid` | `Uuid` |
//! | `bytea` (hex `\x..` or escape output) | `Bytes` |
//! | `date`, `time`, `timestamp`, `timestamptz` | `Date`, `Time`, `DateTime`, `Timestamp` (`infinity`, BC dates, offsets with seconds → `Other`) |
//! | arrays | `Array` (nested for several dimensions; explicit bounds → `Other`) |
//! | domains | as their base type |
//! | anything else (`interval`, `money`, `inet`, enums, `tsvector`, ..) | `Other` |

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime};
use nc_core::{ColumnMeta, Value};
use tokio_postgres::types::{Kind, Type};

pub use tokio_postgres::types::Oid;

/// Parses one cell of a built-in type, given as its type OID and server text
/// (`None` is SQL `NULL`). A type the driver does not know is
/// [`Value::Other`] named `oid <n>`.
pub fn parse_text(oid: Oid, text: Option<&str>) -> Value {
    match Type::from_oid(oid) {
        Some(ty) => parse_typed(&ty, text),
        None => match text {
            None => Value::Null,
            Some(t) => other(&format!("oid {oid}"), t),
        },
    }
}

/// Parses one cell of a column of type `ty` (which may be a user type looked
/// up while preparing the statement: enum, domain, array of those...).
pub(crate) fn parse_typed(ty: &Type, text: Option<&str>) -> Value {
    let Some(text) = text else {
        return Value::Null;
    };
    match ty.kind() {
        Kind::Array(elem) => parse_array(text, elem)
            .map(Value::Array)
            .unwrap_or_else(|| other(ty.name(), text)),
        Kind::Domain(base) => parse_typed(base, Some(text)),
        _ => parse_scalar(ty, text),
    }
}

fn other(type_name: &str, text: &str) -> Value {
    Value::Other {
        type_name: type_name.to_owned(),
        text: text.to_owned(),
    }
}

fn parse_scalar(ty: &Type, text: &str) -> Value {
    let parsed = match *ty {
        Type::BOOL => match text {
            "t" => Some(Value::Bool(true)),
            "f" => Some(Value::Bool(false)),
            _ => None,
        },
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => text.parse().ok().map(Value::Int),
        Type::NUMERIC => is_decimal(text).then(|| Value::Decimal(text.to_owned())),
        Type::FLOAT4 | Type::FLOAT8 => text
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(Value::Float),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::CHAR | Type::UNKNOWN => {
            Some(Value::Text(text.to_owned()))
        }
        // `json` stores its text exactly; parsing would drop duplicate
        // keys and reorder them. Keep it verbatim.
        Type::JSON => None,
        Type::JSONB => parse_json(text),
        Type::UUID => text.parse().ok().map(Value::Uuid),
        Type::BYTEA => parse_bytea(text).map(Value::Bytes),
        Type::DATE => NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .map(Value::Date),
        Type::TIME => NaiveTime::parse_from_str(text, "%H:%M:%S%.f")
            .ok()
            .map(Value::Time),
        Type::TIMESTAMP => NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f")
            .ok()
            .map(Value::DateTime),
        Type::TIMESTAMPTZ => parse_timestamptz(text).map(Value::Timestamp),
        _ => None,
    };
    parsed.unwrap_or_else(|| other(ty.name(), text))
}

/// A finite `numeric` as printed by the server: `-?digits[.digits]`.
fn is_decimal(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

/// `timestamptz` in `DateStyle = ISO`: `2024-01-02 03:04:05.123+07`, offsets
/// `+hh`, `+hh:mm`. Offsets with seconds (historic local mean time) and
/// `infinity` are not representable and yield `None`.
fn parse_timestamptz(text: &str) -> Option<DateTime<chrono::FixedOffset>> {
    let sign_at = text.rfind(['+', '-']).filter(|&i| i > 10)?;
    let (dt, offset) = text.split_at(sign_at);
    let offset = match offset.len() {
        3 => format!("{offset}:00"),
        6 => offset.to_owned(),
        _ => return None,
    };
    DateTime::parse_from_str(&format!("{dt}{offset}"), "%Y-%m-%d %H:%M:%S%.f%:z").ok()
}

/// JSON text, unless a number in it would not survive as an `f64`
/// (`serde_json` without arbitrary precision): then `None`, and the caller
/// keeps the server text.
fn parse_json(text: &str) -> Option<Value> {
    if !json_numbers_are_exact(text) {
        return None;
    }
    serde_json::from_str(text).ok().map(Value::Json)
}

/// Whether every number literal in `text` is either an integer that fits
/// `i64`/`u64`, or has at most 15 significant digits and a finite, normal
/// (or truly zero) `f64` value.
fn json_numbers_are_exact(text: &str) -> bool {
    let mut chars = text.char_indices().peekable();
    let mut in_string = false;
    while let Some((i, c)) = chars.next() {
        if in_string {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == '-' || c.is_ascii_digit() {
            let mut end = i + c.len_utf8();
            while let Some(&(j, d)) = chars.peek() {
                if d.is_ascii_digit() || matches!(d, '.' | 'e' | 'E' | '+' | '-') {
                    end = j + d.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            if !json_number_is_exact(&text[i..end]) {
                return false;
            }
        }
    }
    true
}

fn json_number_is_exact(token: &str) -> bool {
    if !token.contains(['.', 'e', 'E']) {
        return token.parse::<i64>().is_ok() || token.parse::<u64>().is_ok();
    }
    let mantissa = token.split(['e', 'E']).next().unwrap_or_default();
    let significant = mantissa
        .bytes()
        .filter(u8::is_ascii_digit)
        .skip_while(|&b| b == b'0')
        .count();
    if significant > 15 {
        return false;
    }
    let Ok(f) = token.parse::<f64>() else {
        return false;
    };
    if significant == 0 {
        // A zero mantissa is exactly zero whatever the exponent.
        return true;
    }
    // Non-zero mantissa: overflow (inf), underflow (0) or subnormal (lost
    // digits) do not keep the value.
    f.is_normal()
}

/// `bytea` output: hex (`\x0aff`, the default) or the old escape format.
fn parse_bytea(text: &str) -> Option<Vec<u8>> {
    if let Some(hex) = text.strip_prefix("\\x") {
        if hex.len() % 2 != 0 {
            return None;
        }
        return (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
            .collect();
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
        } else if bytes.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
        } else {
            let oct = text.get(i + 1..i + 4)?;
            if !oct.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
                return None;
            }
            out.push(u8::from_str_radix(oct, 8).ok()?);
            i += 4;
        }
    }
    Some(out)
}

/// Array literal `{..}` of `elem` values (nested braces for more
/// dimensions). `None` when the text cannot be represented as nested lists
/// (explicit bounds like `[0:1]={..}`) or is malformed.
fn parse_array(text: &str, elem: &Type) -> Option<Vec<Value>> {
    // `box` is the only built-in type whose array delimiter is not `,`.
    let delim = if *elem == Type::BOX { b';' } else { b',' };
    let mut p = ArrayParser {
        src: text,
        pos: 0,
        delim,
        elem,
    };
    let v = p.list()?;
    (p.pos == text.len()).then_some(v)
}

struct ArrayParser<'a> {
    src: &'a str,
    pos: usize,
    delim: u8,
    elem: &'a Type,
}

impl ArrayParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        let found = self.peek() == Some(b);
        if found {
            self.pos += 1;
        }
        found
    }

    /// `{ item (delim item)* }` or `{}`.
    fn list(&mut self) -> Option<Vec<Value>> {
        if !self.eat(b'{') {
            return None;
        }
        let mut items = Vec::new();
        self.skip_ws();
        if self.eat(b'}') {
            return Some(items);
        }
        loop {
            self.skip_ws();
            items.push(self.item()?);
            self.skip_ws();
            if self.eat(b'}') {
                return Some(items);
            }
            if !self.eat(self.delim) {
                return None;
            }
        }
    }

    fn item(&mut self) -> Option<Value> {
        match self.peek()? {
            b'{' => self.list().map(Value::Array),
            b'"' => {
                let text = self.quoted()?;
                Some(parse_typed(self.elem, Some(&text)))
            }
            _ => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if b == self.delim || b == b'}' || b == b'{' || b == b'"' {
                        break;
                    }
                    if b == b'\\' {
                        // Unquoted elements may escape too; keep it simple and
                        // let the quoted form carry those (the server quotes them).
                        return None;
                    }
                    self.pos += 1;
                }
                let raw = self.src[start..self.pos].trim_end();
                if raw.is_empty() {
                    return None;
                }
                if raw.eq_ignore_ascii_case("NULL") {
                    Some(Value::Null)
                } else {
                    Some(parse_typed(self.elem, Some(raw)))
                }
            }
        }
    }

    /// `"..."` with `\x` escapes; returns the unescaped content.
    fn quoted(&mut self) -> Option<String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        let mut chars = self.src[self.pos..].char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.pos += i + 1;
                    return Some(out);
                }
                '\\' => out.push(chars.next()?.1),
                c => out.push(c),
            }
        }
        None
    }
}

/// Column description for the grid. Postgres reports no nullability or key
/// information here; `ty` is `None` when the statement could not be prepared
/// (every cell is then text).
pub(crate) fn column_meta(name: &str, ty: Option<&Type>) -> ColumnMeta {
    ColumnMeta {
        name: name.to_owned(),
        db_type: ty.map_or_else(|| "text".to_owned(), type_label),
        nullable: None,
        is_primary_key: false,
        source_table: None,
        source_column: None,
    }
}

/// `int4`, `text[]`, `mood[]` (the element type name plus `[]` for arrays).
fn type_label(ty: &Type) -> String {
    match ty.kind() {
        Kind::Array(elem) => format!("{}[]", elem.name()),
        _ => ty.name().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
    use nc_core::Value;
    use tokio_postgres::types::Type;

    fn other(type_name: &str, text: &str) -> Value {
        Value::Other {
            type_name: type_name.into(),
            text: text.into(),
        }
    }

    #[test]
    fn parse_text_array_with_quotes_and_nulls() {
        let v = parse_text(
            Type::TEXT_ARRAY.oid(),
            Some(r#"{a,"b,c","d\"e","f\\g",NULL,"NULL",""}"#),
        );
        assert_eq!(
            v,
            Value::Array(vec![
                Value::Text("a".into()),
                Value::Text("b,c".into()),
                Value::Text("d\"e".into()),
                Value::Text("f\\g".into()),
                Value::Null,
                Value::Text("NULL".into()),
                Value::Text(String::new()),
            ])
        );
        assert_eq!(
            parse_text(Type::INT4_ARRAY.oid(), Some("{{1,2},{NULL,4}}")),
            Value::Array(vec![
                Value::Array(vec![Value::Int(1), Value::Int(2)]),
                Value::Array(vec![Value::Null, Value::Int(4)]),
            ])
        );
        assert_eq!(
            parse_text(Type::INT4_ARRAY.oid(), Some("{}")),
            Value::Array(vec![])
        );
        // Whitespace around unquoted elements is not part of the value.
        assert_eq!(
            parse_text(Type::TEXT_ARRAY.oid(), Some("{ a b , c }")),
            Value::Array(vec![Value::Text("a b".into()), Value::Text("c".into())])
        );
        // Non-default lower bounds cannot be represented: keep the text.
        assert_eq!(
            parse_text(Type::INT4_ARRAY.oid(), Some("[0:1]={1,2}")),
            other("_int4", "[0:1]={1,2}")
        );
        // Malformed input never panics and loses nothing.
        assert_eq!(
            parse_text(Type::INT4_ARRAY.oid(), Some("{1,\"2")),
            other("_int4", "{1,\"2")
        );
        // box[] uses `;` as its delimiter.
        assert_eq!(
            parse_text(Type::BOX_ARRAY.oid(), Some("{(1,1),(0,0);(2,2),(1,1)}")),
            Value::Array(vec![
                other("box", "(1,1),(0,0)"),
                other("box", "(2,2),(1,1)")
            ])
        );
    }

    #[test]
    fn parse_text_bytea_hex() {
        assert_eq!(
            parse_text(Type::BYTEA.oid(), Some("\\xdeadBEEF00")),
            Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef, 0x00])
        );
        assert_eq!(
            parse_text(Type::BYTEA.oid(), Some("\\x")),
            Value::Bytes(vec![])
        );
        // `bytea_output = escape`.
        assert_eq!(
            parse_text(Type::BYTEA.oid(), Some(r"a\\b\000\377")),
            Value::Bytes(vec![b'a', b'\\', b'b', 0, 0xff])
        );
        assert_eq!(
            parse_text(Type::BYTEA.oid(), Some("\\xabc")),
            other("bytea", "\\xabc")
        );
        assert_eq!(
            parse_text(Type::BYTEA_ARRAY.oid(), Some(r#"{"\\x0102",NULL}"#)),
            Value::Array(vec![Value::Bytes(vec![1, 2]), Value::Null])
        );
    }

    #[test]
    fn parse_text_numeric_keeps_precision() {
        let big = "12345678901234567890.12345678901234567890";
        assert_eq!(
            parse_text(Type::NUMERIC.oid(), Some(big)),
            Value::Decimal(big.into())
        );
        assert_eq!(
            parse_text(Type::NUMERIC.oid(), Some("-0.000")),
            Value::Decimal("-0.000".into())
        );
        assert_eq!(
            parse_text(Type::NUMERIC.oid(), Some("NaN")),
            other("numeric", "NaN")
        );
        assert_eq!(
            parse_text(Type::NUMERIC.oid(), Some("Infinity")),
            other("numeric", "Infinity")
        );
        assert_eq!(
            parse_text(Type::NUMERIC_ARRAY.oid(), Some("{1.50,NaN}")),
            Value::Array(vec![Value::Decimal("1.50".into()), other("numeric", "NaN")])
        );
    }

    #[test]
    fn parse_text_scalars() {
        assert_eq!(parse_text(Type::INT2.oid(), Some("-7")), Value::Int(-7));
        assert_eq!(
            parse_text(Type::INT4.oid(), Some("2147483647")),
            Value::Int(2_147_483_647)
        );
        assert_eq!(
            parse_text(Type::INT8.oid(), Some("-9223372036854775808")),
            Value::Int(i64::MIN)
        );
        assert_eq!(
            parse_text(Type::OID.oid(), Some("4294967295")),
            Value::Int(4_294_967_295)
        );
        assert_eq!(parse_text(Type::BOOL.oid(), Some("t")), Value::Bool(true));
        assert_eq!(parse_text(Type::BOOL.oid(), Some("f")), Value::Bool(false));
        assert_eq!(
            parse_text(Type::FLOAT8.oid(), Some("1.5e-7")),
            Value::Float(1.5e-7)
        );
        assert_eq!(
            parse_text(Type::FLOAT4.oid(), Some("1.1")),
            Value::Float(1.1)
        );
        assert_eq!(
            parse_text(Type::TEXT.oid(), Some("héllo")),
            Value::Text("héllo".into())
        );
        assert_eq!(
            parse_text(Type::VARCHAR.oid(), Some("")),
            Value::Text(String::new())
        );
        assert_eq!(
            parse_text(Type::BPCHAR.oid(), Some("ab ")),
            Value::Text("ab ".into())
        );
        assert_eq!(
            parse_text(Type::NAME.oid(), Some("pg_class")),
            Value::Text("pg_class".into())
        );
        assert_eq!(parse_text(Type::INT4.oid(), None), Value::Null);
        assert_eq!(parse_text(Type::INT4.oid(), Some("x")), other("int4", "x"));
        assert_eq!(
            parse_text(
                Type::UUID.oid(),
                Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11")
            ),
            Value::Uuid("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".parse().unwrap())
        );
    }

    #[test]
    fn parse_text_non_finite_floats_are_kept_verbatim() {
        for text in ["NaN", "Infinity", "-Infinity"] {
            assert_eq!(
                parse_text(Type::FLOAT8.oid(), Some(text)),
                other("float8", text)
            );
            assert_eq!(
                parse_text(Type::FLOAT4.oid(), Some(text)),
                other("float4", text)
            );
        }
    }

    #[test]
    fn parse_text_json() {
        assert_eq!(
            parse_text(Type::JSONB.oid(), Some(r#"{"a": [1, "x", null]}"#)),
            Value::Json(serde_json::json!({"a": [1, "x", null]}))
        );
        // Numbers that would lose precision as f64 keep the server text.
        let big = r#"{"n": 123456789012345678901234567890}"#;
        assert_eq!(
            parse_text(Type::JSONB.oid(), Some(big)),
            other("jsonb", big)
        );
        let frac = r#"[0.12345678901234567890]"#;
        assert_eq!(
            parse_text(Type::JSONB.oid(), Some(frac)),
            other("jsonb", frac)
        );
        // Underflow to zero / subnormal, overflow to infinity.
        for text in ["1.5e-400", "[1e-310]", "{\"x\": -2E-320}", "1e400"] {
            assert_eq!(
                parse_text(Type::JSONB.oid(), Some(text)),
                other("jsonb", text)
            );
        }
        // A real zero is fine.
        assert_eq!(
            parse_text(Type::JSONB.oid(), Some("[0, 0.0, -0e5, 1e-300]")),
            Value::Json(serde_json::json!([0, 0.0, -0.0, 1e-300]))
        );
        // Digits inside strings do not count.
        assert_eq!(
            parse_text(
                Type::JSONB.oid(),
                Some(r#"{"s": "123456789012345678901234567890"}"#)
            ),
            Value::Json(serde_json::json!({"s": "123456789012345678901234567890"}))
        );
        assert_eq!(
            parse_text(Type::JSONB.oid(), Some("{oops")),
            other("jsonb", "{oops")
        );
    }

    #[test]
    fn parse_text_json_is_kept_verbatim() {
        // `json` keeps its text exactly (duplicate keys, key order, spacing,
        // number spelling), so it is shown as the server sent it.
        for text in [
            r#"{"b":1,"a":1,"a":2}"#,
            "1e-400",
            r#"{"x": 1}"#,
            "[1.50, -2]",
        ] {
            assert_eq!(
                parse_text(Type::JSON.oid(), Some(text)),
                other("json", text)
            );
        }
    }

    #[test]
    fn parse_text_dates_and_times() {
        assert_eq!(
            parse_text(Type::DATE.oid(), Some("2024-02-29")),
            Value::Date(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
        );
        assert_eq!(
            parse_text(Type::DATE.oid(), Some("infinity")),
            other("date", "infinity")
        );
        assert_eq!(
            parse_text(Type::DATE.oid(), Some("0044-03-15 BC")),
            other("date", "0044-03-15 BC")
        );
        assert_eq!(
            parse_text(Type::TIME.oid(), Some("13:14:15.123456")),
            Value::Time(NaiveTime::from_hms_micro_opt(13, 14, 15, 123_456).unwrap())
        );
        assert_eq!(
            parse_text(Type::TIME.oid(), Some("24:00:00")),
            other("time", "24:00:00")
        );
        assert_eq!(
            parse_text(Type::TIMESTAMP.oid(), Some("2024-01-02 03:04:05.5")),
            Value::DateTime(
                NaiveDateTime::parse_from_str("2024-01-02 03:04:05.5", "%Y-%m-%d %H:%M:%S%.f")
                    .unwrap()
            )
        );
        let ts = |s: &str| parse_text(Type::TIMESTAMPTZ.oid(), Some(s));
        assert_eq!(
            ts("2024-01-02 03:04:05+07"),
            Value::Timestamp(
                chrono::DateTime::parse_from_rfc3339("2024-01-02T03:04:05+07:00").unwrap()
            )
        );
        assert_eq!(
            ts("2024-01-02 03:04:05.25-03:30"),
            Value::Timestamp(
                chrono::DateTime::parse_from_rfc3339("2024-01-02T03:04:05.25-03:30").unwrap()
            )
        );
        // Historic local-mean-time offsets carry seconds; keep the text.
        assert_eq!(
            ts("1890-01-01 00:00:00+00:53:28"),
            other("timestamptz", "1890-01-01 00:00:00+00:53:28")
        );
        assert_eq!(ts("-infinity"), other("timestamptz", "-infinity"));
        assert_eq!(
            parse_text(Type::TIMETZ.oid(), Some("10:00:00+02")),
            other("timetz", "10:00:00+02")
        );
    }

    #[test]
    fn parse_text_exotic_types_are_other() {
        for (ty, text) in [
            (Type::INTERVAL, "1 day 02:03:04"),
            (Type::MONEY, "$1,234.56"),
            (Type::INET, "192.168.0.1/24"),
            (Type::CIDR, "10.0.0.0/8"),
            (Type::MACADDR, "08:00:2b:01:02:03"),
            (Type::TS_VECTOR, "'cat':1 'fat':2"),
            (Type::XML, "<a/>"),
            (Type::BIT, "101"),
            (Type::POINT, "(1,2)"),
        ] {
            assert_eq!(
                parse_text(ty.oid(), Some(text)),
                other(ty.name(), text),
                "{ty}"
            );
        }
        // An OID the driver does not know (for example a user enum).
        assert_eq!(
            parse_text(987_654, Some("happy")),
            other("oid 987654", "happy")
        );
    }

    #[test]
    fn typed_parsing_handles_enums_domains_and_their_arrays() {
        let mood = Type::new(
            "mood".into(),
            90_001,
            tokio_postgres::types::Kind::Enum(vec!["sad".into(), "happy".into()]),
            "public".into(),
        );
        assert_eq!(parse_typed(&mood, Some("happy")), other("mood", "happy"));
        let moods = Type::new(
            "_mood".into(),
            90_002,
            tokio_postgres::types::Kind::Array(mood.clone()),
            "public".into(),
        );
        assert_eq!(
            parse_typed(&moods, Some("{sad,NULL}")),
            Value::Array(vec![other("mood", "sad"), Value::Null])
        );
        let posint = Type::new(
            "posint".into(),
            90_003,
            tokio_postgres::types::Kind::Domain(Type::INT4),
            "public".into(),
        );
        assert_eq!(parse_typed(&posint, Some("5")), Value::Int(5));
    }

    #[test]
    fn column_meta_names_types() {
        let c = column_meta("id", Some(&Type::INT4));
        assert_eq!(c.name, "id");
        assert_eq!(c.db_type, "int4");
        assert_eq!(c.nullable, None);
        assert!(!c.is_primary_key);
        assert_eq!(
            column_meta("tags", Some(&Type::TEXT_ARRAY)).db_type,
            "text[]"
        );
        assert_eq!(column_meta("x", None).db_type, "text");
    }
}
