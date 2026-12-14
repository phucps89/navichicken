//! The read side of [`MongoConnection`] as a [`DocumentConnection`]: the
//! explorer listings, `find`, `aggregate`, `explain`, `count`, and
//! cancelling with `killOp` (`write` is [`crate::write`]).
//!
//! * Query texts are shell-JSON ([`shell_json::parse`]); a bad one is
//!   `mongo.json_invalid` before anything is sent.
//! * Documents read from a cursor are converted from their bytes element
//!   by element, never through serde, which would read a sub-document
//!   holding an Extended JSON wrapper key as the wrapped value
//!   ([`current_document`]). Command replies (`explain`) are converted the
//!   same way by the driver (`run_command` returns `RawDocumentBuf` →
//!   `Document`).
//! * `find` and `aggregate` stream each document as canonical Extended JSON
//!   in one [`doc_column`] column, [`ExecOptions::fetch_batch`] rows per
//!   [`ExecEvent::Rows`] (also the server's batch size). A sink `Break` drops
//!   the cursor (the driver then sends `killCursors`) and returns `Ok(())`.
//!   The result caps (rows, bytes) are the sink's: the result buffer answers
//!   `Break` once full, as with every Phase 1 driver.
//! * Both are tagged with `comment = op_tag` and registered under the tag
//!   ([`Running`]) before the command is sent. [`DocumentConnection::canceller`]
//!   marks the registered operation cancelled, then finds it in
//!   `$currentOp` and stops it with `killOp`. The mark covers what `killOp`
//!   cannot reach: an operation the server has not registered yet, and a
//!   cursor idle between two `getMore`s. The stream checks it after the
//!   first command and before each read, and the operation fails with
//!   `db.query_canceled` (its cursor is dropped and killed, as on `Break`).
//! * On a read-only connection a pipeline holding a write stage (`$out`,
//!   `$merge`, or a stage the guard cannot classify) is refused with
//!   `safety.read_only_blocked` (`params.stage`) before anything is sent, by
//!   `aggregate` and `explain` alike.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bson::{Bson, Document, doc};
use mongodb::error::ErrorKind;
use mongodb::{Client, Cursor};
use nc_core::document::{
    AggregateRequest, CollectionInfo, CollectionKind, DocTarget, DocWrite, DocWriteResult,
    DocumentConnection, ExplainTarget, ExplainVerbosity, FindRequest, IndexInfo, JsonInput,
    doc_column,
};
use nc_core::{
    ExecEvent, ExecOptions, ExecSink, NcError, NcResult, QueryCanceller, StatementKind, Value,
    codes,
};
use serde_json::Value as Json;

use crate::connect::MongoConnection;
use crate::errors::map_err;
use crate::guard::{classify_pipeline, pipeline_write_stage};
use crate::shell_json;

/// Server error code of `listIndexes` on a view (`CommandNotSupportedOnView`).
const COMMAND_NOT_SUPPORTED_ON_VIEW: i32 = 166;
/// Server error code of a collection that does not exist (`NamespaceNotFound`).
const NAMESPACE_NOT_FOUND: i32 = 26;

/// The tagged `find` / `aggregate` operations running on one connection,
/// each with its cancelled flag. Shared with the connection's cancellers.
#[derive(Debug, Default, Clone)]
pub(crate) struct Running(Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>);

impl Running {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers the operation tagged `tag` until the guard is dropped.
    fn begin(&self, tag: &str) -> RunGuard {
        let cancelled = Arc::new(AtomicBool::new(false));
        self.lock().insert(tag.to_owned(), Arc::clone(&cancelled));
        RunGuard {
            running: self.clone(),
            tag: tag.to_owned(),
            cancelled,
        }
    }

    /// Marks the operation tagged `tag` cancelled; `false` when none runs
    /// (nothing is recorded then).
    fn cancel(&self, tag: &str) -> bool {
        match self.lock().get(tag) {
            Some(flag) => {
                flag.store(true, Ordering::Release);
                true
            }
            None => false,
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().len()
    }
}

/// One registered operation; unregisters it when dropped.
struct RunGuard {
    running: Running,
    tag: String,
    cancelled: Arc<AtomicBool>,
}

impl RunGuard {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// `db.query_canceled` once the operation was cancelled.
    fn check(&self) -> NcResult<()> {
        if self.is_cancelled() {
            return Err(NcError::new(codes::QUERY_CANCELED));
        }
        Ok(())
    }

    /// A driver error of this operation: `db.query_canceled` when it was
    /// cancelled (whatever the server said), else the mapped error.
    fn error(&self, e: &mongodb::error::Error) -> NcError {
        if self.is_cancelled() {
            return NcError::new(codes::QUERY_CANCELED).with_detail(e.kind.to_string());
        }
        map_err(e)
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut map = self.running.lock();
        // Only this operation's own entry (a reused tag may have replaced it).
        if map
            .get(&self.tag)
            .is_some_and(|flag| Arc::ptr_eq(flag, &self.cancelled))
        {
            map.remove(&self.tag);
        }
    }
}

fn internal(what: &str) -> NcError {
    NcError::new(codes::APP_INTERNAL).with_detail(format!("unexpected parse result: {what}"))
}

fn mongo_err(e: mongodb::error::Error) -> NcError {
    map_err(&e)
}

/// `text` parsed as a document (`Filter`, `Projection`, `Sort`).
fn parse_doc(text: &str, what: JsonInput) -> NcResult<Document> {
    match shell_json::parse(text, what)? {
        Bson::Document(d) => Ok(d),
        _ => Err(internal("document")),
    }
}

/// The stages of `text`. On a read-only connection a pipeline holding a
/// write stage is refused here, so nothing is sent.
fn checked_pipeline(text: &str, read_only: bool) -> NcResult<Vec<Document>> {
    let Bson::Array(stages) = shell_json::parse(text, JsonInput::Pipeline)? else {
        return Err(internal("pipeline"));
    };
    if read_only && let Some(stage) = pipeline_write_stage(&stages) {
        return Err(NcError::new(codes::SAFETY_READ_ONLY_BLOCKED).with_param("stage", stage));
    }
    stages
        .into_iter()
        .map(|s| match s {
            Bson::Document(d) => Ok(d),
            _ => Err(internal("stage")),
        })
        .collect()
}

/// The parsed parts of a [`FindRequest`].
struct FindParts {
    filter: Document,
    projection: Document,
    sort: Document,
    skip: u64,
    limit: Option<i64>,
}

impl FindParts {
    fn parse(req: &FindRequest) -> NcResult<Self> {
        Ok(Self {
            filter: parse_doc(&req.filter, JsonInput::Filter)?,
            projection: parse_doc(&req.projection, JsonInput::Projection)?,
            sort: parse_doc(&req.sort, JsonInput::Sort)?,
            skip: req.skip,
            limit: req.limit.map(|l| i64::try_from(l).unwrap_or(i64::MAX)),
        })
    }

    /// The `find` command explained by `explain`.
    fn command(self, collection: &str) -> Document {
        let mut cmd = doc! { "find": collection, "filter": self.filter };
        if !self.projection.is_empty() {
            cmd.insert("projection", self.projection);
        }
        if !self.sort.is_empty() {
            cmd.insert("sort", self.sort);
        }
        if self.skip > 0 {
            cmd.insert("skip", i64::try_from(self.skip).unwrap_or(i64::MAX));
        }
        if let Some(limit) = self.limit {
            cmd.insert("limit", limit);
        }
        cmd
    }
}

fn batch_size(opts: &ExecOptions) -> u32 {
    u32::try_from(opts.fetch_batch.max(1)).unwrap_or(u32::MAX)
}

fn verbosity(v: ExplainVerbosity) -> &'static str {
    match v {
        ExplainVerbosity::QueryPlanner => "queryPlanner",
        ExplainVerbosity::ExecutionStats => "executionStats",
    }
}

/// One `listCollections` entry (`nameOnly`: `name` and `type`).
fn collection_info(entry: &Document) -> Option<CollectionInfo> {
    let kind = match entry.get_str("type").unwrap_or("collection") {
        "view" => CollectionKind::View,
        "timeseries" => CollectionKind::TimeSeries,
        _ => CollectionKind::Collection,
    };
    Some(CollectionInfo {
        name: entry.get_str("name").ok()?.to_owned(),
        kind,
    })
}

/// A flag the server may store as a boolean or a number.
fn truthy(v: Option<&Bson>) -> bool {
    match v {
        Some(Bson::Boolean(b)) => *b,
        Some(Bson::Int32(n)) => *n != 0,
        Some(Bson::Int64(n)) => *n != 0,
        Some(Bson::Double(n)) => *n != 0.0,
        _ => false,
    }
}

/// One `listIndexes` entry.
fn index_info(spec: &Document) -> Option<IndexInfo> {
    let keys = spec.get_document("key").ok()?;
    let ttl_secs = match spec.get("expireAfterSeconds") {
        Some(Bson::Int32(n)) => Some(i64::from(*n)),
        Some(Bson::Int64(n)) => Some(*n),
        // Seconds as a double: whole seconds, as the server counts them.
        Some(Bson::Double(n)) => Some(*n as i64),
        _ => None,
    };
    Some(IndexInfo {
        name: spec.get_str("name").ok()?.to_owned(),
        keys: shell_json::to_canonical(&Bson::Document(keys.clone())).to_string(),
        unique: truthy(spec.get("unique")),
        sparse: truthy(spec.get("sparse")),
        ttl_secs,
    })
}

/// The cursor's current document, converted from its bytes element by
/// element. Never through serde (`deserialize_current`): the bson crate's
/// serde reader takes any sub-document holding an Extended JSON wrapper key
/// (`$oid`, `$date`, `$numberLong`, ...) for the wrapped value and drops its
/// other keys, so `{v: {a: 1, "$oid": "…"}}` would read as `{v: ObjectId}`.
fn current_document(cursor: &Cursor<Document>) -> Result<Document, mongodb::error::Error> {
    Ok(Document::try_from(cursor.current())?)
}

/// Reads every document of a (short) cursor.
async fn collect(mut cursor: Cursor<Document>) -> Result<Vec<Document>, mongodb::error::Error> {
    let mut out = Vec::new();
    while cursor.advance().await? {
        out.push(current_document(&cursor)?);
    }
    Ok(out)
}

/// Streams `cursor` into `sink` (see the module docs). Returning drops the
/// cursor, which kills it on the server.
async fn stream(
    mut cursor: Cursor<Document>,
    run: &RunGuard,
    opts: &ExecOptions,
    sink: &mut dyn ExecSink,
) -> NcResult<()> {
    run.check()?;
    let start = ExecEvent::ResultStart {
        columns: vec![doc_column()],
    };
    if sink.on_event(start).is_break() {
        return Ok(());
    }
    let size = opts.fetch_batch.max(1);
    let mut batch: Vec<Vec<Value>> = Vec::with_capacity(size);
    loop {
        run.check()?;
        if !cursor.advance().await.map_err(|e| run.error(&e))? {
            break;
        }
        let doc = current_document(&cursor).map_err(mongo_err)?;
        batch.push(vec![Value::Json(shell_json::to_canonical(
            &Bson::Document(doc),
        ))]);
        if batch.len() >= size {
            let rows = std::mem::replace(&mut batch, Vec::with_capacity(size));
            if sink.on_event(ExecEvent::Rows(rows)).is_break() {
                return Ok(());
            }
        }
    }
    if !batch.is_empty() && sink.on_event(ExecEvent::Rows(batch)).is_break() {
        return Ok(());
    }
    let _ = sink.on_event(ExecEvent::ResultEnd {
        affected: None,
        last_insert_id: None,
    });
    Ok(())
}

/// A canonical Extended JSON document as shell-JSON for the editor.
pub(crate) fn render_document(canonical: &Json) -> NcResult<String> {
    Ok(shell_json::format(
        &shell_json::from_canonical(canonical)?,
        true,
    ))
}

/// Checks `text` parses as `what` (`mongo.json_invalid` otherwise).
pub(crate) fn check_json(text: &str, what: JsonInput) -> NcResult<()> {
    shell_json::parse(text, what).map(drop)
}

impl MongoConnection {
    pub(crate) fn collection(&self, t: &DocTarget) -> NcResult<mongodb::Collection<Document>> {
        Ok(self
            .client()?
            .database(&t.database)
            .collection(&t.collection))
    }
}

#[async_trait]
impl DocumentConnection for MongoConnection {
    async fn list_databases(&self) -> NcResult<Vec<String>> {
        self.client()?
            .list_database_names()
            .authorized_databases(true)
            .await
            .map_err(mongo_err)
    }

    async fn list_collections(&self, db: &str) -> NcResult<Vec<CollectionInfo>> {
        let cursor = self
            .client()?
            .database(db)
            .run_cursor_command(doc! {
                "listCollections": 1,
                "nameOnly": true,
                "authorizedCollections": true,
            })
            .await
            .map_err(mongo_err)?;
        let mut out: Vec<CollectionInfo> = collect(cursor)
            .await
            .map_err(mongo_err)?
            .iter()
            .filter_map(collection_info)
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// A view, or a collection that does not exist, has no index: an empty
    /// list rather than an error.
    async fn list_indexes(&self, t: &DocTarget) -> NcResult<Vec<IndexInfo>> {
        let db = self.client()?.database(&t.database);
        let listed = async {
            let cmd = doc! { "listIndexes": t.collection.as_str() };
            collect(db.run_cursor_command(cmd).await?).await
        };
        match listed.await {
            Ok(specs) => Ok(specs.iter().filter_map(index_info).collect()),
            Err(e)
                if matches!(
                    e.kind.as_ref(),
                    ErrorKind::Command(c)
                        if c.code == NAMESPACE_NOT_FOUND || c.code == COMMAND_NOT_SUPPORTED_ON_VIEW
                ) =>
            {
                Ok(Vec::new())
            }
            Err(e) => Err(map_err(&e)),
        }
    }

    async fn find(
        &self,
        req: &FindRequest,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
        op_tag: &str,
    ) -> NcResult<()> {
        let parts = FindParts::parse(req)?;
        let coll = self.collection(&req.target)?;
        let mut find = coll
            .find(parts.filter)
            .skip(parts.skip)
            .batch_size(batch_size(opts))
            .comment(op_tag);
        if !parts.projection.is_empty() {
            find = find.projection(parts.projection);
        }
        if !parts.sort.is_empty() {
            find = find.sort(parts.sort);
        }
        if let Some(limit) = parts.limit {
            find = find.limit(limit);
        }
        let run = self.running().begin(op_tag);
        let cursor = find.await.map_err(|e| run.error(&e))?;
        stream(cursor, &run, opts, sink).await
    }

    async fn aggregate(
        &self,
        req: &AggregateRequest,
        opts: &ExecOptions,
        sink: &mut dyn ExecSink,
        op_tag: &str,
    ) -> NcResult<()> {
        let stages = checked_pipeline(&req.pipeline, self.read_only())?;
        let coll = self.collection(&req.target)?;
        let run = self.running().begin(op_tag);
        let cursor = coll
            .aggregate(stages)
            .batch_size(batch_size(opts))
            .comment(op_tag)
            .await
            .map_err(|e| run.error(&e))?;
        stream(cursor, &run, opts, sink).await
    }

    /// The server's explain output as relaxed Extended JSON (plain numbers
    /// and dates), for display.
    async fn explain(&self, target: &ExplainTarget, v: ExplainVerbosity) -> NcResult<Json> {
        let (t, explained) = match target {
            ExplainTarget::Find(req) => (
                &req.target,
                FindParts::parse(req)?.command(&req.target.collection),
            ),
            ExplainTarget::Aggregate(req) => {
                let stages = checked_pipeline(&req.pipeline, self.read_only())?;
                let cmd = doc! {
                    "aggregate": req.target.collection.as_str(),
                    "pipeline": stages,
                    "cursor": {},
                };
                (&req.target, cmd)
            }
        };
        let reply = self
            .client()?
            .database(&t.database)
            .run_command(doc! { "explain": explained, "verbosity": verbosity(v) })
            .await
            .map_err(mongo_err)?;
        Ok(Bson::Document(reply).into_relaxed_extjson())
    }

    async fn count(&self, t: &DocTarget, filter: &str) -> NcResult<u64> {
        let filter = parse_doc(filter, JsonInput::Filter)?;
        self.collection(t)?
            .count_documents(filter)
            .await
            .map_err(mongo_err)
    }

    /// Inserts, replaces, updates and deletes documents, creates and drops
    /// indexes (the `write` module); refused on a read-only connection.
    async fn write(&self, t: &DocTarget, op: &DocWrite) -> NcResult<DocWriteResult> {
        crate::write::write(self, t, op).await
    }

    /// An error (text that is not an array of stages) is never a `Read`.
    fn classify_aggregate(&self, pipeline: &str) -> NcResult<StatementKind> {
        classify_pipeline(pipeline)
    }

    fn canceller(&self, op_tag: &str) -> Arc<dyn QueryCanceller> {
        Arc::new(MongoCanceller {
            client: self.client_handle(),
            running: self.running().clone(),
            op_tag: op_tag.to_owned(),
        })
    }

    fn render_document(&self, canonical: &Json) -> NcResult<String> {
        render_document(canonical)
    }

    fn check_json(&self, text: &str, what: JsonInput) -> NcResult<()> {
        check_json(text, what)
    }
}

/// Stops the operation whose `comment` is `op_tag`.
struct MongoCanceller {
    /// `None` when the connection was already closed (nothing can run).
    client: Option<Client>,
    running: Running,
    op_tag: String,
}

#[async_trait]
impl QueryCanceller for MongoCanceller {
    /// Marks the operation cancelled (honoured at its next read), then
    /// `$currentOp` (the session user's own operations) filtered on the tag
    /// and `killOp` for each, to stop a command the server is running now.
    /// A tag not running on this connection is a no-op `Ok(())`. Users may
    /// kill their own operations without the `killop` privilege.
    async fn cancel(&self) -> NcResult<()> {
        if !self.running.cancel(&self.op_tag) {
            return Ok(());
        }
        let Some(client) = &self.client else {
            return Ok(());
        };
        match kill_tagged(client, &self.op_tag).await {
            // Closed meanwhile: whatever ran was stopped with it.
            Err(e) if matches!(e.kind.as_ref(), ErrorKind::Shutdown) => Ok(()),
            res => res.map_err(mongo_err),
        }
    }
}

async fn kill_tagged(client: &Client, op_tag: &str) -> Result<(), mongodb::error::Error> {
    let admin = client.database("admin");
    let ops = admin
        .aggregate([
            doc! { "$currentOp": {} },
            doc! { "$match": { "command.comment": op_tag } },
        ])
        .await?;
    let opids: Vec<Bson> = collect(ops)
        .await?
        .into_iter()
        .filter_map(|mut op| op.remove("opid"))
        .collect();
    for opid in opids {
        admin.run_command(doc! { "killOp": 1, "op": opid }).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn find_req(filter: &str, projection: &str, sort: &str) -> FindRequest {
        FindRequest {
            target: DocTarget {
                database: "shop".into(),
                collection: "orders".into(),
            },
            filter: filter.into(),
            projection: projection.into(),
            sort: sort.into(),
            skip: 0,
            limit: None,
        }
    }

    #[test]
    fn find_command_for_explain() {
        let mut req = find_req("{a: NumberLong(1)}", "{b: 1}", "{c: -1}");
        req.skip = 5;
        req.limit = Some(10);
        let cmd = FindParts::parse(&req).unwrap().command("orders");
        assert_eq!(
            cmd,
            doc! {
                "find": "orders",
                "filter": { "a": 1_i64 },
                "projection": { "b": 1 },
                "sort": { "c": -1 },
                "skip": 5_i64,
                "limit": 10_i64,
            }
        );
        // Empty texts: just the filter.
        let cmd = FindParts::parse(&find_req("", "", ""))
            .unwrap()
            .command("orders");
        assert_eq!(cmd, doc! { "find": "orders", "filter": {} });
        // Beyond i64: the largest limit the server takes.
        let mut req = find_req("", "", "");
        req.limit = Some(u64::MAX);
        req.skip = u64::MAX;
        let cmd = FindParts::parse(&req).unwrap().command("orders");
        assert_eq!(cmd.get_i64("limit"), Ok(i64::MAX));
        assert_eq!(cmd.get_i64("skip"), Ok(i64::MAX));
    }

    #[test]
    fn find_parts_reject_bad_texts() {
        for (req, what) in [
            (find_req("{a: }", "", ""), "filter"),
            (find_req("", "[1]", ""), "projection"),
            (find_req("", "", "1"), "sort"),
        ] {
            let err = FindParts::parse(&req).err().expect("invalid");
            assert_eq!(err.code, codes::MONGO_JSON_INVALID, "{what}");
            assert_eq!(err.params["what"], what);
        }
    }

    #[test]
    fn checked_pipeline_blocks_writes_only_when_read_only() {
        for (text, stage) in [
            (r#"[{$match: {}}, {$merge: {into: "x"}}]"#, "$merge"),
            (r#"[{$out: "x"}]"#, "$out"),
            (r#"[{$facet: {a: [{$out: "x"}]}}]"#, "$out"),
            (r#"[{$match: {}, $out: "x"}]"#, "invalid"),
        ] {
            let err = checked_pipeline(text, true).expect_err(text);
            assert_eq!(err.code, codes::SAFETY_READ_ONLY_BLOCKED, "{text}");
            assert_eq!(err.params["stage"], stage, "{text}");
            assert!(checked_pipeline(text, false).is_ok(), "{text}");
        }
        let stages = checked_pipeline("[{$match: {a: 1}}, {$limit: 2}]", true).unwrap();
        assert_eq!(
            stages,
            [doc! { "$match": { "a": 1 } }, doc! { "$limit": 2 }]
        );
        let err = checked_pipeline("{$match: {}}", true).expect_err("not an array");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID);
    }

    #[test]
    fn collection_kinds() {
        let info = |d: Document| collection_info(&d).unwrap();
        assert_eq!(
            info(doc! { "name": "v", "type": "view" }).kind,
            CollectionKind::View
        );
        assert_eq!(
            info(doc! { "name": "w", "type": "timeseries" }).kind,
            CollectionKind::TimeSeries
        );
        assert_eq!(
            info(doc! { "name": "c", "type": "collection" }).kind,
            CollectionKind::Collection
        );
        assert_eq!(info(doc! { "name": "c" }).kind, CollectionKind::Collection);
        assert!(collection_info(&doc! { "type": "view" }).is_none());
    }

    #[test]
    fn index_specs() {
        let i = index_info(&doc! {
            "v": 2, "key": { "a": 1, "b": -1.0 }, "name": "a_1_b_-1",
            "unique": true, "sparse": 1, "expireAfterSeconds": 60_i64,
        })
        .unwrap();
        assert_eq!(i.name, "a_1_b_-1");
        assert_eq!(
            i.keys,
            r#"{"a":{"$numberInt":"1"},"b":{"$numberDouble":"-1.0"}}"#
        );
        assert!(i.unique && i.sparse);
        assert_eq!(i.ttl_secs, Some(60));
        let i =
            index_info(&doc! { "key": { "t": "text" }, "name": "t", "expireAfterSeconds": 30.0 })
                .unwrap();
        assert!(!i.unique && !i.sparse);
        assert_eq!(i.ttl_secs, Some(30));
        assert_eq!(i.keys, r#"{"t":"text"}"#);
        assert!(index_info(&doc! { "name": "no key" }).is_none());
    }

    #[test]
    fn render_and_check_json() {
        let text = render_document(&json!({
            "_id": {"$oid": "65a1b2c3d4e5f60718293a4b"},
            "n": {"$numberLong": "5"},
        }))
        .unwrap();
        assert_eq!(
            text,
            "{\n  _id: ObjectId(\"65a1b2c3d4e5f60718293a4b\"),\n  n: NumberLong(\"5\")\n}"
        );
        let err = render_document(&json!({"$numberLong": "x"})).expect_err("bad EJSON");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID);

        check_json("{a: 1}", JsonInput::Filter).unwrap();
        check_json("[{$match: {}}]", JsonInput::Pipeline).unwrap();
        let err = check_json("{a: }", JsonInput::Filter).expect_err("invalid");
        assert_eq!(err.code, codes::MONGO_JSON_INVALID);
        assert_eq!(err.params["what"], "filter");
        assert!(check_json("{}", JsonInput::Pipeline).is_err());
    }

    /// What `find` / `aggregate` do with their guard: register, then end
    /// by completing, on a sink `Break`, on an error, or cancelled.
    fn op(running: &Running, tag: &str, outcome: &str) -> NcResult<()> {
        let run = running.begin(tag);
        assert_eq!(running.len(), 1, "registered while running");
        match outcome {
            "complete" | "break" => Ok(()),
            "error" => Err(NcError::new(codes::DB_SERVER_ERROR)),
            "cancel" => {
                assert!(running.cancel(tag));
                run.check()?;
                unreachable!("a cancelled operation stops at its next check");
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn running_registry_leaves_nothing_behind() {
        let running = Running::default();
        assert!(op(&running, "t", "complete").is_ok());
        assert_eq!(running.len(), 0, "after completion");
        assert!(op(&running, "t", "break").is_ok());
        assert_eq!(running.len(), 0, "after Break");
        assert!(op(&running, "t", "error").is_err());
        assert_eq!(running.len(), 0, "after an error");
        let err = op(&running, "t", "cancel").expect_err("cancelled");
        assert_eq!(err.code, codes::QUERY_CANCELED);
        assert_eq!(running.len(), 0, "after a cancel");

        // Cancelling a tag that does not run records nothing and does not
        // touch a later operation with that tag.
        assert!(!running.cancel("idle"));
        assert_eq!(running.len(), 0);
        let run = running.begin("idle");
        assert!(run.check().is_ok(), "an earlier cancel never applies");
        drop(run);
        assert_eq!(running.len(), 0);
    }

    #[test]
    fn running_registry_cancels_only_its_tag() {
        let running = Running::default();
        let a = running.begin("a");
        let b = running.begin("b");
        assert!(running.cancel("a"));
        assert_eq!(a.check().unwrap_err().code, codes::QUERY_CANCELED);
        assert!(b.check().is_ok());
        // After a cancel any driver error reads as the cancel.
        let e = mongodb::error::Error::custom("connection reset".to_owned());
        assert_eq!(a.error(&e).code, codes::QUERY_CANCELED);
        assert_ne!(b.error(&e).code, codes::QUERY_CANCELED);
        drop(a);
        assert_eq!(running.len(), 1);
        // A reused tag: the older guard leaves the newer entry alone.
        let b2 = running.begin("b");
        drop(b);
        assert_eq!(running.len(), 1);
        assert!(running.cancel("b"));
        assert!(b2.is_cancelled());
        drop(b2);
        assert_eq!(running.len(), 0);
    }

    #[test]
    fn verbosity_names() {
        assert_eq!(verbosity(ExplainVerbosity::QueryPlanner), "queryPlanner");
        assert_eq!(
            verbosity(ExplainVerbosity::ExecutionStats),
            "executionStats"
        );
    }
}
