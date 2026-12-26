//! MySQL SQL rendering: identifier quoting and literals for the statements
//! the app builds itself (paged `SELECT`, grid `UPDATE`/`INSERT`/`DELETE`).
//! The table designer's DDL is in [`crate::ddl`].
//!
//! Literals must mean the same thing whether or not the session runs with
//! `NO_BACKSLASH_ESCAPES` (the user can switch it at any time with
//! `SET sql_mode`), and a wrong guess would be an injection risk because
//! `mysql_async` always enables multi-statements. So no literal ever relies on
//! backslash escaping:
//!
//! * a string with no `\` and no control character (below U+0020, NUL, tab,
//!   CR and LF included) is quoted with `'` doubled, which reads the same in
//!   both modes;
//! * any other string becomes `_utf8mb4 X'<hex of its UTF-8 bytes>'`, which
//!   contains no quote or backslash at all. The introducer keeps it a
//!   character string (a bare `X'..'` is binary, which e.g. a JSON column
//!   rejects).
//!
//! Connections always use `SET NAMES utf8mb4`; in an ASCII-compatible client
//! character set, UTF-8 text never produces a stray `'` or `\` byte.

use std::fmt::Write as _;

use nc_core::ddl::{
    DdlFailure, DdlOptions, DdlStatement, ObjectEdit, ObjectHeader, ObjectOp, ObjectPlan,
    ServerVersion,
};
use nc_core::model::{SchemaDiff, Table, ValidationIssue};
use nc_core::{LexerMode, NcError, NcResult, SqlDialect, SqlFlavor, TableRef, Value};

use crate::ddl;
use crate::model::normalize_mysql_type;

#[derive(Debug, Default, Clone, Copy)]
pub struct MySqlDialect;

impl SqlDialect for MySqlDialect {
    fn flavor(&self) -> SqlFlavor {
        SqlFlavor::MySql
    }

    /// Backtick-quotes `s`, doubling inner backticks. Every other character
    /// (quotes, `-`, spaces, non-ASCII letters) is valid inside a quoted
    /// identifier.
    ///
    /// NUL (U+0000) is replaced with U+FFFD. MySQL identifiers cannot contain
    /// NUL, and some server lexers end a quoted identifier at a NUL byte
    /// without an error and go on lexing the rest as SQL; with
    /// multi-statements always on, `t\0; DROP TABLE x; -- ` could then run a
    /// second statement. After the replacement the name simply does not
    /// exist and the statement fails. Names arrive over IPC, so this cannot
    /// be left to the caller.
    fn quote_ident(&self, s: &str) -> String {
        format!("`{}`", s.replace('\0', "\u{FFFD}").replace('`', "``"))
    }

    /// Renders `v` so that it reads the same with and without
    /// `NO_BACKSLASH_ESCAPES` (see the module docs).
    ///
    /// * `Null` → `NULL`; `Bool` → `1` / `0`; integers as digits.
    /// * `Float`: shortest round-trip digits, exponent notation outside
    ///   1e-5..1e16; NaN and infinities (which MySQL cannot store) as strings.
    /// * `Decimal`: as is when it is a plain decimal number
    ///   (`[+-]digits[.digits]`), otherwise as a string literal.
    /// * `Bytes` → `X'..'`.
    /// * Dates and times: quoted `YYYY-MM-DD`, `HH:MM:SS[.ffffff]`,
    ///   `YYYY-MM-DD HH:MM:SS[.ffffff]`; a `Timestamp` keeps its UTC offset
    ///   (accepted by MySQL 8.0.19+; the MySQL driver itself never produces
    ///   `Timestamp`).
    /// * `Json`, `Uuid`, `Array`, `Other`: their text as a string literal.
    fn render_literal(&self, v: &Value) -> String {
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => if *b { "1" } else { "0" }.into(),
            Value::Int(i) => i.to_string(),
            Value::UInt(u) => u.to_string(),
            Value::Float(f) => float_literal(*f),
            Value::Decimal(d) if is_plain_decimal(d) => d.clone(),
            Value::Bytes(b) => format!("X'{}'", upper_hex(b)),
            Value::Date(d) => format!("'{}'", d.format("%Y-%m-%d")),
            Value::Time(t) => format!("'{}'", t.format("%H:%M:%S%.f")),
            Value::DateTime(dt) => format!("'{}'", dt.format("%Y-%m-%d %H:%M:%S%.f")),
            Value::Timestamp(ts) => format!("'{}'", ts.format("%Y-%m-%d %H:%M:%S%.f%:z")),
            other => string_literal(&other.to_display_string()),
        }
    }

    fn qualified(&self, t: &TableRef) -> String {
        if t.database.is_empty() {
            self.quote_ident(&t.name)
        } else {
            format!(
                "{}.{}",
                self.quote_ident(&t.database),
                self.quote_ident(&t.name)
            )
        }
    }

    /// See [`normalize_mysql_type`]; the same on every version.
    fn normalize_type(&self, data_type: &str, _server: &ServerVersion) -> String {
        normalize_mysql_type(data_type)
    }

    /// What [`Self::render_changes`] would refuse, per element.
    fn validate_design(
        &self,
        _draft: &Table,
        diff: &SchemaDiff,
        server: &ServerVersion,
    ) -> Vec<ValidationIssue> {
        ddl::design_issues(diff, server)
    }

    fn render_changes(&self, diff: &SchemaDiff, opts: &DdlOptions) -> NcResult<Vec<DdlStatement>> {
        ddl::render(diff, opts)
    }

    /// See [`crate::objects`]; only charset names differ between versions.
    fn render_object_op(
        &self,
        op: &ObjectOp,
        server: &ServerVersion,
    ) -> NcResult<Vec<DdlStatement>> {
        crate::objects::render(op, server)
    }

    /// See [`crate::objects`]: views, procedures, functions and triggers.
    fn object_header(&self, stmt: &str) -> NcResult<ObjectHeader> {
        crate::objects::header(stmt)
    }

    /// See [`crate::objects`]; the same on every version.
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
        ddl::session_setup(opts)
    }

    fn ddl_failure(&self, e: &NcError) -> DdlFailure {
        ddl::failure(e)
    }
}

/// A string literal that does not depend on `NO_BACKSLASH_ESCAPES`.
fn string_literal(s: &str) -> String {
    if s.chars().all(|c| c != '\\' && c >= ' ') {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        format!("_utf8mb4 X'{}'", upper_hex(s.as_bytes()))
    }
}

pub(crate) fn upper_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02X}");
    }
    out
}

fn float_literal(f: f64) -> String {
    if !f.is_finite() {
        return string_literal(&f.to_string());
    }
    // `Display` never uses an exponent, which gives hundreds of digits for
    // extreme values; `{:e}` is still the shortest exact representation.
    if f == 0.0 || (1e-5..1e16).contains(&f.abs()) {
        f.to_string()
    } else {
        format!("{f:e}")
    }
}

/// `[+-]` then digits with at most one `.`, and at least one digit. Such a
/// literal is an exact DECIMAL in MySQL (no exponent, which would make it a
/// DOUBLE).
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
        MySqlDialect.render_literal(&v)
    }

    fn text(s: &str) -> String {
        lit(Value::Text(s.into()))
    }

    fn table(db: &str, name: &str) -> TableRef {
        TableRef {
            database: db.into(),
            schema: None,
            name: name.into(),
        }
    }

    #[test]
    fn quote_ident_backtick_escaping() {
        let d = MySqlDialect;
        assert_eq!(d.flavor(), SqlFlavor::MySql);
        assert_eq!(d.quote_ident("order"), "`order`");
        assert_eq!(d.quote_ident("my-col"), "`my-col`");
        assert_eq!(d.quote_ident("tên khách"), "`tên khách`");
        assert_eq!(d.quote_ident("a`b"), "`a``b`");
        assert_eq!(d.quote_ident("``"), "``````");
        assert_eq!(d.quote_ident("it's \"x\""), "`it's \"x\"`");
        assert_eq!(d.qualified(&table("my db", "order")), "`my db`.`order`");
        assert_eq!(d.qualified(&table("a`b", "c`d")), "`a``b`.`c``d`");
        // Without a database the name is not qualified.
        assert_eq!(d.qualified(&table("", "order")), "`order`");
    }

    #[test]
    fn quote_ident_never_emits_nul() {
        let d = MySqlDialect;
        let evil = "t\0` WHERE 1; DROP TABLE x; -- ";
        let quoted = d.quote_ident(evil);
        assert!(!quoted.contains('\0'), "{quoted:?}");
        assert_eq!(quoted, "`t\u{FFFD}`` WHERE 1; DROP TABLE x; -- `");
        let qualified = d.qualified(&table("d\0b", evil));
        assert!(!qualified.contains('\0'), "{qualified:?}");
        assert!(
            qualified.starts_with("`d\u{FFFD}b`.`t\u{FFFD}"),
            "{qualified:?}"
        );
    }

    #[test]
    fn render_literal_escapes_backslash_and_quote() {
        // Plain text: quotes are doubled, nothing else changes.
        assert_eq!(text(""), "''");
        assert_eq!(text("O'Reilly"), "'O''Reilly'");
        assert_eq!(text("tên khách 🐔"), "'tên khách 🐔'");
        assert_eq!(text("--"), "'--'");
        // A backslash, NUL or control character switches to a hex literal,
        // whose meaning does not depend on NO_BACKSLASH_ESCAPES.
        assert_eq!(text("O'Reilly\\"), "_utf8mb4 X'4F275265696C6C795C'");
        assert_eq!(text("a\0b"), "_utf8mb4 X'610062'");
        assert_eq!(text("a\tb"), "_utf8mb4 X'610962'");
        assert_eq!(text("a\nb"), "_utf8mb4 X'610A62'");
        assert_eq!(text("a\rb"), "_utf8mb4 X'610D62'");
        assert_eq!(text("\u{1b}"), "_utf8mb4 X'1B'");
        assert_eq!(text("ê\\"), "_utf8mb4 X'C3AA5C'");
    }

    #[test]
    fn render_literal_injection_attempt_is_hex() {
        let evil = "\\'; DROP TABLE t; -- ";
        let rendered = text(evil);
        assert_eq!(
            rendered,
            "_utf8mb4 X'5C273B2044524F50205441424C4520743B202D2D20'"
        );
        assert!(!rendered.contains("DROP"));
        // Same rule for JSON and for unsupported values shown as text.
        let json = lit(Value::Json(serde_json::json!({ "k": evil })));
        assert!(json.starts_with("_utf8mb4 X'"), "{json}");
        let other = lit(Value::Other {
            type_name: "geometry".into(),
            text: evil.into(),
        });
        assert!(other.starts_with("_utf8mb4 X'"), "{other}");
    }

    #[test]
    fn render_literal_bytes_hex() {
        assert_eq!(
            lit(Value::Bytes(vec![0xde, 0xad, 0x00, 0x27, 0x5c])),
            "X'DEAD00275C'"
        );
        assert_eq!(lit(Value::Bytes(vec![])), "X''");
    }

    #[test]
    fn render_literal_scalars() {
        assert_eq!(lit(Value::Null), "NULL");
        assert_eq!(lit(Value::Bool(true)), "1");
        assert_eq!(lit(Value::Bool(false)), "0");
        assert_eq!(lit(Value::Int(-3)), "-3");
        assert_eq!(lit(Value::Int(i64::MIN)), "-9223372036854775808");
        assert_eq!(lit(Value::UInt(u64::MAX)), "18446744073709551615");
        assert_eq!(lit(Value::Float(1.5)), "1.5");
        assert_eq!(lit(Value::Float(-0.1)), "-0.1");
        assert_eq!(lit(Value::Float(0.0)), "0");
        // Extreme magnitudes use exponent notation (exact round trip).
        assert_eq!(lit(Value::Float(1e300)), "1e300");
        assert_eq!(lit(Value::Float(-2.5e-10)), "-2.5e-10");
        // MySQL has no NaN/Infinity: sent as text, so a numeric column rejects it.
        assert_eq!(lit(Value::Float(f64::NAN)), "'NaN'");
        assert_eq!(lit(Value::Float(f64::INFINITY)), "'inf'");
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
        // Anything else is rendered as a string literal, never spliced raw.
        assert_eq!(
            lit(Value::Decimal("1; DROP TABLE t".into())),
            "'1; DROP TABLE t'"
        );
        assert_eq!(lit(Value::Decimal("".into())), "''");
        assert_eq!(lit(Value::Decimal("-".into())), "'-'");
        assert_eq!(lit(Value::Decimal(".".into())), "'.'");
        assert_eq!(lit(Value::Decimal("--1".into())), "'--1'");
        assert_eq!(lit(Value::Decimal("1e5".into())), "'1e5'");
        assert_eq!(lit(Value::Decimal("1\\".into())), "_utf8mb4 X'315C'");
    }

    #[test]
    fn render_literal_dates_json_uuid() {
        let d = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        assert_eq!(lit(Value::Date(d)), "'2024-02-29'");
        let t = NaiveTime::from_hms_micro_opt(13, 14, 15, 123_456).unwrap();
        assert_eq!(lit(Value::Time(t)), "'13:14:15.123456'");
        let dt = NaiveDateTime::new(d, t);
        assert_eq!(lit(Value::DateTime(dt)), "'2024-02-29 13:14:15.123456'");
        let ts = chrono::DateTime::parse_from_rfc3339("2024-02-29T13:14:15+07:00").unwrap();
        assert_eq!(lit(Value::Timestamp(ts)), "'2024-02-29 13:14:15+07:00'");
        assert_eq!(
            lit(Value::Json(serde_json::json!({ "a": "O'R" }))),
            r#"'{"a":"O''R"}'"#
        );
        assert_eq!(
            lit(Value::Uuid(uuid::Uuid::nil())),
            "'00000000-0000-0000-0000-000000000000'"
        );
        assert_eq!(
            lit(Value::Other {
                type_name: "time".into(),
                text: "-838:59:59".into()
            }),
            "'-838:59:59'"
        );
    }

    /// The statements nc-core builds with this dialect, on the identifiers and
    /// values of Review Focus #4.
    #[test]
    fn paged_select_and_plan_edits_with_weird_identifiers() {
        let d = MySqlDialect;
        let t = table("shop", "order");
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
                    column: "a`b".into(),
                    op: FilterOp::Like,
                    value: Some(Value::Text("x\0y".into())),
                    values: Vec::new(),
                },
            ],
            raw_where: None,
        };
        assert_eq!(
            build_paged_select(&d, &t, &req).unwrap(),
            "SELECT * FROM `shop`.`order` WHERE `my-col` = _utf8mb4 X'4F275265696C6C795C' \
             AND `a``b` LIKE _utf8mb4 X'780079' ORDER BY `tên khách` DESC LIMIT 500 OFFSET 500"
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
                        kv("a`b", Value::Bytes(vec![0])),
                    ],
                },
                RowEdit::Insert {
                    values: vec![
                        kv("my-col", Value::Text("a\0b".into())),
                        kv("tên khách", Value::Bool(true)),
                    ],
                },
                RowEdit::Delete {
                    key: vec![kv("a`b", Value::Text(nasty.into()))],
                },
            ],
        )
        .unwrap();
        assert_eq!(
            plan,
            vec![
                PlannedStatement {
                    sql: "UPDATE `shop`.`order` SET `tên khách` = _utf8mb4 X'4F275265696C6C795C', \
                          `a``b` = X'00' WHERE `my-col` = 'O''Reilly'"
                        .into(),
                    expect_affected: Some(1),
                },
                PlannedStatement {
                    sql: "INSERT INTO `shop`.`order` (`my-col`, `tên khách`) \
                          VALUES (_utf8mb4 X'610062', 1)"
                        .into(),
                    expect_affected: None,
                },
                PlannedStatement {
                    sql: "DELETE FROM `shop`.`order` WHERE `a``b` = _utf8mb4 X'4F275265696C6C795C'"
                        .into(),
                    expect_affected: Some(1),
                },
            ]
        );
    }
}
