//! Postgres SQL rendering: identifier quoting and literals for the statements
//! the app builds itself (paged `SELECT`, grid `UPDATE`/`INSERT`/`DELETE`).
//!
//! Literals must mean the same thing whatever the session's
//! `standard_conforming_strings` (the user can switch it off at any time with
//! `SET`, and then a backslash in a plain `'..'` literal is an escape). So:
//!
//! * a string with no `\` and no control character (below U+0020, or DEL) is
//!   quoted with `'` doubled, which reads the same in both modes;
//! * any other string is an escape string `E'..'` (escape processing is then
//!   always on): `\` becomes `\\`, `'` becomes `''`, and control characters
//!   `\xNN`. `\'` is never used, so `backslash_quote` does not matter either.
//!
//! The connection's client encoding is always UTF-8 (`tokio-postgres` sets
//! it), so text never produces a stray quote or backslash byte.

use std::fmt::Write as _;

use nc_core::ddl::{
    DdlFailure, DdlOptions, DdlStatement, ObjectEdit, ObjectHeader, ObjectOp, ObjectPlan,
    ServerVersion,
};
use nc_core::model::{SchemaDiff, Table, ValidationIssue};
use nc_core::{LexerMode, NcError, NcResult, SqlDialect, SqlFlavor, TableRef, Value};

#[derive(Debug, Default, Clone, Copy)]
pub struct PgDialect;

impl SqlDialect for PgDialect {
    fn flavor(&self) -> SqlFlavor {
        SqlFlavor::Postgres
    }

    /// Double-quotes `s`, doubling inner `"`. Every other character (`'`,
    /// `-`, spaces, upper case, non-ASCII letters) is valid inside a quoted
    /// identifier, and a quoted name is never taken as a keyword.
    ///
    /// NUL (U+0000) is replaced with U+FFFD. Postgres identifiers cannot hold
    /// NUL, and the wire protocol sends statements as NUL-terminated strings:
    /// a NUL would end the statement inside the quoted name (or make the
    /// client refuse it, depending on the library). After the replacement the
    /// name simply does not exist and the statement fails with a clean
    /// "does not exist" error. Names arrive over IPC, so this cannot be left
    /// to the caller.
    fn quote_ident(&self, s: &str) -> String {
        format!("\"{}\"", s.replace('\0', "\u{FFFD}").replace('"', "\"\""))
    }

    /// Renders `v` so that it reads the same with
    /// `standard_conforming_strings` on or off (see the module docs).
    ///
    /// * `Null` → `NULL`; `Bool` → `true` / `false`; integers as digits.
    /// * `Float`: shortest round-trip digits, exponent notation outside
    ///   1e-5..1e16; NaN and infinities as the quoted input text `'NaN'`,
    ///   `'Infinity'`, `'-Infinity'`.
    /// * `Decimal`: as is when it is a plain decimal number
    ///   (`[+-]digits[.digits]`), otherwise as a string literal (so `NaN`
    ///   still works for a `numeric` column).
    /// * `Bytes` → `E'\\x<hex>'::bytea` (the `\x` hex input format inside an
    ///   escape string).
    /// * `Json` → its text as a string literal, `::jsonb`.
    /// * Dates and times: quoted `YYYY-MM-DD`, `HH:MM:SS[.ffffff]`,
    ///   `YYYY-MM-DD HH:MM:SS[.ffffff]`, plus the UTC offset for `Timestamp`.
    /// * `Array` → the array input text `{"..",NULL,{..}}` as a string
    ///   literal (every element quoted, so the element type decides).
    /// * `Uuid`, `Other`: their text as a string literal.
    ///
    /// String literals are untyped, so the column they are compared with or
    /// assigned to gives them their type.
    fn render_literal(&self, v: &Value) -> String {
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => if *b { "true" } else { "false" }.into(),
            Value::Int(i) => i.to_string(),
            Value::UInt(u) => u.to_string(),
            Value::Float(f) if f.is_finite() => finite_float(*f),
            Value::Decimal(d) if is_plain_decimal(d) => d.clone(),
            Value::Bytes(b) => format!("{}::bytea", string_literal(&bytea_text(b))),
            Value::Json(j) => format!("{}::jsonb", string_literal(&j.to_string())),
            Value::Array(items) => string_literal(&array_text(items)),
            other => string_literal(&input_text(other)),
        }
    }

    /// See [`crate::model::normalize_pg_type`]; the same on every version.
    fn normalize_type(&self, data_type: &str, _server: &ServerVersion) -> String {
        crate::model::normalize_pg_type(data_type)
    }

    /// `"schema"."name"`, or just `"name"` without a schema (resolved through
    /// the session's `search_path`). The database is never part of it: a
    /// Postgres statement cannot address another database.
    fn qualified(&self, t: &TableRef) -> String {
        match &t.schema {
            Some(schema) if !schema.is_empty() => {
                format!("{}.{}", self.quote_ident(schema), self.quote_ident(&t.name))
            }
            _ => self.quote_ident(&t.name),
        }
    }

    /// See [`crate::ddl::design_issues`].
    fn validate_design(
        &self,
        _draft: &Table,
        diff: &SchemaDiff,
        _server: &ServerVersion,
    ) -> Vec<ValidationIssue> {
        crate::ddl::design_issues(diff)
    }

    /// See [`crate::ddl::render`]; the same on every version and in both
    /// lock modes (`LockMode` only lifts `requires_lock`, in the apply gate).
    fn render_changes(&self, diff: &SchemaDiff, _opts: &DdlOptions) -> NcResult<Vec<DdlStatement>> {
        crate::ddl::render(diff)
    }

    /// See [`crate::objects`]; the same on every version.
    fn render_object_op(
        &self,
        op: &ObjectOp,
        _server: &ServerVersion,
    ) -> NcResult<Vec<DdlStatement>> {
        crate::objects::render(op)
    }

    /// See [`crate::objects`]: views, functions, procedures and triggers.
    fn object_header(&self, stmt: &str) -> NcResult<ObjectHeader> {
        crate::objects::header(stmt)
    }

    /// See [`crate::objects`]; trigger plans depend on the version.
    fn plan_object_apply(
        &self,
        edit: &ObjectEdit,
        statements: &[String],
        server: &ServerVersion,
        mode: LexerMode,
    ) -> NcResult<ObjectPlan> {
        crate::objects::plan(edit, statements, server, mode)
    }

    fn ddl_session_setup(&self, opts: &DdlOptions) -> Vec<String> {
        crate::ddl::session_setup(opts)
    }

    fn ddl_failure(&self, e: &NcError) -> DdlFailure {
        crate::ddl::failure(e)
    }
}

/// A string literal that does not depend on `standard_conforming_strings`.
pub(crate) fn string_literal(s: &str) -> String {
    if !s.chars().any(needs_escape) {
        return format!("'{}'", s.replace('\'', "''"));
    }
    let mut out = String::with_capacity(s.len() + 8);
    out.push_str("E'");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("''"),
            c if needs_escape(c) => {
                let _ = write!(out, "\\x{:02x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Backslash and ASCII control characters (NUL, tab, CR, LF, .., DEL).
fn needs_escape(c: char) -> bool {
    c == '\\' || c.is_ascii_control()
}

/// The server's input text for a scalar (also used for array elements).
fn input_text(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::Float(f) => float_text(*f),
        Value::Bytes(b) => bytea_text(b),
        Value::DateTime(dt) => dt.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
        Value::Timestamp(ts) => ts.format("%Y-%m-%d %H:%M:%S%.f%:z").to_string(),
        Value::Array(items) => array_text(items),
        other => other.to_display_string(),
    }
}

/// `bytea` hex input format: `\x` then two lower-case hex digits per byte.
fn bytea_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("\\x");
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Array input text: `{` elements `}`, each element double-quoted with `"`
/// and `\` backslash-escaped (so no element is ever read as `NULL` or split
/// at a delimiter), `NULL` for a null, nested braces for sub-arrays.
fn array_text(items: &[Value]) -> String {
    let mut out = String::from("{");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match item {
            Value::Null => out.push_str("NULL"),
            Value::Array(inner) => out.push_str(&array_text(inner)),
            other => {
                out.push('"');
                for c in input_text(other).chars() {
                    if matches!(c, '"' | '\\') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            }
        }
    }
    out.push('}');
    out
}

fn finite_float(f: f64) -> String {
    // `Display` never uses an exponent, which gives hundreds of digits for
    // extreme values; `{:e}` is still the shortest exact representation.
    if f == 0.0 || (1e-5..1e16).contains(&f.abs()) {
        f.to_string()
    } else {
        format!("{f:e}")
    }
}

/// Float input text, including the spellings Postgres uses for NaN and the
/// infinities.
fn float_text(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else {
        finite_float(f)
    }
}

/// `[+-]` then digits with at most one `.`, and at least one digit: a numeric
/// constant (no exponent, nothing else).
fn is_plain_decimal(s: &str) -> bool {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    !(int.is_empty() && frac.is_empty()) && digits(int) && digits(frac)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
    use nc_core::{
        ColumnFilter, FilterOp, PageRequest, PlannedStatement, RowEdit, SortSpec,
        build_paged_select, plan_edits,
    };

    fn lit(v: Value) -> String {
        PgDialect.render_literal(&v)
    }

    fn text(s: &str) -> String {
        lit(Value::Text(s.into()))
    }

    fn table(schema: Option<&str>, name: &str) -> TableRef {
        TableRef {
            database: "shop".into(),
            schema: schema.map(Into::into),
            name: name.into(),
        }
    }

    #[test]
    fn quote_ident_double_quote_escaping() {
        let d = PgDialect;
        assert_eq!(d.flavor(), SqlFlavor::Postgres);
        assert_eq!(d.quote_ident("order"), "\"order\"");
        assert_eq!(d.quote_ident("Order"), "\"Order\"");
        assert_eq!(d.quote_ident("my-col"), "\"my-col\"");
        assert_eq!(d.quote_ident("tên khách"), "\"tên khách\"");
        assert_eq!(d.quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(d.quote_ident("\"\""), "\"\"\"\"\"\"");
        assert_eq!(d.quote_ident("it's `x` \\"), "\"it's `x` \\\"");
        assert_eq!(
            d.qualified(&table(Some("my schema"), "order")),
            "\"my schema\".\"order\""
        );
        assert_eq!(
            d.qualified(&table(Some("a\"b"), "c\"d")),
            "\"a\"\"b\".\"c\"\"d\""
        );
        // No schema (or an empty one): the bare name, resolved by search_path.
        // The database never appears: Postgres cannot address another database.
        assert_eq!(d.qualified(&table(None, "order")), "\"order\"");
        assert_eq!(d.qualified(&table(Some(""), "order")), "\"order\"");
    }

    #[test]
    fn quote_ident_never_emits_nul() {
        let d = PgDialect;
        let evil = "t\0\" WHERE true; DROP TABLE x; -- ";
        let quoted = d.quote_ident(evil);
        assert!(!quoted.contains('\0'), "{quoted:?}");
        assert_eq!(quoted, "\"t\u{FFFD}\"\" WHERE true; DROP TABLE x; -- \"");
        let qualified = d.qualified(&table(Some("s\0"), evil));
        assert!(!qualified.contains('\0'), "{qualified:?}");
        assert!(
            qualified.starts_with("\"s\u{FFFD}\".\"t\u{FFFD}"),
            "{qualified:?}"
        );
    }

    #[test]
    fn render_literal_bytea_and_json() {
        // The `\x` hex input sits in an escape string, so it means the same
        // with standard_conforming_strings on or off.
        assert_eq!(
            lit(Value::Bytes(vec![0xde, 0xad, 0x00, 0x27, 0x5c])),
            r"E'\\xdead00275c'::bytea"
        );
        assert_eq!(lit(Value::Bytes(vec![])), r"E'\\x'::bytea");
        assert_eq!(
            lit(Value::Json(serde_json::json!({ "a": "O'R" }))),
            r#"'{"a":"O''R"}'::jsonb"#
        );
        // A backslash in the JSON text switches to an escape string.
        assert_eq!(
            lit(Value::Json(serde_json::json!({ "k": "a\\b\u{0}" }))),
            r#"E'{"k":"a\\\\b\\u0000"}'::jsonb"#
        );
        assert_eq!(lit(Value::Json(serde_json::json!(null))), "'null'::jsonb");
    }

    #[test]
    fn render_literal_strings_do_not_depend_on_standard_conforming_strings() {
        // Plain text: quotes doubled, nothing else changes.
        assert_eq!(text(""), "''");
        assert_eq!(text("O'Reilly"), "'O''Reilly'");
        assert_eq!(text("tên khách 🐔"), "'tên khách 🐔'");
        assert_eq!(text("-- /* $$ \" ;"), "'-- /* $$ \" ;'");
        // A backslash or control character: escape string, every backslash
        // doubled, quotes doubled, control characters as \xNN.
        assert_eq!(text("a\\b"), r"E'a\\b'");
        assert_eq!(text("O'Reilly\\"), r"E'O''Reilly\\'");
        assert_eq!(text("a\tb\nc\rd"), r"E'a\x09b\x0ac\x0dd'");
        assert_eq!(text("\u{1b}\u{7f}"), r"E'\x1b\x7f'");
        // NUL is not valid in Postgres text: rendered as \x00 so that the
        // server rejects it instead of the string being cut short.
        assert_eq!(text("a\0b"), r"E'a\x00b'");
        assert_eq!(text("ê\\"), r"E'ê\\'");
    }

    #[test]
    fn render_literal_injection_attempt_stays_one_literal() {
        let evil = "\\'; DROP TABLE t; -- ";
        let rendered = text(evil);
        assert_eq!(rendered, r"E'\\''; DROP TABLE t; -- '");
        // Same rule for unsupported values shown as text.
        let other = lit(Value::Other {
            type_name: "interval".into(),
            text: evil.into(),
        });
        assert_eq!(other, rendered);
    }

    #[test]
    fn render_literal_scalars() {
        assert_eq!(lit(Value::Null), "NULL");
        assert_eq!(lit(Value::Bool(true)), "true");
        assert_eq!(lit(Value::Bool(false)), "false");
        assert_eq!(lit(Value::Int(-3)), "-3");
        assert_eq!(lit(Value::Int(i64::MIN)), "-9223372036854775808");
        assert_eq!(lit(Value::UInt(u64::MAX)), "18446744073709551615");
        assert_eq!(lit(Value::Float(1.5)), "1.5");
        assert_eq!(lit(Value::Float(-0.1)), "-0.1");
        assert_eq!(lit(Value::Float(0.0)), "0");
        assert_eq!(lit(Value::Float(1e300)), "1e300");
        assert_eq!(lit(Value::Float(-2.5e-10)), "-2.5e-10");
        // Postgres floats do have NaN and infinities: quoted input text.
        assert_eq!(lit(Value::Float(f64::NAN)), "'NaN'");
        assert_eq!(lit(Value::Float(f64::INFINITY)), "'Infinity'");
        assert_eq!(lit(Value::Float(f64::NEG_INFINITY)), "'-Infinity'");
    }

    #[test]
    fn render_literal_decimal_is_validated() {
        for ok in [
            "0",
            "-12.50",
            "+7",
            "12345678901234567890.0123456789",
            ".5",
            "5.",
        ] {
            assert_eq!(lit(Value::Decimal(ok.into())), ok, "{ok}");
        }
        // Anything else is a string literal, never spliced raw.
        assert_eq!(lit(Value::Decimal("NaN".into())), "'NaN'");
        assert_eq!(
            lit(Value::Decimal("1; DROP TABLE t".into())),
            "'1; DROP TABLE t'"
        );
        assert_eq!(lit(Value::Decimal("".into())), "''");
        assert_eq!(lit(Value::Decimal("-".into())), "'-'");
        assert_eq!(lit(Value::Decimal("--1".into())), "'--1'");
        assert_eq!(lit(Value::Decimal("1e5".into())), "'1e5'");
        assert_eq!(lit(Value::Decimal("1\\".into())), r"E'1\\'");
    }

    #[test]
    fn render_literal_dates_uuid_other() {
        let d = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        assert_eq!(lit(Value::Date(d)), "'2024-02-29'");
        let t = NaiveTime::from_hms_micro_opt(13, 14, 15, 123_456).unwrap();
        assert_eq!(lit(Value::Time(t)), "'13:14:15.123456'");
        let dt = NaiveDateTime::new(d, t);
        assert_eq!(lit(Value::DateTime(dt)), "'2024-02-29 13:14:15.123456'");
        let ts = chrono::DateTime::parse_from_rfc3339("2024-02-29T13:14:15+07:00").unwrap();
        assert_eq!(lit(Value::Timestamp(ts)), "'2024-02-29 13:14:15+07:00'");
        assert_eq!(
            lit(Value::Uuid(uuid::Uuid::nil())),
            "'00000000-0000-0000-0000-000000000000'"
        );
        assert_eq!(
            lit(Value::Other {
                type_name: "interval".into(),
                text: "1 day 02:00:00".into()
            }),
            "'1 day 02:00:00'"
        );
    }

    #[test]
    fn render_literal_arrays_use_array_input_syntax() {
        assert_eq!(lit(Value::Array(vec![])), "'{}'");
        assert_eq!(
            lit(Value::Array(vec![
                Value::Int(1),
                Value::Null,
                Value::Text("a b,c".into())
            ])),
            r#"'{"1",NULL,"a b,c"}'"#
        );
        // Element quotes and backslashes are backslash-escaped inside the
        // array text, which then needs an escape string.
        assert_eq!(
            lit(Value::Array(vec![Value::Text("q\"b\\'".into())])),
            r#"E'{"q\\"b\\\\''"}'"#
        );
        assert_eq!(
            lit(Value::Array(vec![
                Value::Array(vec![Value::Int(1), Value::Int(2)]),
                Value::Array(vec![Value::Null, Value::Bool(true)]),
            ])),
            r#"'{{"1","2"},{NULL,"true"}}'"#
        );
        assert_eq!(
            lit(Value::Array(vec![Value::Bytes(vec![0xab])])),
            r#"E'{"\\\\xab"}'"#
        );
        assert_eq!(
            lit(Value::Array(vec![
                Value::Float(f64::NAN),
                Value::Text("NULL".into())
            ])),
            r#"'{"NaN","NULL"}'"#
        );
    }

    /// The statements nc-core builds with this dialect, on the identifiers and
    /// values of Review Focus #4.
    #[test]
    fn paged_select_and_plan_edits_with_weird_identifiers() {
        let d = PgDialect;
        let t = table(Some("my schema"), "order");
        let nasty = "O'Reilly\\";
        let req = PageRequest {
            offset: 500,
            limit: 500,
            sort: vec![SortSpec {
                column: "tên khách".into(),
                desc: true,
            }],
            filters: vec![
                ColumnFilter {
                    column: "my-col".into(),
                    op: FilterOp::Eq,
                    value: Some(Value::Text(nasty.into())),
                    values: Vec::new(),
                },
                ColumnFilter {
                    column: "a\"b".into(),
                    op: FilterOp::Like,
                    value: Some(Value::Text("x%".into())),
                    values: Vec::new(),
                },
            ],
            raw_where: None,
        };
        assert_eq!(
            build_paged_select(&d, &t, &req).unwrap(),
            "SELECT * FROM \"my schema\".\"order\" WHERE \"my-col\" = E'O''Reilly\\\\' \
             AND \"a\"\"b\" LIKE 'x%' ORDER BY \"tên khách\" DESC LIMIT 500 OFFSET 500"
        );

        let kv = |k: &str, v: Value| (k.to_owned(), v);
        let plan = plan_edits(
            &d,
            &t,
            &[
                RowEdit::Update {
                    key: vec![kv("my-col", Value::Text("O'Reilly".into()))],
                    changes: vec![
                        kv("tên khách", Value::Text(nasty.into())),
                        kv("a\"b", Value::Bytes(vec![0])),
                    ],
                },
                RowEdit::Insert {
                    values: vec![
                        kv("my-col", Value::Text("a\nb".into())),
                        kv("tên khách", Value::Bool(true)),
                    ],
                },
                RowEdit::Delete {
                    key: vec![kv("a\"b", Value::Text(nasty.into()))],
                },
            ],
        )
        .unwrap();
        assert_eq!(
            plan,
            vec![
                PlannedStatement {
                    sql: "UPDATE \"my schema\".\"order\" SET \"tên khách\" = E'O''Reilly\\\\', \
                          \"a\"\"b\" = E'\\\\x00'::bytea WHERE \"my-col\" = 'O''Reilly'"
                        .into(),
                    expect_affected: Some(1),
                },
                PlannedStatement {
                    sql: "INSERT INTO \"my schema\".\"order\" (\"my-col\", \"tên khách\") \
                          VALUES (E'a\\x0ab', true)"
                        .into(),
                    expect_affected: None,
                },
                PlannedStatement {
                    sql: "DELETE FROM \"my schema\".\"order\" WHERE \"a\"\"b\" = E'O''Reilly\\\\'"
                        .into(),
                    expect_affected: Some(1),
                },
            ]
        );
    }
}
