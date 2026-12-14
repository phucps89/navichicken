//! In-memory MongoDB-like driver used as a test double above the document
//! traits. [`FakeDocs`] is the [`Driver`], the [`Connection`] and the
//! [`DocumentConnection`] at once; every handle cloned from one `FakeDocs`
//! shares the same collections and records.
//!
//! Test-only simplifications (the real shell-JSON parser and the pipeline
//! guard come with the Mongo driver):
//! - Every text is strict JSON (`serde_json`); documents and ids are
//!   canonical Extended JSON compared as JSON values.
//! - Filters only test equality of (dotted) fields; projection and sort are
//!   ignored. `aggregate` runs `$match` (equality), `$skip` and `$limit` and
//!   passes documents through every other stage.
//! - `classify_aggregate` only looks for a top-level `$out` / `$merge` key in
//!   each stage.
//! - Writes follow the real driver's rules that tests rely on: a replaced
//!   document cannot change `_id` (`mongo.id_changed`), `_id_` cannot be
//!   dropped (`mongo.cannot_drop_id_index`), a replace or update that matches
//!   nothing gives `edit.affected_rows_mismatch` (so does a `ReplaceById`
//!   whose `expected` snapshot is not the stored document, compared as
//!   JSON text, field order included), an update with nothing to
//!   set or unset gives `edit.no_changes`, and a field path with an empty
//!   segment or one starting with `$` is `mongo.json_invalid` (`what` =
//!   `path`). Every write that gets past the read-only check is recorded
//!   ([`FakeDocs::writes`]).
//! - [`FakeDocs::slow_find`] makes `find` and `aggregate` wait unless the
//!   operation's canceller fires (`db.query_canceled`).
//! - Read-only comes from [`FakeDocs::read_only`] or the connection config.

use async_trait::async_trait;
use nc_core::document::{
    AggregateRequest, CollectionInfo, CollectionKind, DocTarget, DocWrite, DocWriteResult,
    DocumentConnection, ExplainTarget, ExplainVerbosity, FindRequest, IndexInfo, JsonInput,
    doc_column,
};
use nc_core::{
    Capabilities, ConnectParams, Connection, ConnectionConfig, DataSourceKind, Driver, DriverInfo,
    ExecEvent, ExecOptions, ExecSink, NcError, NcResult, Paradigm, QueryCanceller, ServerInfo,
    StatementKind, Value, codes,
};
use serde_json::{Map, Value as Json, json};
use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Debug)]
struct Collection {
    kind: CollectionKind,
    docs: Vec<Json>,
    /// Indexes other than `_id_`.
    indexes: Vec<IndexInfo>,
}

#[derive(Debug, Default)]
struct State {
    collections: BTreeMap<(String, String), Collection>,
    writes: Vec<(DocTarget, DocWrite)>,
    slow_find: Option<Duration>,
    cancels: HashMap<String, Arc<Notify>>,
    next_oid: u64,
}

impl Default for Collection {
    fn default() -> Self {
        Self {
            kind: CollectionKind::Collection,
            docs: Vec::new(),
            indexes: Vec::new(),
        }
    }
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key(t: &DocTarget) -> (String, String) {
    (t.database.clone(), t.collection.clone())
}

/// `text` parsed as strict JSON of the shape `what` needs; empty filter,
/// projection, sort and index keys mean `{}`.
fn parse(text: &str, what: JsonInput) -> NcResult<Json> {
    let what_name = serde_json::to_value(what)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let invalid = |line: usize, column: usize| {
        NcError::new(codes::MONGO_JSON_INVALID)
            .with_param("what", &what_name)
            .with_param("line", line)
            .with_param("column", column)
    };
    let empty_is_doc = matches!(
        what,
        JsonInput::Filter | JsonInput::Projection | JsonInput::Sort | JsonInput::IndexKeys
    );
    if text.trim().is_empty() && empty_is_doc {
        return Ok(Json::Object(Map::new()));
    }
    let v: Json = serde_json::from_str(text)
        .map_err(|e| invalid(e.line(), e.column()).with_detail(e.to_string()))?;
    let fits = match what {
        JsonInput::Filter
        | JsonInput::Projection
        | JsonInput::Sort
        | JsonInput::Document
        | JsonInput::IndexKeys => v.is_object(),
        JsonInput::Pipeline => v.is_array(),
        JsonInput::Documents => v.is_array() || v.is_object(),
        JsonInput::Value => true,
    };
    if fits { Ok(v) } else { Err(invalid(1, 1)) }
}

/// The value at a dotted `path` of `doc`.
fn get_path<'a>(doc: &'a Json, path: &str) -> Option<&'a Json> {
    path.split('.').try_fold(doc, |v, part| v.get(part))
}

fn matches(doc: &Json, filter: &Json) -> bool {
    filter
        .as_object()
        .is_none_or(|f| f.iter().all(|(k, v)| get_path(doc, k) == Some(v)))
}

fn set_path(doc: &mut Json, path: &str, value: Json) {
    let mut parts: Vec<&str> = path.split('.').collect();
    let last = parts.pop().unwrap_or_default();
    let mut cur = doc;
    for part in parts {
        let Some(obj) = cur.as_object_mut() else {
            return;
        };
        cur = obj.entry(part).or_insert_with(|| Json::Object(Map::new()));
    }
    if let Some(obj) = cur.as_object_mut() {
        obj.insert(last.to_owned(), value);
    }
}

fn unset_path(doc: &mut Json, path: &str) -> bool {
    let mut parts: Vec<&str> = path.split('.').collect();
    let last = parts.pop().unwrap_or_default();
    let parent = parts
        .into_iter()
        .try_fold(&mut *doc, |v, part| v.get_mut(part));
    parent
        .and_then(Json::as_object_mut)
        .is_some_and(|obj| obj.remove(last).is_some())
}

/// A dotted field path must address a field: no empty segment, none
/// starting with `$` (`mongo.json_invalid`, `what` = `path`, as the Mongo
/// driver).
fn check_path(path: &str) -> NcResult<()> {
    let mut column = 1;
    for segment in path.split('.') {
        if segment.is_empty() || segment.starts_with('$') {
            return Err(NcError::new(codes::MONGO_JSON_INVALID)
                .with_param("what", "path")
                .with_param("path", path)
                .with_param("line", 1)
                .with_param("column", column));
        }
        column += segment.chars().count() + 1;
    }
    Ok(())
}

fn read_only_blocked() -> NcError {
    NcError::new(codes::SAFETY_READ_ONLY_BLOCKED)
}

fn mismatch(actual: u64) -> NcError {
    NcError::new(codes::EDIT_AFFECTED_ROWS_MISMATCH)
        .with_param("statement", 1)
        .with_param("expected", 1)
        .with_param("actual", actual)
}

/// The server's default name of an index on `keys` (`a_1_b_-1`).
fn index_name(keys: &Json) -> String {
    keys.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            format!(
                "{k}_{}",
                v.as_str().map_or_else(|| v.to_string(), str::to_owned)
            )
        })
        .collect::<Vec<_>>()
        .join("_")
}

fn id_index() -> IndexInfo {
    IndexInfo {
        name: "_id_".into(),
        keys: r#"{"_id":{"$numberInt":"1"}}"#.into(),
        unique: false,
        sparse: false,
        ttl_secs: None,
    }
}

/// Configurable in-memory MongoDB-like driver (see the module docs).
#[derive(Debug, Clone)]
pub struct FakeDocs {
    info: DriverInfo,
    state: Shared,
    read_only: bool,
}

impl Default for FakeDocs {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDocs {
    pub fn new() -> Self {
        Self {
            info: DriverInfo {
                kind: DataSourceKind::Mongo,
                display_name: "Fake MongoDB",
                default_port: 27017,
                paradigm: Paradigm::Document,
                capabilities: Capabilities::QUERY
                    | Capabilities::BROWSE
                    | Capabilities::EDIT_DATA
                    | Capabilities::CANCEL_QUERY,
            },
            state: Arc::default(),
            read_only: false,
        }
    }

    /// Adds (or replaces) a collection holding `docs` (canonical Extended
    /// JSON documents).
    pub fn with_collection(self, target: DocTarget, docs: Vec<Json>) -> Self {
        self.with_kind(target, CollectionKind::Collection, docs)
    }

    /// Adds (or replaces) a view showing `docs`: listed with
    /// [`CollectionKind::View`], read like a collection.
    pub fn with_view(self, target: DocTarget, docs: Vec<Json>) -> Self {
        self.with_kind(target, CollectionKind::View, docs)
    }

    fn with_kind(self, target: DocTarget, kind: CollectionKind, docs: Vec<Json>) -> Self {
        lock(&self.state).collections.insert(
            key(&target),
            Collection {
                kind,
                docs,
                indexes: Vec::new(),
            },
        );
        self
    }

    /// Refuses writes like a read-only connection (connections made by
    /// `connect` are read-only also when their config says so).
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Every write that got past the read-only check, in order.
    pub fn writes(&self) -> Vec<(DocTarget, DocWrite)> {
        lock(&self.state).writes.clone()
    }

    /// `find` and `aggregate` wait `delay` before answering, unless their
    /// canceller fires first.
    pub fn slow_find(&self, delay: Duration) -> &Self {
        lock(&self.state).slow_find = Some(delay);
        self
    }

    fn cancel_signal(&self, op_tag: &str) -> Arc<Notify> {
        Arc::clone(
            lock(&self.state)
                .cancels
                .entry(op_tag.to_owned())
                .or_default(),
        )
    }

    fn docs(&self, t: &DocTarget) -> Vec<Json> {
        lock(&self.state)
            .collections
            .get(&key(t))
            .map(|c| c.docs.clone())
            .unwrap_or_default()
    }

    /// Waits out [`FakeDocs::slow_find`] (cancellable), then streams `docs`.
    async fn stream(
        &self,
        docs: Vec<Json>,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
        op_tag: &str,
    ) -> NcResult<()> {
        let signal = self.cancel_signal(op_tag);
        let cancelled = signal.notified();
        let delay = lock(&self.state).slow_find;
        if let Some(delay) = delay {
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = cancelled => return Err(NcError::new(codes::QUERY_CANCELED)),
            }
        }
        let start = ExecEvent::ResultStart {
            columns: vec![doc_column()],
        };
        if sink.on_event(start).is_break() {
            return Ok(());
        }
        let rows: Vec<Vec<Value>> = docs.into_iter().map(|d| vec![Value::Json(d)]).collect();
        for batch in rows.chunks(opts.fetch_batch.max(1)) {
            if let ControlFlow::Break(()) = sink.on_event(ExecEvent::Rows(batch.to_vec())) {
                return Ok(());
            }
        }
        let _ = sink.on_event(ExecEvent::ResultEnd {
            affected: None,
            last_insert_id: None,
        });
        Ok(())
    }
}

#[async_trait]
impl Driver for FakeDocs {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn validate(&self, _cfg: &ConnectionConfig) -> NcResult<()> {
        Ok(())
    }

    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>> {
        Ok(Box::new(Self {
            read_only: self.read_only || params.config.read_only,
            ..self.clone()
        }))
    }
}

#[async_trait]
impl Connection for FakeDocs {
    async fn ping(&self) -> NcResult<Duration> {
        Ok(Duration::ZERO)
    }

    async fn server_info(&self) -> NcResult<ServerInfo> {
        Ok(ServerInfo {
            product: "MongoDB".into(),
            version: "7.0.0".into(),
        })
    }

    async fn close(&self) {}

    fn as_document(&self) -> Option<&dyn DocumentConnection> {
        Some(self)
    }
}

/// Applies one write to the store.
fn apply(st: &mut State, t: &DocTarget, op: &DocWrite) -> NcResult<DocWriteResult> {
    let next_oid = &mut st.next_oid;
    let coll = st.collections.entry(key(t)).or_default();
    let find_id = |docs: &[Json], id: &Json| docs.iter().position(|d| d.get("_id") == Some(id));
    Ok(match op {
        DocWrite::Insert { documents } => {
            let docs = match parse(documents, JsonInput::Documents)? {
                Json::Array(docs) => docs,
                doc => vec![doc],
            };
            let count = docs.len() as u64;
            for mut doc in docs {
                if doc.get("_id").is_none() {
                    *next_oid += 1;
                    let mut with_id = Map::new();
                    with_id.insert("_id".into(), json!({"$oid": format!("{:024x}", *next_oid)}));
                    with_id.extend(doc.as_object_mut().map(std::mem::take).unwrap_or_default());
                    doc = Json::Object(with_id);
                }
                coll.docs.push(doc);
            }
            DocWriteResult::Inserted { count }
        }
        DocWrite::ReplaceById {
            id,
            document,
            expected,
        } => {
            let id = parse(id, JsonInput::Value)?;
            let expected = expected
                .as_deref()
                .map(|e| parse(e, JsonInput::Document))
                .transpose()?;
            let mut doc = parse(document, JsonInput::Document)?;
            match doc.get("_id") {
                Some(other) if *other != id => return Err(NcError::new(codes::MONGO_ID_CHANGED)),
                Some(_) => {}
                None => {
                    let mut with_id = Map::new();
                    with_id.insert("_id".into(), id.clone());
                    with_id.extend(doc.as_object_mut().map(std::mem::take).unwrap_or_default());
                    doc = Json::Object(with_id);
                }
            }
            let i = find_id(&coll.docs, &id).ok_or_else(|| mismatch(0))?;
            // As text: `Json` equality ignores field order, the server's does not.
            let text = |v: &Json| serde_json::to_vec(v).ok();
            if expected.is_some_and(|e| text(&e) != text(&coll.docs[i])) {
                return Err(mismatch(0));
            }
            let modified = u64::from(coll.docs[i] != doc);
            coll.docs[i] = doc;
            DocWriteResult::Updated {
                matched: 1,
                modified,
            }
        }
        DocWrite::SetFields { id, set, unset } => {
            if set.is_empty() && unset.is_empty() {
                return Err(NcError::new(codes::EDIT_NO_CHANGES));
            }
            for path in set.iter().map(|(path, _)| path).chain(unset) {
                check_path(path)?;
            }
            let id = parse(id, JsonInput::Value)?;
            let set = set
                .iter()
                .map(|(path, value)| Ok((path, parse(value, JsonInput::Value)?)))
                .collect::<NcResult<Vec<_>>>()?;
            let i = find_id(&coll.docs, &id).ok_or_else(|| mismatch(0))?;
            let before = coll.docs[i].clone();
            for (path, value) in set {
                set_path(&mut coll.docs[i], path, value);
            }
            for path in unset {
                unset_path(&mut coll.docs[i], path);
            }
            DocWriteResult::Updated {
                matched: 1,
                modified: u64::from(coll.docs[i] != before),
            }
        }
        DocWrite::DeleteByIds { ids } => {
            let ids = ids
                .iter()
                .map(|id| parse(id, JsonInput::Value))
                .collect::<NcResult<Vec<_>>>()?;
            let before = coll.docs.len();
            coll.docs
                .retain(|d| !d.get("_id").is_some_and(|id| ids.contains(id)));
            DocWriteResult::Deleted {
                count: (before - coll.docs.len()) as u64,
            }
        }
        DocWrite::CreateIndex { keys, options } => {
            let keys = parse(keys, JsonInput::IndexKeys)?;
            let name = options.name.clone().unwrap_or_else(|| index_name(&keys));
            coll.indexes.retain(|i| i.name != name);
            coll.indexes.push(IndexInfo {
                name: name.clone(),
                keys: keys.to_string(),
                unique: options.unique,
                sparse: options.sparse,
                ttl_secs: options
                    .ttl_secs
                    .map(|t| i64::try_from(t).unwrap_or(i64::MAX)),
            });
            DocWriteResult::IndexCreated { name }
        }
        DocWrite::DropIndex { name } => {
            if name == "_id_" {
                return Err(NcError::new(codes::MONGO_CANNOT_DROP_ID_INDEX));
            }
            let before = coll.indexes.len();
            coll.indexes.retain(|i| i.name != *name);
            if coll.indexes.len() == before {
                return Err(NcError::new(codes::OBJECT_NOT_FOUND).with_param("name", name));
            }
            DocWriteResult::IndexDropped
        }
    })
}

#[async_trait]
impl DocumentConnection for FakeDocs {
    async fn list_databases(&self) -> NcResult<Vec<String>> {
        let mut dbs: Vec<String> = lock(&self.state)
            .collections
            .keys()
            .map(|(db, _)| db.clone())
            .collect();
        dbs.dedup();
        Ok(dbs)
    }

    async fn list_collections(&self, db: &str) -> NcResult<Vec<CollectionInfo>> {
        Ok(lock(&self.state)
            .collections
            .iter()
            .filter(|((d, _), _)| d == db)
            .map(|((_, name), c)| CollectionInfo {
                name: name.clone(),
                kind: c.kind,
            })
            .collect())
    }

    async fn list_indexes(&self, t: &DocTarget) -> NcResult<Vec<IndexInfo>> {
        let st = lock(&self.state);
        let mut out = vec![id_index()];
        if let Some(c) = st.collections.get(&key(t)) {
            out.extend(c.indexes.iter().cloned());
        }
        Ok(out)
    }

    async fn find(
        &self,
        req: &FindRequest,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
        op_tag: &str,
    ) -> NcResult<()> {
        let filter = parse(&req.filter, JsonInput::Filter)?;
        parse(&req.projection, JsonInput::Projection)?;
        parse(&req.sort, JsonInput::Sort)?;
        let docs: Vec<Json> = self
            .docs(&req.target)
            .into_iter()
            .filter(|d| matches(d, &filter))
            .skip(usize::try_from(req.skip).unwrap_or(usize::MAX))
            .take(
                req.limit
                    .map_or(usize::MAX, |l| usize::try_from(l).unwrap_or(usize::MAX)),
            )
            .collect();
        self.stream(docs, opts, sink, op_tag).await
    }

    async fn aggregate(
        &self,
        req: &AggregateRequest,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
        op_tag: &str,
    ) -> NcResult<()> {
        if self.read_only && self.classify_aggregate(&req.pipeline)?.is_write() {
            return Err(read_only_blocked());
        }
        let pipeline = parse(&req.pipeline, JsonInput::Pipeline)?;
        let mut docs = self.docs(&req.target);
        for stage in pipeline.as_array().into_iter().flatten() {
            if let Some(filter) = stage.get("$match") {
                docs.retain(|d| matches(d, filter));
            } else if let Some(n) = stage.get("$skip").and_then(Json::as_u64) {
                docs = docs.into_iter().skip(n as usize).collect();
            } else if let Some(n) = stage.get("$limit").and_then(Json::as_u64) {
                docs.truncate(n as usize);
            }
        }
        self.stream(docs, opts, sink, op_tag).await
    }

    async fn explain(&self, target: &ExplainTarget, v: ExplainVerbosity) -> NcResult<Json> {
        let t = match target {
            ExplainTarget::Find(f) => &f.target,
            ExplainTarget::Aggregate(a) => &a.target,
        };
        let mut plan = json!({
            "queryPlanner": {
                "namespace": format!("{}.{}", t.database, t.collection),
                "winningPlan": {"stage": "COLLSCAN"},
            }
        });
        if v == ExplainVerbosity::ExecutionStats {
            plan["executionStats"] = json!({"nReturned": self.docs(t).len()});
        }
        Ok(plan)
    }

    async fn count(&self, t: &DocTarget, filter: &str) -> NcResult<u64> {
        let filter = parse(filter, JsonInput::Filter)?;
        Ok(self.docs(t).iter().filter(|d| matches(d, &filter)).count() as u64)
    }

    async fn write(&self, t: &DocTarget, op: &DocWrite) -> NcResult<DocWriteResult> {
        if self.read_only {
            return Err(read_only_blocked());
        }
        let mut st = lock(&self.state);
        st.writes.push((t.clone(), op.clone()));
        apply(&mut st, t, op)
    }

    fn classify_aggregate(&self, pipeline: &str) -> NcResult<StatementKind> {
        let stages = parse(pipeline, JsonInput::Pipeline)?;
        let writes = stages
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s.get("$out").is_some() || s.get("$merge").is_some());
        Ok(if writes {
            StatementKind::Write
        } else {
            StatementKind::Read
        })
    }

    fn canceller(&self, op_tag: &str) -> Arc<dyn QueryCanceller> {
        Arc::new(FakeDocsCanceller {
            signal: self.cancel_signal(op_tag),
        })
    }

    fn render_document(&self, canonical: &Json) -> NcResult<String> {
        serde_json::to_string_pretty(canonical)
            .map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))
    }

    fn check_json(&self, text: &str, what: JsonInput) -> NcResult<()> {
        parse(text, what).map(drop)
    }
}

struct FakeDocsCanceller {
    signal: Arc<Notify>,
}

#[async_trait]
impl QueryCanceller for FakeDocsCanceller {
    async fn cancel(&self) -> NcResult<()> {
        // Like `killOp`: only affects an operation running now.
        self.signal.notify_waiters();
        Ok(())
    }
}
