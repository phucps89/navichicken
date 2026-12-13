//! MySQL column metadata and cell values → driver-neutral [`ColumnMeta`] / [`Value`].
//!
//! Sessions use the text protocol, so almost every non-NULL cell arrives as
//! `Bytes` holding the server's text form; it is parsed according to the
//! column type. Binary-protocol variants are handled too, for completeness.
//! Nothing here panics, and anything that cannot be represented exactly
//! (zero dates, `TIME` outside 00:00–23:59, spatial values, new types) becomes
//! [`Value::Other`] so no data is lost.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::{Column, Value as MyValue};
use nc_core::{ColumnMeta, TableRef, Value};
use std::fmt::Write as _;

/// Character set id of `binary` (BLOB, VARBINARY, BINARY, BIT, ...).
const BINARY_CHARSET: u16 = 63;

/// Maps one cell of a result column to a [`Value`].
pub fn to_value(v: MyValue, col: &Column) -> Value {
    match v {
        MyValue::NULL => Value::Null,
        MyValue::Bytes(bytes) => from_text(bytes, col),
        MyValue::Int(i) => Value::Int(i),
        MyValue::UInt(u) => Value::UInt(u),
        MyValue::Float(f) => Value::Float(f64::from(f)),
        MyValue::Double(d) => Value::Float(d),
        MyValue::Date(y, mo, d, h, mi, s, us) => from_binary_date(col, y, mo, d, h, mi, s, us),
        MyValue::Time(neg, days, h, mi, s, us) => from_binary_time(neg, days, h, mi, s, us),
    }
}

/// Describes a result column for the frontend.
///
/// `source_table` is the column's original table (`org_table`) in its
/// database (`schema`), when the server names both: an expression has no
/// table, and a temporary result (no database) is not a table one can edit.
/// `source_column` is the column's name in that table (`org_name`, which an
/// alias does not change).
pub fn column_meta(col: &Column) -> ColumnMeta {
    let flags = col.flags();
    let org_table = col.org_table_str();
    let database = col.schema_str();
    let source_table = (!org_table.is_empty() && !database.is_empty()).then(|| TableRef {
        database: database.into_owned(),
        schema: None,
        name: org_table.into_owned(),
    });
    let org_name = col.org_name_str();
    let source_column =
        (source_table.is_some() && !org_name.is_empty()).then(|| org_name.into_owned());
    ColumnMeta {
        name: col.name_str().into_owned(),
        db_type: type_name(col),
        nullable: Some(!flags.contains(ColumnFlags::NOT_NULL_FLAG)),
        is_primary_key: flags.contains(ColumnFlags::PRI_KEY_FLAG),
        source_table,
        source_column,
    }
}

/// SQL-ish type name of a result column (`INT`, `BIGINT UNSIGNED`, `ENUM`, ...).
pub fn type_name(col: &Column) -> String {
    use ColumnType::*;
    let flags = col.flags();
    let binary = col.character_set() == BINARY_CHARSET;
    let int = |name: &str| {
        if flags.contains(ColumnFlags::UNSIGNED_FLAG) {
            format!("{name} UNSIGNED")
        } else {
            name.to_owned()
        }
    };
    match col.column_type() {
        MYSQL_TYPE_TINY => int("TINYINT"),
        MYSQL_TYPE_SHORT => int("SMALLINT"),
        MYSQL_TYPE_INT24 => int("MEDIUMINT"),
        MYSQL_TYPE_LONG => int("INT"),
        MYSQL_TYPE_LONGLONG => int("BIGINT"),
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "DECIMAL".into(),
        MYSQL_TYPE_FLOAT => "FLOAT".into(),
        MYSQL_TYPE_DOUBLE => "DOUBLE".into(),
        MYSQL_TYPE_NULL => "NULL".into(),
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "TIMESTAMP".into(),
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "DATE".into(),
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "TIME".into(),
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "DATETIME".into(),
        MYSQL_TYPE_YEAR => "YEAR".into(),
        MYSQL_TYPE_BIT => "BIT".into(),
        MYSQL_TYPE_JSON => "JSON".into(),
        MYSQL_TYPE_GEOMETRY => "GEOMETRY".into(),
        MYSQL_TYPE_VECTOR => "VECTOR".into(),
        MYSQL_TYPE_ENUM => "ENUM".into(),
        MYSQL_TYPE_SET => "SET".into(),
        MYSQL_TYPE_STRING | MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_VARCHAR => {
            if flags.contains(ColumnFlags::ENUM_FLAG) {
                "ENUM".into()
            } else if flags.contains(ColumnFlags::SET_FLAG) {
                "SET".into()
            } else {
                let fixed = col.column_type() == MYSQL_TYPE_STRING;
                match (binary, fixed) {
                    (true, true) => "BINARY".into(),
                    (true, false) => "VARBINARY".into(),
                    (false, true) => "CHAR".into(),
                    (false, false) => "VARCHAR".into(),
                }
            }
        }
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => {
            if binary { "BLOB" } else { "TEXT" }.into()
        }
        other => format!("{other:?}")
            .trim_start_matches("MYSQL_TYPE_")
            .to_owned(),
    }
}

fn from_text(bytes: Vec<u8>, col: &Column) -> Value {
    use ColumnType::*;
    let unsigned = col.flags().contains(ColumnFlags::UNSIGNED_FLAG);
    match col.column_type() {
        MYSQL_TYPE_YEAR => parse_or_other(bytes, col, |s| s.parse().ok().map(Value::Int)),
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONG
        | MYSQL_TYPE_LONGLONG => parse_or_other(bytes, col, |s| {
            if unsigned {
                s.parse().ok().map(Value::UInt)
            } else {
                s.parse().ok().map(Value::Int)
            }
        }),
        MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => {
            parse_or_other(bytes, col, |s| s.parse().ok().map(Value::Float))
        }
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => {
            parse_or_other(bytes, col, |s| Some(Value::Decimal(s.to_owned())))
        }
        MYSQL_TYPE_BIT if col.column_length() == 1 => Value::Bool(bytes.iter().any(|b| *b != 0)),
        MYSQL_TYPE_BIT => Value::Bytes(bytes),
        MYSQL_TYPE_JSON => match serde_json::from_slice(&bytes) {
            Ok(json) => Value::Json(json),
            Err(_) => other(col, bytes),
        },
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => parse_or_other(bytes, col, |s| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .map(Value::Date)
        }),
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => parse_or_other(bytes, col, |s| {
            NaiveTime::parse_from_str(s, "%H:%M:%S%.f")
                .ok()
                .map(Value::Time)
        }),
        // TIMESTAMP is shown in the session time zone without an offset, so it
        // maps to a naive date-time like DATETIME.
        MYSQL_TYPE_DATETIME
        | MYSQL_TYPE_DATETIME2
        | MYSQL_TYPE_TIMESTAMP
        | MYSQL_TYPE_TIMESTAMP2 => parse_or_other(bytes, col, |s| {
            NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(Value::DateTime)
        }),
        MYSQL_TYPE_GEOMETRY => Value::Other {
            type_name: "geometry".into(),
            text: hex(&bytes),
        },
        MYSQL_TYPE_STRING
        | MYSQL_TYPE_VAR_STRING
        | MYSQL_TYPE_VARCHAR
        | MYSQL_TYPE_ENUM
        | MYSQL_TYPE_SET
        | MYSQL_TYPE_TINY_BLOB
        | MYSQL_TYPE_MEDIUM_BLOB
        | MYSQL_TYPE_LONG_BLOB
        | MYSQL_TYPE_BLOB => {
            if col.character_set() == BINARY_CHARSET {
                Value::Bytes(bytes)
            } else {
                // Results are utf8mb4; anything else is kept as raw bytes.
                String::from_utf8(bytes).map_or_else(|e| Value::Bytes(e.into_bytes()), Value::Text)
            }
        }
        MYSQL_TYPE_NULL => Value::Null,
        _ => other(col, bytes),
    }
}

/// Parses the cell's text with `parse`; on failure keeps it as [`Value::Other`].
fn parse_or_other(
    bytes: Vec<u8>,
    col: &Column,
    parse: impl FnOnce(&str) -> Option<Value>,
) -> Value {
    match std::str::from_utf8(&bytes).ok().and_then(parse) {
        Some(v) => v,
        None => other(col, bytes),
    }
}

/// Unsupported or unrepresentable value: text if it is UTF-8, hex otherwise.
fn other(col: &Column, bytes: Vec<u8>) -> Value {
    let text = String::from_utf8(bytes).unwrap_or_else(|e| hex(e.as_bytes()));
    Value::Other {
        type_name: type_name(col).to_lowercase(),
        text,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[allow(clippy::too_many_arguments)]
fn from_binary_date(col: &Column, y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8, us: u32) -> Value {
    let date = NaiveDate::from_ymd_opt(i32::from(y), u32::from(mo), u32::from(d));
    let time = NaiveTime::from_hms_micro_opt(u32::from(h), u32::from(mi), u32::from(s), us);
    let is_date = matches!(
        col.column_type(),
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE
    );
    match (date, time) {
        (Some(date), _) if is_date => Value::Date(date),
        (Some(date), Some(time)) => Value::DateTime(date.and_time(time)),
        _ => Value::Other {
            type_name: type_name(col).to_lowercase(),
            text: format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}"),
        },
    }
}

fn from_binary_time(neg: bool, days: u32, h: u8, mi: u8, s: u8, us: u32) -> Value {
    if !neg
        && days == 0
        && let Some(t) =
            NaiveTime::from_hms_micro_opt(u32::from(h), u32::from(mi), u32::from(s), us)
    {
        return Value::Time(t);
    }
    let hours = u64::from(days) * 24 + u64::from(h);
    let sign = if neg { "-" } else { "" };
    Value::Other {
        type_name: "time".into(),
        text: format!("{sign}{hours:02}:{mi:02}:{s:02}.{us:06}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(t: ColumnType) -> Column {
        Column::new(t).with_character_set(45)
    }

    fn bin(t: ColumnType) -> Column {
        Column::new(t).with_character_set(BINARY_CHARSET)
    }

    fn text(v: &str) -> MyValue {
        MyValue::Bytes(v.as_bytes().to_vec())
    }

    #[test]
    fn null_is_null_for_every_type() {
        assert_eq!(
            to_value(MyValue::NULL, &col(ColumnType::MYSQL_TYPE_JSON)),
            Value::Null
        );
        assert_eq!(
            to_value(text(""), &col(ColumnType::MYSQL_TYPE_NULL)),
            Value::Null
        );
    }

    #[test]
    fn integers_respect_unsigned_flag() {
        let signed = col(ColumnType::MYSQL_TYPE_LONGLONG);
        assert_eq!(
            to_value(text("-9223372036854775808"), &signed),
            Value::Int(i64::MIN)
        );
        let unsigned = col(ColumnType::MYSQL_TYPE_LONGLONG).with_flags(ColumnFlags::UNSIGNED_FLAG);
        assert_eq!(
            to_value(text("18446744073709551615"), &unsigned),
            Value::UInt(u64::MAX)
        );
        assert_eq!(type_name(&unsigned), "BIGINT UNSIGNED");
        assert_eq!(type_name(&col(ColumnType::MYSQL_TYPE_TINY)), "TINYINT");
    }

    #[test]
    fn year_is_int_even_though_flagged_unsigned() {
        let y = col(ColumnType::MYSQL_TYPE_YEAR)
            .with_flags(ColumnFlags::UNSIGNED_FLAG | ColumnFlags::ZEROFILL_FLAG);
        assert_eq!(to_value(text("2024"), &y), Value::Int(2024));
        assert_eq!(type_name(&y), "YEAR");
    }

    #[test]
    fn decimal_keeps_text() {
        let d = col(ColumnType::MYSQL_TYPE_NEWDECIMAL);
        assert_eq!(
            to_value(text("12345678901234567890.0123456789"), &d),
            Value::Decimal("12345678901234567890.0123456789".into())
        );
    }

    #[test]
    fn float_parses_and_garbage_is_other() {
        let f = col(ColumnType::MYSQL_TYPE_DOUBLE);
        assert_eq!(to_value(text("1.5"), &f), Value::Float(1.5));
        assert_eq!(to_value(MyValue::Float(0.5), &f), Value::Float(0.5));
        assert_eq!(
            to_value(text("nope"), &f),
            Value::Other {
                type_name: "double".into(),
                text: "nope".into()
            }
        );
    }

    #[test]
    fn bit_one_is_bool_wider_is_bytes() {
        let b1 = bin(ColumnType::MYSQL_TYPE_BIT).with_column_length(1);
        assert_eq!(to_value(MyValue::Bytes(vec![1]), &b1), Value::Bool(true));
        assert_eq!(to_value(MyValue::Bytes(vec![0]), &b1), Value::Bool(false));
        let b8 = bin(ColumnType::MYSQL_TYPE_BIT).with_column_length(8);
        assert_eq!(
            to_value(MyValue::Bytes(vec![0xA5]), &b8),
            Value::Bytes(vec![0xA5])
        );
    }

    #[test]
    fn json_parses_and_invalid_json_is_other() {
        let j = bin(ColumnType::MYSQL_TYPE_JSON);
        assert_eq!(
            to_value(text(r#"{"k": [1, 2]}"#), &j),
            Value::Json(serde_json::json!({"k": [1, 2]}))
        );
        assert!(matches!(to_value(text("{oops"), &j), Value::Other { .. }));
    }

    #[test]
    fn dates_and_times() {
        assert_eq!(
            to_value(text("2024-02-29"), &col(ColumnType::MYSQL_TYPE_DATE)),
            Value::Date(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
        );
        assert_eq!(
            to_value(text("13:14:15"), &col(ColumnType::MYSQL_TYPE_TIME)),
            Value::Time(NaiveTime::from_hms_opt(13, 14, 15).unwrap())
        );
        let dt = col(ColumnType::MYSQL_TYPE_DATETIME);
        assert_eq!(
            to_value(text("2024-02-29 13:14:15.123456"), &dt),
            Value::DateTime(
                NaiveDate::from_ymd_opt(2024, 2, 29)
                    .unwrap()
                    .and_hms_micro_opt(13, 14, 15, 123_456)
                    .unwrap()
            )
        );
        assert_eq!(
            to_value(
                text("2024-01-02 03:04:05"),
                &col(ColumnType::MYSQL_TYPE_TIMESTAMP)
            ),
            Value::DateTime(
                NaiveDate::from_ymd_opt(2024, 1, 2)
                    .unwrap()
                    .and_hms_opt(3, 4, 5)
                    .unwrap()
            )
        );
    }

    #[test]
    fn unrepresentable_temporal_values_are_kept_as_other() {
        assert_eq!(
            to_value(text("-838:59:59"), &col(ColumnType::MYSQL_TYPE_TIME)),
            Value::Other {
                type_name: "time".into(),
                text: "-838:59:59".into()
            }
        );
        assert_eq!(
            to_value(
                text("0000-00-00 00:00:00"),
                &col(ColumnType::MYSQL_TYPE_DATETIME)
            ),
            Value::Other {
                type_name: "datetime".into(),
                text: "0000-00-00 00:00:00".into()
            }
        );
        assert_eq!(
            to_value(text("0000-00-00"), &col(ColumnType::MYSQL_TYPE_DATE)),
            Value::Other {
                type_name: "date".into(),
                text: "0000-00-00".into()
            }
        );
    }

    #[test]
    fn binary_protocol_temporal_values() {
        let date = col(ColumnType::MYSQL_TYPE_DATE);
        assert_eq!(
            to_value(MyValue::Date(2024, 2, 29, 0, 0, 0, 0), &date),
            Value::Date(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
        );
        let dt = col(ColumnType::MYSQL_TYPE_DATETIME);
        assert!(matches!(
            to_value(MyValue::Date(2024, 2, 29, 1, 2, 3, 4), &dt),
            Value::DateTime(_)
        ));
        assert!(matches!(
            to_value(MyValue::Date(0, 0, 0, 0, 0, 0, 0), &dt),
            Value::Other { .. }
        ));
        let t = col(ColumnType::MYSQL_TYPE_TIME);
        assert_eq!(
            to_value(MyValue::Time(false, 0, 1, 2, 3, 0), &t),
            Value::Time(NaiveTime::from_hms_opt(1, 2, 3).unwrap())
        );
        assert_eq!(
            to_value(MyValue::Time(true, 34, 22, 59, 59, 0), &t),
            Value::Other {
                type_name: "time".into(),
                text: "-838:59:59.000000".into()
            }
        );
        assert_eq!(to_value(MyValue::Int(-1), &t), Value::Int(-1));
        assert_eq!(to_value(MyValue::UInt(1), &t), Value::UInt(1));
    }

    #[test]
    fn blob_is_bytes_unless_text_charset() {
        let blob = bin(ColumnType::MYSQL_TYPE_BLOB);
        assert_eq!(
            to_value(MyValue::Bytes(vec![0, 255]), &blob),
            Value::Bytes(vec![0, 255])
        );
        assert_eq!(type_name(&blob), "BLOB");
        let textcol = col(ColumnType::MYSQL_TYPE_BLOB);
        assert_eq!(
            to_value(text("xin chào"), &textcol),
            Value::Text("xin chào".into())
        );
        assert_eq!(type_name(&textcol), "TEXT");
        // Invalid UTF-8 in a text column is kept as bytes, not mangled.
        assert_eq!(
            to_value(MyValue::Bytes(vec![0xff, 0xfe]), &textcol),
            Value::Bytes(vec![0xff, 0xfe])
        );
    }

    #[test]
    fn enum_and_set_are_text() {
        let e = col(ColumnType::MYSQL_TYPE_STRING).with_flags(ColumnFlags::ENUM_FLAG);
        assert_eq!(to_value(text("y"), &e), Value::Text("y".into()));
        assert_eq!(type_name(&e), "ENUM");
        let s = col(ColumnType::MYSQL_TYPE_STRING).with_flags(ColumnFlags::SET_FLAG);
        assert_eq!(to_value(text("a,c"), &s), Value::Text("a,c".into()));
        assert_eq!(type_name(&s), "SET");
        assert_eq!(
            type_name(&col(ColumnType::MYSQL_TYPE_VAR_STRING)),
            "VARCHAR"
        );
        assert_eq!(type_name(&bin(ColumnType::MYSQL_TYPE_STRING)), "BINARY");
    }

    #[test]
    fn geometry_is_hex_other() {
        let g = bin(ColumnType::MYSQL_TYPE_GEOMETRY);
        assert_eq!(
            to_value(MyValue::Bytes(vec![0, 1, 0xab]), &g),
            Value::Other {
                type_name: "geometry".into(),
                text: "0001ab".into()
            }
        );
    }

    #[test]
    fn unknown_types_become_other() {
        let v = bin(ColumnType::MYSQL_TYPE_VECTOR);
        assert_eq!(
            to_value(MyValue::Bytes(vec![0, 0, 0x80, 0x3f]), &v),
            Value::Other {
                type_name: "vector".into(),
                text: "0000803f".into()
            }
        );
        let u = col(ColumnType::MYSQL_TYPE_UNKNOWN);
        assert_eq!(
            to_value(text("abc"), &u),
            Value::Other {
                type_name: "unknown".into(),
                text: "abc".into()
            }
        );
    }

    #[test]
    fn column_meta_reports_flags_and_source() {
        let c = Column::new(ColumnType::MYSQL_TYPE_LONG)
            .with_flags(ColumnFlags::NOT_NULL_FLAG | ColumnFlags::PRI_KEY_FLAG)
            .with_name(b"x")
            .with_org_name(b"id")
            .with_org_table(b"users")
            .with_schema(b"shop");
        let m = column_meta(&c);
        assert_eq!(m.name, "x");
        assert_eq!(m.source_column.as_deref(), Some("id"));
        assert_eq!(m.db_type, "INT");
        assert_eq!(m.nullable, Some(false));
        assert!(m.is_primary_key);
        assert_eq!(
            m.source_table,
            Some(TableRef {
                database: "shop".into(),
                schema: None,
                name: "users".into()
            })
        );
        let expr = column_meta(&Column::new(ColumnType::MYSQL_TYPE_LONGLONG).with_name(b"1"));
        assert_eq!(expr.source_table, None);
        assert_eq!(expr.source_column, None);
        assert_eq!(expr.nullable, Some(true));
        // A table without a database (a temporary result) is not a source.
        let derived = column_meta(
            &Column::new(ColumnType::MYSQL_TYPE_LONG)
                .with_name(b"id")
                .with_org_table(b"d"),
        );
        assert_eq!(derived.source_table, None);
    }
}
