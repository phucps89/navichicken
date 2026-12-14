//! Document paradigm contract (MongoDB, spec §6.1, §15 Phase 2): the requests
//! the document browser and the find/aggregate editors send to a driver, and
//! the [`DocumentConnection`] trait a document driver implements.
//!
//! Query texts (filter, projection, sort, pipeline, documents) are
//! shell-JSON as typed by the user; an empty filter, projection or sort means
//! `{}`. Documents travel back as canonical Extended JSON v2 through the
//! ordinary [`ExecSink`]: one [`doc_column`] column, each row one
//! `Value::Json`, so the result buffer's caps and paging apply unchanged.

use crate::error::NcResult;
use crate::exec::{ColumnMeta, ExecOptions, ExecSink, QueryCanceller};
use crate::sql::{DangerReason, StatementKind};
use crate::value::{IpcValue, Value};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::sync::Arc;

/// Longest argument rendered by [`DocWrite::preview`], in characters.
const PREVIEW_ARG_MAX: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum CollectionKind {
    Collection,
    View,
    TimeSeries,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct CollectionInfo {
    pub name: String,
    pub kind: CollectionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct IndexInfo {
    pub name: String,
    /// The key document, as canonical Extended JSON.
    pub keys: String,
    pub unique: bool,
    pub sparse: bool,
    /// `expireAfterSeconds` of a TTL index.
    pub ttl_secs: Option<i64>,
}

/// A collection (or view) in a database.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct DocTarget {
    pub database: String,
    pub collection: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct FindRequest {
    pub target: DocTarget,
    pub filter: String,
    pub projection: String,
    pub sort: String,
    pub skip: u64,
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct AggregateRequest {
    pub target: DocTarget,
    /// A shell-JSON array of stages.
    pub pipeline: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum ExplainTarget {
    Find(FindRequest),
    Aggregate(AggregateRequest),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ExplainVerbosity {
    QueryPlanner,
    ExecutionStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct IndexOptions {
    /// `None`: the server's default name (`a_1_b_-1`).
    pub name: Option<String>,
    pub unique: bool,
    pub sparse: bool,
    /// `expireAfterSeconds` (TTL index).
    pub ttl_secs: Option<u64>,
}

/// One write made from the document browser. `id` / `ids` are the canonical
/// Extended JSON of `_id`; the other texts are shell-JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum DocWrite {
    /// One document or an array of documents.
    Insert {
        documents: String,
    },
    /// Replaces the document whose `_id` is exactly `id` by `document`.
    /// `expected`: the whole document the edit started from, as canonical
    /// Extended JSON (a row's `ejson`) or shell-JSON (the text
    /// `mongo_document_text` gave); when given, the document is replaced only if it is still
    /// that one (same fields, order and values), so a change made meanwhile
    /// (by anyone) is never reverted: it is `edit.affected_rows_mismatch`
    /// instead.
    ReplaceById {
        id: String,
        document: String,
        #[serde(default)]
        expected: Option<String>,
    },
    /// `set` pairs are a dotted path and a shell-JSON value; `unset` holds
    /// dotted paths. A top-level key containing `.` or starting with `$`
    /// cannot be addressed this way: such documents are edited with
    /// [`DocWrite::ReplaceById`].
    SetFields {
        id: String,
        set: Vec<(String, String)>,
        unset: Vec<String>,
    },
    DeleteByIds {
        ids: Vec<String>,
    },
    CreateIndex {
        keys: String,
        options: IndexOptions,
    },
    DropIndex {
        name: String,
    },
}

impl DocWrite {
    /// How the safety gate treats this write: deleting documents and dropping
    /// an index are dangerous (confirmed in every environment), creating an
    /// index is DDL, the rest are writes.
    pub fn kind(&self, target: &DocTarget) -> StatementKind {
        match self {
            DocWrite::DeleteByIds { ids } => {
                StatementKind::Dangerous(DangerReason::DeleteDocuments {
                    collection: target.collection.clone(),
                    count: ids.len() as u64,
                })
            }
            DocWrite::DropIndex { name } => StatementKind::Dangerous(DangerReason::DropOther {
                kind: "index".into(),
                name: name.clone(),
            }),
            DocWrite::CreateIndex { .. } => StatementKind::Ddl,
            DocWrite::Insert { .. } | DocWrite::ReplaceById { .. } | DocWrite::SetFields { .. } => {
                StatementKind::Write
            }
        }
    }

    /// The write as mongosh-like text (`db.orders.deleteMany({_id: {$in:
    /// […]}})`), each argument cut at 200 characters. Fills the confirmation
    /// dialog's statement preview.
    pub fn preview(&self, target: &DocTarget) -> String {
        let (method, args): (&str, Vec<String>) = match self {
            DocWrite::Insert { documents } => {
                let docs = documents.trim();
                let docs = if docs.starts_with('[') {
                    docs.to_owned()
                } else {
                    format!("[{docs}]")
                };
                ("insertMany", vec![docs])
            }
            DocWrite::ReplaceById { id, document, .. } => (
                "replaceOne",
                vec![id_filter(id), document.trim().to_owned()],
            ),
            DocWrite::SetFields { id, set, unset } => {
                let mut parts = Vec::new();
                if !set.is_empty() {
                    let fields: Vec<String> = set
                        .iter()
                        .map(|(path, value)| format!("{}: {}", json_string(path), value.trim()))
                        .collect();
                    parts.push(format!("$set: {{{}}}", fields.join(", ")));
                }
                if !unset.is_empty() {
                    let fields: Vec<String> = unset
                        .iter()
                        .map(|path| format!("{}: \"\"", json_string(path)))
                        .collect();
                    parts.push(format!("$unset: {{{}}}", fields.join(", ")));
                }
                (
                    "updateOne",
                    vec![id_filter(id), format!("{{{}}}", parts.join(", "))],
                )
            }
            DocWrite::DeleteByIds { ids } => (
                "deleteMany",
                vec![format!("{{_id: {{$in: [{}]}}}}", ids.join(", "))],
            ),
            DocWrite::CreateIndex { keys, options } => {
                let mut args = vec![keys.trim().to_owned()];
                let mut opts = Vec::new();
                if let Some(name) = &options.name {
                    opts.push(format!("name: {}", json_string(name)));
                }
                if options.unique {
                    opts.push("unique: true".to_owned());
                }
                if options.sparse {
                    opts.push("sparse: true".to_owned());
                }
                if let Some(ttl) = options.ttl_secs {
                    opts.push(format!("expireAfterSeconds: {ttl}"));
                }
                if !opts.is_empty() {
                    args.push(format!("{{{}}}", opts.join(", ")));
                }
                ("createIndex", args)
            }
            DocWrite::DropIndex { name } => ("dropIndex", vec![json_string(name)]),
        };
        let args: Vec<String> = args.iter().map(|a| cut(a)).collect();
        format!(
            "{}.{method}({})",
            collection_expr(&target.collection),
            args.join(", ")
        )
    }
}

fn id_filter(id: &str) -> String {
    format!("{{_id: {}}}", id.trim())
}

fn json_string(s: &str) -> String {
    Json::String(s.to_owned()).to_string()
}

/// `db.<name>` when the name is a plain identifier, else
/// `db.getCollection("<name>")`, as mongosh needs.
fn collection_expr(name: &str) -> String {
    let mut chars = name.chars();
    let plain = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        format!("db.{name}")
    } else {
        format!("db.getCollection({})", json_string(name))
    }
}

/// `arg` cut to at most [`PREVIEW_ARG_MAX`] characters, ending in `…` when
/// cut.
fn cut(arg: &str) -> String {
    if arg.chars().count() <= PREVIEW_ARG_MAX {
        return arg.to_owned();
    }
    let mut out: String = arg.chars().take(PREVIEW_ARG_MAX - 1).collect();
    out.push('…');
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum DocWriteResult {
    Inserted { count: u64 },
    Updated { matched: u64, modified: u64 },
    Deleted { count: u64 },
    IndexCreated { name: String },
    IndexDropped,
}

/// What a JSON text must be (checked by [`DocumentConnection::check_json`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum JsonInput {
    Filter,
    Projection,
    Sort,
    Pipeline,
    Document,
    Documents,
    IndexKeys,
    Value,
}

/// The API of a document driver's connection
/// ([`crate::Connection::as_document`]).
#[async_trait]
pub trait DocumentConnection: Send + Sync {
    async fn list_databases(&self) -> NcResult<Vec<String>>;
    async fn list_collections(&self, db: &str) -> NcResult<Vec<CollectionInfo>>;
    async fn list_indexes(&self, t: &DocTarget) -> NcResult<Vec<IndexInfo>>;
    /// Streams the matching documents into `sink` (see the module docs). The
    /// operation is tagged `op_tag` so [`DocumentConnection::canceller`] can
    /// stop it (`db.query_canceled`).
    async fn find(
        &self,
        req: &FindRequest,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
        op_tag: &str,
    ) -> NcResult<()>;
    /// Like [`DocumentConnection::find`]. A pipeline that writes (`$out`,
    /// `$merge`) is refused with `safety.read_only_blocked` on a read-only
    /// connection.
    async fn aggregate(
        &self,
        req: &AggregateRequest,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
        op_tag: &str,
    ) -> NcResult<()>;
    async fn explain(&self, target: &ExplainTarget, v: ExplainVerbosity) -> NcResult<Json>;
    async fn count(&self, t: &DocTarget, filter: &str) -> NcResult<u64>;
    /// Refused with `safety.read_only_blocked` on a read-only connection.
    async fn write(&self, t: &DocTarget, op: &DocWrite) -> NcResult<DocWriteResult>;
    /// `Write` when the pipeline writes (`$out` / `$merge`), else `Read`.
    fn classify_aggregate(&self, pipeline: &str) -> NcResult<StatementKind>;
    /// Stops the operation tagged `op_tag`, if it runs.
    fn canceller(&self, op_tag: &str) -> Arc<dyn QueryCanceller>;
    /// A canonical Extended JSON document as shell-JSON for the editor.
    fn render_document(&self, canonical: &Json) -> NcResult<String>;
    /// Checks `text` parses as `what`; `mongo.json_invalid` otherwise.
    fn check_json(&self, text: &str, what: JsonInput) -> NcResult<()>;
}

/// The single column documents are streamed in.
pub fn doc_column() -> ColumnMeta {
    ColumnMeta {
        name: "document".into(),
        db_type: "bson".into(),
        nullable: None,
        is_primary_key: false,
        source_table: None,
        source_column: None,
    }
}

/// The grid cell of one canonical (or relaxed) Extended JSON value: numbers
/// keep their precision (`$numberLong` beyond 2^53 is `BigInt`,
/// `$numberDecimal` is `Decimal`), `$date` is a timestamp written like Phase 1
/// cells (`…+00:00`), `$binary` is bytes, other BSON types are `Other` with
/// their type name, documents and arrays are JSON (a preview over 64 KB).
pub fn ejson_cell(v: &Json) -> IpcValue {
    match v {
        Json::Null => IpcValue::Null,
        Json::Bool(b) => IpcValue::Bool(*b),
        Json::Number(n) => number_cell(n),
        Json::String(s) => Value::Text(s.clone()).to_ipc(),
        Json::Object(map) => special_cell(map).unwrap_or_else(|| Value::Json(v.clone()).to_ipc()),
        Json::Array(_) => Value::Json(v.clone()).to_ipc(),
    }
}

fn number_cell(n: &serde_json::Number) -> IpcValue {
    if let Some(i) = n.as_i64() {
        Value::Int(i).to_ipc()
    } else if let Some(u) = n.as_u64() {
        Value::UInt(u).to_ipc()
    } else {
        Value::Float(n.as_f64().unwrap_or(f64::NAN)).to_ipc()
    }
}

fn other(type_name: &str, text: impl Into<String>) -> IpcValue {
    IpcValue::Other {
        type_name: type_name.to_owned(),
        text: text.into(),
    }
}

/// The cell of an Extended JSON type wrapper, `None` when `map` is a plain
/// document (or a malformed wrapper, shown as JSON).
fn special_cell(map: &serde_json::Map<String, Json>) -> Option<IpcValue> {
    if map.contains_key("$code") && map.keys().all(|k| k == "$code" || k == "$scope") {
        return map["$code"].as_str().map(|code| other("code", code));
    }
    let (key, inner) = match map.iter().next() {
        Some(entry) if map.len() == 1 => entry,
        _ => return None,
    };
    let text = inner.as_str();
    match key.as_str() {
        "$oid" => text.map(|t| other("objectId", t)),
        "$numberLong" => text?.parse::<i64>().ok().map(|i| Value::Int(i).to_ipc()),
        "$numberInt" => text?.parse::<i32>().ok().map(|i| IpcValue::Int(i.into())),
        "$numberDouble" => double_cell(text?),
        "$numberDecimal" => text.map(|t| IpcValue::Decimal(t.to_owned())),
        "$date" => date_cell(inner),
        "$binary" => {
            let b64 = inner.get("base64")?.as_str()?;
            BASE64.decode(b64).ok().map(|b| Value::Bytes(b).to_ipc())
        }
        "$timestamp" => {
            let t = inner.get("t")?.as_u64()?;
            let i = inner.get("i")?.as_u64()?;
            Some(other("timestamp", format!("Timestamp({t}, {i})")))
        }
        "$regularExpression" => {
            let pattern = inner.get("pattern")?.as_str()?;
            let options = inner.get("options")?.as_str()?;
            Some(other("regex", format!("/{pattern}/{options}")))
        }
        "$minKey" => Some(other("minKey", "MinKey")),
        "$maxKey" => Some(other("maxKey", "MaxKey")),
        "$symbol" => text.map(|t| other("symbol", t)),
        _ => None,
    }
}

fn double_cell(text: &str) -> Option<IpcValue> {
    let f = match text {
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        t => t.parse().ok()?,
    };
    Some(Value::Float(f).to_ipc())
}

/// Canonical `{"$numberLong": "<ms>"}` or relaxed ISO-8601 text.
fn date_cell(inner: &Json) -> Option<IpcValue> {
    let utc = chrono::FixedOffset::east_opt(0)?;
    let ts = match inner {
        Json::String(iso) => chrono::DateTime::parse_from_rfc3339(iso).ok()?,
        _ => {
            let ms = inner.get("$numberLong")?.as_str()?.parse::<i64>().ok()?;
            chrono::DateTime::from_timestamp_millis(ms)?.with_timezone(&utc)
        }
    };
    Some(Value::Timestamp(ts.with_timezone(&utc)).to_ipc())
}

/// A page of documents as grid columns and cells: `_id` first (when any
/// document has one), then the other top-level keys in first-seen order. A
/// field a document lacks is `Other { type_name: "missing", text: "" }`,
/// which the grid shows apart from `null`.
pub fn flatten_page(docs: &[Json]) -> (Vec<String>, Vec<Vec<IpcValue>>) {
    let mut columns: Vec<String> = Vec::new();
    if docs.iter().any(|d| d.get("_id").is_some()) {
        columns.push("_id".to_owned());
    }
    let keys = docs
        .iter()
        .filter_map(Json::as_object)
        .flat_map(|m| m.keys());
    for key in keys {
        if !columns.iter().any(|c| c == key) {
            columns.push(key.clone());
        }
    }
    let rows = docs
        .iter()
        .map(|doc| {
            columns
                .iter()
                .map(|c| match doc.get(c) {
                    Some(v) => ejson_cell(v),
                    None => other("missing", ""),
                })
                .collect()
        })
        .collect();
    (columns, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::DangerReason;
    use serde_json::json;

    fn orders() -> DocTarget {
        DocTarget {
            database: "shop".into(),
            collection: "orders".into(),
        }
    }

    #[test]
    fn doc_write_kind_and_preview() {
        let t = orders();
        let del = DocWrite::DeleteByIds {
            ids: vec![
                r#"{"$oid":"64b000000000000000000001"}"#.into(),
                r#"{"$numberInt":"2"}"#.into(),
            ],
        };
        assert_eq!(
            del.kind(&t),
            StatementKind::Dangerous(DangerReason::DeleteDocuments {
                collection: "orders".into(),
                count: 2
            })
        );
        assert_eq!(
            del.preview(&t),
            r#"db.orders.deleteMany({_id: {$in: [{"$oid":"64b000000000000000000001"}, {"$numberInt":"2"}]}})"#
        );
        let drop = DocWrite::DropIndex { name: "a_1".into() };
        assert_eq!(
            drop.kind(&t),
            StatementKind::Dangerous(DangerReason::DropOther {
                kind: "index".into(),
                name: "a_1".into()
            })
        );
        assert_eq!(drop.preview(&t), r#"db.orders.dropIndex("a_1")"#);
        let create = DocWrite::CreateIndex {
            keys: "{a: 1}".into(),
            options: IndexOptions {
                name: Some("by_a".into()),
                unique: true,
                sparse: true,
                ttl_secs: Some(60),
            },
        };
        assert_eq!(create.kind(&t), StatementKind::Ddl);
        assert_eq!(
            create.preview(&t),
            r#"db.orders.createIndex({a: 1}, {name: "by_a", unique: true, sparse: true, expireAfterSeconds: 60})"#
        );
        let plain = DocWrite::CreateIndex {
            keys: "{a: 1}".into(),
            options: IndexOptions::default(),
        };
        assert_eq!(plain.preview(&t), "db.orders.createIndex({a: 1})");
        let insert = DocWrite::Insert {
            documents: "{a: 1}".into(),
        };
        assert_eq!(insert.kind(&t), StatementKind::Write);
        assert_eq!(insert.preview(&t), "db.orders.insertMany([{a: 1}])");
        let insert = DocWrite::Insert {
            documents: " [{a: 1}, {a: 2}]".into(),
        };
        assert_eq!(insert.preview(&t), "db.orders.insertMany([{a: 1}, {a: 2}])");
        let replace = DocWrite::ReplaceById {
            id: "1".into(),
            document: "{_id: 1, a: 2}".into(),
            expected: Some(r#"{"_id":{"$numberInt":"1"},"a":{"$numberInt":"1"}}"#.into()),
        };
        assert_eq!(replace.kind(&t), StatementKind::Write);
        assert_eq!(
            replace.preview(&t),
            "db.orders.replaceOne({_id: 1}, {_id: 1, a: 2})"
        );
        let set = DocWrite::SetFields {
            id: "1".into(),
            set: vec![("a.b".into(), "2".into()), ("c".into(), r#""x""#.into())],
            unset: vec!["d".into()],
        };
        assert_eq!(set.kind(&t), StatementKind::Write);
        assert_eq!(
            set.preview(&t),
            r#"db.orders.updateOne({_id: 1}, {$set: {"a.b": 2, "c": "x"}, $unset: {"d": ""}})"#
        );
        let only_unset = DocWrite::SetFields {
            id: "1".into(),
            set: vec![],
            unset: vec!["d".into()],
        };
        assert_eq!(
            only_unset.preview(&t),
            r#"db.orders.updateOne({_id: 1}, {$unset: {"d": ""}})"#
        );
    }

    #[test]
    fn replace_by_id_expected_is_optional_on_the_wire() {
        let old: DocWrite =
            serde_json::from_str(r#"{"t":"replace_by_id","v":{"id":"1","document":"{a: 1}"}}"#)
                .unwrap();
        assert_eq!(
            old,
            DocWrite::ReplaceById {
                id: "1".into(),
                document: "{a: 1}".into(),
                expected: None
            }
        );
        let guarded = DocWrite::ReplaceById {
            id: "1".into(),
            document: "{a: 1}".into(),
            expected: Some(r#"{"a":{"$numberInt":"0"}}"#.into()),
        };
        let text = serde_json::to_string(&guarded).unwrap();
        assert!(text.contains(r#""expected":"{\"a\""#), "{text}");
        assert_eq!(serde_json::from_str::<DocWrite>(&text).unwrap(), guarded);
        // The preview stays the operation itself (the guard is not shown).
        assert_eq!(
            guarded.preview(&orders()),
            "db.orders.replaceOne({_id: 1}, {a: 1})"
        );
    }

    #[test]
    fn doc_write_preview_cuts_each_argument_at_200_chars() {
        let t = orders();
        let long = format!("{{a: \"{}\"}}", "x".repeat(1_000));
        let ids: Vec<String> = (0..100).map(|i| i.to_string()).collect();
        for op in [
            DocWrite::Insert {
                documents: long.clone(),
            },
            DocWrite::ReplaceById {
                id: "x".repeat(300),
                document: long.clone(),
                expected: None,
            },
            DocWrite::DeleteByIds { ids },
            DocWrite::CreateIndex {
                keys: long.clone(),
                options: IndexOptions::default(),
            },
            DocWrite::DropIndex {
                name: "n".repeat(300),
            },
        ] {
            let preview = op.preview(&t);
            let args = preview
                .strip_prefix("db.orders.")
                .and_then(|p| p.split_once('('))
                .map(|(_, a)| a.strip_suffix(')').unwrap())
                .unwrap();
            for arg in args.split(", {") {
                assert!(arg.chars().count() <= 200, "{op:?}: {arg}");
            }
            assert!(preview.contains('…'), "{preview}");
        }
    }

    #[test]
    fn doc_write_preview_quotes_unusual_collection_names() {
        let t = DocTarget {
            database: "d".into(),
            collection: "my-orders".into(),
        };
        assert_eq!(
            DocWrite::DropIndex { name: "a".into() }.preview(&t),
            r#"db.getCollection("my-orders").dropIndex("a")"#
        );
    }

    #[test]
    fn ejson_cell_maps_types() {
        assert_eq!(
            ejson_cell(&json!({"$numberLong": "9007199254740993"})),
            IpcValue::BigInt("9007199254740993".into())
        );
        assert_eq!(ejson_cell(&json!({"$numberLong": "5"})), IpcValue::Int(5));
        assert_eq!(ejson_cell(&json!({"$numberInt": "-7"})), IpcValue::Int(-7));
        assert_eq!(
            ejson_cell(&json!({"$numberDecimal": "0.1"})),
            IpcValue::Decimal("0.1".into())
        );
        assert_eq!(
            ejson_cell(&json!({"$oid": "64b000000000000000000001"})),
            IpcValue::Other {
                type_name: "objectId".into(),
                text: "64b000000000000000000001".into()
            }
        );
        let ts = chrono::DateTime::parse_from_rfc3339("1969-12-31T23:59:59+00:00").unwrap();
        assert_eq!(
            ejson_cell(&json!({"$date": {"$numberLong": "-1000"}})),
            IpcValue::Timestamp("1969-12-31T23:59:59+00:00".into())
        );
        assert_eq!(
            ejson_cell(&json!({"$date": {"$numberLong": "-1000"}})),
            Value::Timestamp(ts).to_ipc()
        );
        assert_eq!(
            ejson_cell(&json!({"$date": {"$numberLong": "1500"}})),
            IpcValue::Timestamp("1970-01-01T00:00:01.500+00:00".into())
        );
        assert_eq!(
            ejson_cell(&json!({"$date": "2024-01-02T03:04:05.006Z"})),
            IpcValue::Timestamp("2024-01-02T03:04:05.006+00:00".into())
        );
        assert_eq!(
            ejson_cell(&json!({"$numberDouble": "1.5"})),
            IpcValue::Float(1.5)
        );
        assert_eq!(
            ejson_cell(&json!({"$numberDouble": "-0.0"})),
            IpcValue::Float(-0.0)
        );
        for text in ["NaN", "Infinity", "-Infinity"] {
            assert_eq!(
                ejson_cell(&json!({"$numberDouble": text})),
                IpcValue::Other {
                    type_name: "float".into(),
                    text: text.into()
                }
            );
        }
        assert_eq!(
            ejson_cell(&json!({"$binary": {"base64": "AP8=", "subType": "00"}})),
            IpcValue::Bytes { hex: "00ff".into() }
        );
        let big = base64_encode(&[7u8; 2_000]);
        assert!(matches!(
            ejson_cell(&json!({"$binary": {"base64": big, "subType": "04"}})),
            IpcValue::BytesPreview { len: 2_000, .. }
        ));
        let other = |type_name: &str, text: &str| IpcValue::Other {
            type_name: type_name.into(),
            text: text.into(),
        };
        assert_eq!(
            ejson_cell(&json!({"$timestamp": {"t": 5, "i": 1}})),
            other("timestamp", "Timestamp(5, 1)")
        );
        assert_eq!(
            ejson_cell(&json!({"$regularExpression": {"pattern": "^a", "options": "i"}})),
            other("regex", "/^a/i")
        );
        assert_eq!(
            ejson_cell(&json!({"$minKey": 1})),
            other("minKey", "MinKey")
        );
        assert_eq!(
            ejson_cell(&json!({"$maxKey": 1})),
            other("maxKey", "MaxKey")
        );
        assert_eq!(ejson_cell(&json!({"$symbol": "s"})), other("symbol", "s"));
        assert_eq!(ejson_cell(&json!({"$code": "f()"})), other("code", "f()"));
        assert_eq!(
            ejson_cell(&json!({"$code": "f()", "$scope": {}})),
            other("code", "f()")
        );
        assert_eq!(ejson_cell(&json!(null)), IpcValue::Null);
        assert_eq!(ejson_cell(&json!(true)), IpcValue::Bool(true));
        assert_eq!(ejson_cell(&json!("hi")), IpcValue::Text("hi".into()));
        assert_eq!(ejson_cell(&json!(3)), IpcValue::Int(3));
        assert_eq!(ejson_cell(&json!(2.5)), IpcValue::Float(2.5));
        assert_eq!(
            ejson_cell(&json!({"a": {"$numberInt": "1"}})),
            IpcValue::Json(r#"{"a":{"$numberInt":"1"}}"#.into())
        );
        assert_eq!(ejson_cell(&json!([1, 2])), IpcValue::Json("[1,2]".into()));
        assert!(matches!(
            ejson_cell(&json!({"k": "x".repeat(70_000)})),
            IpcValue::TextPreview { .. }
        ));
        assert!(matches!(
            ejson_cell(&json!("x".repeat(70_000))),
            IpcValue::TextPreview { .. }
        ));
        // Malformed wrappers stay visible as JSON rather than being dropped.
        assert_eq!(
            ejson_cell(&json!({"$numberLong": "x"})),
            IpcValue::Json(r#"{"$numberLong":"x"}"#.into())
        );
    }

    #[test]
    fn flatten_page_id_first_union_order() {
        let docs = vec![
            json!({"b": {"$numberInt": "1"}, "_id": {"$oid": "64b000000000000000000001"}}),
            json!({"a": null}),
        ];
        let (columns, rows) = flatten_page(&docs);
        assert_eq!(columns, ["_id", "b", "a"]);
        let missing = IpcValue::Other {
            type_name: "missing".into(),
            text: String::new(),
        };
        assert_eq!(rows[0][2], missing);
        assert_eq!(rows[1][0], missing);
        assert_eq!(rows[1][1], missing);
        assert_eq!(rows[1][2], IpcValue::Null);
        assert_ne!(missing, IpcValue::Null);
        assert_eq!(rows[0][1], IpcValue::Int(1));
        // Without any `_id` there is no `_id` column.
        let (columns, _) = flatten_page(&[json!({"x": 1})]);
        assert_eq!(columns, ["x"]);
        assert_eq!(flatten_page(&[]), (vec![], vec![]));
    }

    #[test]
    fn flatten_page_keeps_first_seen_order_within_a_document() {
        let doc: Json = serde_json::from_str(r#"{"b": 1, "_id": 2, "a": 3}"#).unwrap();
        let (columns, rows) = flatten_page(&[doc]);
        assert_eq!(columns, ["_id", "b", "a"]);
        assert_eq!(
            rows[0],
            [IpcValue::Int(2), IpcValue::Int(1), IpcValue::Int(3)]
        );
    }

    #[test]
    fn ejson_objects_keep_insertion_order() {
        // BSON field order is data: a document saved unchanged must keep it.
        let text = r#"{"z":{"$numberInt":"1"},"_id":{"$oid":"64b000000000000000000001"},"a":{"y":1,"b":2}}"#;
        let doc: Json = serde_json::from_str(text).unwrap();
        let keys: Vec<&str> = doc
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["z", "_id", "a"]);
        assert_eq!(doc.to_string(), text);
        assert_eq!(
            ejson_cell(&doc["a"]),
            IpcValue::Json(r#"{"y":1,"b":2}"#.into())
        );
    }

    #[test]
    fn doc_column_is_one_bson_column() {
        let c = doc_column();
        assert_eq!((c.name.as_str(), c.db_type.as_str()), ("document", "bson"));
        assert!(!c.is_primary_key);
        assert!(c.source_table.is_none());
    }

    #[test]
    fn document_types_serialize_tagged() {
        let op = DocWrite::SetFields {
            id: "1".into(),
            set: vec![("a".into(), "2".into())],
            unset: vec![],
        };
        let json = serde_json::to_value(&op).unwrap();
        assert_eq!(
            json,
            json!({"t": "set_fields", "v": {"id": "1", "set": [["a", "2"]], "unset": []}})
        );
        assert_eq!(serde_json::from_value::<DocWrite>(json).unwrap(), op);
        assert_eq!(
            serde_json::to_value(CollectionKind::TimeSeries).unwrap(),
            "time_series"
        );
        assert_eq!(
            serde_json::to_value(JsonInput::IndexKeys).unwrap(),
            "index_keys"
        );
        assert_eq!(
            serde_json::to_value(ExplainVerbosity::ExecutionStats).unwrap(),
            "execution_stats"
        );
        assert_eq!(
            serde_json::to_value(DocWriteResult::IndexDropped).unwrap(),
            json!({"t": "index_dropped"})
        );
    }

    fn base64_encode(bytes: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    /// Compile-time check that the document trait is usable as a trait object.
    #[allow(dead_code)]
    struct ObjectSafe {
        conn: Box<dyn DocumentConnection>,
    }
}
