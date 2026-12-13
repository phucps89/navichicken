//! Driver-neutral cell values and their IPC encoding.

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use uuid::Uuid;

/// Largest integer JavaScript can represent exactly (2^53 - 1).
pub const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
/// `Bytes` longer than this (in bytes) are sent as a preview.
pub const BYTES_PREVIEW_LIMIT: usize = 1024;
/// `Text` longer than this (in bytes) is sent as a preview.
pub const TEXT_PREVIEW_LIMIT: usize = 65_536;

/// A single cell value, independent of the database driver.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    /// Kept as text to preserve precision.
    Decimal(String),
    Text(String),
    Bytes(Vec<u8>),
    Date(NaiveDate),
    Time(NaiveTime),
    DateTime(NaiveDateTime),
    Timestamp(DateTime<FixedOffset>),
    Json(serde_json::Value),
    Uuid(Uuid),
    Array(Vec<Value>),
    /// Unsupported type, shown as text without losing data.
    Other {
        type_name: String,
        text: String,
    },
}

/// How a [`Value`] crosses IPC to the frontend. Large or imprecise values are
/// downgraded to strings or previews. All `len` fields are byte lengths.
/// Deserialized when the grid sends back the original key values of an
/// edited row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum IpcValue {
    Null,
    Bool(bool),
    Int(i64),
    BigInt(String),
    Float(f64),
    Decimal(String),
    Text(String),
    /// `len` is the full length in bytes.
    TextPreview {
        preview: String,
        len: usize,
    },
    Bytes {
        hex: String,
    },
    /// `len` is the full length in bytes.
    BytesPreview {
        hex: String,
        len: usize,
    },
    Date(String),
    Time(String),
    DateTime(String),
    Timestamp(String),
    Json(String),
    Uuid(String),
    Array(Vec<IpcValue>),
    Other {
        type_name: String,
        text: String,
    },
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn fmt_date(d: &NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn fmt_time(t: &NaiveTime) -> String {
    t.format("%H:%M:%S%.f").to_string()
}

fn fmt_datetime(dt: &NaiveDateTime) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.f").to_string()
}

fn fmt_timestamp(ts: &DateTime<FixedOffset>) -> String {
    ts.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false)
}

/// Longest prefix of `s` that is at most `max` bytes and ends on a char boundary.
fn truncate_at_boundary(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl Value {
    /// Encode for IPC without precision loss and without huge payloads.
    pub fn to_ipc(&self) -> IpcValue {
        match self {
            Value::Null => IpcValue::Null,
            Value::Bool(b) => IpcValue::Bool(*b),
            Value::Int(i) if i.unsigned_abs() <= MAX_SAFE_INT as u64 => IpcValue::Int(*i),
            Value::Int(i) => IpcValue::BigInt(i.to_string()),
            Value::UInt(u) if *u <= MAX_SAFE_INT as u64 => IpcValue::Int(*u as i64),
            Value::UInt(u) => IpcValue::BigInt(u.to_string()),
            Value::Float(f) if f.is_finite() => IpcValue::Float(*f),
            // JSON has no NaN/Infinity (serde_json writes `null`): send them as text.
            Value::Float(f) => IpcValue::Other {
                type_name: "float".to_owned(),
                text: if f.is_nan() {
                    "NaN"
                } else if f.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                }
                .to_owned(),
            },
            Value::Decimal(d) => IpcValue::Decimal(d.clone()),
            Value::Text(t) if t.len() > TEXT_PREVIEW_LIMIT => IpcValue::TextPreview {
                preview: truncate_at_boundary(t, TEXT_PREVIEW_LIMIT).to_owned(),
                len: t.len(),
            },
            Value::Text(t) => IpcValue::Text(t.clone()),
            Value::Bytes(b) if b.len() > BYTES_PREVIEW_LIMIT => IpcValue::BytesPreview {
                hex: hex(&b[..BYTES_PREVIEW_LIMIT]),
                len: b.len(),
            },
            Value::Bytes(b) => IpcValue::Bytes { hex: hex(b) },
            Value::Date(d) => IpcValue::Date(fmt_date(d)),
            Value::Time(t) => IpcValue::Time(fmt_time(t)),
            Value::DateTime(dt) => IpcValue::DateTime(fmt_datetime(dt)),
            Value::Timestamp(ts) => IpcValue::Timestamp(fmt_timestamp(ts)),
            Value::Json(j) => {
                let text = j.to_string();
                if text.len() > TEXT_PREVIEW_LIMIT {
                    IpcValue::TextPreview {
                        preview: truncate_at_boundary(&text, TEXT_PREVIEW_LIMIT).to_owned(),
                        len: text.len(),
                    }
                } else {
                    IpcValue::Json(text)
                }
            }
            Value::Uuid(u) => IpcValue::Uuid(u.to_string()),
            Value::Array(a) => IpcValue::Array(a.iter().map(Value::to_ipc).collect()),
            Value::Other { type_name, text } => IpcValue::Other {
                type_name: type_name.clone(),
                text: text.clone(),
            },
        }
    }

    /// Full-fidelity text form, used for copy and CSV export. `Null` is `NULL`
    /// and bytes are `0x`-prefixed hex.
    pub fn to_display_string(&self) -> String {
        match self {
            Value::Null => "NULL".to_owned(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::UInt(u) => u.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Decimal(s) | Value::Text(s) => s.clone(),
            Value::Bytes(b) => format!("0x{}", hex(b)),
            Value::Date(d) => fmt_date(d),
            Value::Time(t) => fmt_time(t),
            Value::DateTime(dt) => fmt_datetime(dt),
            Value::Timestamp(ts) => fmt_timestamp(ts),
            Value::Json(j) => j.to_string(),
            Value::Uuid(u) => u.to_string(),
            Value::Array(a) => {
                let items: Vec<String> = a.iter().map(Value::to_display_string).collect();
                format!("[{}]", items.join(", "))
            }
            Value::Other { text, .. } => text.clone(),
        }
    }

    /// Rough memory footprint in bytes, for bounding result buffers.
    pub fn approx_size(&self) -> usize {
        let base = std::mem::size_of::<Value>();
        base + match self {
            Value::Decimal(s) | Value::Text(s) => s.len(),
            Value::Bytes(b) => b.len(),
            Value::Json(j) => json_size(j),
            Value::Array(a) => a.iter().map(Value::approx_size).sum(),
            Value::Other { type_name, text } => type_name.len() + text.len(),
            _ => 0,
        }
    }
}

fn json_size(j: &serde_json::Value) -> usize {
    let base = std::mem::size_of::<serde_json::Value>();
    base + match j {
        serde_json::Value::String(s) => s.len(),
        serde_json::Value::Array(a) => a.iter().map(json_size).sum(),
        serde_json::Value::Object(o) => o.iter().map(|(k, v)| k.len() + json_size(v)).sum(),
        _ => 0,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_int_within_safe_range_is_number() {
        assert_eq!(
            Value::Int(9_007_199_254_740_991).to_ipc(),
            IpcValue::Int(9_007_199_254_740_991)
        );
        assert_eq!(
            Value::Int(-9_007_199_254_740_991).to_ipc(),
            IpcValue::Int(-9_007_199_254_740_991)
        );
        assert_eq!(Value::UInt(5).to_ipc(), IpcValue::Int(5));
    }

    #[test]
    fn ipc_int_beyond_safe_range_is_string() {
        assert_eq!(
            Value::Int(9_007_199_254_740_992).to_ipc(),
            IpcValue::BigInt("9007199254740992".into())
        );
        assert_eq!(
            Value::Int(i64::MIN).to_ipc(),
            IpcValue::BigInt(i64::MIN.to_string())
        );
        assert_eq!(
            Value::UInt(u64::MAX).to_ipc(),
            IpcValue::BigInt(u64::MAX.to_string())
        );
    }

    #[test]
    fn ipc_decimal_always_string() {
        assert_eq!(
            Value::Decimal("12.3400".into()).to_ipc(),
            IpcValue::Decimal("12.3400".into())
        );
    }

    #[test]
    fn ipc_bytes_over_1k_is_preview() {
        let v = Value::Bytes(vec![0xAB; 2000]).to_ipc();
        match v {
            IpcValue::BytesPreview { hex, len } => {
                assert_eq!(hex.len(), 2048);
                assert_eq!(len, 2000);
            }
            other => panic!("expected BytesPreview, got {other:?}"),
        }
        assert_eq!(
            Value::Bytes(vec![0x0f, 0xa0]).to_ipc(),
            IpcValue::Bytes { hex: "0fa0".into() }
        );
        assert!(matches!(
            Value::Bytes(vec![0; 1024]).to_ipc(),
            IpcValue::Bytes { .. }
        ));
    }

    #[test]
    fn ipc_text_over_64k_is_preview() {
        let v = Value::Text("a".repeat(70_000)).to_ipc();
        match v {
            IpcValue::TextPreview { preview, len } => {
                assert_eq!(len, 70_000);
                assert_eq!(preview.len(), TEXT_PREVIEW_LIMIT);
            }
            other => panic!("expected TextPreview, got {other:?}"),
        }
    }

    #[test]
    fn ipc_text_preview_cuts_on_char_boundary() {
        // 3-byte chars: 65_536 is not a multiple of 3, so a naive cut would split one.
        let text = "€".repeat(30_000);
        match Value::Text(text.clone()).to_ipc() {
            IpcValue::TextPreview { preview, len } => {
                assert_eq!(len, text.len());
                assert!(preview.len() <= TEXT_PREVIEW_LIMIT);
                assert!(preview.len() > TEXT_PREVIEW_LIMIT - 4);
                assert!(preview.chars().all(|c| c == '€'));
            }
            other => panic!("expected TextPreview, got {other:?}"),
        }
        assert_eq!(
            Value::Text("short".into()).to_ipc(),
            IpcValue::Text("short".into())
        );
    }

    #[test]
    fn ipc_json_over_64k_is_preview() {
        let big = Value::Json(serde_json::json!({ "k": "é".repeat(40_000) }));
        let full = big.to_display_string();
        match big.to_ipc() {
            IpcValue::TextPreview { preview, len } => {
                assert_eq!(len, full.len());
                assert!(preview.len() <= TEXT_PREVIEW_LIMIT);
                assert!(full.starts_with(&preview));
            }
            other => panic!("expected TextPreview, got {other:?}"),
        }
    }

    #[test]
    fn ipc_json_serialization_shape() {
        assert_eq!(
            serde_json::to_string(&IpcValue::Int(5)).unwrap(),
            r#"{"t":"int","v":5}"#
        );
        assert_eq!(
            serde_json::to_string(&IpcValue::Null).unwrap(),
            r#"{"t":"null"}"#
        );
        assert_eq!(
            serde_json::to_string(&IpcValue::BytesPreview {
                hex: "00".into(),
                len: 9
            })
            .unwrap(),
            r#"{"t":"bytes_preview","v":{"hex":"00","len":9}}"#
        );
    }

    #[test]
    fn ipc_temporal_values_are_iso8601() {
        use chrono::{DateTime, NaiveDate, NaiveTime};
        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let t = NaiveTime::from_hms_opt(1, 2, 3).unwrap();
        assert_eq!(Value::Date(d).to_ipc(), IpcValue::Date("2026-12-12".into()));
        assert_eq!(Value::Time(t).to_ipc(), IpcValue::Time("01:02:03".into()));
        assert_eq!(
            Value::DateTime(d.and_time(t)).to_ipc(),
            IpcValue::DateTime("2026-12-12T01:02:03".into())
        );
        let ts = DateTime::parse_from_rfc3339("2026-12-12T01:02:03.5+07:00").unwrap();
        assert_eq!(
            Value::Timestamp(ts).to_ipc(),
            IpcValue::Timestamp("2026-12-12T01:02:03.500+07:00".into())
        );
    }

    #[test]
    fn ipc_other_variants_and_nesting() {
        let u = uuid::Uuid::nil();
        assert_eq!(Value::Uuid(u).to_ipc(), IpcValue::Uuid(u.to_string()));
        assert_eq!(
            Value::Json(serde_json::json!({"a": 1})).to_ipc(),
            IpcValue::Json(r#"{"a":1}"#.into())
        );
        assert_eq!(Value::Float(1.5).to_ipc(), IpcValue::Float(1.5));
        for (f, text) in [
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            let ipc = Value::Float(f).to_ipc();
            assert_eq!(
                ipc,
                IpcValue::Other {
                    type_name: "float".into(),
                    text: text.into()
                }
            );
            assert!(serde_json::to_string(&ipc).unwrap().contains(text));
        }
        assert_eq!(
            Value::Array(vec![Value::Int(1), Value::UInt(u64::MAX), Value::Null]).to_ipc(),
            IpcValue::Array(vec![
                IpcValue::Int(1),
                IpcValue::BigInt(u64::MAX.to_string()),
                IpcValue::Null
            ])
        );
        assert_eq!(
            Value::Other {
                type_name: "tsvector".into(),
                text: "'a':1".into()
            }
            .to_ipc(),
            IpcValue::Other {
                type_name: "tsvector".into(),
                text: "'a':1".into()
            }
        );
    }

    #[test]
    fn display_string_forms() {
        assert_eq!(Value::Null.to_display_string(), "NULL");
        assert_eq!(Value::Bool(true).to_display_string(), "true");
        assert_eq!(Value::Int(-3).to_display_string(), "-3");
        assert_eq!(Value::Decimal("1.50".into()).to_display_string(), "1.50");
        assert_eq!(Value::Text("hi".into()).to_display_string(), "hi");
        assert_eq!(Value::Bytes(vec![1, 255]).to_display_string(), "0x01ff");
        assert_eq!(
            Value::Array(vec![Value::Int(1), Value::Text("x".into())]).to_display_string(),
            "[1, x]"
        );
        assert_eq!(
            Value::Other {
                type_name: "money".into(),
                text: "$1".into()
            }
            .to_display_string(),
            "$1"
        );
    }

    #[test]
    fn approx_size_counts_text_bytes() {
        assert!(Value::Text("abc".into()).approx_size() >= 3);
        assert!(Value::Bytes(vec![0; 1000]).approx_size() >= 1000);
        assert!(Value::Array(vec![Value::Text("x".repeat(500))]).approx_size() >= 500);
    }
}
