//! MongoDB commands of the engine against `FakeDocs`: find (collection
//! pages and editor queries), aggregate and writes through the safety gate,
//! cancel by op id, document text, history, export and result ownership.

use super::*;
use crate::engine::run::ConfirmReasonView;
use crate::engine::run::tests::{H, config, open_typed, typed_harness, typed_harness_with};
use crate::engine::{ConfirmItem, ExportFormat};
use nc_core::document::{CollectionKind, DocWriteResult, IndexOptions};
use nc_core::sql::DangerReason;
use nc_core::{ConnectionConfig, DataSourceKind, Environment, SessionId};
use nc_testkit::{FakeDocs, FakeKv};
use serde_json::{Value as Json, json};
use std::time::Duration;

fn harness(docs: &FakeDocs) -> H {
    typed_harness(&FakeKv::new(), docs)
}

fn orders() -> DocTarget {
    DocTarget {
        database: "shop".into(),
        collection: "orders".into(),
    }
}

fn oid(i: usize) -> Json {
    json!({"$oid": format!("{i:024x}")})
}

/// `n` documents `{_id, n}` with ObjectId ids 1..=n.
fn numbered(n: usize) -> Vec<Json> {
    (1..=n)
        .map(|i| json!({"_id": oid(i), "n": {"$numberInt": i.to_string()}}))
        .collect()
}

fn find_req(target: DocTarget) -> FindRequest {
    FindRequest {
        target,
        filter: String::new(),
        projection: String::new(),
        sort: String::new(),
        skip: 0,
        limit: None,
    }
}

fn agg_req(pipeline: &str) -> AggregateRequest {
    AggregateRequest {
        target: orders(),
        pipeline: pipeline.into(),
    }
}

fn needs_token<T: std::fmt::Debug>(out: &GatedOutcome<T>) -> (String, Vec<ConfirmItem>) {
    match out {
        GatedOutcome::NeedsConfirmation { token, items } => (token.clone(), items.clone()),
        other => panic!("expected NeedsConfirmation, got {other:?}"),
    }
}

fn done<T: std::fmt::Debug>(out: GatedOutcome<T>) -> T {
    match out {
        GatedOutcome::Done { value } => value,
        other => panic!("expected Done, got {other:?}"),
    }
}

fn blocked() -> String {
    codes::SAFETY_READ_ONLY_BLOCKED.to_owned()
}

/// Saves and opens a MongoDB connection with these settings.
async fn mongo(h: &H, environment: Environment, read_only: bool) -> ConnectionConfig {
    let cfg = config(DataSourceKind::Mongo, environment, read_only);
    h.open(&cfg).await;
    cfg
}

impl H {
    async fn find(
        &self,
        conn_id: ConnectionId,
        req: FindRequest,
        origin: FindOrigin,
    ) -> NcResult<DocResultView> {
        let op_id = uuid::Uuid::new_v4().to_string();
        self.engine
            .mongo_find(&self.ctx, conn_id, req, op_id, origin)
            .await
    }

    async fn aggregate(
        &self,
        conn_id: ConnectionId,
        req: AggregateRequest,
        token: Option<String>,
    ) -> NcResult<GatedOutcome<DocResultView>> {
        let op_id = uuid::Uuid::new_v4().to_string();
        self.engine
            .mongo_aggregate(&self.ctx, conn_id, req, op_id, token)
            .await
    }

    async fn write(
        &self,
        conn_id: ConnectionId,
        op: &DocWrite,
        token: Option<String>,
    ) -> NcResult<GatedOutcome<DocWriteSummary>> {
        self.engine
            .mongo_write(conn_id, orders(), op.clone(), token)
            .await
    }

    fn mongo_history(&self) -> Vec<nc_profile::HistoryEntry> {
        self.history()
            .into_iter()
            .filter(|e| e.language == HistoryLanguage::Mongo)
            .collect()
    }
}

fn ids(page: &DocPage) -> Vec<String> {
    page.rows.iter().map(|r| r.id.clone().unwrap()).collect()
}

// ---------------------------------------------------------------------- find

#[tokio::test]
async fn mongo_find_first_page_and_has_more() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(1_200));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;

    // Collection tab: one server-side page of 500, `has_more` from the 501st.
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Collection)
        .await
        .unwrap();
    assert_eq!(view.page.rows.len(), 500);
    assert!(view.page.has_more);
    assert_eq!(view.total_buffered, 500, "the 501st document is not kept");
    assert!(!view.truncated);
    assert_eq!(ids(&view.page)[0], oid(1).to_string());
    assert_eq!(ids(&view.page)[499], oid(500).to_string());
    // The probe document is not part of the result.
    let rest = h
        .engine
        .mongo_fetch_docs(view.result_id, 0, 10_000)
        .unwrap();
    assert_eq!(rest.rows.len(), 500);
    assert!(!rest.has_more);

    // The last page.
    let last = FindRequest {
        skip: 1_000,
        ..find_req(orders())
    };
    let view = h.find(cfg.id, last, FindOrigin::Collection).await.unwrap();
    assert_eq!(view.page.rows.len(), 200);
    assert!(!view.page.has_more);
    assert_eq!(ids(&view.page)[0], oid(1_001).to_string());

    // A limit within one page is the user's: exactly that many, no more.
    let limited = FindRequest {
        limit: Some(10),
        ..find_req(orders())
    };
    let view = h
        .find(cfg.id, limited, FindOrigin::Collection)
        .await
        .unwrap();
    assert_eq!(view.page.rows.len(), 10);
    assert!(!view.page.has_more);
    // A larger one still pages by 500.
    let limited = FindRequest {
        limit: Some(800),
        ..find_req(orders())
    };
    let view = h
        .find(cfg.id, limited, FindOrigin::Collection)
        .await
        .unwrap();
    assert_eq!(view.page.rows.len(), 500);
    assert!(view.page.has_more);

    // Editor query: everything streams into the buffer; first page of 500.
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Editor)
        .await
        .unwrap();
    assert_eq!(view.total_buffered, 1_200);
    assert_eq!(view.page.rows.len(), 500);
    assert!(view.page.has_more);
    let page = h.engine.mongo_fetch_docs(view.result_id, 500, 500).unwrap();
    assert_eq!(page.rows.len(), 500);
    assert!(page.has_more);
    assert_eq!(ids(&page)[0], oid(501).to_string());
    let page = h
        .engine
        .mongo_fetch_docs(view.result_id, 1_000, 500)
        .unwrap();
    assert_eq!(page.rows.len(), 200);
    assert!(!page.has_more);
    let page = h
        .engine
        .mongo_fetch_docs(view.result_id, 5_000, 500)
        .unwrap();
    assert!(page.rows.is_empty() && !page.has_more);
}

#[tokio::test]
async fn mongo_find_editor_stops_at_the_buffer_cap() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(30));
    let h = typed_harness_with_limits(&docs, 25);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Editor)
        .await
        .unwrap();
    assert_eq!(view.total_buffered, 25);
    assert!(view.truncated);
}

fn typed_harness_with_limits(docs: &FakeDocs, rows: usize) -> H {
    typed_harness_with(
        &FakeKv::new(),
        docs,
        Some((rows, nc_core::DEFAULT_MAX_BYTES)),
    )
}

#[tokio::test]
async fn mongo_find_flattens_id_first() {
    let docs = FakeDocs::new().with_collection(
        orders(),
        vec![
            json!({"b": {"$numberLong": "9007199254740993"}, "_id": oid(1)}),
            json!({"_id": {"$numberInt": "2"}, "a": "x"}),
        ],
    );
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Collection)
        .await
        .unwrap();
    assert_eq!(view.page.columns, ["_id", "b", "a"]);
    let row = &view.page.rows[0];
    assert_eq!(
        row.id.as_deref(),
        Some(r#"{"$oid":"000000000000000000000001"}"#)
    );
    assert_eq!(
        row.cells,
        [
            IpcValue::Other {
                type_name: "objectId".into(),
                text: "000000000000000000000001".into()
            },
            IpcValue::BigInt("9007199254740993".into()),
            IpcValue::Other {
                type_name: "missing".into(),
                text: String::new()
            },
        ]
    );
    let text =
        r#"{"b":{"$numberLong":"9007199254740993"},"_id":{"$oid":"000000000000000000000001"}}"#;
    assert_eq!(row.ejson.as_deref(), Some(text));
    assert_eq!(row.len, text.len());
    assert_eq!(
        view.page.rows[1].id.as_deref(),
        Some(r#"{"$numberInt":"2"}"#)
    );
    assert_eq!(view.read_only_reason, None);
}

#[tokio::test]
async fn mongo_large_document_row_has_no_inline_ejson() {
    use base64::Engine as _;
    let big_text = "x".repeat(70_000);
    let blob = base64::engine::general_purpose::STANDARD.encode([7u8; 2_048]);
    let small_blob = base64::engine::general_purpose::STANDARD.encode([7u8; 1_024]);
    // Raw text under 64 KB, but every `"` is escaped twice over IPC.
    let quotes = "\"".repeat(30_000);
    let docs = FakeDocs::new().with_collection(
        orders(),
        vec![
            json!({"_id": oid(1), "text": big_text}),
            json!({"_id": oid(2), "nested": {"bin": {"$binary": {"base64": blob, "subType": "00"}}}}),
            json!({"_id": oid(3), "bin": {"$binary": {"base64": small_blob, "subType": "00"}}}),
            json!({"_id": oid(4), "q": quotes}),
        ],
    );
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Editor)
        .await
        .unwrap();
    let rows = &view.page.rows;
    assert_eq!(rows[0].ejson, None, "70 KB document");
    assert!(rows[0].len > 70_000);
    assert_eq!(rows[1].ejson, None, "2 KB $binary payload");
    assert!(rows[2].ejson.is_some(), "a 1 KB $binary is inline");
    let compact = serde_json::to_string(&json!({"_id": oid(4), "q": "\"".repeat(30_000)})).unwrap();
    assert!(compact.len() < 64 * 1024, "raw text fits");
    assert_eq!(rows[3].ejson, None, "escaped for IPC it does not");

    // The document text is whole for both (render_document of the buffered
    // canonical document).
    let text = h
        .engine
        .mongo_document_text(view.result_id, 0)
        .await
        .unwrap();
    assert!(text.contains(&"x".repeat(70_000)));
    let text = h
        .engine
        .mongo_document_text(view.result_id, 1)
        .await
        .unwrap();
    assert!(text.contains(&blob));
    let err = h
        .engine
        .mongo_document_text(view.result_id, 9)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::RUN_CELL_NOT_FOUND);
}

#[test]
fn document_text_cap_counts_escaped_length() {
    assert!(check_text_size("abc", 5).is_ok());
    // 3 raw bytes, but 2 + 3 * 6 bytes once serialized.
    let err = check_text_size("\u{1}\u{2}\u{3}", 10).unwrap_err();
    assert_eq!(err.code, codes::RUN_CELL_TOO_LARGE);
    assert_eq!(MAX_DOCUMENT_TEXT_BYTES, 64 * 1024 * 1024);
}

#[tokio::test]
async fn mongo_find_limit_zero_is_empty_and_never_sent() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    // A slow driver would make the call wait: limit 0 never reaches it
    // (MongoDB reads limit 0 as "no limit").
    docs.slow_find(Duration::from_secs(30));
    for origin in [FindOrigin::Collection, FindOrigin::Editor] {
        let req = FindRequest {
            limit: Some(0),
            ..find_req(orders())
        };
        let view = tokio::time::timeout(Duration::from_secs(5), h.find(cfg.id, req, origin))
            .await
            .expect("limit 0 is answered without the driver")
            .unwrap();
        assert!(view.page.rows.is_empty());
        assert!(!view.page.has_more);
        assert_eq!(view.total_buffered, 0);
    }
}

#[test]
fn driver_limit_never_zero() {
    assert_eq!(collection_page_limits(None), (Some(501), Some(500)));
    assert_eq!(collection_page_limits(Some(500)), (Some(500), None));
    assert_eq!(collection_page_limits(Some(501)), (Some(501), Some(500)));
    assert_eq!(collection_page_limits(Some(1)), (Some(1), None));
}

#[tokio::test]
async fn view_result_is_read_only() {
    let view_target = DocTarget {
        database: "shop".into(),
        collection: "big_orders".into(),
    };
    let no_ids = DocTarget {
        database: "shop".into(),
        collection: "events".into(),
    };
    let docs = FakeDocs::new()
        .with_collection(orders(), numbered(2))
        .with_view(view_target.clone(), numbered(2))
        .with_collection(no_ids.clone(), vec![json!({"a": 1}), json!({"_id": 2})]);
    let h = harness(&docs);
    let dev = mongo(&h, Environment::Dev, false).await;
    let read_only = mongo(&h, Environment::Dev, true).await;

    let listed = h
        .engine
        .mongo_list_collections(dev.id, "shop")
        .await
        .unwrap();
    assert!(
        listed
            .iter()
            .any(|c| c.name == "big_orders" && c.kind == CollectionKind::View)
    );

    let reason = |view: DocResultView| view.read_only_reason;
    for origin in [FindOrigin::Collection, FindOrigin::Editor] {
        let v = h.find(dev.id, find_req(view_target.clone()), origin).await;
        assert_eq!(
            reason(v.unwrap()).as_deref(),
            Some(codes::MONGO_VIEW_READ_ONLY)
        );
        let v = h.find(dev.id, find_req(orders()), origin).await;
        assert_eq!(reason(v.unwrap()), None);
        let v = h.find(dev.id, find_req(no_ids.clone()), origin).await;
        assert_eq!(reason(v.unwrap()).as_deref(), Some(codes::EDIT_MISSING_KEY));
        let v = h.find(read_only.id, find_req(orders()), origin).await;
        assert_eq!(
            reason(v.unwrap()).as_deref(),
            Some(codes::SAFETY_READ_ONLY_BLOCKED)
        );
    }
    let req = AggregateRequest {
        target: view_target,
        pipeline: "[]".into(),
    };
    let out = done(h.aggregate(dev.id, req, None).await.unwrap());
    assert_eq!(
        out.read_only_reason.as_deref(),
        Some(codes::MONGO_VIEW_READ_ONLY)
    );
}

// ----------------------------------------------------------------- aggregate

#[tokio::test]
async fn mongo_aggregate_merge_on_prod_needs_confirmation() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Prod, false).await;
    let merge = agg_req(r#"[{"$match": {}}, {"$merge": {"into": "copy"}}]"#);

    let out = h.aggregate(cfg.id, merge.clone(), None).await.unwrap();
    let (token, items) = needs_token(&out);
    assert_eq!(
        items,
        [ConfirmItem {
            statement_index: 0,
            sql_preview: format!("db.orders.aggregate({})", merge.pipeline),
            reason: ConfirmReasonView::ProdWrite,
            type_name: None,
            ddl: None,
        }]
    );
    assert!(h.mongo_history().is_empty(), "nothing ran");

    // The token of this pipeline does not confirm another one.
    let other = agg_req(r#"[{"$merge": {"into": "elsewhere"}}]"#);
    let out = h
        .aggregate(cfg.id, other, Some(token.clone()))
        .await
        .unwrap();
    needs_token(&out);
    assert!(h.mongo_history().is_empty());
    // ... nor the same pipeline on another collection.
    let (token, _) = needs_token(&h.aggregate(cfg.id, merge.clone(), None).await.unwrap());
    let moved = AggregateRequest {
        target: DocTarget {
            database: "shop".into(),
            collection: "archive".into(),
        },
        ..merge.clone()
    };
    needs_token(&h.aggregate(cfg.id, moved, Some(token)).await.unwrap());
    assert!(h.mongo_history().is_empty());

    let (token, _) = needs_token(&h.aggregate(cfg.id, merge.clone(), None).await.unwrap());
    let view = done(
        h.aggregate(cfg.id, merge.clone(), Some(token))
            .await
            .unwrap(),
    );
    assert_eq!(view.total_buffered, 3);
    assert_eq!(h.mongo_history().len(), 1);

    // A read pipeline on Prod runs at once.
    let view = done(
        h.aggregate(cfg.id, agg_req(r#"[{"$limit": 2}]"#), None)
            .await
            .unwrap(),
    );
    assert_eq!(view.total_buffered, 2);
    assert_eq!(view.page.rows.len(), 2);
    assert!(!view.page.has_more);
}

#[tokio::test]
async fn mongo_aggregate_merge_read_only_blocked() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, true).await;
    for pipeline in [
        r#"[{"$out": "copy"}]"#,
        r#"[{"$match": {}}, {"$merge": {"into": "copy"}}]"#,
    ] {
        let out = h.aggregate(cfg.id, agg_req(pipeline), None).await.unwrap();
        assert_eq!(out, GatedOutcome::Blocked { code: blocked() }, "{pipeline}");
    }
    assert!(
        h.mongo_history().is_empty(),
        "a blocked pipeline never runs"
    );
    // Reads still run on a read-only connection.
    let view = done(h.aggregate(cfg.id, agg_req("[]"), None).await.unwrap());
    assert_eq!(view.total_buffered, 3);

    // A pipeline the classifier cannot read is the error, never a read.
    let err = h
        .aggregate(cfg.id, agg_req("[{oops"), None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::MONGO_JSON_INVALID);
    let dev = mongo(&h, Environment::Dev, false).await;
    let err = h
        .aggregate(dev.id, agg_req(r#"{"$match": {}}"#), None)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::MONGO_JSON_INVALID);
    assert_eq!(h.mongo_history().len(), 1);
}

// -------------------------------------------------------------------- writes

#[tokio::test]
async fn mongo_delete_always_confirms_and_warns_missing() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let delete = DocWrite::DeleteByIds {
        ids: vec![oid(1).to_string(), oid(99).to_string()],
    };

    let out = h.write(cfg.id, &delete, None).await.unwrap();
    let (token, items) = needs_token(&out);
    assert_eq!(
        items,
        [ConfirmItem {
            statement_index: 0,
            sql_preview: delete.preview(&orders()),
            reason: ConfirmReasonView::Dangerous {
                reason: DangerReason::DeleteDocuments {
                    collection: "orders".into(),
                    count: 2
                }
            },
            type_name: None,
            ddl: None,
        }]
    );
    assert!(docs.writes().is_empty(), "nothing sent before confirmation");

    // The token of one write does not confirm another.
    let other = DocWrite::DeleteByIds {
        ids: vec![oid(2).to_string()],
    };
    needs_token(&h.write(cfg.id, &other, Some(token)).await.unwrap());
    assert!(docs.writes().is_empty());

    let (token, _) = needs_token(&h.write(cfg.id, &delete, None).await.unwrap());
    let summary = done(h.write(cfg.id, &delete, Some(token)).await.unwrap());
    assert_eq!(summary.result, DocWriteResult::Deleted { count: 1 });
    assert_eq!(summary.warnings.len(), 1);
    let w = &summary.warnings[0];
    assert_eq!(w.code, codes::MONGO_DOCUMENTS_MISSING);
    assert_eq!(w.params["expected"], "2");
    assert_eq!(w.params["actual"], "1");
    assert_eq!(docs.writes(), [(orders(), delete.clone())]);

    // A plain write in Dev runs without confirmation and without warnings.
    let insert = DocWrite::Insert {
        documents: r#"{"a": 1}"#.into(),
    };
    let summary = done(h.write(cfg.id, &insert, None).await.unwrap());
    assert_eq!(summary.result, DocWriteResult::Inserted { count: 1 });
    assert!(summary.warnings.is_empty());

    // Driver refusals pass through unchanged.
    let replace = DocWrite::ReplaceById {
        id: oid(2).to_string(),
        document: format!(r#"{{"_id": {}, "a": 1}}"#, oid(3)),
        expected: None,
    };
    let err = h.write(cfg.id, &replace, None).await.unwrap_err();
    assert_eq!(err.code, codes::MONGO_ID_CHANGED);
}

#[tokio::test]
async fn mongo_guarded_replace_passes_its_snapshot_and_binds_the_token_to_it() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Prod, false).await;
    let stored = format!(r#"{{"_id": {}, "n": {{"$numberInt": "2"}}}}"#, oid(2));
    let stale = format!(r#"{{"_id": {}, "n": {{"$numberInt": "7"}}}}"#, oid(2));
    let replace = |expected: &str| DocWrite::ReplaceById {
        id: oid(2).to_string(),
        document: r#"{"n": {"$numberInt": "20"}}"#.into(),
        expected: Some(expected.into()),
    };

    // Prod confirms; the token is for this snapshot, not another one.
    let (token, items) = needs_token(&h.write(cfg.id, &replace(&stale), None).await.unwrap());
    assert_eq!(items.len(), 1);
    needs_token(
        &h.write(cfg.id, &replace(&stored), Some(token.clone()))
            .await
            .unwrap(),
    );
    assert!(docs.writes().is_empty());

    // Confirmed, the stale snapshot reaches the driver, which refuses it.
    let (token, _) = needs_token(&h.write(cfg.id, &replace(&stale), None).await.unwrap());
    let err = h
        .write(cfg.id, &replace(&stale), Some(token))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EDIT_AFFECTED_ROWS_MISMATCH);
    assert_eq!(docs.writes(), [(orders(), replace(&stale))]);

    let (token, _) = needs_token(&h.write(cfg.id, &replace(&stored), None).await.unwrap());
    let summary = done(
        h.write(cfg.id, &replace(&stored), Some(token))
            .await
            .unwrap(),
    );
    assert_eq!(
        summary.result,
        DocWriteResult::Updated {
            matched: 1,
            modified: 1
        }
    );
}

#[tokio::test]
async fn mongo_write_read_only_blocked_nothing_sent() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Prod, true).await;
    for op in [
        DocWrite::Insert {
            documents: r#"{"a": 1}"#.into(),
        },
        DocWrite::SetFields {
            id: oid(1).to_string(),
            set: vec![("a".into(), "2".into())],
            unset: vec![],
        },
        DocWrite::DeleteByIds {
            ids: vec![oid(1).to_string()],
        },
        DocWrite::CreateIndex {
            keys: r#"{"a": 1}"#.into(),
            options: IndexOptions::default(),
        },
        DocWrite::DropIndex { name: "a_1".into() },
    ] {
        let out = h.write(cfg.id, &op, None).await.unwrap();
        assert_eq!(out, GatedOutcome::Blocked { code: blocked() }, "{op:?}");
    }
    assert!(docs.writes().is_empty());
}

// -------------------------------------------------------------------- cancel

#[tokio::test]
async fn mongo_cancel_by_op_id_stops_slow_find() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    docs.slow_find(Duration::from_secs(30));
    let op_id = "5f0c6a52-0000-4000-8000-000000000001".to_owned();

    let find = h.engine.mongo_find(
        &h.ctx,
        cfg.id,
        find_req(orders()),
        op_id.clone(),
        FindOrigin::Editor,
    );
    let stop = async {
        // Wait until the find is registered and running.
        while !h.engine.mongo_op_running(&op_id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        // A second operation with the same id is refused, not overwritten.
        let dup = h
            .engine
            .mongo_find(
                &h.ctx,
                cfg.id,
                find_req(orders()),
                op_id.clone(),
                FindOrigin::Editor,
            )
            .await
            .unwrap_err();
        assert_eq!(dup.code, codes::MONGO_OP_ID_IN_USE);
        assert!(h.engine.mongo_op_running(&op_id), "still the first one");
        h.engine.mongo_cancel(op_id.clone()).await.unwrap();
    };
    let (res, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(find, stop) })
            .await
            .expect("the cancel stops the find");
    assert_eq!(res.unwrap_err().code, codes::QUERY_CANCELED);
    // The op is forgotten when it ends, also on error.
    assert!(!h.engine.mongo_op_running(&op_id));
    // Cancelling an op that is not running does nothing.
    h.engine.mongo_cancel(op_id.clone()).await.unwrap();
    h.engine.mongo_cancel("unknown".into()).await.unwrap();

    // The id can be used again once its op ended.
    docs.slow_find(Duration::ZERO);
    let view = h
        .engine
        .mongo_find(
            &h.ctx,
            cfg.id,
            find_req(orders()),
            op_id.clone(),
            FindOrigin::Editor,
        )
        .await
        .unwrap();
    assert_eq!(view.total_buffered, 3);
    assert!(!h.engine.mongo_op_running(&op_id));
    // The cancelled editor query is in the history, as failed.
    let hist = h.mongo_history();
    assert_eq!(hist.len(), 2);
    assert!(!hist[0].ok && hist[1].ok);
}

// ------------------------------------------------------------------- history

#[tokio::test]
async fn mongo_history_recorded_for_editor_queries_only() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let req = FindRequest {
        filter: r#"{"n": {"$numberInt": "2"}}"#.into(),
        projection: r#"{"n": 1}"#.into(),
        sort: r#"{"n": -1}"#.into(),
        skip: 1,
        limit: Some(5),
        ..find_req(orders())
    };
    h.find(cfg.id, req.clone(), FindOrigin::Collection)
        .await
        .unwrap();
    assert!(
        h.mongo_history().is_empty(),
        "collection pages are not recorded"
    );

    h.find(cfg.id, req.clone(), FindOrigin::Editor)
        .await
        .unwrap();
    h.find(cfg.id, find_req(orders()), FindOrigin::Editor)
        .await
        .unwrap();
    done(
        h.aggregate(cfg.id, agg_req(r#"[{"$limit": 1}]"#), None)
            .await
            .unwrap(),
    );
    let hist = h.mongo_history();
    let texts: Vec<&str> = hist.iter().map(|e| e.sql.as_str()).collect();
    assert_eq!(
        texts,
        [
            r#"db.orders.find({"n": {"$numberInt": "2"}}, {"n": 1}).sort({"n": -1}).skip(1).limit(5)"#,
            "db.orders.find({})",
            r#"db.orders.aggregate([{"$limit": 1}])"#,
        ]
    );
    for e in &hist {
        assert_eq!(e.connection_id, Some(cfg.id));
        assert_eq!(e.database.as_deref(), Some("shop"));
        assert!(e.ok);
    }
    assert_eq!(hist[1].rows, Some(3));
    assert_eq!(hist[2].rows, Some(1));
}

#[test]
fn history_text_quotes_unusual_collection_names() {
    let target = DocTarget {
        database: "d".into(),
        collection: "my-orders".into(),
    };
    assert_eq!(
        aggregate_text(&AggregateRequest {
            target,
            pipeline: " [] ".into()
        }),
        r#"db.getCollection("my-orders").aggregate([])"#
    );
}

// --------------------------------------------------------------------- export

#[tokio::test]
async fn mongo_export_json_is_canonical_and_csv_union_columns() {
    let docs = vec![
        json!({
            "_id": oid(1),
            "name": "a, \"quoted\"\nline",
            "big": {"$numberLong": "9007199254740993"},
            "price": {"$numberDecimal": "0.1"},
            "nested": {"x": {"$numberInt": "1"}, "when": {"$date": {"$numberLong": "1500"}}},
        }),
        json!({"tags": ["a", {"$numberInt": "2"}], "_id": {"$numberInt": "2"}, "name": null}),
    ];
    let fake = FakeDocs::new().with_collection(orders(), docs.clone());
    let h = harness(&fake);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Editor)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();

    let json_path = dir.path().join("orders.json");
    let summary = h
        .engine
        .mongo_export(view.result_id, ExportFormat::Json, json_path.clone())
        .await
        .unwrap();
    assert_eq!(summary.rows, 2);
    assert!(summary.warnings.is_empty());
    let written: Json = serde_json::from_slice(&std::fs::read(&json_path).unwrap()).unwrap();
    // Lossless: the canonical documents, field order and types kept.
    assert_eq!(written, Json::Array(docs.clone()));
    let text = std::fs::read_to_string(&json_path).unwrap();
    assert!(text.contains(r#""big":{"$numberLong":"9007199254740993"}"#));

    let csv_path = dir.path().join("orders.csv");
    let summary = h
        .engine
        .mongo_export(view.result_id, ExportFormat::Csv, csv_path.clone())
        .await
        .unwrap();
    assert_eq!(summary.rows, 2);
    let csv = std::fs::read_to_string(&csv_path).unwrap();
    let expected = "\u{FEFF}_id,name,big,price,nested,tags\r\n\
        000000000000000000000001,\"a, \"\"quoted\"\"\nline\",9007199254740993,0.1,\
        \"{\"\"x\"\":1,\"\"when\"\":{\"\"$date\"\":\"\"1970-01-01T00:00:01.500Z\"\"}}\",\r\n\
        2,,,,,\"[\"\"a\"\",2]\"\r\n";
    assert_eq!(csv, expected);

    // Only the target was written in the directory.
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");

    let err = h
        .engine
        .mongo_export(view.result_id, ExportFormat::Csv, "relative.csv".into())
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::EXPORT_INVALID_PATH);
}

#[tokio::test]
async fn mongo_export_warns_when_truncated() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(30));
    let h = typed_harness_with_limits(&docs, 25);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Editor)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let summary = h
        .engine
        .mongo_export(
            view.result_id,
            ExportFormat::Json,
            dir.path().join("o.json"),
        )
        .await
        .unwrap();
    assert_eq!(summary.rows, 25);
    assert_eq!(summary.warnings[0].code, codes::EXPORT_RESULT_TRUNCATED);
}

#[test]
fn relaxed_json_of_canonical_values() {
    let canonical = json!({
        "i": {"$numberInt": "7"},
        "l": {"$numberLong": "-9007199254740993"},
        "d": {"$numberDouble": "1.5"},
        "nan": {"$numberDouble": "NaN"},
        "date": {"$date": {"$numberLong": "-1000"}},
        "in_range": {"$date": {"$numberLong": "1500"}},
        "far": {"$date": {"$numberLong": "253402300800000"}},
        "arr": [{"$numberInt": "1"}, {"k": {"$numberLong": "2"}}],
        "oid": {"$oid": "000000000000000000000001"},
    });
    assert_eq!(
        relaxed(&canonical),
        json!({
            "i": 7,
            "l": -9007199254740993_i64,
            "d": 1.5,
            "nan": {"$numberDouble": "NaN"},
            "date": {"$date": {"$numberLong": "-1000"}},
            "in_range": {"$date": "1970-01-01T00:00:01.500Z"},
            "far": {"$date": {"$numberLong": "253402300800000"}},
            "arr": [1, {"k": 2}],
            "oid": {"$oid": "000000000000000000000001"},
        })
    );
}

// --------------------------------------------------------- ownership, misc

#[tokio::test]
async fn mongo_results_released_with_connection() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let view = h
        .find(cfg.id, find_req(orders()), FindOrigin::Collection)
        .await
        .unwrap();
    assert!(h.engine.mongo_fetch_docs(view.result_id, 0, 10).is_ok());
    h.engine.close(cfg.id).await;
    let not_found = codes::RUN_RESULT_NOT_FOUND;
    assert_eq!(
        h.engine
            .mongo_fetch_docs(view.result_id, 0, 10)
            .unwrap_err()
            .code,
        not_found
    );
    assert_eq!(
        h.engine
            .mongo_document_text(view.result_id, 0)
            .await
            .unwrap_err()
            .code,
        not_found
    );
    let dir = tempfile::tempdir().unwrap();
    let err = h
        .engine
        .mongo_export(
            view.result_id,
            ExportFormat::Json,
            dir.path().join("x.json"),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, not_found);
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());

    // A result of an editor session, or one that is not documents, is not
    // a document result.
    let docs_result = || nc_core::BufferedResult {
        columns: vec![doc_column()],
        rows: vec![vec![Value::Json(json!({"_id": 1}))]],
        ..Default::default()
    };
    let sql = h.engine.results.insert(SessionId::new(), docs_result());
    let other = nc_core::BufferedResult {
        columns: vec![nc_core::ColumnMeta {
            db_type: "text".into(),
            ..doc_column()
        }],
        ..docs_result()
    };
    let cfg = mongo(&h, Environment::Dev, false).await;
    let kv = h.engine.results.insert_for_connection(cfg.id, other);
    for id in [sql, kv] {
        assert_eq!(
            h.engine.mongo_fetch_docs(id, 0, 10).unwrap_err().code,
            not_found
        );
        let err = h.engine.mongo_document_text(id, 0).await.unwrap_err();
        assert_eq!(err.code, not_found);
    }
}

#[tokio::test]
async fn mongo_explorer_count_explain_and_json_check() {
    let docs = FakeDocs::new()
        .with_collection(orders(), numbered(3))
        .with_collection(
            DocTarget {
                database: "crm".into(),
                collection: "people".into(),
            },
            vec![],
        );
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, true).await;
    let id = cfg.id;
    assert_eq!(
        h.engine.mongo_list_databases(id).await.unwrap(),
        ["crm", "shop"]
    );
    let colls = h.engine.mongo_list_collections(id, "shop").await.unwrap();
    assert_eq!(colls.len(), 1);
    let indexes = h.engine.mongo_list_indexes(id, &orders()).await.unwrap();
    assert_eq!(indexes[0].name, "_id_");
    assert_eq!(
        h.engine
            .mongo_count(id, &orders(), r#"{"n": {"$numberInt": "2"}}"#)
            .await
            .unwrap(),
        1
    );
    let plan = h
        .engine
        .mongo_explain(
            id,
            &ExplainTarget::Find(find_req(orders())),
            ExplainVerbosity::ExecutionStats,
        )
        .await
        .unwrap();
    assert!(plan.contains('\n'), "pretty: {plan}");
    let plan: Json = serde_json::from_str(&plan).unwrap();
    assert_eq!(plan["executionStats"]["nReturned"], 3);
    h.engine
        .mongo_check_json(id, "{}", JsonInput::Filter)
        .unwrap();
    let err = h
        .engine
        .mongo_check_json(id, "[", JsonInput::Pipeline)
        .unwrap_err();
    assert_eq!(err.code, codes::MONGO_JSON_INVALID);

    // Another kind of connection is refused.
    let redis = open_typed(&h, DataSourceKind::Redis, Environment::Dev, false).await;
    let err = h
        .engine
        .mongo_list_databases(redis.config.id)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::SESSION_WRONG_PARADIGM);
    let err = h
        .engine
        .mongo_list_databases(ConnectionId::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::SESSION_CONNECTION_NOT_OPEN);
}

#[test]
fn doc_types_ipc_shape() {
    assert_eq!(
        serde_json::to_value(FindOrigin::Collection).unwrap(),
        "collection"
    );
    assert_eq!(
        serde_json::from_value::<FindOrigin>(json!("editor")).unwrap(),
        FindOrigin::Editor
    );
}

#[tokio::test]
async fn closing_the_connection_stops_its_running_find() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    docs.slow_find(Duration::from_secs(30));
    let op_id = "5f0c6a52-0000-4000-8000-000000000002".to_owned();
    let find = h.engine.mongo_find(
        &h.ctx,
        cfg.id,
        find_req(orders()),
        op_id.clone(),
        FindOrigin::Collection,
    );
    let close = async {
        while !h.engine.mongo_op_running(&op_id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.engine.close(cfg.id).await;
    };
    let (res, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(find, close) })
            .await
            .expect("closing stops the find");
    assert_eq!(res.unwrap_err().code, codes::QUERY_CANCELED);
    assert!(!h.engine.mongo_op_running(&op_id));
    assert!(
        h.engine.results.is_empty(),
        "no result outlives its connection"
    );
}

// ------------------------------------------------------- reshaped results

#[tokio::test]
async fn projected_finds_and_aggregates_are_read_only() {
    let docs = FakeDocs::new().with_collection(orders(), numbered(3));
    let h = harness(&docs);
    let cfg = mongo(&h, Environment::Dev, false).await;
    let reshaped = Some(codes::MONGO_RESULT_RESHAPED);
    for origin in [FindOrigin::Collection, FindOrigin::Editor] {
        for (projection, expected) in [
            (r#"{"n": 1}"#, reshaped),
            // An `_id`-only inclusion still hides every other field.
            (r#"{"_id": 1}"#, reshaped),
            (r#"{"n": 0}"#, reshaped),
            ("", None),
            ("   ", None),
            ("{}", None),
            (" { } ", None),
        ] {
            let req = FindRequest {
                projection: projection.into(),
                ..find_req(orders())
            };
            let view = h.find(cfg.id, req, origin).await.unwrap();
            assert_eq!(
                view.read_only_reason.as_deref(),
                expected,
                "{origin:?} {projection:?}"
            );
        }
    }
    // Every aggregation's output is a pipeline's, even one that passes the
    // documents through.
    for pipeline in ["[]", r#"[{"$match": {}}]"#, r#"[{"$limit": 2}]"#] {
        let view = done(h.aggregate(cfg.id, agg_req(pipeline), None).await.unwrap());
        assert_eq!(view.read_only_reason.as_deref(), reshaped, "{pipeline}");
    }
}

#[test]
fn projection_reshapes_only_when_not_empty() {
    for text in [
        "",
        "  \n",
        "{}",
        "{ }",
        "/* none */ {}",
        "// nothing\n{}",
        "// only a comment\n",
    ] {
        assert!(!projection_reshapes(text), "{text:?}");
    }
    for text in ["{_id: 1}", "{n: 0}", r#"{"a.b": 1}"#, "{a: {$slice: 2}}"] {
        assert!(projection_reshapes(text), "{text:?}");
    }
    // Text that cannot be read is never taken for "no projection".
    assert!(projection_reshapes("{"));
}

#[tokio::test]
async fn read_only_reason_precedence() {
    let view_target = DocTarget {
        database: "shop".into(),
        collection: "big_orders".into(),
    };
    let no_ids = DocTarget {
        database: "shop".into(),
        collection: "events".into(),
    };
    let docs = FakeDocs::new()
        .with_collection(orders(), numbered(2))
        .with_view(view_target.clone(), vec![json!({"a": 1})])
        .with_collection(no_ids.clone(), vec![json!({"a": 1})]);
    let h = harness(&docs);
    let dev = mongo(&h, Environment::Dev, false).await;
    let read_only = mongo(&h, Environment::Dev, true).await;
    let projected = |target: DocTarget| FindRequest {
        projection: r#"{"a": 1}"#.into(),
        ..find_req(target)
    };
    let reason = |v: DocResultView| v.read_only_reason;

    // 1. A read-only connection beats everything (a view, a projection,
    //    rows without `_id`).
    let v = h
        .find(
            read_only.id,
            projected(view_target.clone()),
            FindOrigin::Editor,
        )
        .await
        .unwrap();
    assert_eq!(reason(v).as_deref(), Some(codes::SAFETY_READ_ONLY_BLOCKED));
    let v = done(
        h.aggregate(read_only.id, agg_req("[]"), None)
            .await
            .unwrap(),
    );
    assert_eq!(reason(v).as_deref(), Some(codes::SAFETY_READ_ONLY_BLOCKED));
    // 2. A view beats a projection or a pipeline (and rows without `_id`).
    let v = h
        .find(dev.id, projected(view_target.clone()), FindOrigin::Editor)
        .await
        .unwrap();
    assert_eq!(reason(v).as_deref(), Some(codes::MONGO_VIEW_READ_ONLY));
    let req = AggregateRequest {
        target: view_target,
        pipeline: "[]".into(),
    };
    let v = done(h.aggregate(dev.id, req, None).await.unwrap());
    assert_eq!(reason(v).as_deref(), Some(codes::MONGO_VIEW_READ_ONLY));
    // 3. A projection or a pipeline beats rows without `_id`.
    let v = h
        .find(dev.id, projected(no_ids.clone()), FindOrigin::Editor)
        .await
        .unwrap();
    assert_eq!(reason(v).as_deref(), Some(codes::MONGO_RESULT_RESHAPED));
    let req = AggregateRequest {
        target: no_ids.clone(),
        pipeline: "[]".into(),
    };
    let v = done(h.aggregate(dev.id, req, None).await.unwrap());
    assert_eq!(reason(v).as_deref(), Some(codes::MONGO_RESULT_RESHAPED));
    // 4. Rows without `_id` last.
    let v = h
        .find(dev.id, find_req(no_ids), FindOrigin::Editor)
        .await
        .unwrap();
    assert_eq!(reason(v).as_deref(), Some(codes::EDIT_MISSING_KEY));
}
