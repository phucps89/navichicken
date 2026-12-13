//! Ordering of [`Value`]s for sorting a buffered result.
//!
//! Type-aware: numbers numerically (integers and decimals exactly, floats by
//! value), dates and timestamps chronologically, times of day in order, text
//! by a case- and accent-insensitive collation. `NULL` is greater than
//! everything: last when ascending, first when descending (the order is
//! simply reversed). Values of different kinds (rare within one column)
//! order by kind: booleans, numbers, dates, times, text, binary, arrays.

use crate::value::Value;
use chrono::NaiveDateTime;
use std::cmp::Ordering;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// A value reduced to what it sorts by. Variants are in kind order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SortKey {
    Bool(bool),
    Number(Number),
    /// Dates, date-times and timestamps (timestamps at their UTC instant).
    Instant(NaiveDateTime),
    Time(chrono::NaiveTime),
    Text(TextKey),
    Bytes(Vec<u8>),
    Array(TextKey),
    Null,
}

impl SortKey {
    pub fn of(value: &Value) -> SortKey {
        match value {
            Value::Null => SortKey::Null,
            Value::Bool(b) => SortKey::Bool(*b),
            Value::Int(i) => SortKey::Number(Number::exact(&i.to_string())),
            Value::UInt(u) => SortKey::Number(Number::exact(&u.to_string())),
            Value::Float(f) => SortKey::Number(Number::Float(*f)),
            Value::Decimal(d) => SortKey::Number(Number::exact(d)),
            Value::Date(d) => SortKey::Instant(d.and_time(chrono::NaiveTime::MIN)),
            Value::DateTime(dt) => SortKey::Instant(*dt),
            Value::Timestamp(ts) => SortKey::Instant(ts.naive_utc()),
            Value::Time(t) => SortKey::Time(*t),
            Value::Text(s) => SortKey::Text(TextKey::new(s)),
            Value::Uuid(u) => SortKey::Text(TextKey::new(&u.to_string())),
            Value::Json(j) => SortKey::Text(TextKey::new(&j.to_string())),
            Value::Other { text, .. } => SortKey::Text(TextKey::new(text)),
            Value::Bytes(b) => SortKey::Bytes(b.clone()),
            Value::Array(_) => SortKey::Array(TextKey::new(&value.to_display_string())),
        }
    }
}

/// How `a` and `b` sort ascending.
pub fn compare(a: &Value, b: &Value) -> Ordering {
    SortKey::of(a).cmp(&SortKey::of(b))
}

/// The order of `rows` sorted by `sorts` (column index, descending), as
/// indexes into `rows`. Stable: rows that compare equal keep their order.
/// Columns out of range are ignored.
pub fn sort_order(rows: &[Vec<Value>], sorts: &[(usize, bool)]) -> Vec<usize> {
    let width = rows.first().map_or(0, Vec::len);
    let sorts: Vec<(usize, bool)> = sorts.iter().copied().filter(|(c, _)| *c < width).collect();
    let mut order: Vec<usize> = (0..rows.len()).collect();
    if sorts.is_empty() {
        return order;
    }
    // Keys are computed once per row, not per comparison.
    let keys: Vec<Vec<SortKey>> = rows
        .iter()
        .map(|row| {
            sorts
                .iter()
                .map(|(c, _)| row.get(*c).map_or(SortKey::Null, SortKey::of))
                .collect()
        })
        .collect();
    order.sort_by(|&a, &b| {
        for (i, (_, desc)) in sorts.iter().enumerate() {
            let ord = keys[a][i].cmp(&keys[b][i]);
            let ord = if *desc { ord.reverse() } else { ord };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    });
    order
}

/// A number: exact (integers, decimals) or floating point.
#[derive(Debug, Clone)]
pub enum Number {
    Exact(Decimal),
    Float(f64),
}

impl Number {
    /// From decimal text; text that is not a plain decimal (`NaN`,
    /// `Infinity`) is read as a float.
    fn exact(text: &str) -> Number {
        Decimal::parse(text).map_or_else(
            || Number::Float(text.trim().parse().unwrap_or(f64::NAN)),
            Number::Exact,
        )
    }

    fn as_f64(&self) -> f64 {
        match self {
            Number::Exact(d) => d.to_f64(),
            Number::Float(f) => *f,
        }
    }
}

impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Number::Exact(a), Number::Exact(b)) => a.cmp(b),
            _ => self.as_f64().total_cmp(&other.as_f64()),
        }
    }
}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Number {}

/// A decimal number as digits, compared exactly (`1.50` = `1.5`, `-0` = `0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decimal {
    negative: bool,
    /// Without leading zeros.
    int: String,
    /// Without trailing zeros.
    frac: String,
}

impl Decimal {
    fn parse(text: &str) -> Option<Decimal> {
        let text = text.trim();
        let (negative, digits) = match text.as_bytes().first()? {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
        if (int.is_empty() && frac.is_empty())
            || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let int = int.trim_start_matches('0').to_owned();
        let frac = frac.trim_end_matches('0').to_owned();
        let zero = int.is_empty() && frac.is_empty();
        Some(Decimal {
            negative: negative && !zero,
            int,
            frac,
        })
    }

    fn to_f64(&self) -> f64 {
        let text = format!(
            "{}{}.{}",
            if self.negative { "-" } else { "" },
            if self.int.is_empty() { "0" } else { &self.int },
            if self.frac.is_empty() {
                "0"
            } else {
                &self.frac
            }
        );
        text.parse().unwrap_or(f64::NAN)
    }

    fn cmp_magnitude(&self, other: &Self) -> Ordering {
        self.int
            .len()
            .cmp(&other.int.len())
            .then_with(|| self.int.cmp(&other.int))
            .then_with(|| self.frac.cmp(&other.frac))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => self.cmp_magnitude(other),
            (true, true) => other.cmp_magnitude(self),
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Text collated in three levels: letters ignoring case and accents (`đ`
/// as its own letter after `d`, as in Vietnamese), then the accents, then
/// the exact text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextKey {
    letters: Vec<u32>,
    accents: Vec<char>,
    text: String,
}

impl TextKey {
    pub fn new(text: &str) -> TextKey {
        let mut letters = Vec::with_capacity(text.len());
        let mut accents = Vec::new();
        for c in text.nfd() {
            if is_combining_mark(c) {
                accents.push(c);
                continue;
            }
            for lower in c.to_lowercase() {
                // Weights leave room for đ right after d.
                let weight = match lower {
                    'đ' => u32::from('d') * 2 + 1,
                    other => u32::from(other) * 2,
                };
                letters.push(weight);
            }
            accents.push(' ');
        }
        TextKey {
            letters,
            accents,
            text: text.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, NaiveDate, TimeZone};

    fn sorted(values: Vec<Value>) -> Vec<Value> {
        let rows: Vec<Vec<Value>> = values.into_iter().map(|v| vec![v]).collect();
        sort_order(&rows, &[(0, false)])
            .into_iter()
            .map(|i| rows[i][0].clone())
            .collect()
    }

    fn texts(values: &[&str]) -> Vec<Value> {
        values
            .iter()
            .map(|s| Value::Text((*s).to_owned()))
            .collect()
    }

    #[test]
    fn numbers_compare_numerically_not_as_text() {
        let values = vec![
            Value::Int(10),
            Value::Int(9),
            Value::Float(9.5),
            Value::UInt(100),
            Value::Int(-3),
        ];
        assert_eq!(
            sorted(values),
            vec![
                Value::Int(-3),
                Value::Int(9),
                Value::Float(9.5),
                Value::Int(10),
                Value::UInt(100)
            ]
        );
        // Numbers before text in a mixed column.
        assert_eq!(
            compare(&Value::Int(1000), &Value::Text("1".into())),
            Ordering::Less
        );
    }

    #[test]
    fn decimals_compare_exactly() {
        let d = |s: &str| Value::Decimal(s.to_owned());
        assert_eq!(compare(&d("1.50"), &d("1.5")), Ordering::Equal);
        assert_eq!(compare(&d("-0.00"), &d("0")), Ordering::Equal);
        assert_eq!(compare(&d("10.0"), &d("9.99")), Ordering::Greater);
        assert_eq!(compare(&d("-10"), &d("-9.5")), Ordering::Less);
        // Beyond f64 precision.
        assert_eq!(
            compare(
                &d("12345678901234567890.000000000000000001"),
                &d("12345678901234567890")
            ),
            Ordering::Greater
        );
        assert_eq!(
            compare(
                &d("12345678901234567891"),
                &Value::UInt(12345678901234567890)
            ),
            Ordering::Greater
        );
        assert_eq!(compare(&d("2.5"), &Value::Int(2)), Ordering::Greater);
        assert_eq!(compare(&d("NaN"), &Value::Int(i64::MAX)), Ordering::Greater);
    }

    #[test]
    fn nulls_last_ascending_first_descending() {
        let rows = vec![vec![Value::Int(2)], vec![Value::Null], vec![Value::Int(1)]];
        assert_eq!(sort_order(&rows, &[(0, false)]), vec![2, 0, 1]);
        assert_eq!(sort_order(&rows, &[(0, true)]), vec![1, 0, 2]);
    }

    #[test]
    fn dates_and_times_chronologically() {
        let date = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let tz = FixedOffset::east_opt(7 * 3600).unwrap();
        let values = vec![
            Value::Date(date(2026, 11, 28)),
            Value::DateTime(date(2026, 1, 2).and_hms_opt(3, 4, 5).unwrap()),
            Value::Date(date(2025, 12, 31)),
        ];
        assert_eq!(
            sorted(values),
            vec![
                Value::Date(date(2025, 12, 31)),
                Value::DateTime(date(2026, 1, 2).and_hms_opt(3, 4, 5).unwrap()),
                Value::Date(date(2026, 11, 28)),
            ]
        );
        // Timestamps at their instant: 08:00+07:00 is before 02:00 UTC.
        let a = Value::Timestamp(tz.with_ymd_and_hms(2026, 1, 1, 8, 0, 0).unwrap());
        let b = Value::Timestamp(
            FixedOffset::east_opt(0)
                .unwrap()
                .with_ymd_and_hms(2026, 1, 1, 2, 0, 0)
                .unwrap(),
        );
        assert_eq!(compare(&a, &b), Ordering::Less);
        let t = |h, m| Value::Time(chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap());
        assert_eq!(compare(&t(9, 30), &t(10, 0)), Ordering::Less);
    }

    #[test]
    fn text_ignores_case_then_accents() {
        assert_eq!(
            sorted(texts(&["banana", "Apple", "cherry", "apple"])),
            texts(&["Apple", "apple", "banana", "cherry"])
        );
        // Accents only break ties; đ is its own letter after d.
        assert_eq!(
            sorted(texts(&[
                "Đà Nẵng",
                "Dương",
                "an",
                "Ăn",
                "Bình",
                "binh",
                "Cần Thơ",
                "Hà Nội",
                "hà"
            ])),
            texts(&[
                "an",
                "Ăn",
                "binh",
                "Bình",
                "Cần Thơ",
                "Dương",
                "Đà Nẵng",
                "hà",
                "Hà Nội"
            ])
        );
        // Same letters: unaccented first, then by case.
        assert_eq!(
            compare(&Value::Text("ÉCOLE".into()), &Value::Text("ecole".into())),
            Ordering::Greater
        );
        assert_eq!(
            compare(&Value::Text("Ecole".into()), &Value::Text("ecole".into())),
            Ordering::Less
        );
        assert_eq!(
            compare(&Value::Text("ecole".into()), &Value::Text("école".into())),
            Ordering::Less
        );
    }

    #[test]
    fn multi_column_and_stable() {
        let rows = vec![
            vec![Value::Text("b".into()), Value::Int(1)],
            vec![Value::Text("a".into()), Value::Int(2)],
            vec![Value::Text("b".into()), Value::Int(0)],
            vec![Value::Text("a".into()), Value::Int(2)],
        ];
        assert_eq!(
            sort_order(&rows, &[(0, false), (1, true)]),
            vec![1, 3, 0, 2]
        );
        // Out-of-range columns are ignored; no sort keeps the order.
        assert_eq!(sort_order(&rows, &[(9, false)]), vec![0, 1, 2, 3]);
    }
}
