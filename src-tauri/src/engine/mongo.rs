//! MongoDB (document) operations of the app: the explorer listings, finds
//! and aggregations into connection-owned result buffers, explain and
//! count, document text, JSON checks, cancel by op id, writes behind the
//! safety gate, and JSON / CSV export (spec §15 Phase 2).
//!
//! * Listings, `explain`, `count` and JSON checks go straight to the
//!   driver: they only read.
//! * Each result row is a [`DocRow`]: grid cells, `_id`, and the whole
//!   document inline only when it is small (64 KB serialized, no `$binary`
//!   over 1 KB); a larger one is loaded with `mongo_document_text`. Every
//!   size cap counts the JSON-escaped length the text has over IPC.
//! * `find` has two shapes ([`FindOrigin`]). A collection tab reads one
//!   server-side page: `limit` 501 (500 shown, the 501st only says
//!   `has_more`; next page: `skip + total_buffered`), never recorded in the
//!   history. An editor query streams into the result buffer up to its caps
//!   (100,000 documents / 256 MB) and is recorded. MongoDB reads `limit: 0`
//!   as "no limit", so a requested limit of 0 is answered with an empty
//!   result and never sent.
//! * `aggregate` is classified by the driver (a classifier error, e.g.
//!   `mongo.json_invalid`, is the error) and goes through [`gated`]: a
//!   `$out` / `$merge` pipeline is a write (confirmed on Prod, blocked on a
//!   read-only connection). Every pipeline that runs is recorded.
//! * Every write ([`DocWrite`]) goes through [`gated`] with its mongosh-like
//!   preview; deleting documents always needs confirming.
//! * Results are owned by their connection ([`ResultStore`]): released by
//!   [`Engine::close`], after which `mongo_fetch_docs`,
//!   `mongo_document_text` and `mongo_export` answer `run.result_not_found`.
//! * A running `find` / `aggregate` is tagged `"nc:" + op_id` (the UI picks
//!   the op id) and its canceller kept in [`Engine`]'s op map, outside any
//!   connection lock, until it ends; `mongo_cancel(op_id)` uses it. A
//!   second operation with an op id that is running is refused
//!   (`mongo.op_id_in_use`). Both are bounded by the connection's query
//!   timeout, and closing the connection cancels them.
//! * History holds the user's filter / projection / sort / pipeline texts
//!   as given (redacted by [`HistoryRepo::record`]); nothing here logs a
//!   query or a document.
//!
//! [`ResultStore`]: super::ResultStore

use super::data::{check_export_path, csv_record, export_warnings, write_file_atomically};
use super::redis::{json_escaped_len, json_str_len};
use super::run::{
    FIRST_PAGE_ROWS, GatedOutcome, MAX_FULL_CELL_BYTES, MAX_PAGE_ROWS, ResultOwner, ResultView,
    bounded, gated, query_timeout,
};
use super::sessions::{CANCEL_GRACE, OpenConnection, blocking};
use super::{Engine, EngineCtx, ExportFormat, ExportSummary};
use crate::ipc::error::IpcError;
use nc_core::document::{
    AggregateRequest, CollectionInfo, CollectionKind, DocTarget, DocWrite, DocWriteResult,
    ExplainTarget, ExplainVerbosity, FindRequest, IndexInfo, JsonInput, doc_column, flatten_page,
};
use nc_core::value::{BYTES_PREVIEW_LIMIT, TEXT_PREVIEW_LIMIT};
use nc_core::{
    BufferedResult, ConnectionId, ExecOptions, IpcValue, NcError, NcResult, QueryCanceller,
    ResultBuffer, ResultId, Value, codes,
};
use nc_profile::{HistoryEntry, HistoryLanguage, HistoryRepo};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use specta::Type;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::time::Instant;

/// Documents a collection tab page shows (and the first page of an editor
/// result).
pub const DOC_PAGE_SIZE: usize = FIRST_PAGE_ROWS;
/// Most bytes a document's text may take, serialized for IPC (escaped,
/// quoted), to travel inline in [`DocRow::ejson`]: the 64 KB text preview
/// limit.
pub const INLINE_DOC_MAX_BYTES: usize = TEXT_PREVIEW_LIMIT;
/// Largest `$binary` payload (decoded bytes) a document may hold to travel
/// inline in [`DocRow::ejson`]: the 1 KB bytes preview limit.
pub const INLINE_BINARY_MAX_BYTES: usize = BYTES_PREVIEW_LIMIT;
/// Most bytes `mongo_document_text` returns, serialized for IPC (escaped,
/// quoted); past it `run.cell_too_large`.
pub const MAX_DOCUMENT_TEXT_BYTES: usize = MAX_FULL_CELL_BYTES;

/// Prefix of the driver's op tag (`comment`) of a find / aggregate.
const OP_TAG_PREFIX: &str = "nc:";
/// `purpose` of the confirmation token of an aggregation.
const AGGREGATE_PURPOSE: &str = "mongo_aggregate";
/// `purpose` of the confirmation token of a write.
const WRITE_PURPOSE: &str = "mongo_write";

/// One document of a page.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct DocRow {
    /// Canonical Extended JSON of `_id`; `None` when the document has none.
    pub id: Option<String>,
    /// One cell per [`DocPage::columns`] entry (`missing` when the document
    /// lacks the field; documents and arrays as JSON previews).
    pub cells: Vec<IpcValue>,
    /// The whole document as canonical Extended JSON, only when its text
    /// is at most [`INLINE_DOC_MAX_BYTES`] serialized for IPC and it holds
    /// no `$binary` payload over [`INLINE_BINARY_MAX_BYTES`] (spec §7.1);
    /// otherwise `None`: load it with `mongo_document_text`.
    pub ejson: Option<String>,
    /// Bytes of the document's canonical Extended JSON text.
    pub len: usize,
}

/// Who runs a find: the collection tab (server-side pages, not recorded)
/// or the query editor (buffered, recorded in the history).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FindOrigin {
    Collection,
    Editor,
}

/// A page of documents as grid columns and rows.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct DocPage {
    /// `_id` first (when any document of the page has one), then the other
    /// top-level keys in first-seen order.
    pub columns: Vec<String>,
    pub rows: Vec<DocRow>,
    /// Collection tab first page: the server has documents past this page
    /// (or the buffer cap cut it). Otherwise: more buffered documents
    /// follow this page.
    pub has_more: bool,
}

/// What a find or an aggregation returned.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct DocResultView {
    /// Pass to `mongo_fetch_docs` / `mongo_document_text` / `mongo_export`
    /// / `release_result`. Owned by the connection.
    pub result_id: ResultId,
    /// Up to [`DOC_PAGE_SIZE`] documents.
    pub page: DocPage,
    /// Documents held in the buffer.
    pub total_buffered: u64,
    /// The buffer's cap was hit: the server had more documents.
    pub truncated: bool,
    pub elapsed_ms: u64,
    /// Why the documents cannot be edited (an error code), the first that
    /// applies: `safety.read_only_blocked` on a read-only connection,
    /// `mongo.view_read_only` for a view, `mongo.result_reshaped` for an
    /// aggregation's output or a find with a projection, `edit.missing_key`
    /// when a document lacks `_id`; `None` when they can.
    pub read_only_reason: Option<String>,
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct DocWriteSummary {
    pub result: DocWriteResult,
    /// E.g. `mongo.documents_missing` when fewer documents were deleted than
    /// selected.
    pub warnings: Vec<IpcError>,
}

/// What an aggregation's confirmation token is bound to: the connection,
/// the target and the pipeline text (the whole request).
#[derive(Serialize)]
struct AggregatePayload<'a> {
    conn_id: ConnectionId,
    req: &'a AggregateRequest,
}

/// What a write's confirmation token is bound to.
#[derive(Serialize)]
struct WritePayload<'a> {
    conn_id: ConnectionId,
    target: &'a DocTarget,
    op: &'a DocWrite,
}

/// Running finds / aggregates by op id: their connection and canceller
/// (`Engine::mongo_ops`).
pub(super) type MongoOps = Mutex<HashMap<String, (ConnectionId, Arc<dyn QueryCanceller>)>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running find / aggregate in the op map: its entry is removed when
/// this is dropped (the operation ended, failed or was cancelled).
struct RunningOp<'a> {
    ops: &'a MongoOps,
    op_id: String,
}

impl Drop for RunningOp<'_> {
    fn drop(&mut self) {
        lock(self.ops).remove(&self.op_id);
    }
}

/// A read the driver streams into a result buffer.
#[derive(Clone, Copy)]
enum DocQuery<'a> {
    Find(&'a FindRequest),
    Aggregate(&'a AggregateRequest),
}

static NO_DOCUMENT: Json = Json::Null;

/// The document a buffered row holds (one `Value::Json` cell).
fn doc_of(row: &[Value]) -> &Json {
    match row.first() {
        Some(Value::Json(doc)) => doc,
        _ => &NO_DOCUMENT,
    }
}

/// Counts the bytes serde_json writes, raw and escaped inside a JSON string.
#[derive(Default)]
struct Lengths {
    raw: usize,
    escaped: usize,
}

impl Write for Lengths {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.raw += buf.len();
        self.escaped += buf.iter().map(|&b| json_escaped_len(b)).sum::<usize>();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Bytes of `doc`'s compact JSON text, and of that text sent as a JSON
/// string (quoted and escaped), without building it.
fn text_lengths(doc: &Json) -> (usize, usize) {
    let mut lengths = Lengths::default();
    // Writing a `Value` to a writer that never fails cannot fail.
    let _ = serde_json::to_writer(&mut lengths, doc);
    (lengths.raw, 2 + lengths.escaped)
}

/// Decoded bytes of a base64 text.
fn base64_decoded_len(b64: &str) -> usize {
    let padding = b64.bytes().rev().take_while(|&b| b == b'=').count().min(2);
    (b64.len() / 4 * 3).saturating_sub(padding)
}

/// Whether `v` holds a `$binary` payload over [`INLINE_BINARY_MAX_BYTES`].
fn has_large_binary(v: &Json) -> bool {
    match v {
        Json::Object(map) => {
            let payload = map
                .get("$binary")
                .and_then(|b| b.get("base64"))
                .and_then(Json::as_str);
            if let Some(b64) = payload.filter(|_| map.len() == 1)
                && base64_decoded_len(b64) > INLINE_BINARY_MAX_BYTES
            {
                return true;
            }
            map.values().any(has_large_binary)
        }
        Json::Array(items) => items.iter().any(has_large_binary),
        _ => false,
    }
}

fn doc_row(doc: &Json, cells: Vec<IpcValue>) -> DocRow {
    let (len, ipc_len) = text_lengths(doc);
    let inline = ipc_len <= INLINE_DOC_MAX_BYTES && !has_large_binary(doc);
    DocRow {
        id: doc.get("_id").map(Json::to_string),
        cells,
        ejson: inline.then(|| doc.to_string()),
        len,
    }
}

fn doc_page<'a>(docs: impl Iterator<Item = &'a Json>, has_more: bool) -> DocPage {
    let docs: Vec<Json> = docs.cloned().collect();
    let (columns, cells) = flatten_page(&docs);
    let rows = docs
        .iter()
        .zip(cells)
        .map(|(doc, cells)| doc_row(doc, cells))
        .collect();
    DocPage {
        columns,
        rows,
        has_more,
    }
}

/// The driver limit of a collection tab page and, when it probes for one
/// document more, the page size to cut back to. A user limit within one
/// page is sent as is (no probe: nothing past it is wanted); otherwise 501
/// is sent and 500 kept. A limit of 0 stays 0, which [`Engine::read_docs`]
/// answers without the driver.
fn collection_page_limits(limit: Option<u64>) -> (Option<u64>, Option<usize>) {
    match limit {
        Some(l) if l <= DOC_PAGE_SIZE as u64 => (Some(l), None),
        _ => (Some(DOC_PAGE_SIZE as u64 + 1), Some(DOC_PAGE_SIZE)),
    }
}

/// An empty document result.
fn empty_doc_result() -> BufferedResult {
    BufferedResult {
        columns: vec![doc_column()],
        complete: true,
        ..BufferedResult::default()
    }
}

fn is_doc_result(result: &BufferedResult) -> bool {
    result.columns.len() == 1 && result.columns[0] == doc_column()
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
        format!("db.getCollection({})", Json::String(name.to_owned()))
    }
}

/// A filter / projection / sort text as given; empty means `{}`.
fn json_arg(text: &str) -> &str {
    match text.trim() {
        "" => "{}",
        t => t,
    }
}

/// The history text of a find:
/// `db.<coll>.find(<filter>, <projection>).sort(<sort>).skip(n).limit(n)`,
/// each part only when set.
fn find_text(req: &FindRequest) -> String {
    let mut text = format!(
        "{}.find({}",
        collection_expr(&req.target.collection),
        json_arg(&req.filter)
    );
    if !req.projection.trim().is_empty() {
        text.push_str(", ");
        text.push_str(req.projection.trim());
    }
    text.push(')');
    if !req.sort.trim().is_empty() {
        text.push_str(&format!(".sort({})", req.sort.trim()));
    }
    if req.skip > 0 {
        text.push_str(&format!(".skip({})", req.skip));
    }
    if let Some(limit) = req.limit {
        text.push_str(&format!(".limit({limit})"));
    }
    text
}

/// The history text (and confirmation preview) of an aggregation:
/// `db.<coll>.aggregate(<pipeline>)`.
fn aggregate_text(req: &AggregateRequest) -> String {
    format!(
        "{}.aggregate({})",
        collection_expr(&req.target.collection),
        req.pipeline.trim()
    )
}

/// `run.cell_too_large` when `text` takes more than `max` bytes serialized
/// for IPC (quoted and escaped).
fn check_text_size(text: &str, max: usize) -> NcResult<()> {
    let len = json_str_len(text.as_bytes());
    if len > max {
        return Err(NcError::new(codes::RUN_CELL_TOO_LARGE).with_param("len", len));
    }
    Ok(())
}

/// Whether a find's projection text leaves documents other than stored:
/// it parses (shell-JSON, comments included) to a non-empty document. An
/// `{_id: 1}` inclusion hides every other field, so it counts. Text that
/// cannot be parsed counts too (never taken for "no projection").
fn projection_reshapes(projection: &str) -> bool {
    use nc_driver_mongo::shell_json;
    match shell_json::parse(projection, JsonInput::Projection) {
        Ok(parsed) => !shell_json::to_canonical(&parsed)
            .as_object()
            .is_some_and(serde_json::Map::is_empty),
        Err(_) => true,
    }
}

/// Why documents read from `target` cannot be edited (see
/// [`DocResultView::read_only_reason`]). The most fundamental reason wins,
/// in this order:
/// 1. `safety.read_only_blocked`: the connection is read-only;
/// 2. `mongo.view_read_only`: the target is a view;
/// 3. `mongo.result_reshaped`: the documents are a projection or a
///    pipeline's output (`reshaped`), so saving one whole would drop the
///    fields left out or write computed ones;
/// 4. `edit.missing_key`: a document lacks `_id`.
///
/// A listing that fails is logged and the target taken for a collection:
/// the server refuses writes to a view anyway.
async fn read_only_reason(
    conn: &OpenConnection,
    target: &DocTarget,
    reshaped: bool,
    result: &BufferedResult,
) -> Option<String> {
    if conn.config.read_only {
        return Some(codes::SAFETY_READ_ONLY_BLOCKED.to_owned());
    }
    let listed = match conn.doc() {
        Ok(doc) => doc.list_collections(&target.database).await,
        Err(e) => Err(e),
    };
    match listed {
        Ok(listed) => {
            let view = listed
                .iter()
                .any(|c| c.name == target.collection && c.kind == CollectionKind::View);
            if view {
                return Some(codes::MONGO_VIEW_READ_ONLY.to_owned());
            }
        }
        Err(e) => {
            tracing::warn!(code = %e.code, "cannot tell whether a collection is a view");
        }
    }
    if reshaped {
        return Some(codes::MONGO_RESULT_RESHAPED.to_owned());
    }
    if result.rows.iter().any(|r| doc_of(r).get("_id").is_none()) {
        return Some(codes::EDIT_MISSING_KEY.to_owned());
    }
    None
}

impl Engine {
    /// An open MongoDB connection (`session.connection_not_open`;
    /// `session.wrong_paradigm` with `expected = document` on another
    /// kind).
    fn doc_conn(&self, conn_id: ConnectionId) -> NcResult<Arc<OpenConnection>> {
        let conn = self.connection(conn_id).ok_or_else(|| {
            NcError::new(codes::SESSION_CONNECTION_NOT_OPEN).with_param("id", conn_id)
        })?;
        conn.doc()?;
        Ok(conn)
    }

    pub async fn mongo_list_databases(&self, conn_id: ConnectionId) -> NcResult<Vec<String>> {
        self.doc_conn(conn_id)?.doc()?.list_databases().await
    }

    pub async fn mongo_list_collections(
        &self,
        conn_id: ConnectionId,
        db: &str,
    ) -> NcResult<Vec<CollectionInfo>> {
        self.doc_conn(conn_id)?.doc()?.list_collections(db).await
    }

    pub async fn mongo_list_indexes(
        &self,
        conn_id: ConnectionId,
        target: &DocTarget,
    ) -> NcResult<Vec<IndexInfo>> {
        self.doc_conn(conn_id)?.doc()?.list_indexes(target).await
    }

    /// Runs a find (see the module docs for the two origins). Errors:
    /// the driver's (`mongo.json_invalid`, `db.query_canceled`, ..),
    /// `run.timeout`, `mongo.op_id_in_use`.
    pub async fn mongo_find(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        req: FindRequest,
        op_id: String,
        origin: FindOrigin,
    ) -> NcResult<DocResultView> {
        let conn = self.doc_conn(conn_id)?;
        let (sent, page_cap) = match origin {
            FindOrigin::Collection => {
                let (limit, cap) = collection_page_limits(req.limit);
                (
                    FindRequest {
                        limit,
                        ..req.clone()
                    },
                    cap,
                )
            }
            FindOrigin::Editor => (req.clone(), None),
        };
        let executed_at = chrono::Utc::now();
        let started = Instant::now();
        let res = self.read_docs(&conn, &op_id, DocQuery::Find(&sent)).await;
        let elapsed_ms = elapsed_ms(started);
        if origin == FindOrigin::Editor {
            self.record_mongo(
                ctx,
                &conn,
                &req.target,
                find_text(&req),
                executed_at,
                elapsed_ms,
                &res,
            )
            .await;
        }
        let mut result = res?;
        let has_more = match (origin, page_cap) {
            (FindOrigin::Collection, Some(cap)) => {
                let more = result.rows.len() > cap || result.truncated;
                result.rows.truncate(cap);
                more
            }
            (FindOrigin::Collection, None) => result.truncated,
            (FindOrigin::Editor, _) => result.rows.len() > DOC_PAGE_SIZE,
        };
        let reshaped = projection_reshapes(&req.projection);
        self.doc_result_view(&conn, &req.target, reshaped, result, has_more, elapsed_ms)
            .await
    }

    /// Runs an aggregation behind the safety gate (item:
    /// `db.<coll>.aggregate(<pipeline>)` with the driver's classification;
    /// its error is the error). The token is bound to the connection, the
    /// target and the pipeline text.
    pub async fn mongo_aggregate(
        &self,
        ctx: &EngineCtx,
        conn_id: ConnectionId,
        req: AggregateRequest,
        op_id: String,
        confirm_token: Option<String>,
    ) -> NcResult<GatedOutcome<DocResultView>> {
        let conn = self.doc_conn(conn_id)?;
        let kind = conn.doc()?.classify_aggregate(&req.pipeline)?;
        let text = aggregate_text(&req);
        let payload = AggregatePayload { conn_id, req: &req };
        let items = vec![(text.clone(), kind)];
        gated(
            &conn,
            AGGREGATE_PURPOSE,
            &payload,
            items,
            confirm_token,
            async {
                let executed_at = chrono::Utc::now();
                let started = Instant::now();
                let res = self
                    .read_docs(&conn, &op_id, DocQuery::Aggregate(&req))
                    .await;
                let elapsed_ms = elapsed_ms(started);
                self.record_mongo(ctx, &conn, &req.target, text, executed_at, elapsed_ms, &res)
                    .await;
                let result = res?;
                let has_more = result.rows.len() > DOC_PAGE_SIZE;
                // A pipeline's output is never the stored documents.
                self.doc_result_view(&conn, &req.target, true, result, has_more, elapsed_ms)
                    .await
            },
        )
        .await
    }

    /// The query plan as pretty relaxed Extended JSON.
    pub async fn mongo_explain(
        &self,
        conn_id: ConnectionId,
        target: &ExplainTarget,
        verbosity: ExplainVerbosity,
    ) -> NcResult<String> {
        let plan = self
            .doc_conn(conn_id)?
            .doc()?
            .explain(target, verbosity)
            .await?;
        serde_json::to_string_pretty(&plan)
            .map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))
    }

    pub async fn mongo_count(
        &self,
        conn_id: ConnectionId,
        target: &DocTarget,
        filter: &str,
    ) -> NcResult<u64> {
        self.doc_conn(conn_id)?.doc()?.count(target, filter).await
    }

    /// Checks an editor's text parses as `what` without running anything
    /// (`mongo.json_invalid` with line and column otherwise).
    pub fn mongo_check_json(
        &self,
        conn_id: ConnectionId,
        text: &str,
        what: JsonInput,
    ) -> NcResult<()> {
        self.doc_conn(conn_id)?.doc()?.check_json(text, what)
    }

    /// Up to `limit` (at most [`MAX_PAGE_ROWS`]) buffered documents from
    /// `offset`; `has_more` when more follow.
    pub fn mongo_fetch_docs(
        &self,
        result_id: ResultId,
        offset: u64,
        limit: u32,
    ) -> NcResult<DocPage> {
        let (view, _) = self.doc_result(result_id)?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(view.len());
        let end = start
            .saturating_add(limit.min(MAX_PAGE_ROWS) as usize)
            .min(view.len());
        let docs = (start..end).filter_map(|i| view.row(i)).map(|r| doc_of(r));
        Ok(doc_page(docs, end < view.len()))
    }

    /// The buffered document at `index` as the editor's shell-JSON text
    /// (`render_document`), whole up to [`MAX_DOCUMENT_TEXT_BYTES`]
    /// (`run.cell_too_large` past it). A document whose text cannot be
    /// written back unchanged fails with the driver's `mongo.json_invalid`
    /// (the editor then edits fields one by one).
    pub async fn mongo_document_text(&self, result_id: ResultId, index: u64) -> NcResult<String> {
        let (view, conn_id) = self.doc_result(result_id)?;
        let conn = self.doc_conn(conn_id)?;
        blocking(move || {
            let doc = usize::try_from(index)
                .ok()
                .and_then(|i| view.row(i))
                .map(|r| doc_of(r))
                .ok_or_else(|| {
                    NcError::new(codes::RUN_CELL_NOT_FOUND)
                        .with_param("row", index)
                        .with_param("col", 0)
                })?;
            let text = conn.doc()?.render_document(doc)?;
            check_text_size(&text, MAX_DOCUMENT_TEXT_BYTES)?;
            Ok(text)
        })
        .await
    }

    /// Stops the find / aggregate running under `op_id` (`killOp` through
    /// the driver). An op id that is not running is a no-op.
    pub async fn mongo_cancel(&self, op_id: String) -> NcResult<()> {
        let canceller = lock(&self.mongo_ops).get(&op_id).map(|(_, c)| c.clone());
        let Some(canceller) = canceller else {
            return Ok(());
        };
        match tokio::time::timeout(CANCEL_GRACE, canceller.cancel()).await {
            Ok(res) => res,
            Err(_) => {
                tracing::warn!("mongo operation canceller did not answer");
                Ok(())
            }
        }
    }

    /// Applies one write behind the safety gate (item: `op.preview(&target)`,
    /// `op.kind(&target)`); the token is bound to the connection, the
    /// target and the whole `op`. The driver's refusals
    /// (`mongo.document_not_editable`, `mongo.id_changed`, ..) pass through.
    pub async fn mongo_write(
        &self,
        conn_id: ConnectionId,
        target: DocTarget,
        op: DocWrite,
        confirm_token: Option<String>,
    ) -> NcResult<GatedOutcome<DocWriteSummary>> {
        let conn = self.doc_conn(conn_id)?;
        let payload = WritePayload {
            conn_id,
            target: &target,
            op: &op,
        };
        let items = vec![(op.preview(&target), op.kind(&target))];
        gated(
            &conn,
            WRITE_PURPOSE,
            &payload,
            items,
            confirm_token,
            async {
                let result = conn.doc()?.write(&target, &op).await?;
                let mut warnings = Vec::new();
                if let (DocWrite::DeleteByIds { ids }, DocWriteResult::Deleted { count }) =
                    (&op, &result)
                    && *count < ids.len() as u64
                {
                    warnings.push(IpcError::from(
                        NcError::new(codes::MONGO_DOCUMENTS_MISSING)
                            .with_param("expected", ids.len())
                            .with_param("actual", *count),
                    ));
                }
                Ok(DocWriteSummary { result, warnings })
            },
        )
        .await
    }

    /// Writes every buffered document to `path` (absolute, from the save
    /// dialog), through a temporary file renamed over it. JSON: an array of
    /// canonical Extended JSON v2 documents (lossless; `mongoimport
    /// --jsonArray` reads it). CSV: RFC 4180 with a UTF-8 BOM, one column
    /// per top-level key of any document (`_id` first); see [`csv_cell`].
    pub async fn mongo_export(
        &self,
        result_id: ResultId,
        format: ExportFormat,
        path: PathBuf,
    ) -> NcResult<ExportSummary> {
        let (view, _) = self.doc_result(result_id)?;
        check_export_path(&path)?;
        let view = blocking(move || {
            write_file_atomically(&path, |out| match format {
                ExportFormat::Json => write_docs_json(out, &view),
                ExportFormat::Csv => write_docs_csv(out, &view),
            })
            .map(|()| view)
        })
        .await?;
        Ok(ExportSummary {
            rows: view.len() as u64,
            warnings: export_warnings(&view),
        })
    }

    /// Whether an operation runs under `op_id`.
    #[cfg(test)]
    pub(super) fn mongo_op_running(&self, op_id: &str) -> bool {
        lock(&self.mongo_ops).contains_key(op_id)
    }

    /// A buffered document result and its connection; any other result (an
    /// editor session's, a non-document one) or a released one is
    /// `run.result_not_found`.
    fn doc_result(&self, result_id: ResultId) -> NcResult<(ResultView, ConnectionId)> {
        match self.results.get_owned(result_id)? {
            (view, ResultOwner::Connection(conn_id)) if is_doc_result(&view.result) => {
                Ok((view, conn_id))
            }
            _ => Err(NcError::new(codes::RUN_RESULT_NOT_FOUND).with_param("id", result_id)),
        }
    }

    /// Registers the canceller of a starting operation under `op_id`;
    /// `mongo.op_id_in_use` when one already runs under it (two operations
    /// sharing a tag could not be cancelled apart).
    fn register_op(
        &self,
        op_id: &str,
        conn_id: ConnectionId,
        canceller: Arc<dyn QueryCanceller>,
    ) -> NcResult<RunningOp<'_>> {
        use std::collections::hash_map::Entry;
        match lock(&self.mongo_ops).entry(op_id.to_owned()) {
            Entry::Occupied(_) => {
                return Err(NcError::new(codes::MONGO_OP_ID_IN_USE).with_param("op_id", op_id));
            }
            Entry::Vacant(slot) => {
                slot.insert((conn_id, canceller));
            }
        }
        Ok(RunningOp {
            ops: &self.mongo_ops,
            op_id: op_id.to_owned(),
        })
    }

    /// Streams a find / aggregate into a result buffer (the engine's caps),
    /// tagged `"nc:" + op_id` and cancellable by `op_id` while it runs,
    /// bounded by the connection's query timeout. A find with limit 0 is
    /// answered empty without reaching the driver (MongoDB would read it as
    /// "no limit").
    async fn read_docs(
        &self,
        conn: &OpenConnection,
        op_id: &str,
        query: DocQuery<'_>,
    ) -> NcResult<BufferedResult> {
        if let DocQuery::Find(req) = query
            && req.limit == Some(0)
        {
            return Ok(empty_doc_result());
        }
        let doc = conn.doc()?;
        let tag = format!("{OP_TAG_PREFIX}{op_id}");
        let canceller = doc.canceller(&tag);
        let _running = self.register_op(op_id, conn.config.id, canceller.clone())?;
        let mut buffer = ResultBuffer::new(self.result_limits.0, self.result_limits.1);
        let opts = ExecOptions::default();
        let exec = async {
            match query {
                DocQuery::Find(req) => doc.find(req, &opts, &mut buffer, &tag).await,
                DocQuery::Aggregate(req) => doc.aggregate(req, &opts, &mut buffer, &tag).await,
            }
        };
        bounded(exec, query_timeout(&conn.config), canceller.as_ref())
            .await
            .unwrap_or_else(Err)?;
        Ok(buffer
            .into_results()
            .into_iter()
            .find(|r| !r.columns.is_empty())
            .unwrap_or_else(empty_doc_result))
    }

    /// Stores `result` for `conn` and returns its view with the first page.
    async fn doc_result_view(
        &self,
        conn: &Arc<OpenConnection>,
        target: &DocTarget,
        reshaped: bool,
        result: BufferedResult,
        has_more: bool,
        elapsed_ms: u64,
    ) -> NcResult<DocResultView> {
        let read_only_reason = read_only_reason(conn, target, reshaped, &result).await;
        let page = doc_page(
            result.rows.iter().take(DOC_PAGE_SIZE).map(|r| doc_of(r)),
            has_more,
        );
        let total_buffered = result.rows.len() as u64;
        let truncated = result.truncated;
        let conn_id = conn.config.id;
        let result_id = self.results.insert_for_connection(conn_id, result);
        // Closed (or reopened) meanwhile: its results are released, so this
        // one must not outlive it either.
        if !self
            .connection(conn_id)
            .is_some_and(|c| Arc::ptr_eq(&c, conn))
        {
            self.results.release(result_id);
            return Err(NcError::new(codes::SESSION_CONNECTION_NOT_OPEN).with_param("id", conn_id));
        }
        Ok(DocResultView {
            result_id,
            page,
            total_buffered,
            truncated,
            elapsed_ms,
            read_only_reason,
        })
    }

    /// One history entry (`language: Mongo`, redacted by
    /// [`HistoryRepo::record`]) for an operation that ran (`res`: what it
    /// returned); one refused before it started (`mongo.op_id_in_use`) is
    /// not recorded. A failure to record is logged only.
    #[expect(clippy::too_many_arguments, reason = "one history entry's fields")]
    async fn record_mongo(
        &self,
        ctx: &EngineCtx,
        conn: &OpenConnection,
        target: &DocTarget,
        text: String,
        executed_at: chrono::DateTime<chrono::Utc>,
        duration_ms: u64,
        res: &NcResult<BufferedResult>,
    ) {
        if matches!(res, Err(e) if e.code == codes::MONGO_OP_ID_IN_USE) {
            return;
        }
        let rows = res.as_ref().ok().map(|r| r.rows.len() as u64);
        let entry = HistoryEntry {
            id: None,
            connection_id: Some(conn.config.id),
            database: Some(target.database.clone()),
            sql: text,
            executed_at,
            duration_ms,
            ok: rows.is_some(),
            rows,
            language: HistoryLanguage::Mongo,
        };
        let db = ctx.profile.db.clone();
        if let Err(e) = blocking(move || HistoryRepo::record(&db, entry)).await {
            tracing::warn!(code = %e.code, "cannot record query history");
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// `[`, the canonical documents (one per line, compact), `]`.
fn write_docs_json(out: &mut impl Write, view: &ResultView) -> std::io::Result<()> {
    out.write_all(b"[")?;
    for (i, row) in view.rows().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"\n")?;
        serde_json::to_writer(&mut *out, doc_of(row))?;
    }
    out.write_all(b"\n]\n")
}

/// UTF-8 BOM, a header of every top-level key (`_id` first, then in
/// first-seen order), then one record per document (see [`csv_cell`]).
fn write_docs_csv(out: &mut impl Write, view: &ResultView) -> std::io::Result<()> {
    out.write_all("\u{FEFF}".as_bytes())?;
    let docs: Vec<&Json> = view.rows().map(|r| doc_of(r)).collect();
    let columns = union_columns(&docs);
    csv_record(out, columns.iter().map(|c| c.as_str().into()))?;
    for row in view.rows() {
        let doc = doc_of(row);
        csv_record(out, columns.iter().map(|c| csv_cell(doc.get(c))))?;
    }
    Ok(())
}

/// Top-level keys of `docs`: `_id` first when any document has one, then
/// the others in first-seen order.
fn union_columns(docs: &[&Json]) -> Vec<String> {
    let mut columns = Vec::new();
    let mut seen = HashSet::new();
    if docs.iter().any(|d| d.get("_id").is_some()) {
        seen.insert("_id");
        columns.push("_id".to_owned());
    }
    for key in docs
        .iter()
        .filter_map(|d| d.as_object())
        .flat_map(|m| m.keys())
    {
        if seen.insert(key.as_str()) {
            columns.push(key.clone());
        }
    }
    columns
}

/// A CSV field of a top-level value, for spreadsheets: empty for a missing
/// field or `null`; strings as they are; numbers (Int32, Int64, Double,
/// Decimal128) as their exact digits; ObjectId as its hex; a date as
/// ISO-8601 UTC; anything else (documents, arrays, binary, ..) as relaxed
/// Extended JSON text.
fn csv_cell(value: Option<&Json>) -> Cow<'static, str> {
    match value {
        None | Some(Json::Null) => "".into(),
        Some(v) => scalar_text(v)
            .unwrap_or_else(|| relaxed(v).to_string())
            .into(),
    }
}

/// The plain text of a scalar value (see [`csv_cell`]); `None` for the rest.
fn scalar_text(v: &Json) -> Option<String> {
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Bool(_) | Json::Number(_) => Some(v.to_string()),
        Json::Object(map) if map.len() == 1 => {
            let (key, inner) = map.iter().next()?;
            match key.as_str() {
                "$oid" | "$numberInt" | "$numberLong" | "$numberDouble" | "$numberDecimal" => {
                    inner.as_str().map(str::to_owned)
                }
                "$date" => {
                    let ms = inner.get("$numberLong")?.as_str()?.parse::<i64>().ok()?;
                    iso_millis(ms)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn iso_millis(ms: i64) -> Option<String> {
    let ts = chrono::DateTime::from_timestamp_millis(ms)?;
    Some(ts.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// First millisecond of year 10000: relaxed Extended JSON writes dates from
/// 1970 up to this as ISO-8601 text.
const RELAXED_DATE_END_MS: i64 = 253_402_300_800_000;

/// A canonical Extended JSON value in relaxed form: Int32 / Int64 and
/// finite doubles as JSON numbers (exact: serde_json keeps i64), dates in
/// 1970–9999 as ISO-8601 text; every other type wrapper as it is.
fn relaxed(v: &Json) -> Json {
    match v {
        Json::Array(items) => Json::Array(items.iter().map(relaxed).collect()),
        Json::Object(map) if !map.is_empty() && map.keys().all(|k| k.starts_with('$')) => {
            relaxed_wrapper(map).unwrap_or_else(|| v.clone())
        }
        Json::Object(map) => {
            Json::Object(map.iter().map(|(k, v)| (k.clone(), relaxed(v))).collect())
        }
        other => other.clone(),
    }
}

/// The relaxed form of a type wrapper, `None` when it stays canonical.
fn relaxed_wrapper(map: &serde_json::Map<String, Json>) -> Option<Json> {
    if map.len() != 1 {
        return None;
    }
    let (key, inner) = map.iter().next()?;
    let text = inner.as_str();
    match key.as_str() {
        "$numberInt" => text?.parse::<i32>().ok().map(Json::from),
        "$numberLong" => text?.parse::<i64>().ok().map(Json::from),
        "$numberDouble" => {
            let f = text?.parse::<f64>().ok().filter(|f| f.is_finite())?;
            serde_json::Number::from_f64(f).map(Json::Number)
        }
        "$date" => {
            let ms = inner.get("$numberLong")?.as_str()?.parse::<i64>().ok()?;
            if !(0..RELAXED_DATE_END_MS).contains(&ms) {
                return None;
            }
            let mut out = serde_json::Map::new();
            out.insert("$date".into(), Json::String(iso_millis(ms)?));
            Some(Json::Object(out))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
