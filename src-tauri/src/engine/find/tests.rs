//! Find in buffered results, against `FakeDriver`.

use super::*;
use crate::engine::ResultSort;
use crate::engine::run::tests::{H, col, completed, harness_with, rows_view};
use nc_core::{Environment, NcError, TableRef, codes};
use nc_testkit::FakeDriver;

/// A run of `SELECT * FROM t` over these rows (columns `c0`, `c1`, ..).
async fn result_of(rows: Vec<Vec<Value>>) -> (H, ResultId) {
    let width = rows.first().map_or(1, Vec::len);
    let cols = (0..width)
        .map(|i| col(&format!("c{i}"), i as u32 + 1, i == 0))
        .collect();
    let table = TableRef {
        database: "shop".into(),
        schema: None,
        name: "t".into(),
    };
    let h = harness_with(FakeDriver::new().with_table(table, cols, rows), None);
    let sid = h.session(Environment::Dev, false).await;
    let view = completed(h.run(sid, "SELECT * FROM t").await).remove(0);
    let id = rows_view(&view).0;
    (h, id)
}

fn part(result_id: ResultId, generation: u64) -> FindPart {
    FindPart {
        result_id,
        generation,
    }
}

fn query(text: &str) -> FindQuery {
    FindQuery {
        text: text.into(),
        match_case: false,
        column: None,
    }
}

async fn find(h: &H, id: ResultId, q: FindQuery) -> Vec<(u64, u32)> {
    let found = h
        .engine
        .find_in_results(vec![part(id, 0)], q)
        .await
        .unwrap();
    assert!(!found.capped);
    found.matches.iter().map(|m| (m.row, m.col)).collect()
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

fn vietnamese() -> Vec<Vec<Value>> {
    vec![
        vec![Value::Int(1), text("Đà Nẵng")],
        vec![Value::Int(2), text("đà lạt")],
        vec![Value::Int(3), text("ĐÀ")],
        vec![Value::Int(4), text("Hà Nội")],
        vec![Value::Int(5), Value::Null],
    ]
}

#[tokio::test]
async fn ignores_case_by_default_with_unicode_lower_case() {
    let (h, id) = result_of(vietnamese()).await;
    // "Đ"/"đ" and accented capitals fold like ASCII letters.
    assert_eq!(find(&h, id, query("đà")).await, [(0, 1), (1, 1), (2, 1)]);
    assert_eq!(find(&h, id, query("NẴNG")).await, [(0, 1)]);
    assert_eq!(find(&h, id, query("nỘi")).await, [(3, 1)]);
    assert_eq!(find(&h, id, query("xyz")).await, []);
}

#[tokio::test]
async fn match_case_compares_exactly() {
    let (h, id) = result_of(vietnamese()).await;
    let exact = |t: &str| FindQuery {
        match_case: true,
        ..query(t)
    };
    assert_eq!(find(&h, id, exact("Đà")).await, [(0, 1)]);
    assert_eq!(find(&h, id, exact("ĐÀ")).await, [(2, 1)]);
    assert_eq!(find(&h, id, exact("đà")).await, [(1, 1)]);
}

#[tokio::test]
async fn a_column_scope_searches_only_that_column() {
    let (h, id) = result_of(vec![
        vec![text("an"), text("ban")],
        vec![text("x"), text("an")],
    ])
    .await;
    assert_eq!(find(&h, id, query("an")).await, [(0, 0), (0, 1), (1, 1)]);
    let in_col = |c: u32| FindQuery {
        column: Some(c),
        ..query("an")
    };
    assert_eq!(find(&h, id, in_col(1)).await, [(0, 1), (1, 1)]);
    assert_eq!(find(&h, id, in_col(0)).await, [(0, 0)]);
    // A column the result does not have: nothing.
    assert_eq!(find(&h, id, in_col(7)).await, []);
}

#[tokio::test]
async fn null_never_matches_and_empty_text_finds_nothing() {
    let (h, id) = result_of(vec![
        vec![Value::Int(1), Value::Null],
        vec![Value::Int(2), text("null value")],
    ])
    .await;
    assert_eq!(find(&h, id, query("NULL")).await, [(1, 1)]);
    assert_eq!(find(&h, id, query("nu")).await, [(1, 1)]);
    assert_eq!(find(&h, id, query("")).await, []);
}

#[tokio::test]
async fn values_match_their_displayed_text() {
    let date = chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
    let (h, id) = result_of(vec![vec![
        Value::Int(1234),
        Value::Decimal("12.3400".into()),
        Value::Float(1.5),
        Value::Bool(true),
        Value::Bytes(vec![0xde, 0xad, 0x01]),
        Value::Date(date),
        Value::DateTime(date.and_hms_opt(2, 16, 50).unwrap()),
        Value::Json(serde_json::json!({"greeting": "Xin chào"})),
        Value::Uuid(uuid::Uuid::nil()),
    ]])
    .await;
    let at = |found: Vec<(u64, u32)>| found.into_iter().map(|(_, c)| c).collect::<Vec<_>>();
    assert_eq!(at(find(&h, id, query("23")).await), [0]);
    assert_eq!(at(find(&h, id, query("3400")).await), [1]);
    assert_eq!(at(find(&h, id, query("1.5")).await), [2]);
    assert_eq!(at(find(&h, id, query("TRU")).await), [3]);
    // Bytes as their hex display, `0x` included.
    assert_eq!(at(find(&h, id, query("0xDEAD")).await), [4]);
    assert_eq!(at(find(&h, id, query("ad01")).await), [4]);
    assert_eq!(at(find(&h, id, query("2026-11-28")).await), [5, 6]);
    assert_eq!(at(find(&h, id, query("T02:16")).await), [6]);
    assert_eq!(at(find(&h, id, query("\"greeting\":\"xin")).await), [7]);
    assert_eq!(at(find(&h, id, query("00000000-0000-0000")).await), [8]);
}

#[tokio::test]
async fn floats_match_the_text_the_grid_shows() {
    let (h, id) = result_of(vec![vec![
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
        Value::Float(f64::NAN),
        Value::Float(1e21),
        Value::Float(1e-7),
        Value::Float(-0.0),
    ]])
    .await;
    let at = |found: Vec<(u64, u32)>| found.into_iter().map(|(_, c)| c).collect::<Vec<_>>();
    assert_eq!(at(find(&h, id, query("infinity")).await), [0, 1]);
    assert_eq!(at(find(&h, id, query("-Inf")).await), [1]);
    assert_eq!(at(find(&h, id, query("nan")).await), [2]);
    assert_eq!(at(find(&h, id, query("1e+21")).await), [3]);
    assert_eq!(at(find(&h, id, query("e-7")).await), [4]);
    // -0 shows as 0, not -0.
    assert!(at(find(&h, id, query("-0")).await).is_empty());
    assert_eq!(at(find(&h, id, query("0")).await), [5]);
    assert_eq!(at(find(&h, id, query("inf")).await), [0, 1]);
}

#[tokio::test]
async fn searches_full_values_beyond_the_grid_preview() {
    let long = format!("{}needle", "x".repeat(70_000));
    let (h, id) = result_of(vec![vec![Value::Int(1), Value::Text(long)]]).await;
    assert_eq!(find(&h, id, query("NEEDLE")).await, [(0, 1)]);
}

#[tokio::test]
async fn stops_at_the_cap() {
    let rows: Vec<Vec<Value>> = (0..(MAX_FIND_MATCHES as i64 + 5))
        .map(|i| vec![Value::Int(i), text("hit")])
        .collect();
    let (h, id) = result_of(rows).await;
    let found = h
        .engine
        .find_in_results(vec![part(id, 0)], query("hit"))
        .await
        .unwrap();
    assert!(found.capped);
    assert_eq!(found.matches.len(), MAX_FIND_MATCHES);
    assert_eq!(
        found.matches.last().unwrap().row,
        MAX_FIND_MATCHES as u64 - 1
    );

    // Exactly as many matches as the cap: not capped.
    let view = h.engine.results.get(id).unwrap();
    let three = find_matches(std::slice::from_ref(&view), &query("hit"), 3);
    assert_eq!((three.matches.len(), three.capped), (3, true));
    let (h2, id2) = result_of(vec![
        vec![Value::Int(1), text("hit")],
        vec![Value::Int(2), text("hit")],
    ])
    .await;
    let view = h2.engine.results.get(id2).unwrap();
    let two = find_matches(std::slice::from_ref(&view), &query("hit"), 2);
    assert_eq!((two.matches.len(), two.capped), (2, false));
}

#[tokio::test]
async fn rows_are_positions_in_the_sorted_order_and_a_stale_order_is_refused() {
    let (h, id) = result_of(vec![
        vec![Value::Int(1), text("an")],
        vec![Value::Int(2), text("bình")],
        vec![Value::Int(3), text("an")],
    ])
    .await;
    assert_eq!(find(&h, id, query("an")).await, [(0, 1), (2, 1)]);
    let sorted = h
        .engine
        .sort_result(
            id,
            vec![ResultSort {
                column: 0,
                desc: true,
            }],
        )
        .await
        .unwrap();
    // Display order is now 3, 2, 1.
    let found = h
        .engine
        .find_in_results(vec![part(id, sorted.generation)], query("an"))
        .await
        .unwrap();
    let rows: Vec<u64> = found.matches.iter().map(|m| m.row).collect();
    assert_eq!(rows, [0, 2]);
    let found = h
        .engine
        .find_in_results(vec![part(id, sorted.generation)], query("bình"))
        .await
        .unwrap();
    assert_eq!(found.matches, [FindMatch { row: 1, col: 1 }]);

    // The order the caller shows is no longer the result's: refused.
    let err: NcError = h
        .engine
        .find_in_results(vec![part(id, 0)], query("an"))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_RESULT_REORDERED);
    let err = h
        .engine
        .find_in_results(vec![part(ResultId::new(), 0)], query("an"))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_RESULT_NOT_FOUND);
}

#[tokio::test]
async fn rows_of_several_parts_follow_each_other() {
    let (h, id) = result_of(vec![
        vec![Value::Int(1), text("an")],
        vec![Value::Int(2), text("x")],
    ])
    .await;
    // The same result twice, as the table tab passes its loaded pages.
    let found = h
        .engine
        .find_in_results(vec![part(id, 0), part(id, 0)], query("an"))
        .await
        .unwrap();
    let rows: Vec<u64> = found.matches.iter().map(|m| m.row).collect();
    assert_eq!(rows, [0, 2]);
}
