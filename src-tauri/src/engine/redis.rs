//! Redis (key-value) operations of the app: the key browser and value
//! viewers, typed edits behind the safety gate, the console and the server
//! panels (spec §15 Phase 2).
//!
//! * Browsing (`overview`, `scan`, `key_info`, `read_value`) and the server
//!   panels (`info`, `client_list`, `slowlog`) go straight to the driver's
//!   shared connection: they only read, and `SCAN` is the only way keys are
//!   listed.
//! * Every edit ([`KvOp`]) and every console line goes through
//!   [`gated`]: the read-only flag and the environment decide whether it
//!   runs, is blocked, or needs a confirmation token first.
//! * A console is its own server connection ([`KvConsole`]), kept as a
//!   [`ConsoleSession`] behind a tokio mutex held while a line runs. Its
//!   stopper sits in a separate map, so [`Engine::redis_console_stop`] never
//!   waits for the running line: Redis has no server-side cancel, so stopping
//!   abandons the console's connection, the running line ends with
//!   `session.connection_lost`, and the next line reopens the console in the
//!   same database (`session.reopened_transaction_lost` when a `MULTI` was
//!   open). A line that runs past the connection's query timeout is
//!   abandoned the same way (`run.timeout`, `outcome_unknown`).
//! * Console lines are recorded in the query history (`language: Redis`),
//!   redacted by [`HistoryRepo::record`]; nothing here logs a line.

use super::run::{GatedOutcome, gated, query_timeout};
use super::sessions::{CANCEL_GRACE, OpenConnection, blocking, ends_session};
use super::{Engine, EngineCtx};
use crate::ipc::error::IpcError;
use async_trait::async_trait;
use nc_core::kv::{
    ClientEntry, InfoSection, KV_FULL_VALUE_MAX, KeyInfo, KvBytes, KvConsole, KvOp, KvOverview,
    KvReply, ScanPage, ScanRequest, SlowlogEntry, ValuePage, ValueRequest, parse_command_line,
};
use nc_core::sql::DangerReason;
use nc_core::{ConnectionId, NcError, NcResult, QueryCanceller, SessionId, StatementKind, codes};
use nc_profile::{HistoryEntry, HistoryLanguage, HistoryRepo};
use serde::Serialize;
use specta::Type;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

/// `purpose` of the confirmation token of a key-browser edit.
const APPLY_PURPOSE: &str = "redis_apply";
/// `purpose` of the confirmation token of a console line.
const CONSOLE_PURPOSE: &str = "redis_console";

/// Most bytes of JSON one console reply (the whole `ConsoleReply` a run
/// returns) is sent to the UI as; the elements past it become
/// [`KvReply::Omitted`] and the reply carries the warning
/// `redis.reply_truncated`. Counted as serialized (see [`cap_reply`]):
/// escaped text, base64, and each element's JSON envelope.
///
/// 64 MiB is the largest payload the result-size rules let one IPC call
/// carry: the same cap as a full value load ([`KV_FULL_VALUE_MAX`],
/// `run.cell_too_large`). The 256 MB result buffer is paged out to the
/// grid, never sent at once, and a console reply has no paging: without a
/// cap, 10,000 elements per nesting level of 64 KiB previews reach hundreds
/// of megabytes.
pub const CONSOLE_REPLY_MAX_BYTES: usize = KV_FULL_VALUE_MAX;

/// Room kept out of [`CONSOLE_REPLY_MAX_BYTES`] for what wraps the reply
/// (`{"kind":"done","value":{..}}`, `db`, `in_multi`, `elapsed_ms` and the
/// warnings, a few hundred bytes at most).
const CONSOLE_REPLY_ENVELOPE: usize = 4096;

/// Room a container keeps for the markers it may end with when it is cut:
/// a `(Omitted, Nil)` pair (or `Omitted` element) and, in a map, an
/// `Omitted` value. At most 115 bytes of JSON (counts of 20 digits).
const MARKER_RESERVE: usize = 128;

/// What one console line returned.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct ConsoleReply {
    pub reply: KvReply,
    /// The database the next line runs in (follows `SELECT`, also a queued
    /// one inside `MULTI`).
    pub db: u32,
    /// Whether a `MULTI` is open.
    pub in_multi: bool,
    pub elapsed_ms: u64,
    /// E.g. `session.reopened_transaction_lost` (the console had to be
    /// reopened after its connection was lost inside `MULTI`) or
    /// `redis.reply_truncated` (the reply was cut to
    /// [`CONSOLE_REPLY_MAX_BYTES`]).
    pub warnings: Vec<IpcError>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The stopper of a console, kept in [`Engine`]'s stopper map. It stays the
/// same object when the console is reopened (the new console's stopper
/// replaces the inner one), and it remembers that it was used, so the next
/// line reopens the console even when nothing was running.
pub(super) struct ConsoleStopper {
    current: Mutex<Arc<dyn QueryCanceller>>,
    stopped: AtomicBool,
}

impl ConsoleStopper {
    fn new(inner: Arc<dyn QueryCanceller>) -> Self {
        Self {
            current: Mutex::new(inner),
            stopped: AtomicBool::new(false),
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl QueryCanceller for ConsoleStopper {
    async fn cancel(&self) -> NcResult<()> {
        self.stopped.store(true, Ordering::SeqCst);
        let inner = lock(&self.current).clone();
        inner.cancel().await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Health {
    Alive,
    /// The console's connection is gone (lost, stopped or timed out);
    /// `in_multi` when a `MULTI` was open.
    Dead {
        in_multi: bool,
    },
}

/// One console tab: its own server connection, plus what reopening it
/// needs.
pub struct ConsoleSession {
    id: SessionId,
    conn: Arc<OpenConnection>,
    console: Box<dyn KvConsole>,
    stopper: Arc<ConsoleStopper>,
    health: Health,
    /// The database the console is in outside a transaction: a reopened
    /// console starts there (a `SELECT` queued in a lost `MULTI` never ran).
    committed_db: u32,
    /// Warnings not yet delivered with a reply.
    pending_warnings: Vec<NcError>,
}

impl ConsoleSession {
    /// Call before each line. A dead (or stopped) console is replaced by a
    /// new one in the same database; the warning
    /// `session.reopened_transaction_lost` waits for the next reply when the
    /// old one died inside `MULTI`. Never re-runs anything.
    async fn prepare(&mut self) -> NcResult<()> {
        if self.health == Health::Alive && self.stopper.is_stopped() {
            self.health = Health::Dead {
                in_multi: self.console.in_multi(),
            };
        }
        let Health::Dead { in_multi } = self.health else {
            return Ok(());
        };
        // Cleared before opening: a stop that arrives meanwhile is seen below.
        self.stopper.stopped.store(false, Ordering::SeqCst);
        let console = self.conn.kv()?.open_console(self.committed_db).await?;
        let inner = console.stopper();
        *lock(&self.stopper.current) = inner.clone();
        self.console = console;
        self.health = Health::Alive;
        if self.stopper.is_stopped() {
            // Stopped while reopening: the new connection goes too.
            let _ = tokio::time::timeout(CANCEL_GRACE, inner.cancel()).await;
        }
        tracing::info!(session_id = %self.id, conn_id = %self.conn.config.id, "redis console reopened");
        if in_multi {
            self.pending_warnings
                .push(NcError::new(codes::SESSION_REOPENED_TRANSACTION_LOST));
        }
        Ok(())
    }

    /// Runs one line, bounded by `timeout`. When it fires, the console's
    /// connection is abandoned (Redis cannot cancel a command) and the
    /// error is `run.timeout` with `outcome_unknown`: the command may have
    /// run. A lost connection marks the console dead.
    async fn run(&mut self, argv: &[Vec<u8>], timeout: Option<Duration>) -> NcResult<KvReply> {
        let had_multi = self.console.in_multi();
        let res = match timeout {
            None => self.console.run(argv).await,
            Some(limit) => match tokio::time::timeout(limit, self.console.run(argv)).await {
                Ok(res) => res,
                Err(_) => {
                    let _ = tokio::time::timeout(CANCEL_GRACE, self.stopper.cancel()).await;
                    self.health = Health::Dead {
                        in_multi: had_multi,
                    };
                    tracing::warn!(session_id = %self.id, "redis console line timed out; console abandoned");
                    return Err(NcError::new(codes::RUN_TIMEOUT)
                        .with_param("secs", limit.as_secs())
                        .with_param("outcome_unknown", true));
                }
            },
        };
        match &res {
            Err(e) if ends_session(e) => {
                self.health = Health::Dead {
                    in_multi: had_multi,
                };
                tracing::warn!(session_id = %self.id, "redis console connection lost");
            }
            Ok(_) if !self.console.in_multi() => self.committed_db = self.console.db(),
            _ => {}
        }
        res
    }
}

/// A console in [`Engine`]'s map, with the connection it belongs to (so
/// closing the connection finds it without waiting for a running line).
#[derive(Clone)]
pub(super) struct ConsoleEntry {
    pub(super) conn_id: ConnectionId,
    pub(super) session: Arc<tokio::sync::Mutex<ConsoleSession>>,
}

/// What a console line's confirmation token is bound to: the console, the
/// database the line runs in, whether it is queued in a `MULTI`, and its
/// exact arguments.
#[derive(Serialize)]
struct ConsoleLine<'a> {
    session_id: SessionId,
    db: u32,
    in_multi: bool,
    argv: &'a [Vec<u8>],
}

/// What a key-browser edit's confirmation token is bound to.
#[derive(Serialize)]
struct ApplyPayload<'a> {
    conn_id: ConnectionId,
    db: u32,
    op: &'a KvOp,
}

fn session_not_found(id: SessionId) -> NcError {
    NcError::new(codes::SESSION_NOT_FOUND).with_param("id", id)
}

/// Decimal digits of `n`.
fn digits(n: u64) -> usize {
    n.checked_ilog10().map_or(1, |d| d as usize + 1)
}

/// Bytes of `bytes` (valid UTF-8) as a serde_json string: quotes, `\"` and
/// `\\`, the short escapes of `\b \t \n \f \r`, `\u00XX` for the other
/// control bytes; everything else (multi-byte UTF-8 included) as is.
pub(super) fn json_str_len(bytes: &[u8]) -> usize {
    2 + bytes.iter().map(|&b| json_escaped_len(b)).sum::<usize>()
}

/// Bytes one byte of a UTF-8 string takes inside a serde_json string (see
/// [`json_str_len`], which adds the two quotes).
pub(super) fn json_escaped_len(b: u8) -> usize {
    match b {
        b'"' | b'\\' | 0x08 | 0x09 | 0x0a | 0x0c | 0x0d => 2,
        0..=0x1f => 6,
        _ => 1,
    }
}

/// `{"t":"<name>","v":` and the closing `}` of a tagged enum value (a
/// variant without content, such as `nil`, is shorter).
fn envelope(name: &str) -> usize {
    13 + name.len()
}

/// Bytes of JSON `r` serializes to without its elements (for a container:
/// the envelope and brackets). Never less than serde_json writes.
fn own_json_cost(r: &KvReply) -> usize {
    let str_cost = |name: &str, s: &str| envelope(name) + json_str_len(s.as_bytes());
    match r {
        KvReply::Nil => envelope("nil"),
        KvReply::Int(i) => envelope("int") + digits(i.unsigned_abs()) + usize::from(*i < 0),
        KvReply::Bool(_) => envelope("bool") + "false".len(),
        KvReply::Simple(s) => str_cost("simple", s),
        KvReply::Double(s) => str_cost("double", s),
        KvReply::Error(s) => str_cost("error", s),
        KvReply::Bulk(item) => {
            let bytes = &item.bytes.0;
            // `KvBytes` crosses as `IpcBytes`: text when UTF-8, else base64.
            let ipc = if std::str::from_utf8(bytes).is_ok() {
                envelope("utf8") + json_str_len(bytes)
            } else {
                envelope("base64") + 2 + bytes.len().div_ceil(3) * 4
            };
            // {"bytes":<ipc>,"len":<len>}
            envelope("bulk")
                + r#"{"bytes":"#.len()
                + ipc
                + r#","len":"#.len()
                + digits(item.len)
                + 1
        }
        // {"count":<count>}
        KvReply::Omitted { count } => {
            envelope("omitted") + r#"{"count":"#.len() + digits(*count) + 1
        }
        KvReply::Array(_) => envelope("array") + 2,
        KvReply::Set(_) => envelope("set") + 2,
        KvReply::Map(_) => envelope("map") + 2,
    }
}

/// Bytes of JSON `r` serializes to, counted as [`cap_reply`] does (a comma
/// after every element, `[k,v]` around every map pair): never less than
/// serde_json writes. The tests check it against serde_json.
#[cfg(test)]
pub(super) fn json_cost(r: &KvReply) -> usize {
    own_json_cost(r)
        + match r {
            KvReply::Array(v) | KvReply::Set(v) => v.iter().map(|e| 1 + json_cost(e)).sum(),
            KvReply::Map(pairs) => pairs
                .iter()
                .map(|(k, v)| 4 + json_cost(k) + json_cost(v))
                .sum(),
            _ => 0,
        }
}

/// Cuts `reply` so it serializes to at most `max_bytes` of JSON (each
/// element counted by `own_json_cost`, plus a comma after every element and
/// `[k,v]` around every map pair): the elements past it become one [`KvReply::Omitted`] per
/// container (`(Omitted, Nil)` in a map), counting what was left out.
/// Returns whether anything was cut.
pub(super) fn cap_reply(reply: KvReply, max_bytes: usize) -> (KvReply, bool) {
    let mut cap = ReplyCap {
        // What a reply that does not fit at all becomes is paid from this.
        left: max_bytes.saturating_sub(MARKER_RESERVE),
        cut: false,
    };
    let reply = cap.reply(reply).unwrap_or_else(|omitted| {
        cap.cut = true;
        KvReply::Omitted { count: omitted }
    });
    (reply, cap.cut)
}

struct ReplyCap {
    left: usize,
    cut: bool,
}

impl ReplyCap {
    /// The elements `r` stands for (an `Omitted` already counts several).
    fn count(r: &KvReply) -> u64 {
        match r {
            KvReply::Omitted { count } => *count,
            _ => 1,
        }
    }

    fn take(&mut self, cost: usize) -> bool {
        if cost > self.left {
            return false;
        }
        self.left -= cost;
        true
    }

    /// `r` within what is left, or `Err(count)` when not even its start
    /// fits. A container also takes [`MARKER_RESERVE`], which pays for the
    /// markers it ends with if it is cut, and gets it back if it is not.
    fn reply(&mut self, r: KvReply) -> Result<KvReply, u64> {
        let container = matches!(r, KvReply::Array(_) | KvReply::Set(_) | KvReply::Map(_));
        let cost = own_json_cost(&r) + if container { MARKER_RESERVE } else { 0 };
        if !self.take(cost) {
            return Err(Self::count(&r));
        }
        let (r, cut) = match r {
            KvReply::Array(v) => {
                let (v, cut) = self.seq(v);
                (KvReply::Array(v), cut)
            }
            KvReply::Set(v) => {
                let (v, cut) = self.seq(v);
                (KvReply::Set(v), cut)
            }
            KvReply::Map(pairs) => {
                let (pairs, cut) = self.map(pairs);
                (KvReply::Map(pairs), cut)
            }
            other => (other, false),
        };
        if container && !cut {
            self.left += MARKER_RESERVE;
        }
        Ok(r)
    }

    /// The elements that fit (each followed by a comma), then an `Omitted`
    /// for the rest; and whether any were left out.
    fn seq(&mut self, items: Vec<KvReply>) -> (Vec<KvReply>, bool) {
        let mut out = Vec::with_capacity(items.len());
        let mut rest = items.into_iter();
        while let Some(item) = rest.next() {
            let res = if self.take(1) {
                self.reply(item)
            } else {
                Err(Self::count(&item))
            };
            match res {
                Ok(item) => out.push(item),
                Err(count) => {
                    self.cut = true;
                    let count = count + rest.map(|r| Self::count(&r)).sum::<u64>();
                    out.push(KvReply::Omitted { count });
                    return (out, true);
                }
            }
        }
        (out, false)
    }

    /// The pairs that fit (each `[k,v]` followed by a comma), then a
    /// `(Omitted, Nil)` for the rest; a value that does not fit after its
    /// key becomes `Omitted` and ends the map. Also whether any were left
    /// out.
    fn map(&mut self, pairs: Vec<(KvReply, KvReply)>) -> (Vec<(KvReply, KvReply)>, bool) {
        let mut out = Vec::with_capacity(pairs.len());
        let mut rest = pairs.into_iter();
        while let Some((k, v)) = rest.next() {
            let key = if self.take(4) {
                self.reply(k)
            } else {
                Err(Self::count(&k))
            };
            let k = match key {
                Ok(k) => k,
                Err(count) => {
                    self.cut = true;
                    let count = count + rest.map(|(k, _)| Self::count(&k)).sum::<u64>();
                    out.push((KvReply::Omitted { count }, KvReply::Nil));
                    return (out, true);
                }
            };
            match self.reply(v) {
                Ok(v) => out.push((k, v)),
                Err(count) => {
                    self.cut = true;
                    out.push((k, KvReply::Omitted { count }));
                    let count = rest.map(|(k, _)| Self::count(&k)).sum::<u64>();
                    if count > 0 {
                        out.push((KvReply::Omitted { count }, KvReply::Nil));
                    }
                    return (out, true);
                }
            }
        }
        (out, false)
    }
}

impl Engine {
    /// An open Redis connection (`session.connection_not_open`;
    /// `session.wrong_paradigm` with `expected = key_value` on another
    /// kind).
    fn kv_conn(&self, conn_id: ConnectionId) -> NcResult<Arc<OpenConnection>> {
        let conn = self.connection(conn_id).ok_or_else(|| {
            NcError::new(codes::SESSION_CONNECTION_NOT_OPEN).with_param("id", conn_id)
        })?;
        conn.kv()?;
        Ok(conn)
    }

    pub async fn redis_overview(&self, conn_id: ConnectionId) -> NcResult<KvOverview> {
        self.kv_conn(conn_id)?.kv()?.overview().await
    }

    /// One page of keys (`SCAN` only); `req.cursor` is passed through as is.
    pub async fn redis_scan(&self, conn_id: ConnectionId, req: &ScanRequest) -> NcResult<ScanPage> {
        self.kv_conn(conn_id)?.kv()?.scan(req).await
    }

    pub async fn redis_key_info(
        &self,
        conn_id: ConnectionId,
        db: u32,
        key: &KvBytes,
    ) -> NcResult<Option<KeyInfo>> {
        self.kv_conn(conn_id)?.kv()?.key_info(db, &key.0).await
    }

    pub async fn redis_read_value(
        &self,
        conn_id: ConnectionId,
        db: u32,
        key: &KvBytes,
        req: &ValueRequest,
    ) -> NcResult<ValuePage> {
        self.kv_conn(conn_id)?
            .kv()?
            .read_value(db, &key.0, req)
            .await
    }

    /// Applies one key-browser edit behind the safety gate (item:
    /// `op.preview()`, `op.kind()`); the token is bound to the connection,
    /// `db` and the whole `op`.
    pub async fn redis_apply(
        &self,
        conn_id: ConnectionId,
        db: u32,
        op: KvOp,
        confirm_token: Option<String>,
    ) -> NcResult<GatedOutcome<KvReply>> {
        let conn = self.kv_conn(conn_id)?;
        let payload = ApplyPayload {
            conn_id,
            db,
            op: &op,
        };
        let items = vec![(op.preview(), op.kind())];
        gated(
            &conn,
            APPLY_PURPOSE,
            &payload,
            items,
            confirm_token,
            async { conn.kv()?.apply(db, &op).await },
        )
        .await
    }

    pub async fn redis_server_info(
        &self,
        conn_id: ConnectionId,
        node: Option<&str>,
    ) -> NcResult<Vec<InfoSection>> {
        self.kv_conn(conn_id)?.kv()?.info(node).await
    }

    pub async fn redis_client_list(
        &self,
        conn_id: ConnectionId,
        node: Option<&str>,
    ) -> NcResult<Vec<ClientEntry>> {
        self.kv_conn(conn_id)?.kv()?.client_list(node).await
    }

    pub async fn redis_slowlog(
        &self,
        conn_id: ConnectionId,
        node: Option<&str>,
        count: u32,
    ) -> NcResult<Vec<SlowlogEntry>> {
        self.kv_conn(conn_id)?.kv()?.slowlog(node, count).await
    }

    /// Opens a console on an open Redis connection, in database `db`.
    pub async fn redis_open_console(&self, conn_id: ConnectionId, db: u32) -> NcResult<SessionId> {
        let conn = self.kv_conn(conn_id)?;
        let console = conn.kv()?.open_console(db).await?;
        let id = SessionId::new();
        let stopper = Arc::new(ConsoleStopper::new(console.stopper()));
        let session = ConsoleSession {
            id,
            conn: conn.clone(),
            console,
            stopper: stopper.clone(),
            health: Health::Alive,
            committed_db: db,
            pending_warnings: Vec::new(),
        };
        let entry = ConsoleEntry {
            conn_id,
            session: Arc::new(tokio::sync::Mutex::new(session)),
        };
        if !self.insert_console(&conn, id, entry, stopper) {
            // Closed while the console was opening.
            return Err(NcError::new(codes::SESSION_CONNECTION_NOT_OPEN).with_param("id", conn_id));
        }
        Ok(id)
    }

    /// Closes a console, abandoning a running line. Closing a console that
    /// is not open does nothing.
    pub async fn redis_close_console(&self, id: SessionId) {
        if let Some(stopper) = self.remove_console(id) {
            let _ = tokio::time::timeout(CANCEL_GRACE, stopper.cancel()).await;
        }
    }

    /// Stops the console's running line (if any) without waiting for it:
    /// its connection is abandoned, the line ends with
    /// `session.connection_lost`, and the next line reopens the console.
    pub async fn redis_console_stop(&self, id: SessionId) -> NcResult<()> {
        let stopper = self
            .console_stopper(id)
            .ok_or_else(|| session_not_found(id))?;
        match tokio::time::timeout(CANCEL_GRACE, stopper.cancel()).await {
            Ok(res) => res,
            Err(_) => {
                tracing::warn!(session_id = %id, "redis console stopper did not answer");
                Ok(())
            }
        }
    }

    /// Runs one console line: parsed as redis-cli does, classified by the
    /// driver in the console's current database (a classifier error, e.g.
    /// `redis.command_refused`, is the error), judged by the safety gate,
    /// then run within the connection's query timeout and recorded in the
    /// history. `confirm_token` is the token of the `NeedsConfirmation` the
    /// user just confirmed.
    pub async fn redis_console_run(
        &self,
        ctx: &EngineCtx,
        session_id: SessionId,
        line: String,
        confirm_token: Option<String>,
    ) -> NcResult<GatedOutcome<ConsoleReply>> {
        let entry = self.console_entry(session_id)?;
        let mut console = entry.session.lock().await;
        // Closed (with its connection) while this line waited for the
        // previous one: never reopen it.
        if !lock(&self.consoles)
            .get(&session_id)
            .is_some_and(|e| Arc::ptr_eq(&e.session, &entry.session))
        {
            return Err(session_not_found(session_id));
        }
        console.prepare().await?;
        let argv = parse_command_line(&line)?;
        if argv.is_empty() {
            return Err(NcError::new(codes::RUN_NO_STATEMENT));
        }
        let conn = console.conn.clone();
        let db = console.console.db();
        let in_multi = console.console.in_multi();
        let mut kind = conn.kv()?.classify(db, &argv).await?;
        if let StatementKind::Dangerous(DangerReason::FlushAll { name }) = &mut kind {
            // The name to type back is the connection's, not the driver's.
            name.clone_from(&conn.config.name);
        }
        let payload = ConsoleLine {
            session_id,
            db,
            in_multi,
            argv: &argv,
        };
        let timeout = query_timeout(&conn.config);
        let items = vec![(line.clone(), kind)];
        gated(
            &conn,
            CONSOLE_PURPOSE,
            &payload,
            items,
            confirm_token,
            async {
                let executed_at = chrono::Utc::now();
                let started = Instant::now();
                let res = console.run(&argv, timeout).await;
                let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let ok = matches!(&res, Ok(r) if !matches!(r, KvReply::Error(_)));
                let entry = HistoryEntry {
                    id: None,
                    connection_id: Some(conn.config.id),
                    database: Some(db.to_string()),
                    sql: line.clone(),
                    executed_at,
                    duration_ms: elapsed_ms,
                    ok,
                    rows: None,
                    language: HistoryLanguage::Redis,
                };
                let profile_db = ctx.profile.db.clone();
                if let Err(e) = blocking(move || HistoryRepo::record(&profile_db, entry)).await {
                    tracing::warn!(code = %e.code, "cannot record query history");
                }
                let (reply, cut) =
                    cap_reply(res?, CONSOLE_REPLY_MAX_BYTES - CONSOLE_REPLY_ENVELOPE);
                let mut warnings: Vec<IpcError> = console
                    .pending_warnings
                    .drain(..)
                    .map(IpcError::from)
                    .collect();
                if cut {
                    warnings.push(IpcError::from(
                        NcError::new(codes::REDIS_REPLY_TRUNCATED)
                            .with_param("limit_mb", CONSOLE_REPLY_MAX_BYTES / (1024 * 1024)),
                    ));
                }
                Ok(ConsoleReply {
                    reply,
                    db: console.console.db(),
                    in_multi: console.console.in_multi(),
                    elapsed_ms,
                    warnings,
                })
            },
        )
        .await
    }

    fn console_entry(&self, id: SessionId) -> NcResult<ConsoleEntry> {
        lock(&self.consoles)
            .get(&id)
            .cloned()
            .ok_or_else(|| session_not_found(id))
    }

    fn console_stopper(&self, id: SessionId) -> Option<Arc<dyn QueryCanceller>> {
        lock(&self.console_stoppers).get(&id).cloned()
    }
}

#[cfg(test)]
mod tests;
