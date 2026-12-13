//! Ordering of [`Value`]s for sorting a buffered result.
//!
//! Type-aware: numbers numerically (integers and decimals exactly, floats by
//! value), dates and timestamps chronologically, times of day in order, text
//! by a case- and accent-insensitive collation. `NULL` is greater than
//! everything: last when ascending, first when descending (the order is
//! simply reversed). Values of different kinds (rare within one column)
//! order by kind: booleans, numbers, dates, times, text, binary, arrays.
//!
//! A sort keeps one small key per value ([`SortKey`]): for text only its
//! first [`PREFIX_LETTERS`] letters, for binary nothing. Values that tie on
//! their keys are then compared in full from the values themselves, so the
//! memory a sort takes grows with the rows, not with the size of the text.

use crate::value::Value;
use chrono::NaiveDateTime;
use std::borrow::Cow;
use std::cmp::Ordering;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Letters of a text its [`SortKey`] holds (case- and accent-folded).
pub const PREFIX_LETTERS: usize = 64;

/// A value reduced to what it sorts by, as far as a small key can tell.
/// Variants are in kind order. Two keys that are equal may still be
/// different values: [`compare`] then compares the values in full.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SortKey {
    Bool(bool),
    Number(Number),
    /// Dates, date-times and timestamps (timestamps at their UTC instant).
    Instant(NaiveDateTime),
    Time(chrono::NaiveTime),
    /// The first [`PREFIX_LETTERS`] collation letters of the text.
    Text(Box<[u32]>),
    /// Binary values compare their bytes in place.
    Bytes,
    /// The first letters of the array's display text.
    Array(Box<[u32]>),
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
            Value::Text(_) | Value::Uuid(_) | Value::Json(_) | Value::Other { .. } => {
                SortKey::Text(prefix(&text_of(value)))
            }
            Value::Bytes(_) => SortKey::Bytes,
            Value::Array(_) => SortKey::Array(prefix(&text_of(value))),
        }
    }

    /// Heap memory the key holds (bytes).
    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        match self {
            SortKey::Text(p) | SortKey::Array(p) => p.len() * 4,
            SortKey::Number(Number::Exact(d)) => d.int.capacity() + d.frac.capacity(),
            _ => 0,
        }
    }
}

/// How `a` and `b` sort ascending.
pub fn compare(a: &Value, b: &Value) -> Ordering {
    compare_keyed(&SortKey::of(a), a, &SortKey::of(b), b)
}

/// How `a` and `b` (whose keys are `ka`, `kb`) sort ascending: by the keys,
/// then, on a tie, by the values in full.
fn compare_keyed(ka: &SortKey, a: &Value, kb: &SortKey, b: &Value) -> Ordering {
    ka.cmp(kb).then_with(|| match ka {
        // Equal prefixes: the texts may still differ further on.
        SortKey::Text(_) | SortKey::Array(_) => compare_text(&text_of(a), &text_of(b)),
        SortKey::Bytes => match (a, b) {
            (Value::Bytes(x), Value::Bytes(y)) => x.cmp(y),
            _ => Ordering::Equal,
        },
        _ => Ordering::Equal,
    })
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
    let cell = |row: usize, col: usize| rows[row].get(col).unwrap_or(&Value::Null);
    order.sort_by(|&a, &b| {
        for (i, (col, desc)) in sorts.iter().enumerate() {
            let ord = compare_keyed(&keys[a][i], cell(a, *col), &keys[b][i], cell(b, *col));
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
}

/// A total order over every number: finite ones by value (exact against
/// exact, a float by its decimal value; `-0` = `0`), infinities beyond every
/// finite number (decimals too large for a float included), `NaN` after
/// everything (a negative `NaN` before everything).
impl Ord for Number {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Number::Exact(a), Number::Exact(b)) => a.cmp(b),
            (Number::Float(a), Number::Float(b)) => {
                a.partial_cmp(b).unwrap_or_else(|| a.total_cmp(b))
            }
            (Number::Exact(a), Number::Float(b)) => compare_exact_float(a, *b),
            (Number::Float(a), Number::Exact(b)) => compare_exact_float(b, *a).reverse(),
        }
    }
}

/// How the exact number `d` compares with the float `f`.
fn compare_exact_float(d: &Decimal, f: f64) -> Ordering {
    if f.is_nan() {
        return if f.is_sign_negative() {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if f.is_infinite() {
        return if f > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    // A finite float prints as a plain decimal (no exponent): its exact
    // shortest form, which orders floats as their values do.
    Decimal::parse(&f.to_string()).map_or(Ordering::Equal, |f| d.cmp(&f))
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

/// The text a value sorts by (text-like values and arrays), borrowed when
/// the value holds it.
fn text_of(value: &Value) -> Cow<'_, str> {
    match value {
        Value::Text(s) | Value::Other { text: s, .. } => Cow::Borrowed(s),
        Value::Uuid(u) => Cow::Owned(u.to_string()),
        Value::Json(j) => Cow::Owned(j.to_string()),
        other => Cow::Owned(other.to_display_string()),
    }
}

/// The collation letters of `text`: case- and accent-folded, weighted so
/// `đ` is its own letter right after `d` (as in Vietnamese).
fn letters(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'đ' => u32::from('d') * 2 + 1,
            other => u32::from(other) * 2,
        })
}

/// The accents of `text`: its combining marks in place, a space for every
/// other character.
fn accents(text: &str) -> impl Iterator<Item = char> + '_ {
    text.nfd()
        .map(|c| if is_combining_mark(c) { c } else { ' ' })
}

/// The first [`PREFIX_LETTERS`] letters of `text`. Two prefixes that differ
/// order their texts already (a shorter one holds its whole text).
fn prefix(text: &str) -> Box<[u32]> {
    letters(text).take(PREFIX_LETTERS).collect()
}

/// Text collated in three levels: letters ignoring case and accents, then
/// the accents, then the exact text. Streams both texts: nothing is copied.
fn compare_text(a: &str, b: &str) -> Ordering {
    letters(a)
        .cmp(letters(b))
        .then_with(|| accents(a).cmp(accents(b)))
        .then_with(|| a.cmp(b))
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

    #[test]
    fn keys_hold_a_bounded_prefix_not_a_copy_of_the_text() {
        // A sort keeps one key per row: for big text, JSON or binary cells
        // it must not hold (a multiple of) the value itself.
        let long = "Đà Nẵng é ".repeat(100_000);
        for value in [
            Value::Text(long.clone()),
            Value::Json(serde_json::json!({ "k": long })),
            Value::Other {
                type_name: "money".into(),
                text: long.clone(),
            },
            Value::Array(vec![Value::Text(long.clone())]),
            Value::Bytes(vec![7; 1_000_000]),
        ] {
            let key = SortKey::of(&value);
            assert!(key.heap_bytes() <= 512, "{} bytes", key.heap_bytes());
        }
    }

    #[test]
    fn long_texts_that_share_a_prefix_still_sort_in_full() {
        let base = "x".repeat(10_000);
        let rows: Vec<Vec<Value>> = ["b", "A", "é", "a", "e", "đ", "d"]
            .iter()
            .map(|tail| vec![Value::Text(format!("{base}{tail}"))])
            .collect();
        let order: Vec<&str> = sort_order(&rows, &[(0, false)])
            .into_iter()
            .map(|i| match &rows[i][0] {
                Value::Text(t) => &t[base.len()..],
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(order, vec!["A", "a", "b", "d", "đ", "e", "é"]);
        // Binary: by bytes, past any common prefix.
        let bytes = |tail: u8| {
            let mut b = vec![0u8; 5_000];
            b.push(tail);
            Value::Bytes(b)
        };
        assert_eq!(compare(&bytes(2), &bytes(1)), Ordering::Greater);
        assert_eq!(compare(&bytes(1), &bytes(1)), Ordering::Equal);
        // JSON past the prefix too.
        let json = |n: i64| Value::Json(serde_json::json!({ "pad": base, "n": n }));
        assert_eq!(compare(&json(1), &json(2)), Ordering::Less);
    }

    #[test]
    fn numbers_beyond_f64_and_infinities_are_a_total_order() {
        let d = |s: &str| Value::Decimal(s.to_owned());
        let huge = format!("1{}", "0".repeat(400));
        let huger = format!("2{}", "0".repeat(400));
        // Postgres numeric holds both Infinity and values beyond f64.
        let values = vec![
            Value::Float(f64::INFINITY),
            d(&huger),
            d("Infinity"),
            d(&format!("-{huge}")),
            d(&huge),
            Value::Float(-0.0),
            d("-Infinity"),
            Value::Int(0),
            Value::Float(1e300),
            Value::Float(f64::NAN),
            d("0.1"),
            Value::Float(0.1),
        ];
        for a in &values {
            for b in &values {
                assert_eq!(compare(a, b), compare(b, a).reverse(), "{a:?} vs {b:?}");
                for c in &values {
                    if compare(a, b) != Ordering::Greater && compare(b, c) != Ordering::Greater {
                        assert_ne!(compare(a, c), Ordering::Greater, "{a:?} <= {b:?} <= {c:?}");
                    }
                }
            }
        }
        assert_eq!(
            compare(&d(&huge), &Value::Float(f64::INFINITY)),
            Ordering::Less
        );
        assert_eq!(compare(&d(&huge), &d(&huger)), Ordering::Less);
        assert_eq!(compare(&d(&huge), &Value::Float(1e300)), Ordering::Greater);
        assert_eq!(
            compare(&d(&format!("-{huge}")), &d("-Infinity")),
            Ordering::Greater
        );
        assert_eq!(
            compare(&Value::Float(-0.0), &Value::Int(0)),
            Ordering::Equal
        );
        assert_eq!(compare(&d("0.1"), &Value::Float(0.1)), Ordering::Equal);
        assert_eq!(
            compare(&Value::Float(f64::NAN), &Value::Float(f64::INFINITY)),
            Ordering::Greater
        );
        // The sort itself finishes (a non-total order may panic in `sort_by`).
        let rows: Vec<Vec<Value>> = values.iter().cloned().map(|v| vec![v]).collect();
        let order = sort_order(&rows, &[(0, false)]);
        assert_eq!(rows[order[0]][0], d("-Infinity"));
        assert!(matches!(rows[*order.last().unwrap()][0], Value::Float(f) if f.is_nan()));
    }
}
