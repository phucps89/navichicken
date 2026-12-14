use nc_core::document::{
    AggregateRequest, DocTarget, DocWrite, DocWriteResult, DocumentConnection, FindRequest,
    IndexOptions, JsonInput,
};
use nc_core::{
    DataSourceKind, Driver, ExecOptions, NcError, Paradigm, ResultBuffer, StatementKind, Value,
    codes,
};
use nc_testkit::FakeDocs;
use serde_json::json;
use std::time::{Duration, Instant};

fn orders() -> DocTarget {
    DocTarget {
        database: "shop".into(),
        collection: "orders".into(),
    }
}

fn find(filter: &str) -> FindRequest {
    FindRequest {
        target: orders(),
        filter: filter.into(),
        projection: String::new(),
        sort: String::new(),
        skip: 0,
        limit: None,
    }
}

fn docs() -> FakeDocs {
    FakeDocs::new().with_collection(
        orders(),
        vec![
            json!({"_id": {"$numberInt": "1"}, "status": "new", "n": {"$numberInt": "5"}}),
            json!({"_id": {"$numberInt": "2"}, "status": "paid"}),
            json!({"_id": {"$numberInt": "3"}, "status": "new"}),
        ],
    )
}

async fn rows(fake: &FakeDocs, req: &FindRequest) -> Result<Vec<serde_json::Value>, NcError> {
    let mut buf = ResultBuffer::new(1000, 1 << 20);
    fake.find(req, &ExecOptions::default(), &mut buf, "op-1")
        .await?;
    let result = buf.into_results().remove(0);
    assert_eq!(result.columns[0].name, "document");
    Ok(result
        .rows
        .into_iter()
        .map(|mut r| match r.remove(0) {
            Value::Json(j) => j,
            other => panic!("{other:?}"),
        })
        .collect())
}

#[tokio::test]
async fn fake_docs_find_filters_by_equality_and_records_writes() {
    let fake = docs();
    assert_eq!(fake.info().kind, DataSourceKind::Mongo);
    assert_eq!(fake.info().paradigm, Paradigm::Document);
    let found = rows(&fake, &find(r#"{"status": "new"}"#)).await.unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(rows(&fake, &find("")).await.unwrap().len(), 3);
    let limited = FindRequest {
        skip: 1,
        limit: Some(1),
        ..find("")
    };
    assert_eq!(
        rows(&fake, &limited).await.unwrap()[0]["_id"],
        json!({"$numberInt": "2"})
    );
    assert_eq!(
        fake.count(&orders(), r#"{"status": "paid"}"#)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rows(&fake, &find("{status: 'new'}"))
            .await
            .unwrap_err()
            .code,
        codes::MONGO_JSON_INVALID
    );

    let set = DocWrite::SetFields {
        id: r#"{"$numberInt": "2"}"#.into(),
        set: vec![
            ("status".into(), r#""shipped""#.into()),
            ("a.b".into(), "1".into()),
        ],
        unset: vec![],
    };
    assert_eq!(
        fake.write(&orders(), &set).await.unwrap(),
        DocWriteResult::Updated {
            matched: 1,
            modified: 1
        }
    );
    let shipped = rows(&fake, &find(r#"{"status": "shipped"}"#))
        .await
        .unwrap();
    assert_eq!(shipped[0]["a"], json!({"b": 1}));
    // Refused like the Mongo driver does (on another fake, so the writes
    // recorded below stay these).
    let other = docs();
    let nothing = DocWrite::SetFields {
        id: r#"{"$numberInt": "2"}"#.into(),
        set: vec![],
        unset: vec![],
    };
    assert_eq!(
        other.write(&orders(), &nothing).await.unwrap_err().code,
        codes::EDIT_NO_CHANGES
    );
    for path in ["", "a..b", "$x", "a.$[]"] {
        let bad = DocWrite::SetFields {
            id: r#"{"$numberInt": "2"}"#.into(),
            set: vec![],
            unset: vec![path.into()],
        };
        let err = other.write(&orders(), &bad).await.unwrap_err();
        assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{path:?}");
        assert_eq!(err.params["what"], "path", "{path:?}");
    }
    let del = DocWrite::DeleteByIds {
        ids: vec![
            r#"{"$numberInt": "1"}"#.into(),
            r#"{"$numberInt": "9"}"#.into(),
        ],
    };
    assert_eq!(
        fake.write(&orders(), &del).await.unwrap(),
        DocWriteResult::Deleted { count: 1 }
    );
    let insert = DocWrite::Insert {
        documents: r#"[{"x": 1}, {"x": 2}]"#.into(),
    };
    assert_eq!(
        fake.write(&orders(), &insert).await.unwrap(),
        DocWriteResult::Inserted { count: 2 }
    );
    let replace = DocWrite::ReplaceById {
        id: r#"{"$numberInt": "3"}"#.into(),
        document: r#"{"_id": {"$numberInt": "4"}}"#.into(),
        expected: None,
    };
    assert_eq!(
        fake.write(&orders(), &replace).await.unwrap_err().code,
        codes::MONGO_ID_CHANGED
    );
    let drop_id = DocWrite::DropIndex {
        name: "_id_".into(),
    };
    assert_eq!(
        fake.write(&orders(), &drop_id).await.unwrap_err().code,
        codes::MONGO_CANNOT_DROP_ID_INDEX
    );
    let create = DocWrite::CreateIndex {
        keys: r#"{"status": 1}"#.into(),
        options: IndexOptions::default(),
    };
    assert_eq!(
        fake.write(&orders(), &create).await.unwrap(),
        DocWriteResult::IndexCreated {
            name: "status_1".into()
        }
    );
    let names: Vec<_> = fake
        .list_indexes(&orders())
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["_id_", "status_1"]);
    assert_eq!(rows(&fake, &find("")).await.unwrap().len(), 4);
    let recorded: Vec<_> = fake
        .writes()
        .into_iter()
        .map(|(t, w)| (t.collection, w))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("orders".to_owned(), set),
            ("orders".to_owned(), del),
            ("orders".to_owned(), insert),
            ("orders".to_owned(), replace),
            ("orders".to_owned(), drop_id),
            ("orders".to_owned(), create),
        ]
    );
    assert_eq!(fake.list_databases().await.unwrap(), ["shop"]);
    assert_eq!(
        fake.list_collections("shop").await.unwrap()[0].name,
        "orders"
    );
}

#[tokio::test]
async fn fake_docs_aggregate_classify_and_read_only() {
    let fake = docs().read_only(true);
    assert_eq!(
        fake.classify_aggregate(r#"[{"$match": {}}, {"$out": "x"}]"#)
            .unwrap(),
        StatementKind::Write
    );
    assert_eq!(
        fake.classify_aggregate(r#"[{"$match": {"status": "new"}}]"#)
            .unwrap(),
        StatementKind::Read
    );
    assert_eq!(
        fake.classify_aggregate("{}").unwrap_err().code,
        codes::MONGO_JSON_INVALID
    );
    let mut buf = ResultBuffer::new(1000, 1 << 20);
    let req = AggregateRequest {
        target: orders(),
        pipeline: r#"[{"$match": {"status": "new"}}, {"$limit": 1}]"#.into(),
    };
    fake.aggregate(&req, &ExecOptions::default(), &mut buf, "a")
        .await
        .unwrap();
    assert_eq!(buf.into_results()[0].rows.len(), 1);
    let merge = AggregateRequest {
        target: orders(),
        pipeline: r#"[{"$merge": "x"}]"#.into(),
    };
    let mut buf = ResultBuffer::new(1000, 1 << 20);
    assert_eq!(
        fake.aggregate(&merge, &ExecOptions::default(), &mut buf, "a")
            .await
            .unwrap_err()
            .code,
        codes::SAFETY_READ_ONLY_BLOCKED
    );
    let insert = DocWrite::Insert {
        documents: "{}".into(),
    };
    assert_eq!(
        fake.write(&orders(), &insert).await.unwrap_err().code,
        codes::SAFETY_READ_ONLY_BLOCKED
    );
    assert!(fake.writes().is_empty());
    assert!(fake.check_json("[1]", JsonInput::Pipeline).is_ok());
    let err = fake
        .check_json("{\n  \"a\": }", JsonInput::Filter)
        .unwrap_err();
    assert_eq!(err.code, codes::MONGO_JSON_INVALID);
    assert_eq!(
        (err.params["what"].as_str(), err.params["line"].as_str()),
        ("filter", "2")
    );
    assert_eq!(
        fake.check_json("[]", JsonInput::Document).unwrap_err().code,
        codes::MONGO_JSON_INVALID
    );
}

#[tokio::test]
async fn fake_docs_slow_find_honours_canceller() {
    let fake = docs();
    fake.slow_find(Duration::from_secs(10));
    let canceller = fake.canceller("op-slow");
    let started = Instant::now();
    let cancel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        canceller.cancel().await.unwrap();
    });
    let mut buf = ResultBuffer::new(1000, 1 << 20);
    let err = fake
        .find(&find(""), &ExecOptions::default(), &mut buf, "op-slow")
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::QUERY_CANCELED);
    assert!(started.elapsed() < Duration::from_secs(5));
    cancel.await.unwrap();
}

#[tokio::test]
async fn fake_docs_views_are_listed_as_views_and_read_like_collections() {
    use nc_core::document::{CollectionInfo, CollectionKind};
    let view = DocTarget {
        database: "shop".into(),
        collection: "new_orders".into(),
    };
    let fake = docs().with_view(view.clone(), vec![json!({"_id": {"$numberInt": "1"}})]);
    assert_eq!(
        fake.list_collections("shop").await.unwrap(),
        [
            CollectionInfo {
                name: "new_orders".into(),
                kind: CollectionKind::View,
            },
            CollectionInfo {
                name: "orders".into(),
                kind: CollectionKind::Collection,
            },
        ]
    );
    let req = FindRequest {
        target: view,
        ..find("")
    };
    assert_eq!(rows(&fake, &req).await.unwrap().len(), 1);
}

#[tokio::test]
async fn fake_docs_replace_with_expected_needs_the_stored_document() {
    let fake = docs();
    let replace = |expected: &str| DocWrite::ReplaceById {
        id: r#"{"$numberInt": "2"}"#.into(),
        document: r#"{"status": "shipped"}"#.into(),
        expected: Some(expected.into()),
    };
    // A stale snapshot (the status changed since), or the same fields in another order: refused.
    for stale in [
        r#"{"_id": {"$numberInt": "2"}, "status": "new"}"#,
        r#"{"status": "paid", "_id": {"$numberInt": "2"}}"#,
    ] {
        let err = fake.write(&orders(), &replace(stale)).await.unwrap_err();
        assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH, "{stale}");
        assert_eq!(err.params["actual"], "0");
    }
    assert_eq!(
        rows(&fake, &find(r#"{"status": "paid"}"#))
            .await
            .unwrap()
            .len(),
        1
    );
    // The stored document: replaced.
    let done = fake
        .write(
            &orders(),
            &replace(r#"{"_id": {"$numberInt": "2"}, "status": "paid"}"#),
        )
        .await
        .unwrap();
    assert_eq!(
        done,
        DocWriteResult::Updated {
            matched: 1,
            modified: 1
        }
    );
    assert_eq!(
        rows(&fake, &find(r#"{"status": "shipped"}"#))
            .await
            .unwrap()
            .len(),
        1
    );
}
