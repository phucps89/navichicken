//! Table pages, grid edits and export, against `FakeDriver`.

use super::*;
use crate::engine::run::tests::{
    H, col, completed, config, harness, harness_with, rows_view, user_cols, user_rows, users,
};
use crate::engine::{ConfirmReasonView, StatementResultView};
use nc_core::{ConnectionConfig, DataSourceKind, Environment, FilterOp, SortSpec, Value};
use nc_testkit::{FakeDriver, TxEvent};

fn kv(column: &str, value: Value) -> (String, Value) {
    (column.to_owned(), value)
}

fn page(offset: u64, limit: u32) -> PageRequest {
    PageRequest {
        offset,
        limit,
        sort: Vec::new(),
        filters: Vec::new(),
        raw_where: None,
    }
}

/// Saves and opens a MySQL connection with these settings.
async fn open(h: &H, environment: Environment, read_only: bool) -> ConnectionConfig {
    let cfg = config(DataSourceKind::MySql, environment, read_only);
    h.open(&cfg).await;
    cfg
}

fn three_edits() -> Vec<RowEdit> {
    vec![
        RowEdit::Update {
            key: vec![kv("id", Value::Int(1))],
            changes: vec![kv("name", Value::Text("Bé Na".into()))],
        },
        RowEdit::Delete {
            key: vec![kv("id", Value::Int(2))],
        },
        RowEdit::Insert {
            values: vec![kv("name", Value::Text("new".into()))],
        },
    ]
}

/// The statements that reached the fake that are not reads.
fn writes(h: &H) -> Vec<String> {
    h.fake
        .executed()
        .into_iter()
        .filter(|s| !s.starts_with("SELECT"))
        .collect()
}

#[tokio::test]
async fn apply_edits_commits_on_success() {
    let h = harness();
    let cfg = open(&h, Environment::Dev, false).await;
    h.fake.write_result(1, None);
    let out = h
        .engine
        .apply_edits(cfg.id, &users(), &three_edits(), false, None)
        .await
        .unwrap();
    assert_eq!(out, ApplyOutcome::Applied { statements: 3 });
    assert_eq!(
        writes(&h),
        [
            "UPDATE `shop`.`users` SET `name` = 'Bé Na' WHERE `id` = 1",
            "DELETE FROM `shop`.`users` WHERE `id` = 2",
            "INSERT INTO `shop`.`users` (`name`) VALUES ('new')",
        ]
    );
    assert_eq!(h.fake.transactions(), [TxEvent::Begin, TxEvent::Commit]);
    // A fresh session with the connection's read-only setting.
    let opened = h.fake.sessions_opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].database.as_deref(), Some("shop"));
    assert!(!opened[0].read_only);
    // The preview shows exactly what runs.
    let preview = h
        .engine
        .preview_edits(cfg.id, &users(), &three_edits(), false)
        .await
        .unwrap();
    assert_eq!(preview, writes(&h));
}

#[tokio::test]
async fn apply_edits_rolls_back_on_affected_mismatch() {
    let h = harness();
    let cfg = open(&h, Environment::Dev, false).await;
    // The first UPDATE matches one row, the DELETE none.
    h.fake.queue_affected(&[1, 0]);
    let err = h
        .engine
        .apply_edits(cfg.id, &users(), &three_edits(), false, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH);
    assert_eq!(err.params["statement"], "2");
    assert_eq!(err.params["expected"], "1");
    assert_eq!(err.params["actual"], "0");
    assert_eq!(h.fake.transactions(), [TxEvent::Begin, TxEvent::Rollback]);
    // The INSERT after it never ran.
    assert_eq!(writes(&h).len(), 2);
}

#[tokio::test]
async fn apply_edits_needs_confirmation_on_prod() {
    let h = harness();
    let cfg = open(&h, Environment::Prod, false).await;
    h.fake.write_result(1, None);
    let edits = three_edits();
    let token = match h
        .engine
        .apply_edits(cfg.id, &users(), &edits, false, None)
        .await
        .unwrap()
    {
        ApplyOutcome::NeedsConfirmation { token, items } => {
            assert_eq!(items.len(), 3);
            assert!(
                items
                    .iter()
                    .all(|i| i.reason == ConfirmReasonView::ProdWrite)
            );
            assert_eq!(
                items[1].sql_preview,
                "DELETE FROM `shop`.`users` WHERE `id` = 2"
            );
            token
        }
        other => panic!("expected NeedsConfirmation, got {other:?}"),
    };
    assert!(writes(&h).is_empty(), "nothing runs before confirming");
    assert!(h.fake.transactions().is_empty());

    // A token for other edits does not confirm these.
    let other = vec![RowEdit::Delete {
        key: vec![kv("id", Value::Int(3))],
    }];
    let out = h
        .engine
        .apply_edits(cfg.id, &users(), &other, false, Some(token.clone()))
        .await
        .unwrap();
    assert!(matches!(out, ApplyOutcome::NeedsConfirmation { .. }));
    assert!(writes(&h).is_empty());

    // The token is single-use: that call took it, so ask again.
    let token = match h
        .engine
        .apply_edits(cfg.id, &users(), &edits, false, None)
        .await
        .unwrap()
    {
        ApplyOutcome::NeedsConfirmation { token, .. } => token,
        other => panic!("expected NeedsConfirmation, got {other:?}"),
    };
    let out = h
        .engine
        .apply_edits(cfg.id, &users(), &edits, false, Some(token.clone()))
        .await
        .unwrap();
    assert_eq!(out, ApplyOutcome::Applied { statements: 3 });
    assert_eq!(writes(&h).len(), 3);
    let again = h
        .engine
        .apply_edits(cfg.id, &users(), &edits, false, Some(token))
        .await
        .unwrap();
    assert!(matches!(again, ApplyOutcome::NeedsConfirmation { .. }));
    assert_eq!(writes(&h).len(), 3);
}

#[tokio::test]
async fn apply_edits_blocked_when_read_only() {
    let h = harness();
    let cfg = open(&h, Environment::Dev, true).await;
    let out = h
        .engine
        .apply_edits(cfg.id, &users(), &three_edits(), false, None)
        .await
        .unwrap();
    assert_eq!(
        out,
        ApplyOutcome::Blocked {
            code: codes::SAFETY_READ_ONLY_BLOCKED.into()
        }
    );
    assert!(writes(&h).is_empty());
    assert!(h.fake.transactions().is_empty());
}

#[tokio::test]
async fn apply_edits_refuses_a_key_that_is_not_the_tables() {
    let h = harness();
    let cfg = open(&h, Environment::Dev, false).await;
    let edits = [RowEdit::Update {
        key: vec![kv("name", Value::Text("user 1".into()))],
        changes: vec![kv("email", Value::Text("x".into()))],
    }];
    for err in [
        h.engine
            .apply_edits(cfg.id, &users(), &edits, false, None)
            .await
            .unwrap_err(),
        h.engine
            .preview_edits(cfg.id, &users(), &edits, false)
            .await
            .unwrap_err(),
    ] {
        assert_eq!(err.code, codes::EDIT_MISSING_KEY);
    }
    assert!(writes(&h).is_empty());
}

#[tokio::test]
async fn open_table_page_has_more_uses_limit_plus_one() {
    let rows: Vec<Vec<Value>> = (1..=5)
        .map(|i| vec![Value::Int(i), Value::Text(format!("user {i}")), Value::Null])
        .collect();
    let h = harness_with(
        FakeDriver::new().with_table(users(), user_cols(), rows),
        None,
    );
    let cfg = open(&h, Environment::Dev, false).await;
    let first = h
        .engine
        .open_table_page(cfg.id, &users(), page(0, 2))
        .await
        .unwrap();
    assert_eq!(first.rows.len(), 2);
    assert!(first.has_more);
    assert_eq!(first.rows[0][0], IpcValue::Int(1));
    assert_eq!(first.keys.primary, ["id"]);
    assert_eq!(first.key_columns, ["id"]);
    assert_eq!(first.read_only_reason, None);
    assert_eq!(first.columns.len(), 3);
    // Pages are ordered by the primary key unless a sort is given.
    assert_eq!(
        h.fake.executed().last().unwrap(),
        "SELECT * FROM `shop`.`users` ORDER BY `id` ASC LIMIT 3 OFFSET 0"
    );

    let last = h
        .engine
        .open_table_page(cfg.id, &users(), page(4, 2))
        .await
        .unwrap();
    assert_eq!(last.rows.len(), 1);
    assert!(!last.has_more);
    let exact = h
        .engine
        .open_table_page(cfg.id, &users(), page(3, 2))
        .await
        .unwrap();
    assert_eq!(exact.rows.len(), 2);
    assert!(!exact.has_more, "the extra row is only asked for");

    // One data session, kept across pages, read-only on the server even
    // though the connection is writable (it only ever runs reads).
    let opened = h.fake.sessions_opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].database.as_deref(), Some("shop"));
    assert!(opened[0].read_only);

    // A requested sort and filters replace the default order; the key still
    // ends it so rows tying on `name` cannot repeat or vanish across pages.
    let req = PageRequest {
        sort: vec![SortSpec {
            column: "name".into(),
            desc: true,
        }],
        filters: vec![ColumnFilter {
            column: "email".into(),
            op: FilterOp::IsNull,
            value: None,
            values: Vec::new(),
        }],
        raw_where: Some("id > 1".into()),
        ..page(0, 10)
    };
    h.engine
        .open_table_page(cfg.id, &users(), req)
        .await
        .unwrap();
    assert_eq!(
        h.fake.executed().last().unwrap(),
        "SELECT * FROM `shop`.`users` WHERE `email` IS NULL AND (id > 1) \
         ORDER BY `name` DESC, `id` ASC LIMIT 11 OFFSET 0"
    );
}

#[test]
fn key_tie_breaker_appends_missing_key_columns() {
    let spec = |column: &str, desc: bool| SortSpec {
        column: column.into(),
        desc,
    };
    let keys = TableKeys {
        primary: vec!["a".into(), "b".into()],
        unique_not_null: vec![vec!["u".into()]],
    };
    let mut sort = vec![spec("name", true), spec("b", true)];
    add_key_tie_breaker(&mut sort, &keys);
    assert_eq!(
        sort,
        [spec("name", true), spec("b", true), spec("a", false)],
        "a key column already sorted keeps its direction"
    );

    let mut sort = Vec::new();
    add_key_tie_breaker(&mut sort, &keys);
    assert_eq!(sort, [spec("a", false), spec("b", false)]);

    let unique_only = TableKeys {
        primary: Vec::new(),
        unique_not_null: vec![Vec::new(), vec!["u".into()]],
    };
    let mut sort = vec![spec("name", false)];
    add_key_tie_breaker(&mut sort, &unique_only);
    assert_eq!(sort, [spec("name", false), spec("u", false)]);

    let mut sort = vec![spec("name", false)];
    add_key_tie_breaker(&mut sort, &TableKeys::default());
    assert_eq!(sort, [spec("name", false)], "no key: sort as given");
}

#[tokio::test]
async fn open_table_page_refuses_a_where_that_is_not_a_read() {
    let h = harness();
    let cfg = open(&h, Environment::Dev, false).await;
    for raw in [
        "1 = 1; DELETE FROM users",
        "id IN (SELECT 1) FOR UPDATE; DROP TABLE x",
    ] {
        let req = PageRequest {
            raw_where: Some(raw.into()),
            ..page(0, 10)
        };
        let err = h
            .engine
            .open_table_page(cfg.id, &users(), req)
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::DATA_QUERY_NOT_READ, "{raw}");
        let err = h
            .engine
            .count_rows(cfg.id, &users(), &[], Some(raw))
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::DATA_QUERY_NOT_READ, "{raw}");
    }
    assert!(h.fake.executed().iter().all(|s| !s.contains("DELETE")));
}

#[tokio::test]
async fn count_rows_counts_on_the_data_session() {
    let h = harness();
    let cfg = open(&h, Environment::Dev, false).await;
    let n = h
        .engine
        .count_rows(cfg.id, &users(), &[], Some("id > 0"))
        .await
        .unwrap();
    assert_eq!(n, 3);
    assert_eq!(
        h.fake.executed().last().unwrap(),
        "SELECT COUNT(*) FROM `shop`.`users` WHERE (id > 0)"
    );
}

#[tokio::test]
async fn in_filters_apply_to_pages_and_counts_alike() {
    let h = harness();
    let cfg = open(&h, Environment::Dev, false).await;
    let filters = vec![ColumnFilter {
        column: "name".into(),
        op: FilterOp::In,
        value: None,
        values: vec![Value::Text("An".into()), Value::Text("O'Neil".into())],
    }];
    let req = PageRequest {
        filters: filters.clone(),
        ..page(0, 5)
    };
    h.engine
        .open_table_page(cfg.id, &users(), req)
        .await
        .unwrap();
    assert_eq!(
        h.fake.executed().last().unwrap(),
        "SELECT * FROM `shop`.`users` WHERE `name` IN ('An', 'O''Neil') \
         ORDER BY `id` ASC LIMIT 6 OFFSET 0"
    );
    h.engine
        .count_rows(cfg.id, &users(), &filters, None)
        .await
        .unwrap();
    assert_eq!(
        h.fake.executed().last().unwrap(),
        "SELECT COUNT(*) FROM `shop`.`users` WHERE `name` IN ('An', 'O''Neil')"
    );
    // A NOT IN list holding NULL is refused before anything runs.
    let ran = h.fake.executed().len();
    let null_in = [ColumnFilter {
        op: FilterOp::NotIn,
        values: vec![Value::Null],
        ..filters[0].clone()
    }];
    let e = h
        .engine
        .count_rows(cfg.id, &users(), &null_in, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::PAGING_NOT_IN_NULL);
    assert_eq!(h.fake.executed().len(), ran);
}

#[tokio::test]
async fn open_table_page_says_why_it_is_read_only() {
    let notes = TableRef {
        database: "shop".into(),
        schema: None,
        name: "notes".into(),
    };
    let fake = FakeDriver::new()
        .with_table(users(), user_cols(), user_rows())
        .with_table(
            notes.clone(),
            vec![col("body", 1, false)],
            vec![vec![Value::Text("x".into())]],
        );
    let h = harness_with(fake, None);
    let dev = open(&h, Environment::Dev, false).await;
    let ro = open(&h, Environment::Dev, true).await;
    let reason = |p: TablePage| (p.read_only_reason, p.key_columns);
    assert_eq!(
        reason(
            h.engine
                .open_table_page(dev.id, &notes, page(0, 5))
                .await
                .unwrap()
        ),
        (Some(codes::EDIT_MISSING_KEY.to_owned()), vec![])
    );
    assert_eq!(
        reason(
            h.engine
                .open_table_page(ro.id, &users(), page(0, 5))
                .await
                .unwrap()
        ),
        (Some(codes::SAFETY_READ_ONLY_BLOCKED.to_owned()), vec![])
    );

    // Postgres: a table with inheritance children is read-only.
    let parent = TableRef {
        database: "shop".into(),
        schema: Some("public".into()),
        name: "users".into(),
    };
    let fake = FakeDriver::new()
        .with_kind(DataSourceKind::Postgres)
        .with_table(parent.clone(), user_cols(), user_rows())
        .with_inheritance_children(&parent);
    let h = harness_with(fake, None);
    let cfg = config(DataSourceKind::Postgres, Environment::Dev, false);
    h.open(&cfg).await;
    assert_eq!(
        reason(
            h.engine
                .open_table_page(cfg.id, &parent, page(0, 5))
                .await
                .unwrap()
        ),
        (Some(codes::EDIT_INHERITED_TABLE.to_owned()), vec![])
    );
}

#[tokio::test]
async fn fetch_cell_returns_full_value() {
    let big = "Tiếng Việt ".repeat(10_000);
    let fake = FakeDriver::new().with_table(
        users(),
        user_cols(),
        vec![vec![
            Value::Int(1),
            Value::Text(big.clone()),
            Value::Bytes(vec![7; 5000]),
        ]],
    );
    let h = harness_with(fake, None);
    let cfg = open(&h, Environment::Dev, false).await;
    let p = h
        .engine
        .open_table_page(cfg.id, &users(), page(0, 10))
        .await
        .unwrap();
    assert!(matches!(p.rows[0][1], IpcValue::TextPreview { len, .. } if len == big.len()));
    assert!(matches!(
        p.rows[0][2],
        IpcValue::BytesPreview { len: 5000, .. }
    ));
    assert_eq!(
        h.engine.fetch_cell(p.result_id, 0, 1, 0).unwrap(),
        crate::engine::IpcFullValue::Text(big)
    );
    // Page results go with their connection.
    h.engine.close(cfg.id).await;
    assert_eq!(
        h.engine.fetch_cell(p.result_id, 0, 1, 0).unwrap_err().code,
        codes::RUN_RESULT_NOT_FOUND
    );
}

/// A result of `rows` over the columns `cols`, from an editor run.
async fn result_of(
    cols: Vec<nc_core::ColumnInfo>,
    rows: Vec<Vec<Value>>,
    limits: Option<(usize, usize)>,
) -> (H, ResultId) {
    let table = TableRef {
        database: "shop".into(),
        schema: None,
        name: "t".into(),
    };
    let h = harness_with(FakeDriver::new().with_table(table, cols, rows), limits);
    let sid = h.session(Environment::Dev, false).await;
    let view = completed(h.run(sid, "SELECT * FROM t").await).remove(0);
    let id = rows_view(&view).0;
    (h, id)
}

#[tokio::test]
async fn export_csv_bom_header_nulls_and_quotes() {
    let long = "x".repeat(70_000);
    let (h, id) = result_of(
        vec![
            col("id", 1, true),
            col("ghi chú", 2, false),
            col("a,b", 3, false),
        ],
        vec![
            vec![Value::Int(1), Value::Null, Value::Text("plain".into())],
            vec![
                Value::Int(2),
                Value::Text("a,b".into()),
                Value::Text("say \"hi\"".into()),
            ],
            vec![
                Value::Int(3),
                Value::Text("line1\nline2".into()),
                Value::Text("tiếng Việt".into()),
            ],
            vec![
                Value::Int(4),
                Value::Text(long.clone()),
                Value::Text(String::new()),
            ],
        ],
        None,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.csv");
    let summary = h
        .engine
        .export_result(id, ExportFormat::Csv, path.clone())
        .await
        .unwrap();
    assert_eq!(
        summary,
        ExportSummary {
            rows: 4,
            warnings: vec![]
        }
    );
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..3], b"\xEF\xBB\xBF", "UTF-8 BOM");
    let text = std::str::from_utf8(&bytes[3..]).unwrap();
    let expected = format!(
        "id,ghi chú,\"a,b\"\r\n\
         1,,plain\r\n\
         2,\"a,b\",\"say \"\"hi\"\"\"\r\n\
         3,\"line1\nline2\",tiếng Việt\r\n\
         4,{long},\r\n"
    );
    assert_eq!(text, expected, "the full value, not the 64 KB preview");
    // Only the target is left in the folder (the temporary file was renamed).
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    // Overwrites an existing file.
    std::fs::write(&path, "old").unwrap();
    h.engine
        .export_result(id, ExportFormat::Csv, path.clone())
        .await
        .unwrap();
    assert!(
        std::fs::read(&path)
            .unwrap()
            .starts_with(b"\xEF\xBB\xBFid,")
    );
}

#[tokio::test]
async fn export_json_types() {
    let (h, id) = result_of(
        vec![
            col("int", 1, true),
            col("big", 2, false),
            col("float", 3, false),
            col("dec", 4, false),
            col("bool", 5, false),
            col("null", 6, false),
            col("text", 7, false),
            col("json", 8, false),
            col("bytes", 9, false),
            col("text", 10, false),
        ],
        vec![vec![
            Value::Int(-5),
            Value::UInt(u64::MAX),
            Value::Float(1.5),
            Value::Decimal("12.3400".into()),
            Value::Bool(true),
            Value::Null,
            Value::Text("Bé Na".into()),
            Value::Json(serde_json::json!({"a": [1, null]})),
            Value::Bytes(vec![0xde, 0xad]),
            Value::Text("second".into()),
        ]],
        None,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.json");
    let summary = h
        .engine
        .export_result(id, ExportFormat::Json, path.clone())
        .await
        .unwrap();
    assert_eq!(summary.rows, 1);
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!([{
            "int": -5,
            // Beyond 2^53: a string, so no digit is lost.
            "big": u64::MAX.to_string(),
            "float": 1.5,
            "dec": "12.3400",
            "bool": true,
            "null": null,
            "text": "Bé Na",
            "json": {"a": [1, null]},
            "bytes": "0xdead",
            // A repeated column name keeps both values.
            "text_2": "second",
        }])
    );
}

#[tokio::test]
async fn export_warns_when_the_result_was_truncated_and_refuses_relative_paths() {
    let (h, id) = result_of(user_cols(), user_rows(), Some((2, 1 << 20))).await;
    let dir = tempfile::tempdir().unwrap();
    let summary = h
        .engine
        .export_result(id, ExportFormat::Csv, dir.path().join("t.csv"))
        .await
        .unwrap();
    assert_eq!(summary.rows, 2);
    assert_eq!(summary.warnings.len(), 1);
    assert_eq!(summary.warnings[0].code, codes::EXPORT_RESULT_TRUNCATED);
    assert_eq!(summary.warnings[0].params["rows"], "2");

    let err = h
        .engine
        .export_result(id, ExportFormat::Csv, PathBuf::from("relative.csv"))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EXPORT_INVALID_PATH);
    let err = h
        .engine
        .export_result(
            id,
            ExportFormat::Csv,
            dir.path().join("missing").join("t.csv"),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EXPORT_IO);
}

#[tokio::test]
async fn editor_results_of_an_inherited_pg_table_are_read_only_unless_only() {
    let parent = TableRef {
        database: "shop".into(),
        schema: Some("public".into()),
        name: "users".into(),
    };
    let fake = FakeDriver::new()
        .with_kind(DataSourceKind::Postgres)
        .with_table(parent.clone(), user_cols(), user_rows())
        .with_inheritance_children(&parent);
    let h = harness_with(fake, None);
    let sid = h
        .session_for(&config(DataSourceKind::Postgres, Environment::Dev, false))
        .await;
    let edit_info = |v: &StatementResultView| match v {
        StatementResultView::Rows {
            editable_table,
            key_columns,
            read_only_reason,
            ..
        } => (
            editable_table.clone(),
            key_columns.clone(),
            read_only_reason.clone(),
        ),
        other => panic!("expected Rows, got {other:?}"),
    };
    let view = completed(h.run(sid, "SELECT * FROM users").await).remove(0);
    assert_eq!(
        edit_info(&view),
        (None, vec![], Some(codes::EDIT_INHERITED_TABLE.to_owned()))
    );
    let view = completed(h.run(sid, "SELECT * FROM ONLY users").await).remove(0);
    assert_eq!(
        edit_info(&view),
        (Some(parent), vec!["id".to_owned()], None)
    );
    assert!(matches!(
        view,
        StatementResultView::Rows {
            from_only: true,
            ..
        }
    ));
    // No key among the columns: read-only, and said why.
    let view = completed(h.run(sid, "SELECT name FROM ONLY users").await).remove(0);
    assert_eq!(
        edit_info(&view),
        (None, vec![], Some(codes::EDIT_MISSING_KEY.to_owned()))
    );
}

#[tokio::test]
async fn a_page_cut_by_the_byte_cap_is_not_the_last() {
    // 50 KB per row against a 120 KB buffer: the page stops after a few rows.
    let rows: Vec<Vec<Value>> = (1..=10)
        .map(|i| vec![Value::Int(i), Value::Text("x".repeat(50_000)), Value::Null])
        .collect();
    let h = harness_with(
        FakeDriver::new().with_table(users(), user_cols(), rows),
        Some((100_000, 120_000)),
    );
    let cfg = open(&h, Environment::Dev, false).await;
    let first = h
        .engine
        .open_table_page(cfg.id, &users(), page(0, 500))
        .await
        .unwrap();
    assert!(first.rows.len() < 10, "{} rows", first.rows.len());
    assert!(first.has_more, "a short page cut by the cap is not the end");
    // The next page starts after the rows that arrived.
    let next = h
        .engine
        .open_table_page(cfg.id, &users(), page(first.rows.len() as u64, 500))
        .await
        .unwrap();
    assert_eq!(next.rows[0][0], IpcValue::Int(first.rows.len() as i64 + 1));
}

#[tokio::test]
async fn apply_edits_refuses_a_table_the_grid_may_not_edit() {
    let notes = TableRef {
        database: "shop".into(),
        schema: None,
        name: "notes".into(),
    };
    let fake = FakeDriver::new().with_table(
        notes.clone(),
        vec![col("body", 1, false)],
        vec![vec![Value::Text("x".into())]],
    );
    let h = harness_with(fake, None);
    let cfg = open(&h, Environment::Dev, false).await;
    let insert = [RowEdit::Insert {
        values: vec![kv("body", Value::Text("y".into()))],
    }];
    for err in [
        h.engine
            .apply_edits(cfg.id, &notes, &insert, false, None)
            .await
            .unwrap_err(),
        h.engine
            .preview_edits(cfg.id, &notes, &insert, false)
            .await
            .unwrap_err(),
    ] {
        assert_eq!(err.code, codes::EDIT_MISSING_KEY);
    }
    h.fake
        .fail_next_metadata(NcError::new(codes::DB_SERVER_ERROR));
    let err = h
        .engine
        .apply_edits(cfg.id, &notes, &insert, false, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EDIT_KEYS_UNAVAILABLE);
    assert!(writes(&h).is_empty());

    // Postgres: a parent with inheritance children only through `ONLY`.
    let parent = TableRef {
        database: "shop".into(),
        schema: Some("public".into()),
        name: "users".into(),
    };
    let fake = FakeDriver::new()
        .with_kind(DataSourceKind::Postgres)
        .with_table(parent.clone(), user_cols(), user_rows())
        .with_inheritance_children(&parent);
    let h = harness_with(fake, None);
    let cfg = config(DataSourceKind::Postgres, Environment::Dev, false);
    h.open(&cfg).await;
    h.fake.write_result(1, None);
    let update = [RowEdit::Update {
        key: vec![kv("id", Value::Int(1))],
        changes: vec![kv("name", Value::Text("x".into()))],
    }];
    let err = h
        .engine
        .apply_edits(cfg.id, &parent, &update, false, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EDIT_INHERITED_TABLE);
    assert!(writes(&h).is_empty());
    let out = h
        .engine
        .apply_edits(cfg.id, &parent, &update, true, None)
        .await
        .unwrap();
    assert_eq!(out, ApplyOutcome::Applied { statements: 1 });
    assert_eq!(
        writes(&h),
        ["UPDATE ONLY \"public\".\"users\" SET \"name\" = 'x' WHERE \"id\" = 1"]
    );
}

#[tokio::test]
async fn table_page_without_source_columns_or_keys_says_why() {
    let fake = FakeDriver::new()
        .with_table(users(), user_cols(), user_rows())
        .with_unknown_source_columns(&users());
    let h = harness_with(fake, None);
    let cfg = open(&h, Environment::Dev, false).await;
    let p = h
        .engine
        .open_table_page(cfg.id, &users(), page(0, 5))
        .await
        .unwrap();
    assert_eq!(
        (p.read_only_reason.as_deref(), p.key_columns.len()),
        (Some(codes::EDIT_SOURCE_COLUMN_UNKNOWN), 0)
    );

    let h = harness();
    let cfg = open(&h, Environment::Dev, false).await;
    h.fake
        .fail_next_metadata(NcError::new(codes::DB_SERVER_ERROR));
    let p = h
        .engine
        .open_table_page(cfg.id, &users(), page(0, 5))
        .await
        .unwrap();
    assert_eq!(
        p.read_only_reason.as_deref(),
        Some(codes::EDIT_KEYS_UNAVAILABLE)
    );
}

fn part(id: ResultId, rows: &[u64]) -> CopyPart {
    CopyPart {
        result_id: id,
        rows: rows.to_vec(),
        generation: 0,
    }
}

#[tokio::test]
async fn copy_csv_quotes_commas_quotes_line_breaks_and_nulls() {
    let (h, id) = result_of(
        vec![
            col("id", 1, true),
            col("note", 2, false),
            col("x", 3, false),
        ],
        vec![
            vec![Value::Int(1), Value::Text("a, b".into()), Value::Null],
            vec![
                Value::Int(2),
                Value::Text("say \"hi\"\nnext".into()),
                Value::Text("plain".into()),
            ],
        ],
        None,
    )
    .await;
    let csv = h
        .engine
        .copy_rows(vec![part(id, &[0, 1])], None, CopyFormat::Csv, false, None)
        .await
        .unwrap();
    // Header always, CRLF, no BOM; NULL is an empty field.
    assert_eq!(
        csv,
        "id,note,x\r\n1,\"a, b\",\r\n2,\"say \"\"hi\"\"\nnext\",plain\r\n"
    );
    // Picked columns, in the given order; TSV with a header row on request.
    let tsv = h
        .engine
        .copy_rows(
            vec![part(id, &[1, 0])],
            Some(vec![2, 0]),
            CopyFormat::Tsv,
            true,
            None,
        )
        .await
        .unwrap();
    assert_eq!(tsv, "x\tid\nplain\t2\n\t1");
}

#[tokio::test]
async fn copy_writes_floats_as_the_grid_shows_them() {
    let (h, id) = result_of(
        vec![
            col("inf", 1, true),
            col("neg_inf", 2, false),
            col("nan", 3, false),
            col("big", 4, false),
            col("small", 5, false),
            col("neg_zero", 6, false),
        ],
        vec![vec![
            Value::Float(f64::INFINITY),
            Value::Float(f64::NEG_INFINITY),
            Value::Float(f64::NAN),
            Value::Float(1e21),
            Value::Float(1e-7),
            Value::Float(-0.0),
        ]],
        None,
    )
    .await;
    let tsv = h
        .engine
        .copy_rows(vec![part(id, &[0])], None, CopyFormat::Tsv, false, None)
        .await
        .unwrap();
    assert_eq!(tsv, "Infinity\t-Infinity\tNaN\t1e+21\t1e-7\t0");
    let csv = h
        .engine
        .copy_rows(vec![part(id, &[0])], None, CopyFormat::Csv, false, None)
        .await
        .unwrap();
    assert_eq!(
        csv,
        "inf,neg_inf,nan,big,small,neg_zero\r\nInfinity,-Infinity,NaN,1e+21,1e-7,0\r\n"
    );
}

#[tokio::test]
async fn copy_json_types_values_and_keys() {
    let (h, id) = result_of(
        vec![
            col("int", 1, true),
            col("big", 2, false),
            col("neg_big", 3, false),
            col("dec", 4, false),
            col("nan", 5, false),
            col("inf", 6, false),
            col("bytes", 7, false),
            col("json", 8, false),
            col("when", 9, false),
            col("int", 10, false),
            col("null", 11, false),
            col("safe", 12, false),
        ],
        vec![vec![
            Value::Int(9_007_199_254_740_992),
            Value::UInt(u64::MAX),
            Value::Int(-9_007_199_254_740_992),
            Value::Decimal("12.3400".into()),
            Value::Float(f64::NAN),
            Value::Float(f64::NEG_INFINITY),
            Value::Bytes(vec![0xde, 0xad, 0x01]),
            Value::Json(serde_json::json!({"a": [1, null]})),
            Value::DateTime(
                chrono::NaiveDate::from_ymd_opt(2026, 11, 28)
                    .unwrap()
                    .and_hms_opt(2, 16, 50)
                    .unwrap(),
            ),
            Value::Bool(true),
            Value::Null,
            Value::Int(-9_007_199_254_740_991),
        ]],
        None,
    )
    .await;
    let text = h
        .engine
        .copy_rows(vec![part(id, &[0])], None, CopyFormat::Json, false, None)
        .await
        .unwrap();
    assert!(
        text.starts_with("[\n  {\n    \"int\": \"9007199254740992\","),
        "{text}"
    );
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        json,
        serde_json::json!([{
            // ±2^53 is not a safe integer in JavaScript: a string.
            "int": "9007199254740992",
            "big": "18446744073709551615",
            "neg_big": "-9007199254740992",
            "dec": "12.3400",
            "nan": "NaN",
            "inf": "-Infinity",
            "bytes": "0xdead01",
            "json": {"a": [1, null]},
            "when": "2026-11-28T02:16:50",
            "int_2": true,
            "null": null,
            "safe": -9_007_199_254_740_991_i64,
        }])
    );
}

#[tokio::test]
async fn copy_uses_full_values_not_previews_and_follows_parts() {
    let long = "phở ".repeat(20_000);
    let (h, id) = result_of(
        vec![col("id", 1, true), col("body", 2, false)],
        vec![
            vec![Value::Int(1), Value::Text(long.clone())],
            vec![Value::Int(2), Value::Text("short".into())],
        ],
        None,
    )
    .await;
    // The grid only has a preview of the long text.
    let page = h.engine.fetch_page(id, 0, 1).unwrap();
    assert!(matches!(page[0][1], IpcValue::TextPreview { .. }));
    let tsv = h
        .engine
        .copy_rows(
            vec![part(id, &[0])],
            Some(vec![1]),
            CopyFormat::Tsv,
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(tsv, long);
    // Several parts (pages) are copied in order; rows out of range are skipped.
    let both = h
        .engine
        .copy_rows(
            vec![part(id, &[1, 99]), part(id, &[1])],
            Some(vec![0]),
            CopyFormat::Tsv,
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(both, "2\n2");
    let err = h
        .engine
        .copy_rows(
            vec![part(ResultId::new(), &[0])],
            None,
            CopyFormat::Csv,
            false,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_RESULT_NOT_FOUND);
}

#[tokio::test]
async fn copy_refuses_more_than_the_cap() {
    let (h, id) = result_of(
        vec![col("id", 1, true), col("body", 2, false)],
        vec![vec![Value::Int(1), Value::Text("x".repeat(2_000))]],
        None,
    )
    .await;
    let view = h.engine.results.get(id).unwrap();
    let options = CopyOptions {
        columns: None,
        format: CopyFormat::Json,
        header: false,
        target: None,
        cap: 1_000,
    };
    let err = copy_text(&[(view, vec![0])], &options).unwrap_err();
    assert_eq!(err.code, codes::COPY_TOO_LARGE);
    assert_eq!(MAX_COPY_BYTES, 50 * 1024 * 1024);
}

#[tokio::test]
async fn copy_insert_renders_full_values_in_each_dialect() {
    let (h, id) = result_of(
        vec![
            col("weird `name\"", 1, true),
            col("who", 2, false),
            col("note", 3, false),
            col("raw", 4, false),
            col("big", 5, false),
            col("dec", 6, false),
            col("f", 7, false),
        ],
        vec![vec![
            Value::Int(1),
            Value::Text("O'Reilly\\".into()),
            Value::Null,
            Value::Bytes(vec![0xde, 0xad]),
            Value::UInt(u64::MAX),
            Value::Decimal("12.3400".into()),
            Value::Float(f64::NAN),
        ]],
        None,
    )
    .await;
    let table = TableRef {
        database: "shop".into(),
        schema: Some("public".into()),
        name: "my table".into(),
    };
    let insert = |kind, table: Option<TableRef>| {
        let engine = &h.engine;
        async move {
            engine
                .copy_rows(
                    vec![part(id, &[0])],
                    None,
                    CopyFormat::Insert,
                    false,
                    Some(CopyTarget { kind, table }),
                )
                .await
                .unwrap()
        }
    };
    // MySQL: backticks; a string with a backslash as a hex literal (same
    // under any sql_mode); bytes as X''; NaN (MySQL has none) as a string.
    let mysql = insert(DataSourceKind::MySql, Some(table.clone())).await;
    assert_eq!(
        mysql,
        "INSERT INTO `shop`.`my table` (`weird ``name\"`, `who`, `note`, `raw`, `big`, `dec`, `f`) \
         VALUES (1, _utf8mb4 X'4F275265696C6C795C', NULL, X'DEAD', 18446744073709551615, 12.3400, 'NaN');"
    );
    // Postgres: double quotes, schema-qualified (no database), escape-safe literals.
    let pg = insert(DataSourceKind::Postgres, Some(table)).await;
    assert!(
        pg.starts_with(
            "INSERT INTO \"public\".\"my table\" (\"weird `name\"\"\", \"who\", \"note\", \"raw\", \"big\", \"dec\", \"f\") VALUES (1, "
        ),
        "{pg}"
    );
    assert!(
        pg.contains(", NULL, E'\\\\xdead'::bytea, 18446744073709551615, 12.3400, "),
        "{pg}"
    );
    assert!(pg.ends_with(");"), "{pg}");
    // Unknown table: the placeholder, to be replaced before running.
    let unknown = insert(DataSourceKind::MySql, None).await;
    assert!(
        unknown.starts_with(&format!(
            "INSERT INTO {INSERT_TABLE_PLACEHOLDER} (`weird ``name\"`"
        )),
        "{unknown}"
    );
    // INSERT without a target is refused.
    let err = h
        .engine
        .copy_rows(vec![part(id, &[0])], None, CopyFormat::Insert, false, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::APP_INTERNAL);
}

#[tokio::test]
async fn copy_insert_one_statement_per_row_with_picked_columns() {
    let (h, id) = result_of(user_cols(), user_rows(), None).await;
    let text = h
        .engine
        .copy_rows(
            vec![part(id, &[1, 0])],
            Some(vec![0]),
            CopyFormat::Insert,
            false,
            Some(CopyTarget {
                kind: DataSourceKind::MySql,
                table: Some(users()),
            }),
        )
        .await
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines
            .iter()
            .all(|l| l.starts_with("INSERT INTO `shop`.`users` (") && l.ends_with(");"))
    );
}

#[tokio::test]
async fn copy_insert_for_a_non_sql_kind_is_wrong_paradigm() {
    let (h, id) = result_of(user_cols(), user_rows(), None).await;
    for kind in [DataSourceKind::Redis, DataSourceKind::Mongo] {
        let err = h
            .engine
            .copy_rows(
                vec![part(id, &[0])],
                None,
                CopyFormat::Insert,
                false,
                Some(CopyTarget { kind, table: None }),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::SESSION_WRONG_PARADIGM);
        assert_eq!(err.params["expected"], "sql");
    }
}
