//! In-memory Redis-like driver used as a test double above the key-value
//! traits. [`FakeKv`] is the [`Driver`], the [`Connection`] and the
//! [`KeyValueConnection`] at once; every handle cloned from one `FakeKv`
//! shares the same keys and records.
//!
//! Behaviour:
//! - Keys live per database, sorted by their bytes. TTLs never run out.
//! - `scan` walks the database in pages of ten keys and keeps going until it
//!   has `limit` matches or the keyspace is done, so the cursor (the position
//!   of the next page) always sits on a page boundary; `None` when finished.
//!   `pattern` is a Redis glob (`*`, `?`, `[a-z]`, `[^x]`, `\` escapes).
//! - `read_value` reads windows and cuts every item with
//!   [`KvItem::from_prefix`]; the wrong type gives `redis.wrong_type`, a
//!   missing key or hash field `redis.key_not_found`.
//! - `apply` follows the real driver: `Create` and `Rename` never overwrite
//!   (`redis.key_exists`), `ListSet` / `ListRemoveAt` check the element is
//!   still `expected` (`redis.list_changed`). Every op that gets past the
//!   read-only check is recorded ([`FakeKv::ops`]).
//! - `classify` uses the core command table
//!   ([`nc_core::kv::classify_command`]): a refused command fails with
//!   `redis.command_refused`, a command outside the table is a `Write`,
//!   `FLUSHALL` names the connection (`"fake"` until `connect` gives it the
//!   config's name). The console refuses refused commands, and on a
//!   read-only connection whatever is not a read.
//! - The console knows `PING`, `ECHO`, `SELECT`, `GET`, `SET`, `DEL`,
//!   `UNLINK`, `EXISTS`, `DBSIZE`, `MULTI`, `EXEC`, `DISCARD` (others answer
//!   an error reply) and records every line ([`FakeKv::console_lines`]).
//!   Its `db()` is where the next command runs: inside `MULTI` it follows a
//!   queued `SELECT` (what the console's commands are classified against),
//!   `DISCARD` reverts it, and `EXEC` leaves the last `SELECT` that worked.
//!   Inside `MULTI` a `SELECT` with a malformed index is refused
//!   (`redis.command_refused`) and one past the 16 databases fails with
//!   `db.unknown_database`; neither is queued.
//!   [`FakeKv::drop_console_after`] and [`FakeKv::slow_console`] simulate a
//!   lost connection and a blocking command; cancelling the console's
//!   `stopper` closes its connection.
//! - Read-only comes from [`FakeKv::read_only`] or the connection config.

use async_trait::async_trait;
use nc_core::kv::{
    Classified, ClientEntry, InfoSection, KV_FULL_VALUE_MAX, KV_TEXT_PREVIEW, KeyEntry, KeyInfo,
    KeyType, KeyValueConnection, KvBytes, KvConsole, KvDatabase, KvItem, KvMode, KvNode, KvOp,
    KvOverview, KvReply, NewKeyValue, ScanPage, ScanRequest, SlowlogEntry, StreamEntry, ValuePage,
    ValueRequest, ZItem, classify_command, command_refused, parse_db_index,
};
use nc_core::{
    Capabilities, ConnectParams, Connection, ConnectionConfig, DataSourceKind, Driver, DriverInfo,
    NcError, NcResult, Paradigm, QueryCanceller, ServerInfo, StatementKind, codes,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;

/// Keys examined per `SCAN` page.
const SCAN_PAGE: usize = 10;
/// Window size when a request asks for 0 items.
const DEFAULT_WINDOW: usize = 100;
/// Databases reported by `overview`.
const DATABASES: u32 = 16;

#[derive(Debug, Clone, PartialEq)]
enum Data {
    String(Vec<u8>),
    Hash(Fields),
    List(Vec<Vec<u8>>),
    Set(Vec<Vec<u8>>),
    /// Kept sorted by score, then member.
    ZSet(Vec<(Vec<u8>, f64)>),
    /// Kept sorted by id.
    Stream(Vec<(StreamId, Fields)>),
}

type StreamId = (u64, u64);
type Fields = Vec<(Vec<u8>, Vec<u8>)>;

impl Data {
    fn key_type(&self) -> KeyType {
        match self {
            Data::String(_) => KeyType::String,
            Data::Hash(_) => KeyType::Hash,
            Data::List(_) => KeyType::List,
            Data::Set(_) => KeyType::Set,
            Data::ZSet(_) => KeyType::ZSet,
            Data::Stream(_) => KeyType::Stream,
        }
    }

    fn length(&self) -> u64 {
        (match self {
            Data::String(s) => s.len(),
            Data::Hash(h) => h.len(),
            Data::List(l) | Data::Set(l) => l.len(),
            Data::ZSet(z) => z.len(),
            Data::Stream(s) => s.len(),
        }) as u64
    }

    fn is_empty(&self) -> bool {
        !matches!(self, Data::String(_)) && self.length() == 0
    }
}

#[derive(Debug, Clone)]
struct Entry {
    data: Data,
    ttl_ms: Option<i64>,
}

type Db = BTreeMap<Vec<u8>, Entry>;

#[derive(Debug, Default)]
struct State {
    dbs: BTreeMap<u32, Db>,
    ops: Vec<KvOp>,
    console_lines: Vec<Vec<Vec<u8>>>,
    /// Console runs left before the next one drops its connection.
    drop_console_after: Option<usize>,
    slow_console: Option<Duration>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wrong_type() -> NcError {
    NcError::new(codes::REDIS_WRONG_TYPE)
        .with_detail("WRONGTYPE Operation against a key holding the wrong kind of value")
}

fn key_not_found() -> NcError {
    NcError::new(codes::REDIS_KEY_NOT_FOUND)
}

fn server_error(msg: &str) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("prefix", "ERR")
        .with_detail(msg)
}

fn read_only_blocked() -> NcError {
    NcError::new(codes::SAFETY_READ_ONLY_BLOCKED)
}

fn connection_lost() -> NcError {
    NcError::new(codes::SESSION_CONNECTION_LOST)
}

/// How the fake judges a command: the core table, with what it does not
/// know counted as a write.
fn classify_argv(argv: &[Vec<u8>], db: u32, connection_name: &str) -> NcResult<StatementKind> {
    match classify_command(argv, db, connection_name) {
        Classified::Kind(kind) => Ok(kind),
        Classified::Refused { command } => Err(command_refused(&command)),
        Classified::NotInTable => Ok(StatementKind::Write),
    }
}

fn parse_score(text: &str) -> NcResult<f64> {
    match text.trim().to_ascii_lowercase().as_str() {
        "inf" | "+inf" => Ok(f64::INFINITY),
        "-inf" => Ok(f64::NEG_INFINITY),
        t => t
            .parse::<f64>()
            .ok()
            .filter(|f| !f.is_nan())
            .ok_or_else(|| server_error("ERR value is not a valid float")),
    }
}

/// A score as Redis writes it.
fn score_text(f: f64) -> String {
    if f.is_infinite() {
        if f > 0.0 { "inf" } else { "-inf" }.to_owned()
    } else {
        f.to_string()
    }
}

fn parse_stream_id(id: &str) -> NcResult<StreamId> {
    let invalid = || server_error("ERR Invalid stream ID specified as stream command argument");
    let (ms, seq) = id.split_once('-').unwrap_or((id, "0"));
    Ok((
        ms.parse().map_err(|_| invalid())?,
        seq.parse().map_err(|_| invalid())?,
    ))
}

fn stream_id_text((ms, seq): StreamId) -> String {
    format!("{ms}-{seq}")
}

fn item(bytes: &[u8]) -> KvItem {
    let len = bytes.len() as u64;
    let prefix = bytes[..bytes.len().min(KV_TEXT_PREVIEW)].to_vec();
    KvItem::from_prefix(prefix, len)
}

fn sort_zset(z: &mut [(Vec<u8>, f64)]) {
    z.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
}

/// Redis glob matching (`stringmatchlen`): `*`, `?`, `[...]` with ranges and
/// `^` negation, `\` escapes.
fn glob_match(pattern: &[u8], s: &[u8]) -> bool {
    match pattern.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => (0..=s.len()).any(|i| glob_match(rest, &s[i..])),
        Some((b'?', rest)) => !s.is_empty() && glob_match(rest, &s[1..]),
        Some((b'[', rest)) => {
            let Some((&c, tail)) = s.split_first() else {
                return false;
            };
            let (negate, mut p) = match rest.split_first() {
                Some((b'^', r)) => (true, r),
                _ => (false, rest),
            };
            let mut matched = false;
            loop {
                match p {
                    [] => break,
                    [b']', r @ ..] => {
                        p = r;
                        break;
                    }
                    [b'\\', x, r @ ..] => {
                        matched |= *x == c;
                        p = r;
                    }
                    [lo, b'-', hi, r @ ..] if *hi != b']' => {
                        let (lo, hi) = if lo <= hi { (*lo, *hi) } else { (*hi, *lo) };
                        matched |= (lo..=hi).contains(&c);
                        p = r;
                    }
                    [x, r @ ..] => {
                        matched |= *x == c;
                        p = r;
                    }
                }
            }
            matched != negate && glob_match(p, tail)
        }
        Some((b'\\', [x, rest @ ..])) => s.first() == Some(x) && glob_match(rest, &s[1..]),
        Some((x, rest)) => s.first() == Some(x) && glob_match(rest, &s[1..]),
    }
}

fn matches(pattern: Option<&KvBytes>, s: &[u8]) -> bool {
    pattern.is_none_or(|p| glob_match(&p.0, s))
}

/// A window of a hash or set read by cursor position: `count` matching items
/// from `cursor`, and the position after them (`None` at the end).
fn window<'a, T>(
    items: &'a [T],
    cursor: Option<&str>,
    count: u32,
    keep: impl Fn(&T) -> bool,
) -> NcResult<(Vec<&'a T>, Option<String>)> {
    let mut pos = parse_cursor(cursor)?;
    let count = if count == 0 {
        DEFAULT_WINDOW
    } else {
        count as usize
    };
    let mut out = Vec::new();
    while pos < items.len() && out.len() < count {
        if keep(&items[pos]) {
            out.push(&items[pos]);
        }
        pos += 1;
    }
    Ok((out, (pos < items.len()).then(|| pos.to_string())))
}

fn parse_cursor(cursor: Option<&str>) -> NcResult<usize> {
    cursor.map_or(Ok(0), |c| {
        c.parse().map_err(|_| server_error("ERR invalid cursor"))
    })
}

impl State {
    fn db(&mut self, db: u32) -> &mut Db {
        self.dbs.entry(db).or_default()
    }

    fn entry(&self, db: u32, key: &[u8]) -> Option<&Entry> {
        self.dbs.get(&db)?.get(key)
    }

    /// The data of `key` for a write that may create it (`make`), refusing
    /// another type.
    fn data_mut(
        &mut self,
        db: u32,
        key: &KvBytes,
        make: impl FnOnce() -> Data,
        fits: fn(&Data) -> bool,
    ) -> NcResult<&mut Data> {
        let entry = self.db(db).entry(key.0.clone()).or_insert_with(|| Entry {
            data: make(),
            ttl_ms: None,
        });
        if fits(&entry.data) {
            Ok(&mut entry.data)
        } else {
            Err(wrong_type())
        }
    }

    /// Drops `key` when its collection became empty (as Redis does).
    fn drop_if_empty(&mut self, db: u32, key: &KvBytes) {
        let d = self.db(db);
        if d.get(&key.0).is_some_and(|e| e.data.is_empty()) {
            d.remove(&key.0);
        }
    }

    fn list_mut(&mut self, db: u32, key: &KvBytes) -> NcResult<&mut Vec<Vec<u8>>> {
        match self.db(db).get_mut(&key.0).map(|e| &mut e.data) {
            Some(Data::List(l)) => Ok(l),
            Some(_) => Err(wrong_type()),
            None => Err(key_not_found()),
        }
    }

    fn apply(&mut self, db: u32, op: &KvOp) -> NcResult<KvReply> {
        let ok = || KvReply::Simple("OK".into());
        let reply = match op {
            KvOp::SetString {
                key,
                value,
                keep_ttl,
            } => {
                let d = self.db(db);
                let ttl_ms = d.get(&key.0).and_then(|e| e.ttl_ms).filter(|_| *keep_ttl);
                d.insert(
                    key.0.clone(),
                    Entry {
                        data: Data::String(value.0.clone()),
                        ttl_ms,
                    },
                );
                ok()
            }
            KvOp::HashSet { key, field, value } => {
                let Data::Hash(h) = self.data_mut(
                    db,
                    key,
                    || Data::Hash(Vec::new()),
                    |d| matches!(d, Data::Hash(_)),
                )?
                else {
                    unreachable!("checked by data_mut")
                };
                match h.iter_mut().find(|(f, _)| *f == field.0) {
                    Some((_, v)) => {
                        *v = value.0.clone();
                        KvReply::Int(0)
                    }
                    None => {
                        h.push((field.0.clone(), value.0.clone()));
                        KvReply::Int(1)
                    }
                }
            }
            KvOp::HashDel { key, fields } => {
                let removed = match self.db(db).get_mut(&key.0).map(|e| &mut e.data) {
                    Some(Data::Hash(h)) => {
                        let before = h.len();
                        h.retain(|(f, _)| !fields.iter().any(|x| x.0 == *f));
                        before - h.len()
                    }
                    Some(_) => return Err(wrong_type()),
                    None => 0,
                };
                self.drop_if_empty(db, key);
                KvReply::Int(removed as i64)
            }
            KvOp::ListSet {
                key,
                index,
                expected,
                value,
            } => {
                let list = self.list_mut(db, key)?;
                let i = list_index(list.len(), *index)
                    .ok_or_else(|| NcError::new(codes::REDIS_LIST_CHANGED))?;
                if list[i] != expected.0 {
                    return Err(NcError::new(codes::REDIS_LIST_CHANGED));
                }
                list[i] = value.0.clone();
                ok()
            }
            KvOp::ListPush { key, values, head } => {
                let Data::List(l) = self.data_mut(
                    db,
                    key,
                    || Data::List(Vec::new()),
                    |d| matches!(d, Data::List(_)),
                )?
                else {
                    unreachable!("checked by data_mut")
                };
                for v in values {
                    if *head {
                        l.insert(0, v.0.clone());
                    } else {
                        l.push(v.0.clone());
                    }
                }
                KvReply::Int(l.len() as i64)
            }
            KvOp::ListRemoveAt {
                key,
                index,
                expected,
            } => {
                let list = self.list_mut(db, key)?;
                match list_index(list.len(), *index) {
                    Some(i) if list[i] == expected.0 => {
                        list.remove(i);
                    }
                    _ => return Err(NcError::new(codes::REDIS_LIST_CHANGED)),
                }
                self.drop_if_empty(db, key);
                KvReply::Int(1)
            }
            KvOp::SetAdd { key, members } => KvReply::Int(self.set_add(db, key, members)?),
            KvOp::SetRem { key, members } => KvReply::Int(self.set_rem(db, key, members)?),
            KvOp::SetReplace { key, old, new } => {
                let removed = self.set_rem(db, key, std::slice::from_ref(old))?;
                let added = self.set_add(db, key, std::slice::from_ref(new))?;
                KvReply::Array(vec![KvReply::Int(removed), KvReply::Int(added)])
            }
            KvOp::ZAdd { key, member, score } => {
                KvReply::Int(self.zadd(db, key, &[(member.clone(), score.clone())])?)
            }
            KvOp::ZRem { key, members } => KvReply::Int(self.zrem(db, key, members)?),
            KvOp::ZReplace {
                key,
                old,
                new,
                score,
            } => {
                parse_score(score)?;
                let removed = self.zrem(db, key, std::slice::from_ref(old))?;
                let added = self.zadd(db, key, &[(new.clone(), score.clone())])?;
                KvReply::Array(vec![KvReply::Int(removed), KvReply::Int(added)])
            }
            KvOp::StreamAdd { key, id, fields } => {
                let id = self.xadd(db, key, id.as_deref(), fields)?;
                KvReply::Bulk(item(id.as_bytes()))
            }
            KvOp::StreamDel { key, ids } => {
                let ids = ids
                    .iter()
                    .map(|id| parse_stream_id(id))
                    .collect::<NcResult<Vec<_>>>()?;
                let removed = match self.db(db).get_mut(&key.0).map(|e| &mut e.data) {
                    Some(Data::Stream(s)) => {
                        let before = s.len();
                        s.retain(|(id, _)| !ids.contains(id));
                        before - s.len()
                    }
                    Some(_) => return Err(wrong_type()),
                    None => 0,
                };
                KvReply::Int(removed as i64)
            }
            KvOp::Expire { key, ttl_ms } => match self.db(db).get_mut(&key.0) {
                Some(e) => {
                    e.ttl_ms = Some(i64::try_from(*ttl_ms).unwrap_or(i64::MAX));
                    KvReply::Int(1)
                }
                None => KvReply::Int(0),
            },
            KvOp::Persist { key } => {
                let had_ttl = self
                    .db(db)
                    .get_mut(&key.0)
                    .and_then(|e| e.ttl_ms.take())
                    .is_some();
                KvReply::Int(i64::from(had_ttl))
            }
            KvOp::Rename { key, new_key } => {
                let d = self.db(db);
                if !d.contains_key(&key.0) {
                    return Err(key_not_found());
                }
                if d.contains_key(&new_key.0) {
                    return Err(NcError::new(codes::REDIS_KEY_EXISTS));
                }
                let entry = d.remove(&key.0).expect("checked above");
                d.insert(new_key.0.clone(), entry);
                KvReply::Int(1)
            }
            KvOp::Delete { keys } => {
                let d = self.db(db);
                KvReply::Int(keys.iter().filter(|k| d.remove(&k.0).is_some()).count() as i64)
            }
            KvOp::Create { key, value, ttl_ms } => {
                if self.db(db).contains_key(&key.0) {
                    return Err(NcError::new(codes::REDIS_KEY_EXISTS));
                }
                let data = new_data(value)?;
                self.db(db).insert(
                    key.0.clone(),
                    Entry {
                        data,
                        ttl_ms: ttl_ms.map(|t| i64::try_from(t).unwrap_or(i64::MAX)),
                    },
                );
                ok()
            }
        };
        Ok(reply)
    }

    fn set_add(&mut self, db: u32, key: &KvBytes, members: &[KvBytes]) -> NcResult<i64> {
        let Data::Set(s) = self.data_mut(
            db,
            key,
            || Data::Set(Vec::new()),
            |d| matches!(d, Data::Set(_)),
        )?
        else {
            unreachable!("checked by data_mut")
        };
        let mut added = 0;
        for m in members {
            if !s.contains(&m.0) {
                s.push(m.0.clone());
                added += 1;
            }
        }
        Ok(added)
    }

    fn set_rem(&mut self, db: u32, key: &KvBytes, members: &[KvBytes]) -> NcResult<i64> {
        let removed = match self.db(db).get_mut(&key.0).map(|e| &mut e.data) {
            Some(Data::Set(s)) => {
                let before = s.len();
                s.retain(|x| !members.iter().any(|m| m.0 == *x));
                before - s.len()
            }
            Some(_) => return Err(wrong_type()),
            None => 0,
        };
        self.drop_if_empty(db, key);
        Ok(removed as i64)
    }

    fn zadd(&mut self, db: u32, key: &KvBytes, members: &[(KvBytes, String)]) -> NcResult<i64> {
        let scored = members
            .iter()
            .map(|(m, s)| Ok((m.0.clone(), parse_score(s)?)))
            .collect::<NcResult<Vec<_>>>()?;
        let Data::ZSet(z) = self.data_mut(
            db,
            key,
            || Data::ZSet(Vec::new()),
            |d| matches!(d, Data::ZSet(_)),
        )?
        else {
            unreachable!("checked by data_mut")
        };
        let mut added = 0;
        for (member, score) in scored {
            match z.iter_mut().find(|(m, _)| *m == member) {
                Some(slot) => slot.1 = score,
                None => {
                    z.push((member, score));
                    added += 1;
                }
            }
        }
        sort_zset(z);
        Ok(added)
    }

    fn zrem(&mut self, db: u32, key: &KvBytes, members: &[KvBytes]) -> NcResult<i64> {
        let removed = match self.db(db).get_mut(&key.0).map(|e| &mut e.data) {
            Some(Data::ZSet(z)) => {
                let before = z.len();
                z.retain(|(x, _)| !members.iter().any(|m| m.0 == *x));
                before - z.len()
            }
            Some(_) => return Err(wrong_type()),
            None => 0,
        };
        self.drop_if_empty(db, key);
        Ok(removed as i64)
    }

    fn xadd(
        &mut self,
        db: u32,
        key: &KvBytes,
        id: Option<&str>,
        fields: &[(KvBytes, KvBytes)],
    ) -> NcResult<String> {
        let wanted = id.map(parse_stream_id).transpose()?;
        let Data::Stream(s) = self.data_mut(
            db,
            key,
            || Data::Stream(Vec::new()),
            |d| matches!(d, Data::Stream(_)),
        )?
        else {
            unreachable!("checked by data_mut")
        };
        let last = s.last().map_or((0, 0), |(id, _)| *id);
        let id = match wanted {
            Some(id) if id <= last => {
                return Err(server_error(
                    "ERR The ID specified in XADD is equal or smaller than the target stream top item",
                ));
            }
            Some(id) => id,
            None => (last.0 + 1, 0),
        };
        s.push((
            id,
            fields
                .iter()
                .map(|(f, v)| (f.0.clone(), v.0.clone()))
                .collect(),
        ));
        Ok(stream_id_text(id))
    }

    fn read_value(&self, db: u32, key: &[u8], req: &ValueRequest) -> NcResult<ValuePage> {
        let data = &self.entry(db, key).ok_or_else(key_not_found)?.data;
        let page = match (req, data) {
            (ValueRequest::String { full }, Data::String(s)) => {
                if *full {
                    if s.len() > KV_FULL_VALUE_MAX {
                        return Err(
                            NcError::new(codes::RUN_CELL_TOO_LARGE).with_param("len", s.len())
                        );
                    }
                    ValuePage::String {
                        value: KvItem {
                            bytes: KvBytes(s.clone()),
                            len: s.len() as u64,
                        },
                    }
                } else {
                    ValuePage::String { value: item(s) }
                }
            }
            (ValueRequest::HashField { field, full }, Data::Hash(h)) => {
                let (_, v) = h
                    .iter()
                    .find(|(f, _)| *f == field.0)
                    .ok_or_else(key_not_found)?;
                if v.len() > KV_FULL_VALUE_MAX {
                    return Err(NcError::new(codes::RUN_CELL_TOO_LARGE).with_param("len", v.len()));
                }
                let value = if *full {
                    KvItem {
                        bytes: KvBytes(v.clone()),
                        len: v.len() as u64,
                    }
                } else {
                    item(v)
                };
                ValuePage::Field { value }
            }
            (
                ValueRequest::Hash {
                    cursor,
                    count,
                    pattern,
                },
                Data::Hash(h),
            ) => {
                let (entries, cursor) = window(h, cursor.as_deref(), *count, |(f, _)| {
                    matches(pattern.as_ref(), f)
                })?;
                ValuePage::Hash {
                    entries: entries
                        .into_iter()
                        .map(|(f, v)| (item(f), item(v)))
                        .collect(),
                    cursor,
                }
            }
            (ValueRequest::List { start, count }, Data::List(l)) => {
                let len = l.len() as i64;
                let from = if *start < 0 {
                    (len + start).max(0)
                } else {
                    *start
                };
                let items = l
                    .iter()
                    .skip(usize::try_from(from).unwrap_or(usize::MAX))
                    .take(*count as usize)
                    .map(|v| item(v))
                    .collect();
                ValuePage::List {
                    start: from,
                    items,
                    total: l.len() as u64,
                }
            }
            (
                ValueRequest::Set {
                    cursor,
                    count,
                    pattern,
                },
                Data::Set(s),
            ) => {
                let (members, cursor) = window(s, cursor.as_deref(), *count, |m| {
                    matches(pattern.as_ref(), m)
                })?;
                ValuePage::Set {
                    members: members.into_iter().map(|m| item(m)).collect(),
                    cursor,
                }
            }
            (ValueRequest::ZSet { start, count, rev }, Data::ZSet(z)) => {
                let ordered: Box<dyn Iterator<Item = &(Vec<u8>, f64)>> = if *rev {
                    Box::new(z.iter().rev())
                } else {
                    Box::new(z.iter())
                };
                let items = ordered
                    .skip(usize::try_from(*start).unwrap_or(usize::MAX))
                    .take(*count as usize)
                    .map(|(m, s)| ZItem {
                        member: item(m),
                        score: score_text(*s),
                    })
                    .collect();
                ValuePage::ZSet {
                    start: *start,
                    items,
                    total: z.len() as u64,
                }
            }
            (ValueRequest::Stream { from, count, rev }, Data::Stream(s)) => {
                let from = from.as_deref().map(parse_stream_id).transpose()?;
                let ordered: Vec<&(StreamId, Fields)> = if *rev {
                    s.iter()
                        .rev()
                        .filter(|(id, _)| from.is_none_or(|f| *id <= f))
                        .collect()
                } else {
                    s.iter()
                        .filter(|(id, _)| from.is_none_or(|f| *id >= f))
                        .collect()
                };
                let count = *count as usize;
                let entries = ordered
                    .iter()
                    .take(count)
                    .map(|(id, fields)| StreamEntry {
                        id: stream_id_text(*id),
                        fields: fields.iter().map(|(f, v)| (item(f), item(v))).collect(),
                    })
                    .collect();
                ValuePage::Stream {
                    entries,
                    next: ordered.get(count).map(|(id, _)| stream_id_text(*id)),
                    total: s.len() as u64,
                    groups: Vec::new(),
                }
            }
            _ => return Err(wrong_type()),
        };
        Ok(page)
    }
}

/// The position `index` (negative counts from the end) names in a list of
/// `len` elements, if any.
fn list_index(len: usize, index: i64) -> Option<usize> {
    let len = i64::try_from(len).ok()?;
    let i = if index < 0 { len + index } else { index };
    (0..len).contains(&i).then_some(i as usize)
}

fn new_data(value: &NewKeyValue) -> NcResult<Data> {
    let pairs = |p: &[(KvBytes, KvBytes)]| -> Fields {
        p.iter().map(|(a, b)| (a.0.clone(), b.0.clone())).collect()
    };
    Ok(match value {
        NewKeyValue::String(v) => Data::String(v.0.clone()),
        NewKeyValue::Hash(p) => {
            let mut h: Fields = Vec::new();
            for (f, v) in pairs(p) {
                match h.iter_mut().find(|(x, _)| *x == f) {
                    Some(slot) => slot.1 = v,
                    None => h.push((f, v)),
                }
            }
            Data::Hash(h)
        }
        NewKeyValue::List(items) => Data::List(items.iter().map(|i| i.0.clone()).collect()),
        NewKeyValue::Set(members) => {
            let mut s: Vec<Vec<u8>> = Vec::new();
            for m in members {
                if !s.contains(&m.0) {
                    s.push(m.0.clone());
                }
            }
            Data::Set(s)
        }
        NewKeyValue::ZSet(members) => {
            let mut z = Vec::new();
            for (m, score) in members {
                let score = parse_score(score)?;
                z.retain(|(x, _): &(Vec<u8>, f64)| *x != m.0);
                z.push((m.0.clone(), score));
            }
            sort_zset(&mut z);
            Data::ZSet(z)
        }
        NewKeyValue::Stream(fields) => Data::Stream(vec![((1, 0), pairs(fields))]),
    })
}

/// Configurable in-memory Redis-like driver (see the module docs).
#[derive(Debug, Clone)]
pub struct FakeKv {
    info: DriverInfo,
    state: Shared,
    read_only: bool,
    /// The connection's name (`FLUSHALL` confirmation).
    name: String,
}

impl Default for FakeKv {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeKv {
    pub fn new() -> Self {
        Self {
            info: DriverInfo {
                kind: DataSourceKind::Redis,
                display_name: "Fake Redis",
                default_port: 6379,
                paradigm: Paradigm::KeyValue,
                capabilities: Capabilities::QUERY | Capabilities::BROWSE | Capabilities::EDIT_DATA,
            },
            state: Arc::default(),
            read_only: false,
            name: "fake".into(),
        }
    }

    /// Adds (or replaces) `key` in database `db`.
    ///
    /// # Panics
    /// When a sorted-set score is not a number.
    pub fn with_key(self, db: u32, key: impl AsRef<[u8]>, value: NewKeyValue) -> Self {
        let data = new_data(&value).expect("valid fake key value");
        lock(&self.state)
            .db(db)
            .insert(key.as_ref().to_vec(), Entry { data, ttl_ms: None });
        self
    }

    /// Refuses writes like a read-only connection (connections made by
    /// `connect` are read-only also when their config says so).
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Every op `apply` accepted (past the read-only check), in order.
    pub fn ops(&self) -> Vec<KvOp> {
        lock(&self.state).ops.clone()
    }

    /// Every line run in any console, in order.
    pub fn console_lines(&self) -> Vec<Vec<Vec<u8>>> {
        lock(&self.state).console_lines.clone()
    }

    /// After `n` more console runs, the next run loses its connection
    /// (`session.connection_lost`) and the console is dead.
    pub fn drop_console_after(&self, n: usize) -> &Self {
        lock(&self.state).drop_console_after = Some(n);
        self
    }

    /// Every console run waits `delay` before answering, unless the
    /// console's stopper is cancelled first.
    pub fn slow_console(&self, delay: Duration) -> &Self {
        lock(&self.state).slow_console = Some(delay);
        self
    }
}

#[async_trait]
impl Driver for FakeKv {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn validate(&self, _cfg: &ConnectionConfig) -> NcResult<()> {
        Ok(())
    }

    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>> {
        Ok(Box::new(Self {
            read_only: self.read_only || params.config.read_only,
            name: params.config.name.clone(),
            ..self.clone()
        }))
    }
}

#[async_trait]
impl Connection for FakeKv {
    async fn ping(&self) -> NcResult<Duration> {
        Ok(Duration::ZERO)
    }

    async fn server_info(&self) -> NcResult<ServerInfo> {
        Ok(ServerInfo {
            product: "Redis".into(),
            version: "7.2.0".into(),
        })
    }

    async fn close(&self) {}

    fn as_key_value(&self) -> Option<&dyn KeyValueConnection> {
        Some(self)
    }
}

#[async_trait]
impl KeyValueConnection for FakeKv {
    async fn overview(&self) -> NcResult<KvOverview> {
        let st = lock(&self.state);
        Ok(KvOverview {
            mode: KvMode::Standalone,
            nodes: vec![KvNode {
                id: "fake".into(),
                addr: "127.0.0.1:6379".into(),
                primary: true,
            }],
            databases: (0..DATABASES)
                .map(|index| KvDatabase {
                    index,
                    keys: st.dbs.get(&index).map_or(0, |d| d.len() as u64),
                })
                .collect(),
            separator: nc_core::kv::DEFAULT_KEY_SEPARATOR.into(),
        })
    }

    async fn scan(&self, req: &ScanRequest) -> NcResult<ScanPage> {
        let st = lock(&self.state);
        let empty = Db::new();
        let db = st.dbs.get(&req.db).unwrap_or(&empty);
        let keys: Vec<(&Vec<u8>, &Entry)> = db.iter().collect();
        let limit = req.limit.max(1) as usize;
        let mut pos = parse_cursor(req.cursor.as_deref())?;
        let mut found = Vec::new();
        loop {
            let end = (pos + SCAN_PAGE).min(keys.len());
            for (key, entry) in keys.get(pos..end).unwrap_or_default() {
                let key_type = entry.data.key_type();
                if matches(req.pattern.as_ref(), key)
                    && req.key_type.as_ref().is_none_or(|t| *t == key_type)
                {
                    found.push(KeyEntry {
                        key: KvBytes((*key).clone()),
                        key_type,
                    });
                }
            }
            pos = end;
            if pos >= keys.len() {
                return Ok(ScanPage {
                    keys: found,
                    cursor: None,
                });
            }
            if found.len() >= limit {
                return Ok(ScanPage {
                    keys: found,
                    cursor: Some(pos.to_string()),
                });
            }
        }
    }

    async fn key_info(&self, db: u32, key: &[u8]) -> NcResult<Option<KeyInfo>> {
        Ok(lock(&self.state).entry(db, key).map(|e| KeyInfo {
            key: KvBytes(key.to_vec()),
            key_type: e.data.key_type(),
            ttl_ms: e.ttl_ms,
            length: e.data.length(),
            encoding: None,
            memory_bytes: None,
        }))
    }

    async fn read_value(&self, db: u32, key: &[u8], req: &ValueRequest) -> NcResult<ValuePage> {
        lock(&self.state).read_value(db, key, req)
    }

    async fn apply(&self, db: u32, op: &KvOp) -> NcResult<KvReply> {
        if self.read_only {
            return Err(read_only_blocked());
        }
        let mut st = lock(&self.state);
        st.ops.push(op.clone());
        st.apply(db, op)
    }

    async fn classify(&self, db: u32, argv: &[Vec<u8>]) -> NcResult<StatementKind> {
        classify_argv(argv, db, &self.name)
    }

    async fn open_console(&self, db: u32) -> NcResult<Box<dyn KvConsole>> {
        Ok(Box::new(FakeConsole {
            state: Arc::clone(&self.state),
            db,
            read_only: self.read_only,
            name: self.name.clone(),
            queued: None,
            queued_db: db,
            link: Arc::default(),
        }))
    }

    async fn info(&self, _node: Option<&str>) -> NcResult<Vec<InfoSection>> {
        let st = lock(&self.state);
        let keyspace = st
            .dbs
            .iter()
            .filter(|(_, d)| !d.is_empty())
            .map(|(i, d)| (format!("db{i}"), format!("keys={},expires=0", d.len())))
            .collect();
        Ok(vec![
            InfoSection {
                name: "Server".into(),
                entries: vec![
                    ("redis_version".into(), "7.2.0".into()),
                    ("redis_mode".into(), "standalone".into()),
                ],
            },
            InfoSection {
                name: "Keyspace".into(),
                entries: keyspace,
            },
        ])
    }

    async fn client_list(&self, _node: Option<&str>) -> NcResult<Vec<ClientEntry>> {
        Ok(vec![ClientEntry {
            fields: vec![
                ("id".into(), "1".into()),
                ("addr".into(), "127.0.0.1:50000".into()),
                ("name".into(), String::new()),
                ("db".into(), "0".into()),
            ],
        }])
    }

    async fn slowlog(&self, _node: Option<&str>, _count: u32) -> NcResult<Vec<SlowlogEntry>> {
        Ok(Vec::new())
    }
}

/// The console's own "connection": closed by a drop or by its stopper.
#[derive(Debug, Default)]
struct ConsoleLink {
    closed: AtomicBool,
    stop: Notify,
}

impl ConsoleLink {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.stop.notify_waiters();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

struct ConsoleStopper {
    link: Arc<ConsoleLink>,
}

#[async_trait]
impl QueryCanceller for ConsoleStopper {
    async fn cancel(&self) -> NcResult<()> {
        self.link.close();
        Ok(())
    }
}

struct FakeConsole {
    state: Shared,
    db: u32,
    read_only: bool,
    name: String,
    /// Commands queued since `MULTI`.
    queued: Option<Vec<Vec<Vec<u8>>>>,
    /// While `queued`: the database the next queued command will run in
    /// (moved by a queued `SELECT`).
    queued_db: u32,
    link: Arc<ConsoleLink>,
}

impl FakeConsole {
    /// Runs one command (not `MULTI`/`EXEC`/`DISCARD`) against the store.
    fn execute(&mut self, argv: &[Vec<u8>]) -> KvReply {
        let name = String::from_utf8_lossy(&argv[0]).to_ascii_uppercase();
        let args = &argv[1..];
        let mut st = lock(&self.state);
        let db = self.db;
        let error = |e: NcError| KvReply::Error(e.detail.unwrap_or(e.code));
        let wrong_args = || {
            KvReply::Error(format!(
                "ERR wrong number of arguments for '{}' command",
                name.to_ascii_lowercase()
            ))
        };
        match (name.as_str(), args) {
            ("PING", []) => KvReply::Simple("PONG".into()),
            ("PING" | "ECHO", [msg]) => KvReply::Bulk(item(msg)),
            ("SELECT", [index]) => {
                match std::str::from_utf8(index).ok().and_then(|i| i.parse().ok()) {
                    Some(i) if i < DATABASES => {
                        self.db = i;
                        KvReply::Simple("OK".into())
                    }
                    _ => KvReply::Error("ERR DB index is out of range".into()),
                }
            }
            ("GET", [key]) => match st.entry(db, key).map(|e| &e.data) {
                Some(Data::String(s)) => KvReply::Bulk(item(s)),
                Some(_) => error(wrong_type()),
                None => KvReply::Nil,
            },
            ("SET", [key, value]) => {
                let op = KvOp::SetString {
                    key: KvBytes(key.clone()),
                    value: KvBytes(value.clone()),
                    keep_ttl: false,
                };
                st.apply(db, &op).unwrap_or_else(error)
            }
            ("DEL" | "UNLINK", keys) if !keys.is_empty() => {
                let op = KvOp::Delete {
                    keys: keys.iter().map(|k| KvBytes(k.clone())).collect(),
                };
                st.apply(db, &op).unwrap_or_else(error)
            }
            ("EXISTS", keys) if !keys.is_empty() => {
                KvReply::Int(keys.iter().filter(|k| st.entry(db, k).is_some()).count() as i64)
            }
            ("DBSIZE", []) => KvReply::Int(st.dbs.get(&db).map_or(0, |d| d.len() as i64)),
            (
                "PING" | "ECHO" | "SELECT" | "GET" | "SET" | "DEL" | "UNLINK" | "EXISTS" | "DBSIZE",
                _,
            ) => wrong_args(),
            _ => KvReply::Error(format!(
                "ERR unknown command '{}'",
                String::from_utf8_lossy(&argv[0])
            )),
        }
    }

    /// Waits out [`FakeKv::slow_console`], failing when the stopper fires.
    async fn wait(&self, delay: Duration) -> NcResult<()> {
        let stopped = self.link.stop.notified();
        tokio::pin!(stopped);
        // Registered before the check, so a stop in between still wakes us.
        stopped.as_mut().enable();
        if self.link.is_closed() {
            return Err(connection_lost());
        }
        tokio::select! {
            () = tokio::time::sleep(delay) => Ok(()),
            () = stopped => Err(connection_lost()),
        }
    }
}

#[async_trait]
impl KvConsole for FakeConsole {
    async fn run(&mut self, argv: &[Vec<u8>]) -> NcResult<KvReply> {
        if self.link.is_closed() {
            return Err(connection_lost());
        }
        let delay = {
            let mut st = lock(&self.state);
            st.console_lines.push(argv.to_vec());
            let kind = classify_argv(argv, self.db(), &self.name)?;
            if self.read_only && kind.is_write() {
                return Err(read_only_blocked());
            }
            // Inside MULTI a SELECT the server would reject at EXEC is
            // refused before it is queued, as the real console does.
            if self.queued.is_some()
                && let [name, index] = argv
                && name.eq_ignore_ascii_case(b"SELECT")
            {
                match parse_db_index(index) {
                    None => {
                        return Err(command_refused("SELECT").with_param("reason", "invalid_index"));
                    }
                    Some(i) if i >= DATABASES => {
                        return Err(NcError::new(codes::DB_UNKNOWN_DATABASE).with_param("db", i));
                    }
                    Some(_) => {}
                }
            }
            match st.drop_console_after {
                Some(0) => {
                    st.drop_console_after = None;
                    drop(st);
                    self.queued = None;
                    self.link.close();
                    return Err(connection_lost());
                }
                Some(n) => st.drop_console_after = Some(n - 1),
                None => {}
            }
            st.slow_console
        };
        if let Some(delay) = delay {
            self.wait(delay).await.inspect_err(|_| self.queued = None)?;
        }
        let Some(name) = argv.first() else {
            return Ok(KvReply::Error("ERR empty command".into()));
        };
        let name = String::from_utf8_lossy(name).to_ascii_uppercase();
        Ok(match (name.as_str(), self.queued.take()) {
            ("MULTI", None) => {
                self.queued = Some(Vec::new());
                self.queued_db = self.db;
                KvReply::Simple("OK".into())
            }
            ("MULTI", Some(q)) => {
                self.queued = Some(q);
                KvReply::Error("ERR MULTI calls can not be nested".into())
            }
            ("EXEC", Some(q)) => KvReply::Array(q.iter().map(|line| self.execute(line)).collect()),
            ("DISCARD", Some(_)) => KvReply::Simple("OK".into()),
            ("EXEC" | "DISCARD", None) => KvReply::Error(format!("ERR {name} without MULTI")),
            (_, Some(mut q)) => {
                if let ("SELECT", [_, index]) = (name.as_str(), argv)
                    && let Some(i) = parse_db_index(index)
                {
                    self.queued_db = i;
                }
                q.push(argv.to_vec());
                self.queued = Some(q);
                KvReply::Simple("QUEUED".into())
            }
            (_, None) => self.execute(argv),
        })
    }

    fn db(&self) -> u32 {
        if self.queued.is_some() {
            self.queued_db
        } else {
            self.db
        }
    }

    fn in_multi(&self) -> bool {
        self.queued.is_some()
    }

    async fn is_alive(&mut self) -> bool {
        !self.link.is_closed()
    }

    fn stopper(&self) -> Arc<dyn QueryCanceller> {
        Arc::new(ConsoleStopper {
            link: Arc::clone(&self.link),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_like_redis() {
        let cases: &[(&[u8], &[u8], bool)] = &[
            (b"*", b"anything", true),
            (b"user:*", b"user:1", true),
            (b"user:*", b"order:1", false),
            (b"h?llo", b"hello", true),
            (b"h?llo", b"hllo", false),
            (b"h[ae]llo", b"hallo", true),
            (b"h[ae]llo", b"hillo", false),
            (b"h[^e]llo", b"hallo", true),
            (b"h[^e]llo", b"hello", false),
            (b"h[a-b]llo", b"hbllo", true),
            (b"h[a-b]llo", b"hcllo", false),
            (b"a\\*b", b"a*b", true),
            (b"a\\*b", b"axb", false),
            (b"\xff*", b"\xff\xfe:\x00k", true),
        ];
        for (pattern, s, want) in cases {
            assert_eq!(glob_match(pattern, s), *want, "{pattern:?} {s:?}");
        }
    }

    #[test]
    fn list_index_counts_from_both_ends() {
        assert_eq!(list_index(3, 0), Some(0));
        assert_eq!(list_index(3, -1), Some(2));
        assert_eq!(list_index(3, 3), None);
        assert_eq!(list_index(3, -4), None);
    }
}
