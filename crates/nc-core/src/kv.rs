//! Key-value paradigm contract (Redis, spec §6.1, §15 Phase 2): the types the
//! key browser, value viewers and console exchange with a driver, and the
//! [`KeyValueConnection`] / [`KvConsole`] traits a key-value driver implements.
//!
//! Keys, fields, members and values are binary-safe end to end: they are
//! [`KvBytes`] in Rust and cross IPC as [`IpcBytes`] (text when valid UTF-8,
//! base64 otherwise). Large items reach the UI as previews carrying their full
//! length ([`KvItem::from_prefix`]).

use crate::error::{NcError, NcResult};
use crate::exec::QueryCanceller;
use crate::sql::{DangerReason, StatementKind};
use crate::value::{BYTES_PREVIEW_LIMIT, IpcBytes, TEXT_PREVIEW_LIMIT};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::sync::Arc;

pub mod cmdline;
pub mod commands;

pub use cmdline::parse_command_line;
pub use commands::{
    Classified, classify_command, command_refused, kind_from_flags, parse_db_index,
};

/// A text item longer than this (in bytes) reaches the UI as a preview.
pub const KV_TEXT_PREVIEW: usize = TEXT_PREVIEW_LIMIT;
/// A binary item longer than this (in bytes) reaches the UI as a preview.
pub const KV_BYTES_PREVIEW: usize = BYTES_PREVIEW_LIMIT;
/// Largest string value loaded in full (`ValueRequest::String { full: true }`).
pub const KV_FULL_VALUE_MAX: usize = 64 * 1024 * 1024;
/// Keys one key-browser scan returns by default.
pub const DEFAULT_SCAN_LIMIT: u32 = 1000;
/// Most keys one key-browser scan may ask for.
pub const MAX_SCAN_LIMIT: u32 = 10_000;
/// `COUNT` hint of each `SCAN` call.
pub const SCAN_COUNT: u32 = 1000;
/// Most `SCAN` calls one key-browser scan makes before handing back a cursor.
pub const MAX_SCAN_CALLS: u32 = 100;
/// Most elements of a console reply shown; the rest become
/// [`KvReply::Omitted`].
pub const CONSOLE_MAX_ELEMENTS: usize = 10_000;
/// Separator the key tree splits keys on unless the connection sets another.
pub const DEFAULT_KEY_SEPARATOR: &str = ":";

/// Longest argument rendered by [`KvOp::preview`], in characters, quotes
/// included.
const PREVIEW_ARG_MAX: usize = 200;

/// Exact bytes of a key, field, member or value. Crosses IPC as
/// [`IpcBytes`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(into = "IpcBytes", try_from = "IpcBytes")]
pub struct KvBytes(pub Vec<u8>);

impl From<KvBytes> for IpcBytes {
    fn from(b: KvBytes) -> IpcBytes {
        IpcBytes::from_bytes(&b.0)
    }
}

impl TryFrom<IpcBytes> for KvBytes {
    type Error = NcError;

    fn try_from(b: IpcBytes) -> NcResult<KvBytes> {
        b.to_bytes().map(KvBytes)
    }
}

/// On the TypeScript side a `KvBytes` is an `IpcBytes`.
#[cfg(feature = "specta")]
impl specta::Type for KvBytes {
    fn definition(types: &mut specta::Types) -> specta::datatype::DataType {
        <IpcBytes as specta::Type>::definition(types)
    }
}

/// The type of a key (`TYPE`). Module types keep their own name in `Other`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum KeyType {
    String,
    Hash,
    List,
    Set,
    #[serde(rename = "zset")]
    ZSet,
    Stream,
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum KvMode {
    Standalone,
    Cluster,
}

/// One server of the deployment (a cluster lists every node).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct KvNode {
    pub id: String,
    /// `host:port`.
    pub addr: String,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct KvDatabase {
    pub index: u32,
    pub keys: u64,
}

/// What the key browser shows before any key is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct KvOverview {
    pub mode: KvMode,
    pub nodes: Vec<KvNode>,
    pub databases: Vec<KvDatabase>,
    /// Key tree separator ([`DEFAULT_KEY_SEPARATOR`] unless configured).
    pub separator: String,
}

/// One key-browser scan (`SCAN` only, never `KEYS`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ScanRequest {
    pub db: u32,
    /// `None` starts a new scan; otherwise the cursor of the previous page.
    pub cursor: Option<String>,
    /// `MATCH` glob pattern.
    pub pattern: Option<KvBytes>,
    /// `TYPE` filter.
    pub key_type: Option<KeyType>,
    /// Keys wanted (at most [`MAX_SCAN_LIMIT`]).
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ScanPage {
    pub keys: Vec<KeyEntry>,
    /// Where the next page starts; `None` when the scan is finished.
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct KeyEntry {
    pub key: KvBytes,
    pub key_type: KeyType,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct KeyInfo {
    pub key: KvBytes,
    pub key_type: KeyType,
    /// Remaining time to live; `None` when the key does not expire.
    pub ttl_ms: Option<i64>,
    /// Bytes of a string, else the number of fields, elements, members or
    /// entries.
    pub length: u64,
    pub encoding: Option<String>,
    pub memory_bytes: Option<u64>,
}

/// One item of a value (a string, a field, an element, a member...), maybe
/// cut to a preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct KvItem {
    pub bytes: KvBytes,
    /// Full length in bytes; more than `bytes` holds when this is a preview.
    pub len: u64,
}

impl KvItem {
    /// The one preview rule (spec §7.1). `prefix` is the start of an item
    /// whose full length is `len` (the whole item when they match). A prefix
    /// that is UTF-8 text keeps up to [`KV_TEXT_PREVIEW`] bytes, cut at a
    /// character boundary; when the prefix is shorter than the item, its last
    /// character may be cut and still counts as text. Anything else keeps
    /// [`KV_BYTES_PREVIEW`] bytes.
    pub fn from_prefix(mut prefix: Vec<u8>, len: u64) -> KvItem {
        let partial = (prefix.len() as u64) < len;
        let text_len = match std::str::from_utf8(&prefix) {
            Ok(_) => Some(prefix.len()),
            // An incomplete character at the very end of a partial prefix.
            Err(e) if partial && e.error_len().is_none() => Some(e.valid_up_to()),
            Err(_) => None,
        };
        let keep = match text_len {
            Some(n) => {
                let mut end = n.min(KV_TEXT_PREVIEW);
                // Back up to a character start (continuation bytes are 10xxxxxx).
                while end < n && end > 0 && (prefix[end] & 0xc0) == 0x80 {
                    end -= 1;
                }
                end
            }
            None => prefix.len().min(KV_BYTES_PREVIEW),
        };
        prefix.truncate(keep);
        KvItem {
            bytes: KvBytes(prefix),
            len,
        }
    }
}

/// A sorted-set member; `score` is the server's text (`inf`, `1.5`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ZItem {
    pub member: KvItem,
    pub score: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct StreamEntry {
    pub id: String,
    pub fields: Vec<(KvItem, KvItem)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct StreamGroup {
    pub name: String,
    pub consumers: u64,
    pub pending: u64,
    pub last_delivered_id: String,
}

/// Which window of a value to read. Collections are always read in windows
/// (`HSCAN`, `SSCAN`, `LRANGE`, `ZRANGE`, `XRANGE` with a count), never whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum ValueRequest {
    /// `full`: the whole value (up to [`KV_FULL_VALUE_MAX`]) instead of a
    /// preview.
    String {
        full: bool,
    },
    /// One field's value: a preview, or with `full` the whole value (up to
    /// [`KV_FULL_VALUE_MAX`]).
    HashField {
        field: KvBytes,
        full: bool,
    },
    Hash {
        cursor: Option<String>,
        count: u32,
        pattern: Option<KvBytes>,
    },
    List {
        start: i64,
        count: u32,
    },
    Set {
        cursor: Option<String>,
        count: u32,
        pattern: Option<KvBytes>,
    },
    #[serde(rename = "zset")]
    ZSet {
        start: u64,
        count: u32,
        rev: bool,
    },
    Stream {
        /// First entry id (the newest end when `rev`); `None` starts at the
        /// oldest (newest when `rev`) entry.
        from: Option<String>,
        count: u32,
        rev: bool,
    },
}

/// The window [`ValueRequest`] asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum ValuePage {
    String {
        value: KvItem,
    },
    Field {
        value: KvItem,
    },
    Hash {
        entries: Vec<(KvItem, KvItem)>,
        cursor: Option<String>,
    },
    List {
        start: i64,
        items: Vec<KvItem>,
        total: u64,
    },
    Set {
        members: Vec<KvItem>,
        cursor: Option<String>,
    },
    #[serde(rename = "zset")]
    ZSet {
        start: u64,
        items: Vec<ZItem>,
        total: u64,
    },
    Stream {
        entries: Vec<StreamEntry>,
        /// Id of the entry after this window, if any.
        next: Option<String>,
        total: u64,
        groups: Vec<StreamGroup>,
    },
}

/// The value of a key created from the browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum NewKeyValue {
    String(KvBytes),
    Hash(Vec<(KvBytes, KvBytes)>),
    List(Vec<KvBytes>),
    Set(Vec<KvBytes>),
    /// Members with their scores as typed.
    #[serde(rename = "zset")]
    ZSet(Vec<(KvBytes, String)>),
    /// Fields of the first entry (id `*`).
    Stream(Vec<(KvBytes, KvBytes)>),
}

/// One edit made from the key browser or a value viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum KvOp {
    SetString {
        key: KvBytes,
        value: KvBytes,
        keep_ttl: bool,
    },
    HashSet {
        key: KvBytes,
        field: KvBytes,
        value: KvBytes,
    },
    HashDel {
        key: KvBytes,
        fields: Vec<KvBytes>,
    },
    /// Replaces the element at `index` if it still is `expected`.
    ListSet {
        key: KvBytes,
        index: i64,
        expected: KvBytes,
        value: KvBytes,
    },
    ListPush {
        key: KvBytes,
        values: Vec<KvBytes>,
        head: bool,
    },
    /// Removes the element at `index` if it still is `expected`.
    ListRemoveAt {
        key: KvBytes,
        index: i64,
        expected: KvBytes,
    },
    SetAdd {
        key: KvBytes,
        members: Vec<KvBytes>,
    },
    SetRem {
        key: KvBytes,
        members: Vec<KvBytes>,
    },
    SetReplace {
        key: KvBytes,
        old: KvBytes,
        new: KvBytes,
    },
    #[serde(rename = "zadd")]
    ZAdd {
        key: KvBytes,
        member: KvBytes,
        score: String,
    },
    #[serde(rename = "zrem")]
    ZRem {
        key: KvBytes,
        members: Vec<KvBytes>,
    },
    #[serde(rename = "zreplace")]
    ZReplace {
        key: KvBytes,
        old: KvBytes,
        new: KvBytes,
        score: String,
    },
    /// `id: None` lets the server pick (`*`).
    StreamAdd {
        key: KvBytes,
        id: Option<String>,
        fields: Vec<(KvBytes, KvBytes)>,
    },
    StreamDel {
        key: KvBytes,
        ids: Vec<String>,
    },
    Expire {
        key: KvBytes,
        ttl_ms: u64,
    },
    Persist {
        key: KvBytes,
    },
    /// Never overwrites an existing `new_key`.
    Rename {
        key: KvBytes,
        new_key: KvBytes,
    },
    Delete {
        keys: Vec<KvBytes>,
    },
    /// Fails when `key` already exists.
    Create {
        key: KvBytes,
        value: NewKeyValue,
        ttl_ms: Option<u64>,
    },
}

impl KvOp {
    /// How the safety gate treats this edit: deleting keys is dangerous (so
    /// it is confirmed in every environment), everything else is a write.
    pub fn kind(&self) -> StatementKind {
        match self {
            KvOp::Delete { keys } => StatementKind::Dangerous(DangerReason::DeleteKeys {
                count: keys.len() as u64,
            }),
            _ => StatementKind::Write,
        }
    }

    /// The commands this edit amounts to, in redis-cli syntax, one per line:
    /// user data quoted as redis-cli does (see [`quote`]), each argument cut
    /// at 200 characters. Shown by the confirmation dialog.
    pub fn preview(&self) -> String {
        let lines: Vec<Vec<String>> = match self {
            KvOp::SetString {
                key,
                value,
                keep_ttl,
            } => {
                let mut line = cmd("SET", &[key, value]);
                if *keep_ttl {
                    line.push("KEEPTTL".into());
                }
                vec![line]
            }
            KvOp::HashSet { key, field, value } => vec![cmd("HSET", &[key, field, value])],
            KvOp::HashDel { key, fields } => vec![cmd_many("HDEL", key, fields)],
            KvOp::ListSet {
                key, index, value, ..
            } => vec![vec![
                "LSET".into(),
                quote(&key.0),
                index.to_string(),
                quote(&value.0),
            ]],
            KvOp::ListPush { key, values, head } => {
                vec![cmd_many(if *head { "LPUSH" } else { "RPUSH" }, key, values)]
            }
            // Redis has no remove-by-index: the element is marked, then removed.
            KvOp::ListRemoveAt { key, index, .. } => vec![
                vec![
                    "LSET".into(),
                    quote(&key.0),
                    index.to_string(),
                    "<sentinel>".into(),
                ],
                vec![
                    "LREM".into(),
                    quote(&key.0),
                    "1".into(),
                    "<sentinel>".into(),
                ],
            ],
            KvOp::SetAdd { key, members } => vec![cmd_many("SADD", key, members)],
            KvOp::SetRem { key, members } => vec![cmd_many("SREM", key, members)],
            KvOp::SetReplace { key, old, new } => {
                vec![cmd("SREM", &[key, old]), cmd("SADD", &[key, new])]
            }
            KvOp::ZAdd { key, member, score } => vec![zadd(key, [(member, score)])],
            KvOp::ZRem { key, members } => vec![cmd_many("ZREM", key, members)],
            KvOp::ZReplace {
                key,
                old,
                new,
                score,
            } => vec![cmd("ZREM", &[key, old]), zadd(key, [(new, score)])],
            KvOp::StreamAdd { key, id, fields } => vec![xadd(key, id.as_deref(), fields)],
            KvOp::StreamDel { key, ids } => {
                let mut line = vec!["XDEL".to_owned(), quote(&key.0)];
                line.extend(ids.iter().map(|id| quote(id.as_bytes())));
                vec![line]
            }
            KvOp::Expire { key, ttl_ms } => {
                vec![vec!["PEXPIRE".into(), quote(&key.0), ttl_ms.to_string()]]
            }
            KvOp::Persist { key } => vec![cmd("PERSIST", &[key])],
            KvOp::Rename { key, new_key } => vec![cmd("RENAMENX", &[key, new_key])],
            KvOp::Delete { keys } => {
                let mut line = vec!["UNLINK".to_owned()];
                line.extend(keys.iter().map(|k| quote(&k.0)));
                vec![line]
            }
            KvOp::Create { key, value, ttl_ms } => create_lines(key, value, *ttl_ms),
        };
        lines
            .into_iter()
            .map(|line| line.join(" "))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn cmd(name: &str, args: &[&KvBytes]) -> Vec<String> {
    let mut line = vec![name.to_owned()];
    line.extend(args.iter().map(|a| quote(&a.0)));
    line
}

fn cmd_many(name: &str, key: &KvBytes, rest: &[KvBytes]) -> Vec<String> {
    let mut line = vec![name.to_owned(), quote(&key.0)];
    line.extend(rest.iter().map(|a| quote(&a.0)));
    line
}

fn zadd<'a>(
    key: &KvBytes,
    members: impl IntoIterator<Item = (&'a KvBytes, &'a String)>,
) -> Vec<String> {
    let mut line = vec!["ZADD".to_owned(), quote(&key.0)];
    for (member, score) in members {
        line.push(quote(score.as_bytes()));
        line.push(quote(&member.0));
    }
    line
}

fn xadd(key: &KvBytes, id: Option<&str>, fields: &[(KvBytes, KvBytes)]) -> Vec<String> {
    let mut line = vec![
        "XADD".to_owned(),
        quote(&key.0),
        id.map_or_else(|| "*".to_owned(), |id| quote(id.as_bytes())),
    ];
    for (f, v) in fields {
        line.push(quote(&f.0));
        line.push(quote(&v.0));
    }
    line
}

/// What creating a key amounts to. The driver also checks that the key is
/// new and writes atomically; the preview shows the plain commands.
fn create_lines(key: &KvBytes, value: &NewKeyValue, ttl_ms: Option<u64>) -> Vec<Vec<String>> {
    let mut lines = match value {
        NewKeyValue::String(v) => {
            let mut line = cmd("SET", &[key, v]);
            line.push("NX".into());
            if let Some(ttl) = ttl_ms {
                line.extend(["PX".to_owned(), ttl.to_string()]);
            }
            return vec![line];
        }
        NewKeyValue::Hash(pairs) => {
            let mut line = vec!["HSET".to_owned(), quote(&key.0)];
            for (f, v) in pairs {
                line.push(quote(&f.0));
                line.push(quote(&v.0));
            }
            vec![line]
        }
        NewKeyValue::List(items) => vec![cmd_many("RPUSH", key, items)],
        NewKeyValue::Set(members) => vec![cmd_many("SADD", key, members)],
        NewKeyValue::ZSet(members) => vec![zadd(key, members.iter().map(|(m, s)| (m, s)))],
        NewKeyValue::Stream(fields) => vec![xadd(key, None, fields)],
    };
    if let Some(ttl) = ttl_ms {
        lines.push(vec!["PEXPIRE".into(), quote(&key.0), ttl.to_string()]);
    }
    lines
}

/// `bytes` as a redis-cli double-quoted argument: `\\`, `\"`, `\n`, `\r`,
/// `\t`, `\a`, `\b`; other hidden characters ([`is_hidden`]) and bytes that
/// are not UTF-8 as `\xHH`; printable text as is. Cut with `…` so the whole argument stays
/// within [`PREVIEW_ARG_MAX`] characters, never inside an escape.
fn quote(bytes: &[u8]) -> String {
    // Room for the closing quote and the `…`.
    let budget = PREVIEW_ARG_MAX - 2;
    let mut out = String::from("\"");
    let mut chars = 1;
    let mut piece = String::new();
    let mut push = |piece: &str, out: &mut String| {
        let n = piece.chars().count();
        if chars + n > budget {
            return false;
        }
        out.push_str(piece);
        chars += n;
        true
    };
    'chunks: for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            piece.clear();
            escape_char(c, &mut piece);
            if !push(&piece, &mut out) {
                out.push('…');
                break 'chunks;
            }
        }
        for b in chunk.invalid() {
            if !push(&format!("\\x{b:02x}"), &mut out) {
                out.push('…');
                break 'chunks;
            }
        }
    }
    out.push('"');
    out
}

fn escape_char(c: char, out: &mut String) {
    match c {
        '\\' => out.push_str("\\\\"),
        '"' => out.push_str("\\\""),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{7}' => out.push_str("\\a"),
        '\u{8}' => out.push_str("\\b"),
        c if is_hidden(c) => {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                let _ = write!(out, "\\x{b:02x}");
            }
        }
        c => out.push(c),
    }
}

/// A character that would not show (or would reorder the text around it) in
/// a confirmation: control (Cc), format (Cf, e.g. bidi overrides, zero-width
/// space), line and paragraph separators (Zl, Zp). The same set as the UI's
/// `bytes.ts` `HIDDEN`.
fn is_hidden(c: char) -> bool {
    use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
    matches!(
        c.general_category(),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
    )
}

/// A Redis reply, as the console shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum KvReply {
    Nil,
    Int(i64),
    Simple(String),
    Bulk(KvItem),
    Double(String),
    Bool(bool),
    Error(String),
    Array(Vec<KvReply>),
    Map(Vec<(KvReply, KvReply)>),
    Set(Vec<KvReply>),
    /// Elements left out past [`CONSOLE_MAX_ELEMENTS`].
    Omitted {
        count: u64,
    },
}

/// One `INFO` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct InfoSection {
    pub name: String,
    pub entries: Vec<(String, String)>,
}

/// One `CLIENT LIST` line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ClientEntry {
    pub fields: Vec<(String, String)>,
}

/// One `SLOWLOG GET` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SlowlogEntry {
    pub id: u64,
    /// Unix seconds.
    pub timestamp: i64,
    pub duration_us: u64,
    pub args: Vec<String>,
    pub client: Option<String>,
    pub client_name: Option<String>,
}

/// A console's own server connection. Only `Send`: the app owns each console
/// exclusively (behind a mutex) and stops it through [`KvConsole::stopper`].
#[async_trait]
pub trait KvConsole: Send {
    /// Runs one command line. A lost connection fails with
    /// `session.connection_lost`, never reconnecting or re-running; the
    /// console is dead afterwards.
    async fn run(&mut self, argv: &[Vec<u8>]) -> NcResult<KvReply>;
    /// The database commands run in (follows `SELECT`).
    fn db(&self) -> u32;
    /// Whether a `MULTI` is open.
    fn in_multi(&self) -> bool;
    /// Whether the connection still works. Never reconnects.
    async fn is_alive(&mut self) -> bool;
    /// Taken once when the console opens and kept outside the console's
    /// mutex. Cancelling it closes the console's own connection, so a running
    /// [`KvConsole::run`] (for example `BLPOP k 0`) ends with
    /// `session.connection_lost` and the console is dead.
    fn stopper(&self) -> Arc<dyn QueryCanceller>;
}

/// The API of a key-value driver's connection
/// ([`crate::Connection::as_key_value`]).
#[async_trait]
pub trait KeyValueConnection: Send + Sync {
    async fn overview(&self) -> NcResult<KvOverview>;
    /// One page of keys (`SCAN` only, never `KEYS`).
    async fn scan(&self, req: &ScanRequest) -> NcResult<ScanPage>;
    /// `Ok(None)` when the key does not exist.
    async fn key_info(&self, db: u32, key: &[u8]) -> NcResult<Option<KeyInfo>>;
    async fn read_value(&self, db: u32, key: &[u8], req: &ValueRequest) -> NcResult<ValuePage>;
    /// Applies one edit. Refused with `safety.read_only_blocked` on a
    /// read-only connection.
    async fn apply(&self, db: u32, op: &KvOp) -> NcResult<KvReply>;
    /// How the safety gate treats a console command run in database `db` (a
    /// console passes [`KvConsole::db`], so `FlushDb { db }` reflects a
    /// `SELECT`). Fails only with `redis.parse_error` /
    /// `redis.command_refused`.
    async fn classify(&self, db: u32, argv: &[Vec<u8>]) -> NcResult<StatementKind>;
    async fn open_console(&self, db: u32) -> NcResult<Box<dyn KvConsole>>;
    /// `INFO` of `node` (`None`: the default node).
    async fn info(&self, node: Option<&str>) -> NcResult<Vec<InfoSection>>;
    async fn client_list(&self, node: Option<&str>) -> NcResult<Vec<ClientEntry>>;
    async fn slowlog(&self, node: Option<&str>, count: u32) -> NcResult<Vec<SlowlogEntry>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::DangerReason;

    fn b(s: &[u8]) -> KvBytes {
        KvBytes(s.to_vec())
    }

    #[test]
    fn kv_bytes_serializes_as_ipc_bytes() {
        let key = b(b"\xff\xfe:\x00k");
        let json = serde_json::to_value(&key).unwrap();
        assert_eq!(json, serde_json::json!({"t": "base64", "v": "//46AGs="}));
        assert_eq!(serde_json::from_value::<KvBytes>(json).unwrap(), key);
        let text = serde_json::to_value(b(b"user:1")).unwrap();
        assert_eq!(text, serde_json::json!({"t": "utf8", "v": "user:1"}));
        assert_eq!(
            serde_json::from_value::<KvBytes>(text).unwrap(),
            b(b"user:1")
        );
        let bad = serde_json::from_value::<KvBytes>(serde_json::json!({"t": "base64", "v": "!!"}));
        assert!(bad.unwrap_err().to_string().contains("ipc.invalid_bytes"));
    }

    #[test]
    fn kv_op_kind_and_preview() {
        let del = KvOp::Delete {
            keys: vec![KvBytes(b"a".into()), KvBytes(b"\xff".into())],
        };
        assert_eq!(
            del.kind(),
            StatementKind::Dangerous(DangerReason::DeleteKeys { count: 2 })
        );
        assert_eq!(del.preview(), r#"UNLINK "a" "\xff""#);
    }

    #[test]
    fn kv_op_every_other_op_is_a_write_with_redis_cli_preview() {
        let k = || b(b"k");
        let cases: Vec<(KvOp, &str)> = vec![
            (
                KvOp::SetString {
                    key: k(),
                    value: b(b"v \"q\"\n\x00"),
                    keep_ttl: false,
                },
                r#"SET "k" "v \"q\"\n\x00""#,
            ),
            (
                KvOp::SetString {
                    key: k(),
                    value: b(b"v"),
                    keep_ttl: true,
                },
                r#"SET "k" "v" KEEPTTL"#,
            ),
            (
                KvOp::HashSet {
                    key: k(),
                    field: b(b"f"),
                    value: b(b"v"),
                },
                r#"HSET "k" "f" "v""#,
            ),
            (
                KvOp::HashDel {
                    key: k(),
                    fields: vec![b(b"a"), b(b"b")],
                },
                r#"HDEL "k" "a" "b""#,
            ),
            (
                KvOp::ListSet {
                    key: k(),
                    index: -1,
                    expected: b(b"old"),
                    value: b(b"new"),
                },
                r#"LSET "k" -1 "new""#,
            ),
            (
                KvOp::ListPush {
                    key: k(),
                    values: vec![b(b"a")],
                    head: true,
                },
                r#"LPUSH "k" "a""#,
            ),
            (
                KvOp::ListPush {
                    key: k(),
                    values: vec![b(b"a"), b(b"b")],
                    head: false,
                },
                r#"RPUSH "k" "a" "b""#,
            ),
            (
                KvOp::ListRemoveAt {
                    key: k(),
                    index: 3,
                    expected: b(b"x"),
                },
                "LSET \"k\" 3 <sentinel>\nLREM \"k\" 1 <sentinel>",
            ),
            (
                KvOp::SetAdd {
                    key: k(),
                    members: vec![b(b"m")],
                },
                r#"SADD "k" "m""#,
            ),
            (
                KvOp::SetRem {
                    key: k(),
                    members: vec![b(b"m")],
                },
                r#"SREM "k" "m""#,
            ),
            (
                KvOp::SetReplace {
                    key: k(),
                    old: b(b"a"),
                    new: b(b"b"),
                },
                "SREM \"k\" \"a\"\nSADD \"k\" \"b\"",
            ),
            (
                KvOp::ZAdd {
                    key: k(),
                    member: b(b"m"),
                    score: "1.5".into(),
                },
                r#"ZADD "k" "1.5" "m""#,
            ),
            (
                KvOp::ZRem {
                    key: k(),
                    members: vec![b(b"m")],
                },
                r#"ZREM "k" "m""#,
            ),
            (
                KvOp::ZReplace {
                    key: k(),
                    old: b(b"a"),
                    new: b(b"b"),
                    score: "2".into(),
                },
                "ZREM \"k\" \"a\"\nZADD \"k\" \"2\" \"b\"",
            ),
            (
                KvOp::StreamAdd {
                    key: k(),
                    id: None,
                    fields: vec![(b(b"f"), b(b"v"))],
                },
                r#"XADD "k" * "f" "v""#,
            ),
            (
                KvOp::StreamAdd {
                    key: k(),
                    id: Some("5-1".into()),
                    fields: vec![(b(b"f"), b(b"v"))],
                },
                r#"XADD "k" "5-1" "f" "v""#,
            ),
            (
                KvOp::StreamDel {
                    key: k(),
                    ids: vec!["1-0".into(), "2-0".into()],
                },
                r#"XDEL "k" "1-0" "2-0""#,
            ),
            (
                KvOp::Expire {
                    key: k(),
                    ttl_ms: 1500,
                },
                r#"PEXPIRE "k" 1500"#,
            ),
            (KvOp::Persist { key: k() }, r#"PERSIST "k""#),
            (
                KvOp::Rename {
                    key: k(),
                    new_key: b(b"\xffnew"),
                },
                r#"RENAMENX "k" "\xffnew""#,
            ),
            (
                KvOp::Create {
                    key: k(),
                    value: NewKeyValue::String(b(b"v")),
                    ttl_ms: Some(10),
                },
                r#"SET "k" "v" NX PX 10"#,
            ),
            (
                KvOp::Create {
                    key: k(),
                    value: NewKeyValue::String(b(b"v")),
                    ttl_ms: None,
                },
                r#"SET "k" "v" NX"#,
            ),
            (
                KvOp::Create {
                    key: k(),
                    value: NewKeyValue::Hash(vec![(b(b"f"), b(b"v"))]),
                    ttl_ms: Some(10),
                },
                "HSET \"k\" \"f\" \"v\"\nPEXPIRE \"k\" 10",
            ),
            (
                KvOp::Create {
                    key: k(),
                    value: NewKeyValue::List(vec![b(b"a")]),
                    ttl_ms: None,
                },
                r#"RPUSH "k" "a""#,
            ),
            (
                KvOp::Create {
                    key: k(),
                    value: NewKeyValue::Set(vec![b(b"a")]),
                    ttl_ms: None,
                },
                r#"SADD "k" "a""#,
            ),
            (
                KvOp::Create {
                    key: k(),
                    value: NewKeyValue::ZSet(vec![(b(b"a"), "1".into())]),
                    ttl_ms: None,
                },
                r#"ZADD "k" "1" "a""#,
            ),
            (
                KvOp::Create {
                    key: k(),
                    value: NewKeyValue::Stream(vec![(b(b"f"), b(b"v"))]),
                    ttl_ms: None,
                },
                r#"XADD "k" * "f" "v""#,
            ),
        ];
        for (op, preview) in cases {
            assert_eq!(op.kind(), StatementKind::Write, "{op:?}");
            assert_eq!(op.preview(), preview, "{op:?}");
        }
    }

    #[test]
    fn kv_op_preview_keeps_text_readable_and_cuts_each_argument() {
        let op = KvOp::SetString {
            key: b("clé:\t\x07\x08\r\\".as_bytes()),
            value: b(&[b'x'; 500]),
            keep_ttl: false,
        };
        let preview = op.preview();
        assert!(
            preview.starts_with(r#"SET "clé:\t\a\b\r\\" "xxx"#),
            "{preview}"
        );
        let value = preview.split(' ').nth(2).unwrap();
        assert_eq!(value.chars().count(), 200);
        assert!(value.ends_with("…\""), "{value}");
        // An escape is never split by the cut.
        let op = KvOp::Persist {
            key: b(&[0xff; 300]),
        };
        let key = op.preview().split_once(' ').unwrap().1.to_owned();
        assert!(key.chars().count() <= 200);
        assert!(key.ends_with("\\xff…\""), "{key}");
    }

    #[test]
    fn kv_op_preview_escapes_bidi_and_invisible_characters() {
        // Cf (bidi overrides, zero-width, BOM, soft hyphen), Zl and Zp are
        // escaped like control characters, as the UI's bytes.ts shows them.
        let op = KvOp::Delete {
            keys: vec![b(
                "a\u{202e}b\u{200b}c\u{feff}\u{ad}\u{2028}\u{2029}é".as_bytes()
            )],
        };
        assert_eq!(
            op.preview(),
            r#"UNLINK "a\xe2\x80\xaeb\xe2\x80\x8bc\xef\xbb\xbf\xc2\xad\xe2\x80\xa8\xe2\x80\xa9é""#
        );
    }

    #[test]
    fn kv_item_preview_caps_text_64k_binary_1k() {
        let text = KvItem::from_prefix(vec![b'a'; 70_000], 70_000);
        assert_eq!(text.bytes.0.len(), KV_TEXT_PREVIEW);
        assert_eq!(text.len, 70_000);

        let binary = KvItem::from_prefix(vec![0xff; 2_048], 5_000);
        assert_eq!(binary.bytes.0.len(), KV_BYTES_PREVIEW);
        assert_eq!(binary.len, 5_000);

        // A prefix of a longer value may end inside a character: still text,
        // cut before that character.
        let mut cut = "é".repeat(10).into_bytes();
        cut.push(0xc3);
        let item = KvItem::from_prefix(cut, 1_000);
        assert_eq!(item.bytes.0, "é".repeat(10).into_bytes());
        assert_eq!(item.len, 1_000);

        // The whole value ending inside a character is not text.
        let mut whole = vec![b'a'; 2_000];
        whole.push(0xc3);
        let item = KvItem::from_prefix(whole, 2_001);
        assert_eq!(item.bytes.0.len(), KV_BYTES_PREVIEW);

        // Text over the cap is cut at a character boundary.
        let item = KvItem::from_prefix("€".repeat(30_000).into_bytes(), 90_000);
        assert!(item.bytes.0.len() <= KV_TEXT_PREVIEW);
        assert!(item.bytes.0.len() > KV_TEXT_PREVIEW - 3);
        assert!(std::str::from_utf8(&item.bytes.0).is_ok());

        // Small values are kept whole.
        let small = KvItem::from_prefix(b"\x00\x01".to_vec(), 2);
        assert_eq!(
            small,
            KvItem {
                bytes: b(b"\x00\x01"),
                len: 2
            }
        );
    }

    #[test]
    fn kv_constants() {
        assert_eq!(KV_TEXT_PREVIEW, 65_536);
        assert_eq!(KV_BYTES_PREVIEW, 1_024);
        assert_eq!(KV_FULL_VALUE_MAX, 64 * 1024 * 1024);
        assert_eq!((DEFAULT_SCAN_LIMIT, MAX_SCAN_LIMIT), (1000, 10_000));
        assert_eq!((SCAN_COUNT, MAX_SCAN_CALLS), (1000, 100));
        assert_eq!(CONSOLE_MAX_ELEMENTS, 10_000);
        assert_eq!(DEFAULT_KEY_SEPARATOR, ":");
    }

    #[test]
    fn kv_types_serialize_tagged() {
        assert_eq!(
            serde_json::to_value(KeyType::ZSet).unwrap(),
            serde_json::json!({"t": "zset"})
        );
        assert_eq!(
            serde_json::to_value(KeyType::Other("ReJSON-RL".into())).unwrap(),
            serde_json::json!({"t": "other", "v": "ReJSON-RL"})
        );
        assert_eq!(serde_json::to_value(KvMode::Cluster).unwrap(), "cluster");
        let op = KvOp::Expire {
            key: b(b"k"),
            ttl_ms: 5,
        };
        let json = serde_json::to_value(&op).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"t": "expire", "v": {"key": {"t": "utf8", "v": "k"}, "ttl_ms": 5}})
        );
        assert_eq!(serde_json::from_value::<KvOp>(json).unwrap(), op);
        let page = ValuePage::Hash {
            entries: vec![(
                KvItem::from_prefix(b"f".to_vec(), 1),
                KvItem::from_prefix(b"\xff".to_vec(), 1),
            )],
            cursor: None,
        };
        let back: ValuePage = serde_json::from_value(serde_json::to_value(&page).unwrap()).unwrap();
        assert_eq!(back, page);
        let reply = KvReply::Array(vec![KvReply::Nil, KvReply::Omitted { count: 3 }]);
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({"t": "array", "v": [{"t": "nil"}, {"t": "omitted", "v": {"count": 3}}]})
        );
    }

    /// Compile-time check that the key-value traits are usable as trait objects.
    #[allow(dead_code)]
    struct ObjectSafe {
        conn: Box<dyn KeyValueConnection>,
        console: Box<dyn KvConsole>,
    }
}
