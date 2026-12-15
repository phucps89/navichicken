//! Key browsing and value reads (spec §15): keys are listed with `SCAN` only
//! (never `KEYS`), in bounded batches; collections are read in windows
//! (`HSCAN`, `SSCAN`, `LRANGE`, `ZRANGE`, `XRANGE` with a count), never
//! whole; every item reaches the UI through [`KvItem::from_prefix`] with its
//! full length. Every command here is a read, sent through
//! [`RedisConnection`]'s command path (a lost connection re-sends reads).

use std::collections::{BTreeMap, HashMap, HashSet};

use nc_core::kv::{
    KV_BYTES_PREVIEW, KV_FULL_VALUE_MAX, KV_TEXT_PREVIEW, KeyEntry, KeyInfo, KeyType, KvBytes,
    KvDatabase, KvItem, KvMode, KvNode, KvOverview, MAX_SCAN_CALLS, MAX_SCAN_LIMIT, SCAN_COUNT,
    ScanPage, ScanRequest, StreamEntry, StreamGroup, ValuePage, ValueRequest, ZItem,
};
use nc_core::{NcError, NcResult, codes};
use redis::Value;
use redis::cluster_routing::{RoutingInfo, SingleNodeRoutingInfo};

use crate::RedisMode;
use crate::connect::{RedisConnection, cluster_db, convert};

/// Items in a hash or set window when the request asks for 0.
const DEFAULT_WINDOW: u32 = 100;
/// Databases shown when `CONFIG GET databases` is denied (Redis's default).
const DEFAULT_DATABASES: u32 = 16;

fn cmd(name: &str, key: &[u8]) -> redis::Cmd {
    let mut c = redis::cmd(name);
    c.arg(key);
    c
}

fn invalid_cursor() -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("prefix", "ERR")
        .with_detail("ERR invalid cursor")
}

/// A reply of another shape than the command returns.
fn unexpected(what: &str) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("prefix", "type error")
        .with_detail(format!("unexpected reply to {what}"))
}

fn is_denied(e: &NcError) -> bool {
    // NOPERM (ACL), or any other error reply (a renamed or disabled command).
    e.code == codes::REDIS_NOPERM || e.code == codes::DB_SERVER_ERROR
}

/// `None` when the server refused the command (ACL, renamed command);
/// connection errors still fail.
fn unless_denied<T>(res: NcResult<T>) -> NcResult<Option<T>> {
    match res {
        Ok(v) => Ok(Some(v)),
        Err(e) if is_denied(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

fn key_type(name: &str) -> KeyType {
    match name {
        "string" => KeyType::String,
        "hash" => KeyType::Hash,
        "list" => KeyType::List,
        "set" => KeyType::Set,
        "zset" => KeyType::ZSet,
        "stream" => KeyType::Stream,
        other => KeyType::Other(other.to_owned()),
    }
}

fn type_name(t: &KeyType) -> &str {
    match t {
        KeyType::String => "string",
        KeyType::Hash => "hash",
        KeyType::List => "list",
        KeyType::Set => "set",
        KeyType::ZSet => "zset",
        KeyType::Stream => "stream",
        KeyType::Other(name) => name,
    }
}

/// A whole item as the UI gets it: cut to a preview when long.
fn item(bytes: Vec<u8>) -> KvItem {
    let len = bytes.len() as u64;
    KvItem::from_prefix(bytes, len)
}

// ---------------------------------------------------------------- overview

pub(crate) async fn overview(conn: &RedisConnection) -> NcResult<KvOverview> {
    let separator = conn.key_separator().to_owned();
    match conn.mode() {
        RedisMode::Standalone => {
            let mut config = redis::cmd("CONFIG");
            config.arg("GET").arg("databases");
            let count = unless_denied(conn.query::<Vec<String>>(&config).await)?
                .and_then(|pair| pair.get(1).and_then(|n| n.parse::<u32>().ok()))
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_DATABASES);
            let mut info = redis::cmd("INFO");
            info.arg("keyspace");
            let keys = parse_keyspace(&conn.query::<String>(&info).await?);
            Ok(KvOverview {
                mode: KvMode::Standalone,
                nodes: vec![KvNode {
                    id: conn.addr().to_owned(),
                    addr: conn.addr().to_owned(),
                    primary: true,
                }],
                databases: (0..count)
                    .map(|index| KvDatabase {
                        index,
                        keys: keys.get(&index).copied().unwrap_or(0),
                    })
                    .collect(),
                separator,
            })
        }
        RedisMode::Cluster => {
            let topology = ClusterTopology::fetch(conn).await?;
            // One DBSIZE per slot-owning primary, by address: a primary that
            // does not answer fails the overview instead of being left out
            // of the sum.
            let mut keys = 0u64;
            for addr in topology.slot_owning_primaries()? {
                let n: u64 = conn
                    .query_routed(
                        &redis::cmd("DBSIZE"),
                        &RoutingInfo::SingleNode(by_address(&addr)?),
                    )
                    .await?;
                keys += n;
            }
            Ok(KvOverview {
                mode: KvMode::Cluster,
                nodes: topology.nodes(),
                databases: vec![KvDatabase { index: 0, keys }],
                separator,
            })
        }
    }
}

/// `INFO keyspace` → keys per database (`db3:keys=12,expires=0,...`).
fn parse_keyspace(info: &str) -> BTreeMap<u32, u64> {
    info.lines()
        .filter_map(|line| {
            let (db, fields) = line.trim_end().strip_prefix("db")?.split_once(':')?;
            let keys = fields.split(',').find_map(|f| f.strip_prefix("keys="))?;
            Some((db.parse().ok()?, keys.parse().ok()?))
        })
        .collect()
}

/// A cluster's nodes as both `CLUSTER NODES` (ids, flags, slots) and
/// `CLUSTER SLOTS` (endpoints) describe them, each asked of any node.
///
/// redis-rs keys its node connections by the endpoints of `CLUSTER SLOTS`:
/// IPs, or hostnames when the cluster prefers them
/// (`cluster-preferred-endpoint-type hostname`, usual with TLS). Every call
/// routed to one node ([`by_address`]) must name it by that endpoint, so a
/// node's address is its `CLUSTER SLOTS` endpoint when it has one, and its
/// `CLUSTER NODES` `ip:port` otherwise (a node `CLUSTER SLOTS` does not list
/// with a usable host: redis-rs has no connection to it either).
pub(crate) struct ClusterTopology {
    nodes: String,
    /// Node id → `host:port`, from `CLUSTER SLOTS`.
    endpoints: HashMap<String, String>,
}

impl ClusterTopology {
    pub(crate) async fn fetch(conn: &RedisConnection) -> NcResult<Self> {
        let any = RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random);
        let mut nodes = redis::cmd("CLUSTER");
        nodes.arg("NODES");
        let nodes: String = conn.query_routed(&nodes, &any).await?;
        let mut slots = redis::cmd("CLUSTER");
        slots.arg("SLOTS");
        let slots: Value = conn.query_routed(&slots, &any).await?;
        Ok(Self {
            nodes,
            endpoints: parse_slot_endpoints(&slots),
        })
    }

    /// The nodes of `CLUSTER NODES` that have an address (`noaddr` and
    /// `handshake` nodes are left out), each with its endpoint.
    fn node_lines(&self) -> impl Iterator<Item = NodeLine<'_>> {
        self.nodes.lines().filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (id, addr, flags) = (*fields.first()?, *fields.get(1)?, *fields.get(2)?);
            let addr = addr.split(['@', ',']).next()?;
            let flags: Vec<&str> = flags.split(',').collect();
            if addr.is_empty() || flags.iter().any(|f| matches!(*f, "noaddr" | "handshake")) {
                return None;
            }
            let owns_slots = fields.iter().skip(8).any(|slot| {
                !slot.is_empty() && slot.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            });
            Some(NodeLine {
                id,
                addr: self.endpoints.get(id).map_or(addr, String::as_str),
                primary: flags.contains(&"master"),
                owns_slots,
            })
        })
    }

    /// Every node with an address, sorted by address.
    pub(crate) fn nodes(&self) -> Vec<KvNode> {
        let mut nodes: Vec<KvNode> = self
            .node_lines()
            .map(|n| KvNode {
                id: n.id.to_owned(),
                addr: n.addr.to_owned(),
                primary: n.primary,
            })
            .collect();
        nodes.sort_by(|a, b| a.addr.cmp(&b.addr));
        nodes
    }

    /// The primaries that own at least one slot (their endpoints), sorted:
    /// every node a scan or a key count must cover. A failing primary stays
    /// in the list, so reaching it fails rather than its keys being skipped.
    fn slot_owning_primaries(&self) -> NcResult<Vec<String>> {
        let mut addrs: Vec<String> = self
            .node_lines()
            .filter(|n| n.primary && n.owns_slots)
            .map(|n| n.addr.to_owned())
            .collect();
        if addrs.is_empty() {
            return Err(NcError::new(codes::DB_SERVER_ERROR)
                .with_param("prefix", "CLUSTERDOWN")
                .with_detail("CLUSTERDOWN no primary owns a slot"));
        }
        addrs.sort();
        addrs.dedup();
        Ok(addrs)
    }
}

/// `CLUSTER SLOTS` (`[[start, end, [host, port, id, …], …], …]`) → node id →
/// `host:port`, for every node listed with a usable host. Like redis-rs, a
/// host of `?` (unknown) is not an endpoint; an empty, NULL or wildcard host
/// (which redis-rs replaces with the answering node's, unknown here) is left
/// out too, as are malformed entries.
fn parse_slot_endpoints(reply: &Value) -> HashMap<String, String> {
    let text = |v: &Value| match v {
        Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::SimpleString(s) => Some(s.clone()),
        _ => None,
    };
    let mut endpoints = HashMap::new();
    let Value::Array(ranges) = reply else {
        return endpoints;
    };
    for range in ranges {
        let Value::Array(range) = range else { continue };
        for node in range.iter().skip(2) {
            let Value::Array(node) = node else { continue };
            let (Some(host), Some(Value::Int(port)), Some(id)) = (
                node.first().and_then(text),
                node.get(1),
                node.get(2).and_then(text),
            ) else {
                continue;
            };
            if host.is_empty() || matches!(host.as_str(), "?" | "0.0.0.0" | "::") {
                continue;
            }
            endpoints.insert(id, format!("{host}:{port}"));
        }
    }
    endpoints
}

/// One `CLUSTER NODES` line: `<id> <ip:port@cport[,hostname]> <flags>
/// <primary> <ping> <pong> <epoch> <link> <slot> <slot> ...`.
struct NodeLine<'a> {
    id: &'a str,
    /// The node's endpoint (see [`ClusterTopology`]).
    addr: &'a str,
    primary: bool,
    /// Owns at least one slot (`0-5460`, `5461`; `[...]` migration marks
    /// do not count).
    owns_slots: bool,
}

/// A node endpoint (`host:port`, see [`ClusterTopology`]) → routing to that
/// node.
pub(crate) fn by_address(addr: &str) -> NcResult<SingleNodeRoutingInfo> {
    let (host, port) = addr
        .rsplit_once(':')
        .ok_or_else(|| unexpected("CLUSTER NODES"))?;
    Ok(SingleNodeRoutingInfo::ByAddress {
        host: host.to_owned(),
        port: port.parse().map_err(|_| unexpected("CLUSTER NODES"))?,
    })
}

// ---------------------------------------------------------------- scan

/// Where one scan step runs: the database's connection, or one cluster
/// primary (its endpoint, `host:port`).
enum ScanNode {
    Standalone,
    Primary(String),
}

/// Where a scan resumes: node index and `SCAN` cursor. Standalone cursors
/// are the server's (`"1234"`, `primaries` is `None`); cluster ones are
/// `"<primary host:port>:<cursor>"` and must name one of `primaries` (the
/// slot-owning primaries now): a primary that left or lost its slots fails
/// the scan (`db.server_error`, `reason = node_not_primary`) instead of the
/// scan moving on without its keys.
fn parse_scan_cursor(cursor: Option<&str>, primaries: Option<&[String]>) -> NcResult<(usize, u64)> {
    let Some(cursor) = cursor else {
        return Ok((0, 0));
    };
    let Some(primaries) = primaries else {
        return Ok((0, cursor.parse().map_err(|_| invalid_cursor())?));
    };
    let (addr, c) = cursor.rsplit_once(':').ok_or_else(invalid_cursor)?;
    let c = c.parse().map_err(|_| invalid_cursor())?;
    // `host:port` itself.
    let valid_addr = addr
        .rsplit_once(':')
        .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok());
    if !valid_addr {
        return Err(invalid_cursor());
    }
    let node = primaries.iter().position(|p| p == addr).ok_or_else(|| {
        NcError::new(codes::DB_SERVER_ERROR)
            .with_param("prefix", "ERR")
            .with_param("reason", "node_not_primary")
            .with_param("node", addr)
            .with_detail(format!(
                "ERR invalid cursor: {addr} is not a primary that owns slots"
            ))
    })?;
    Ok((node, c))
}

fn scan_cursor(node: &ScanNode, cursor: u64) -> String {
    match node {
        ScanNode::Standalone => cursor.to_string(),
        ScanNode::Primary(addr) => format!("{addr}:{cursor}"),
    }
}

/// One `SCAN <cursor> [MATCH p] COUNT 1000 [TYPE t]` → next cursor, keys.
async fn scan_once(
    conn: &RedisConnection,
    db: u32,
    node: &ScanNode,
    cursor: u64,
    req: &ScanRequest,
) -> NcResult<(u64, Vec<Vec<u8>>)> {
    let mut scan = redis::cmd("SCAN");
    scan.arg(cursor);
    if let Some(p) = &req.pattern {
        scan.arg("MATCH").arg(&p.0);
    }
    scan.arg("COUNT").arg(SCAN_COUNT);
    if let Some(t) = &req.key_type {
        scan.arg("TYPE").arg(type_name(t));
    }
    match node {
        ScanNode::Standalone => conn.query_in(db, &scan).await,
        ScanNode::Primary(addr) => {
            conn.query_routed(&scan, &RoutingInfo::SingleNode(by_address(addr)?))
                .await
        }
    }
}

/// One page of keys. `SCAN` batches until `limit` keys (clamped to
/// `1..=MAX_SCAN_LIMIT`; the last batch is kept whole, so a page may hold a
/// few more), the end of the keyspace (cursor `None`), or `MAX_SCAN_CALLS`
/// calls (cursor where it stopped, so a sparse pattern returns early).
/// Key types come from one pipelined `TYPE` per key unless the request
/// filters by type; a key deleted meanwhile (`none`) is left out.
pub(crate) async fn scan(conn: &RedisConnection, req: &ScanRequest) -> NcResult<ScanPage> {
    let limit = req.limit.clamp(1, MAX_SCAN_LIMIT) as usize;
    let mode = conn.mode();
    let (nodes, (mut node, mut cursor)) = match mode {
        RedisMode::Standalone => (
            vec![ScanNode::Standalone],
            parse_scan_cursor(req.cursor.as_deref(), None)?,
        ),
        RedisMode::Cluster => {
            // Routed by address, the SCANs below would not check it.
            cluster_db(req.db)?;
            let primaries = ClusterTopology::fetch(conn)
                .await?
                .slot_owning_primaries()?;
            let at = parse_scan_cursor(req.cursor.as_deref(), Some(&primaries))?;
            (primaries.into_iter().map(ScanNode::Primary).collect(), at)
        }
    };
    let mut seen = HashSet::new();
    // (node index, key)
    let mut found: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut calls = 0;
    let next = loop {
        let (next_cursor, keys) = scan_once(conn, req.db, &nodes[node], cursor, req).await?;
        calls += 1;
        for key in keys {
            if seen.insert(key.clone()) {
                found.push((node, key));
            }
        }
        cursor = next_cursor;
        if cursor == 0 {
            node += 1;
            if node == nodes.len() {
                break None;
            }
        }
        if found.len() >= limit || calls >= MAX_SCAN_CALLS {
            break Some(scan_cursor(&nodes[node], cursor));
        }
    };
    let keys = match &req.key_type {
        Some(t) => found
            .into_iter()
            .map(|(_, key)| KeyEntry {
                key: KvBytes(key),
                key_type: t.clone(),
            })
            .collect(),
        None => with_types(conn, req.db, &nodes, found).await?,
    };
    Ok(ScanPage { keys, cursor: next })
}

/// The type of each key: one pipeline of `TYPE`s per node the keys came
/// from (all reads, so the pipeline may be re-sent).
async fn with_types(
    conn: &RedisConnection,
    db: u32,
    nodes: &[ScanNode],
    found: Vec<(usize, Vec<u8>)>,
) -> NcResult<Vec<KeyEntry>> {
    let mut types: Vec<Option<KeyType>> = vec![None; found.len()];
    for (n, node) in nodes.iter().enumerate() {
        let positions: Vec<usize> = (0..found.len()).filter(|&i| found[i].0 == n).collect();
        if positions.is_empty() {
            continue;
        }
        let cmds: Vec<redis::Cmd> = positions
            .iter()
            .map(|&i| cmd("TYPE", &found[i].1))
            .collect();
        let route = match node {
            ScanNode::Standalone => None,
            ScanNode::Primary(addr) => Some(by_address(addr)?),
        };
        let replies = conn.query_pipeline(db, route.as_ref(), &cmds).await?;
        if replies.len() != positions.len() {
            return Err(unexpected("TYPE"));
        }
        for (&i, reply) in positions.iter().zip(replies) {
            let name: String = convert(reply)?;
            types[i] = (name != "none").then(|| key_type(&name));
        }
    }
    Ok(found
        .into_iter()
        .zip(types)
        .filter_map(|((_, key), t)| {
            Some(KeyEntry {
                key: KvBytes(key),
                key_type: t?,
            })
        })
        .collect())
}

// ---------------------------------------------------------------- key info

/// `TYPE`, `PTTL`, the length for the type, `OBJECT ENCODING` and
/// `MEMORY USAGE` (`None` when the server refuses them).
pub(crate) async fn key_info(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
) -> NcResult<Option<KeyInfo>> {
    let name: String = conn.query_in(db, &cmd("TYPE", key)).await?;
    if name == "none" {
        return Ok(None);
    }
    let key_type = key_type(&name);
    let pttl: i64 = conn.query_in(db, &cmd("PTTL", key)).await?;
    if pttl == -2 {
        return Ok(None);
    }
    let length_cmd = match key_type {
        KeyType::String => Some("STRLEN"),
        KeyType::Hash => Some("HLEN"),
        KeyType::List => Some("LLEN"),
        KeyType::Set => Some("SCARD"),
        KeyType::ZSet => Some("ZCARD"),
        KeyType::Stream => Some("XLEN"),
        KeyType::Other(_) => None,
    };
    let length = match length_cmd {
        Some(name) => conn.query_in(db, &cmd(name, key)).await?,
        None => 0,
    };
    let mut encoding = redis::cmd("OBJECT");
    encoding.arg("ENCODING").arg(key);
    let encoding = unless_denied(conn.query_in::<Option<String>>(db, &encoding).await)?.flatten();
    let mut memory = redis::cmd("MEMORY");
    memory.arg("USAGE").arg(key);
    let memory_bytes = unless_denied(conn.query_in::<Option<u64>>(db, &memory).await)?.flatten();
    Ok(Some(KeyInfo {
        key: KvBytes(key.to_vec()),
        key_type,
        ttl_ms: (pttl >= 0).then_some(pttl),
        length,
        encoding,
        memory_bytes,
    }))
}

// ---------------------------------------------------------------- values

/// `redis.key_not_found` unless `key` exists (asked only when a read came
/// back empty: an empty string or stream exists, a missing key does not).
async fn ensure_exists(conn: &RedisConnection, db: u32, key: &[u8]) -> NcResult<()> {
    let n: i64 = conn.query_in(db, &cmd("EXISTS", key)).await?;
    if n == 0 {
        Err(NcError::new(codes::REDIS_KEY_NOT_FOUND))
    } else {
        Ok(())
    }
}

fn too_large(len: u64) -> NcError {
    NcError::new(codes::RUN_CELL_TOO_LARGE).with_param("len", len)
}

/// A window size: hash and set windows of 0 become [`DEFAULT_WINDOW`];
/// every window stays within [`MAX_SCAN_LIMIT`] items.
fn window(count: u32, default_when_zero: bool) -> u32 {
    match count {
        0 if default_when_zero => DEFAULT_WINDOW,
        n => n.min(MAX_SCAN_LIMIT),
    }
}

/// `SCAN`-style cursor in a request (`None` starts over) → the server's.
fn parse_window_cursor(cursor: Option<&str>) -> NcResult<u64> {
    cursor.map_or(Ok(0), |c| c.parse().map_err(|_| invalid_cursor()))
}

/// Reads one window of `key` (see [`ValueRequest`]). Another type than the
/// request's gives `redis.wrong_type`; a missing key (or hash field)
/// `redis.key_not_found`.
pub(crate) async fn read_value(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
    req: &ValueRequest,
) -> NcResult<ValuePage> {
    match req {
        ValueRequest::String { full } => read_string(conn, db, key, *full).await,
        ValueRequest::HashField { field, full } => {
            read_hash_field(conn, db, key, &field.0, *full).await
        }
        ValueRequest::Hash {
            cursor,
            count,
            pattern,
        } => {
            let (entries, cursor) = scan_window(
                conn,
                db,
                key,
                "HSCAN",
                cursor.as_deref(),
                *count,
                pattern.as_ref(),
            )
            .await?;
            let mut items = entries.into_iter();
            let mut pairs = Vec::new();
            while let (Some(f), Some(v)) = (items.next(), items.next()) {
                pairs.push((item(f), item(v)));
            }
            Ok(ValuePage::Hash {
                entries: pairs,
                cursor,
            })
        }
        ValueRequest::Set {
            cursor,
            count,
            pattern,
        } => {
            let (members, cursor) = scan_window(
                conn,
                db,
                key,
                "SSCAN",
                cursor.as_deref(),
                *count,
                pattern.as_ref(),
            )
            .await?;
            Ok(ValuePage::Set {
                members: members.into_iter().map(item).collect(),
                cursor,
            })
        }
        ValueRequest::List { start, count } => read_list(conn, db, key, *start, *count).await,
        ValueRequest::ZSet { start, count, rev } => {
            read_zset(conn, db, key, *start, *count, *rev).await
        }
        ValueRequest::Stream { from, count, rev } => {
            read_stream(conn, db, key, from.as_deref(), *count, *rev).await
        }
    }
}

/// `STRLEN`, then `GETRANGE 0 65535` for a preview of a value longer than
/// [`KV_BYTES_PREVIEW`] (a shorter one is read with `GET`). `full` reads the
/// whole value, refused over [`KV_FULL_VALUE_MAX`] (`run.cell_too_large`).
async fn read_string(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
    full: bool,
) -> NcResult<ValuePage> {
    let len: u64 = conn.query_in(db, &cmd("STRLEN", key)).await?;
    if len == 0 {
        ensure_exists(conn, db, key).await?;
        return Ok(ValuePage::String {
            value: item(Vec::new()),
        });
    }
    if full {
        if len > KV_FULL_VALUE_MAX as u64 {
            return Err(too_large(len));
        }
        let bytes: Vec<u8> = conn
            .query_in::<Option<Vec<u8>>>(db, &cmd("GET", key))
            .await?
            .ok_or_else(|| NcError::new(codes::REDIS_KEY_NOT_FOUND))?;
        // It may have grown since STRLEN.
        if bytes.len() > KV_FULL_VALUE_MAX {
            return Err(too_large(bytes.len() as u64));
        }
        let len = bytes.len() as u64;
        return Ok(ValuePage::String {
            value: KvItem {
                bytes: KvBytes(bytes),
                len,
            },
        });
    }
    let value = if len > KV_BYTES_PREVIEW as u64 {
        let mut range = cmd("GETRANGE", key);
        range.arg(0).arg(KV_TEXT_PREVIEW - 1);
        let prefix: Vec<u8> = conn.query_in(db, &range).await?;
        let len = len.max(prefix.len() as u64);
        KvItem::from_prefix(prefix, len)
    } else {
        let bytes: Vec<u8> = conn
            .query_in::<Option<Vec<u8>>>(db, &cmd("GET", key))
            .await?
            .ok_or_else(|| NcError::new(codes::REDIS_KEY_NOT_FOUND))?;
        item(bytes)
    };
    Ok(ValuePage::String { value })
}

/// `HSTRLEN` (refused over [`KV_FULL_VALUE_MAX`]), then `HGET`: the whole
/// value with `full` (refused if it grew past the cap meanwhile), else cut
/// to a preview.
async fn read_hash_field(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
    field: &[u8],
    full: bool,
) -> NcResult<ValuePage> {
    let mut strlen = cmd("HSTRLEN", key);
    strlen.arg(field);
    let len: u64 = conn.query_in(db, &strlen).await?;
    if len > KV_FULL_VALUE_MAX as u64 {
        return Err(too_large(len));
    }
    let mut hget = cmd("HGET", key);
    hget.arg(field);
    let bytes: Vec<u8> = conn
        .query_in::<Option<Vec<u8>>>(db, &hget)
        .await?
        .ok_or_else(|| NcError::new(codes::REDIS_KEY_NOT_FOUND))?;
    if !full {
        return Ok(ValuePage::Field { value: item(bytes) });
    }
    // It may have grown since HSTRLEN.
    if bytes.len() > KV_FULL_VALUE_MAX {
        return Err(too_large(bytes.len() as u64));
    }
    let len = bytes.len() as u64;
    Ok(ValuePage::Field {
        value: KvItem {
            bytes: KvBytes(bytes),
            len,
        },
    })
}

/// One `HSCAN` / `SSCAN` window: the flat reply and the next cursor (`None`
/// when done).
async fn scan_window(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
    command: &str,
    cursor: Option<&str>,
    count: u32,
    pattern: Option<&KvBytes>,
) -> NcResult<(Vec<Vec<u8>>, Option<String>)> {
    let start = parse_window_cursor(cursor)?;
    let mut scan = cmd(command, key);
    scan.arg(start);
    if let Some(p) = pattern {
        scan.arg("MATCH").arg(&p.0);
    }
    scan.arg("COUNT").arg(window(count, true));
    let (next, items): (u64, Vec<Vec<u8>>) = conn.query_in(db, &scan).await?;
    if items.is_empty() && next == 0 && start == 0 {
        ensure_exists(conn, db, key).await?;
    }
    Ok((items, (next != 0).then(|| next.to_string())))
}

/// `LLEN`, then `LRANGE from from+count-1` (a negative `start` counts from
/// the end).
async fn read_list(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
    start: i64,
    count: u32,
) -> NcResult<ValuePage> {
    let total: u64 = conn.query_in(db, &cmd("LLEN", key)).await?;
    if total == 0 {
        ensure_exists(conn, db, key).await?;
    }
    let len = i64::try_from(total).unwrap_or(i64::MAX);
    let from = if start < 0 {
        (len + start).max(0)
    } else {
        start
    };
    let count = window(count, false);
    let items = if count == 0 || from >= len {
        Vec::new()
    } else {
        let mut range = cmd("LRANGE", key);
        range.arg(from).arg(from + i64::from(count) - 1);
        conn.query_in::<Vec<Vec<u8>>>(db, &range)
            .await?
            .into_iter()
            .map(item)
            .collect()
    };
    Ok(ValuePage::List {
        start: from,
        items,
        total,
    })
}

/// `ZCARD`, then `ZRANGE` / `ZREVRANGE start start+count-1 WITHSCORES`.
async fn read_zset(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
    start: u64,
    count: u32,
    rev: bool,
) -> NcResult<ValuePage> {
    let total: u64 = conn.query_in(db, &cmd("ZCARD", key)).await?;
    if total == 0 {
        ensure_exists(conn, db, key).await?;
    }
    let count = window(count, false);
    let items = if count == 0 || start >= total {
        Vec::new()
    } else {
        let mut range = cmd(if rev { "ZREVRANGE" } else { "ZRANGE" }, key);
        range
            .arg(start)
            .arg(start + u64::from(count) - 1)
            .arg("WITHSCORES");
        // RESP2: member, score, member, score...; scores stay Redis's text.
        let flat: Vec<Vec<u8>> = conn.query_in(db, &range).await?;
        let mut flat = flat.into_iter();
        let mut items = Vec::new();
        while let (Some(member), Some(score)) = (flat.next(), flat.next()) {
            items.push(ZItem {
                member: item(member),
                score: String::from_utf8_lossy(&score).into_owned(),
            });
        }
        items
    };
    Ok(ValuePage::ZSet {
        start,
        items,
        total,
    })
}

/// `XLEN`, `XRANGE from + COUNT count+1` (`XREVRANGE from - ...` when
/// `rev`; the extra entry gives `next`), and `XINFO GROUPS`.
async fn read_stream(
    conn: &RedisConnection,
    db: u32,
    key: &[u8],
    from: Option<&str>,
    count: u32,
    rev: bool,
) -> NcResult<ValuePage> {
    let total: u64 = conn.query_in(db, &cmd("XLEN", key)).await?;
    if total == 0 {
        ensure_exists(conn, db, key).await?;
    }
    let count = window(count, false) as usize;
    let mut range = if rev {
        let mut c = cmd("XREVRANGE", key);
        c.arg(from.unwrap_or("+")).arg("-");
        c
    } else {
        let mut c = cmd("XRANGE", key);
        c.arg(from.unwrap_or("-")).arg("+");
        c
    };
    range.arg("COUNT").arg(count + 1);
    let reply: Value = conn.query_in(db, &range).await?;
    let mut entries = parse_stream_entries(reply)?;
    let next = (entries.len() > count).then(|| entries[count].id.clone());
    entries.truncate(count);
    let mut groups = redis::cmd("XINFO");
    groups.arg("GROUPS").arg(key);
    let groups = parse_stream_groups(conn.query_in(db, &groups).await?)?;
    Ok(ValuePage::Stream {
        entries,
        next,
        total,
        groups,
    })
}

/// `[[id, [field, value, ...]], ...]`.
fn parse_stream_entries(reply: Value) -> NcResult<Vec<StreamEntry>> {
    let entries: Vec<Value> = convert(reply)?;
    entries
        .into_iter()
        .map(|entry| {
            let (id, fields): (String, Vec<Vec<u8>>) = convert(entry)?;
            let mut flat = fields.into_iter();
            let mut pairs = Vec::new();
            while let (Some(f), Some(v)) = (flat.next(), flat.next()) {
                pairs.push((item(f), item(v)));
            }
            Ok(StreamEntry { id, fields: pairs })
        })
        .collect()
}

/// `XINFO GROUPS` (RESP2: one flat `name value ...` array per group).
fn parse_stream_groups(reply: Value) -> NcResult<Vec<StreamGroup>> {
    let groups: Vec<Value> = convert(reply)?;
    groups
        .into_iter()
        .map(|group| {
            let flat: Vec<Value> = convert(group)?;
            let mut out = StreamGroup {
                name: String::new(),
                consumers: 0,
                pending: 0,
                last_delivered_id: String::new(),
            };
            let mut flat = flat.into_iter();
            while let (Some(name), Some(value)) = (flat.next(), flat.next()) {
                match convert::<String>(name)?.as_str() {
                    "name" => out.name = convert(value)?,
                    "consumers" => out.consumers = convert(value)?,
                    "pending" => out.pending = convert(value)?,
                    "last-delivered-id" => out.last_delivered_id = convert(value)?,
                    _ => {}
                }
            }
            Ok(out)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyspace_counts_per_database() {
        let info =
            "# Keyspace\r\ndb0:keys=3,expires=1,avg_ttl=0\r\ndb5:keys=2,expires=0,avg_ttl=0\r\n";
        assert_eq!(parse_keyspace(info), BTreeMap::from([(0, 3), (5, 2)]));
        assert!(parse_keyspace("# Keyspace\r\n").is_empty());
    }

    #[test]
    fn cluster_nodes_lines() {
        let text = "\
07c37dfeb235213a872192d90877d0cd55635b91 127.0.0.1:30004@31004,host4 slave e7d1eecce10fd6bb5eb35b9f99a514335d9ba9ca 0 1426238317239 4 connected
67ed2db8d677e59ec4a4cefb06858cf2a1a89fa1 127.0.0.1:30002@31002 master - 0 1426238316232 2 connected 5461-10922
e7d1eecce10fd6bb5eb35b9f99a514335d9ba9ca 127.0.0.1:30001@31001 myself,master - 0 0 1 connected 0-5460
6ec23923021cf3ffec47632106199cb7f496ce01 :0@0 master,noaddr - 1426238316232 1426238316232 0 disconnected
";
        assert_eq!(
            topology(text, Value::Nil).nodes(),
            vec![
                KvNode {
                    id: "e7d1eecce10fd6bb5eb35b9f99a514335d9ba9ca".into(),
                    addr: "127.0.0.1:30001".into(),
                    primary: true,
                },
                KvNode {
                    id: "67ed2db8d677e59ec4a4cefb06858cf2a1a89fa1".into(),
                    addr: "127.0.0.1:30002".into(),
                    primary: true,
                },
                KvNode {
                    id: "07c37dfeb235213a872192d90877d0cd55635b91".into(),
                    addr: "127.0.0.1:30004".into(),
                    primary: false,
                },
            ]
        );
    }

    #[test]
    fn slot_owning_primaries_from_cluster_nodes() {
        let text = "\
r1 10.0.0.4:7003@17003 slave p1 0 1426238317239 4 connected
p2 10.0.0.2:7001@17001 master - 0 1426238316232 2 connected 5461-10922
p1 10.0.0.1:7000@17000,host1 myself,master - 0 0 1 connected 0-5460 [5460->-p2]
empty 10.0.0.5:7004@17004 master - 0 0 5 connected
gone 10.0.0.3:7002@17002 master,fail - 0 0 3 connected 10923 10924-16383
migrating 10.0.0.6:7005@17005 master - 0 0 6 connected [100-<-p1]
new 10.0.0.7:7006@17006 master,handshake - 0 0 0 connected 7
lost :0@0 master,noaddr - 0 0 0 disconnected 8
";
        // Replicas, slot-less primaries (a migration mark is not a slot),
        // handshake and noaddr nodes are left out; a failing primary stays,
        // so scanning it fails instead of skipping its keys.
        assert_eq!(
            topology(text, Value::Nil).slot_owning_primaries().unwrap(),
            vec!["10.0.0.1:7000", "10.0.0.2:7001", "10.0.0.3:7002"]
        );
        let err = topology(
            "r1 10.0.0.4:7003@17003 slave p1 0 0 4 connected\n",
            Value::Nil,
        )
        .slot_owning_primaries()
        .expect_err("no primary owns a slot");
        assert_eq!(err.params["prefix"], "CLUSTERDOWN");
        assert_eq!(
            by_address("10.0.0.1:7000").unwrap(),
            SingleNodeRoutingInfo::ByAddress {
                host: "10.0.0.1".into(),
                port: 7000
            }
        );
        assert!(by_address("nohost").is_err());
    }

    fn bulk(s: &str) -> Value {
        Value::BulkString(s.as_bytes().to_vec())
    }

    /// One `CLUSTER SLOTS` node entry: `[host, port, id, metadata...]`.
    fn slot_node(host: Value, port: i64, id: &str, metadata: Option<Value>) -> Value {
        let mut node = vec![host, Value::Int(port), bulk(id)];
        node.extend(metadata);
        Value::Array(node)
    }

    fn slot_range(start: i64, end: i64, nodes: Vec<Value>) -> Value {
        let mut range = vec![Value::Int(start), Value::Int(end)];
        range.extend(nodes);
        Value::Array(range)
    }

    fn topology(nodes: &str, slots: Value) -> ClusterTopology {
        ClusterTopology {
            nodes: nodes.to_owned(),
            endpoints: parse_slot_endpoints(&slots),
        }
    }

    #[test]
    fn cluster_endpoints_ip_only() {
        // Redis 6.0: `CLUSTER SLOTS` names nodes by IP, like `CLUSTER NODES`.
        let nodes = "\
r1 10.0.0.4:7003@17003 slave p1 0 0 4 connected
p2 10.0.0.2:7001@17001 master - 0 0 2 connected 8192-16383
p1 10.0.0.1:7000@17000 myself,master - 0 0 1 connected 0-8191
";
        let slots = Value::Array(vec![
            slot_range(
                0,
                8191,
                vec![
                    slot_node(bulk("10.0.0.1"), 7000, "p1", None),
                    slot_node(bulk("10.0.0.4"), 7003, "r1", None),
                ],
            ),
            slot_range(
                8192,
                16383,
                vec![slot_node(bulk("10.0.0.2"), 7001, "p2", None)],
            ),
        ]);
        let t = topology(nodes, slots);
        assert_eq!(
            t.slot_owning_primaries().unwrap(),
            vec!["10.0.0.1:7000", "10.0.0.2:7001"]
        );
        let addrs: Vec<(String, String)> = t.nodes().into_iter().map(|n| (n.id, n.addr)).collect();
        assert_eq!(
            addrs,
            [
                ("p1".to_owned(), "10.0.0.1:7000".to_owned()),
                ("p2".to_owned(), "10.0.0.2:7001".to_owned()),
                ("r1".to_owned(), "10.0.0.4:7003".to_owned()),
            ]
        );
    }

    #[test]
    fn cluster_endpoints_announced_hostnames() {
        // Redis 7 with `cluster-preferred-endpoint-type hostname`: redis-rs
        // keys its node connections by the hostnames of `CLUSTER SLOTS`, so
        // every per-node call must name the node that way.
        let nodes = "\
r1 10.0.0.4:7003@17003,node-4.redis.test slave p1 0 0 4 connected
p2 10.0.0.2:7001@17001,node-2.redis.test master - 0 0 2 connected 8192-16383
p1 10.0.0.1:7000@17000,node-1.redis.test myself,master - 0 0 1 connected 0-8191
";
        let meta = |ip: &str| Some(Value::Map(vec![(bulk("ip"), bulk(ip))]));
        let slots = Value::Array(vec![
            slot_range(
                0,
                8191,
                vec![
                    slot_node(bulk("node-1.redis.test"), 7000, "p1", meta("10.0.0.1")),
                    slot_node(bulk("node-4.redis.test"), 7003, "r1", meta("10.0.0.4")),
                ],
            ),
            slot_range(
                8192,
                16383,
                vec![slot_node(
                    Value::SimpleString("node-2.redis.test".into()),
                    7001,
                    "p2",
                    meta("10.0.0.2"),
                )],
            ),
        ]);
        let t = topology(nodes, slots);
        let primaries = t.slot_owning_primaries().unwrap();
        assert_eq!(
            primaries,
            vec!["node-1.redis.test:7000", "node-2.redis.test:7001"]
        );
        let addrs: Vec<String> = t.nodes().into_iter().map(|n| n.addr).collect();
        assert_eq!(
            addrs,
            [
                "node-1.redis.test:7000",
                "node-2.redis.test:7001",
                "node-4.redis.test:7003"
            ]
        );
        assert_eq!(
            by_address(&primaries[0]).unwrap(),
            SingleNodeRoutingInfo::ByAddress {
                host: "node-1.redis.test".into(),
                port: 7000
            }
        );
        // The scan cursor names the primary by that endpoint.
        let cursor = scan_cursor(&ScanNode::Primary(primaries[1].clone()), 42);
        assert_eq!(cursor, "node-2.redis.test:7001:42");
        assert_eq!(
            parse_scan_cursor(Some(&cursor), Some(&primaries)).unwrap(),
            (1, 42)
        );
        let err = parse_scan_cursor(Some("10.0.0.2:7001:42"), Some(&primaries))
            .expect_err("the IP is not the endpoint in use");
        assert_eq!(err.params["reason"], "node_not_primary");
    }

    #[test]
    fn cluster_endpoints_prefer_what_cluster_slots_names() {
        // Hostnames announced but IP endpoints preferred (the default):
        // `CLUSTER SLOTS` names IPs, and so does every call.
        let nodes =
            "p1 10.0.0.1:7000@17000,node-1.redis.test myself,master - 0 0 1 connected 0-16383\n";
        let slots = Value::Array(vec![slot_range(
            0,
            16383,
            vec![slot_node(
                bulk("10.0.0.1"),
                7000,
                "p1",
                Some(Value::Map(vec![(
                    bulk("hostname"),
                    bulk("node-1.redis.test"),
                )])),
            )],
        )]);
        let t = topology(nodes, slots);
        assert_eq!(t.slot_owning_primaries().unwrap(), vec!["10.0.0.1:7000"]);
        assert_eq!(t.nodes()[0].addr, "10.0.0.1:7000");
    }

    #[test]
    fn cluster_endpoints_unknown_hosts_fall_back_to_cluster_nodes() {
        // `?` (unknown), empty, NULL or wildcard hosts are not endpoints:
        // the `CLUSTER NODES` address is used. Malformed entries are skipped.
        let nodes = "\
p1 10.0.0.1:7000@17000 myself,master - 0 0 1 connected 0-4000
p2 10.0.0.2:7001@17001 master - 0 0 2 connected 4001-8000
p3 10.0.0.3:7002@17002 master - 0 0 3 connected 8001-12000
p4 10.0.0.4:7003@17003 master - 0 0 4 connected 12001-16383
";
        let slots = Value::Array(vec![
            slot_range(0, 4000, vec![slot_node(bulk("?"), 7000, "p1", None)]),
            slot_range(4001, 8000, vec![slot_node(bulk(""), 7001, "p2", None)]),
            slot_range(8001, 12000, vec![slot_node(Value::Nil, 7002, "p3", None)]),
            slot_range(
                12001,
                16383,
                vec![slot_node(bulk("0.0.0.0"), 7003, "p4", None)],
            ),
            Value::Array(vec![Value::Int(1)]),
            bulk("junk"),
        ]);
        let t = topology(nodes, slots);
        assert!(t.endpoints.is_empty(), "{:?}", t.endpoints);
        assert_eq!(
            t.slot_owning_primaries().unwrap(),
            vec![
                "10.0.0.1:7000",
                "10.0.0.2:7001",
                "10.0.0.3:7002",
                "10.0.0.4:7003"
            ]
        );
    }

    #[test]
    fn scan_cursors() {
        // Standalone: the server's own cursor.
        assert_eq!(parse_scan_cursor(None, None).unwrap(), (0, 0));
        assert_eq!(parse_scan_cursor(Some("1234"), None).unwrap(), (0, 1234));
        for bad in ["x", "-1", "1:2"] {
            let err = parse_scan_cursor(Some(bad), None).expect_err(bad);
            assert_eq!(err.code, codes::DB_SERVER_ERROR, "{bad}");
        }
        assert_eq!(scan_cursor(&ScanNode::Standalone, 99), "99");

        // Cluster: "<primary ip:port>:<cursor>".
        let primaries = vec!["10.0.0.1:7000".to_owned(), "10.0.0.2:7001".to_owned()];
        let p = Some(primaries.as_slice());
        assert_eq!(parse_scan_cursor(None, p).unwrap(), (0, 0));
        assert_eq!(
            parse_scan_cursor(Some("10.0.0.2:7001:77"), p).unwrap(),
            (1, 77)
        );
        let encoded = scan_cursor(&ScanNode::Primary(primaries[1].clone()), 77);
        assert_eq!(encoded, "10.0.0.2:7001:77");
        assert_eq!(parse_scan_cursor(Some(&encoded), p).unwrap(), (1, 77));
        for bad in [
            "77",
            "1:77",
            "10.0.0.1:77",
            ":7000:0",
            "10.0.0.1:x:0",
            "10.0.0.1:7000:b",
        ] {
            let err = parse_scan_cursor(Some(bad), p).expect_err(bad);
            assert_eq!(err.code, codes::DB_SERVER_ERROR, "{bad}");
            assert!(!err.params.contains_key("reason"), "{bad}: {err:?}");
        }
        // A well-formed address that is not a slot-owning primary (any more)
        // is an explicit error, never a silent move to another node.
        let err = parse_scan_cursor(Some("10.0.0.9:7009:5"), p).expect_err("unknown node");
        assert_eq!(err.code, codes::DB_SERVER_ERROR);
        assert_eq!(err.params["reason"], "node_not_primary");
        assert_eq!(err.params["node"], "10.0.0.9:7009");
    }

    #[test]
    fn type_names_round_trip() {
        for name in [
            "string",
            "hash",
            "list",
            "set",
            "zset",
            "stream",
            "ReJSON-RL",
        ] {
            assert_eq!(type_name(&key_type(name)), name);
        }
        assert_eq!(key_type("zset"), KeyType::ZSet);
    }

    #[test]
    fn windows_default_and_cap() {
        assert_eq!(window(0, true), DEFAULT_WINDOW);
        assert_eq!(window(0, false), 0);
        assert_eq!(window(25, true), 25);
        assert_eq!(window(u32::MAX, false), MAX_SCAN_LIMIT);
    }

    #[test]
    fn stream_replies() {
        let bulk = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let entries = Value::Array(vec![Value::Array(vec![
            bulk("1-1"),
            Value::Array(vec![bulk("f"), bulk("v"), bulk("g"), bulk("w")]),
        ])]);
        let parsed = parse_stream_entries(entries).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "1-1");
        assert_eq!(parsed[0].fields.len(), 2);
        assert_eq!(parsed[0].fields[1].1.bytes.0, b"w");

        let groups = Value::Array(vec![Value::Array(vec![
            bulk("name"),
            bulk("g1"),
            bulk("consumers"),
            Value::Int(2),
            bulk("pending"),
            Value::Int(5),
            bulk("last-delivered-id"),
            bulk("3-0"),
            bulk("entries-read"),
            Value::Nil,
        ])]);
        assert_eq!(
            parse_stream_groups(groups).unwrap(),
            vec![StreamGroup {
                name: "g1".into(),
                consumers: 2,
                pending: 5,
                last_delivered_id: "3-0".into(),
            }]
        );
    }

    /// Every command the browser sends may be sent again after a lost
    /// connection (they are all reads).
    #[test]
    fn browse_commands_are_reads() {
        let all: &[&[&str]] = &[
            &["SCAN", "0", "MATCH", "*", "COUNT", "1000", "TYPE", "hash"],
            &["TYPE", "k"],
            &["PTTL", "k"],
            &["STRLEN", "k"],
            &["HLEN", "k"],
            &["LLEN", "k"],
            &["SCARD", "k"],
            &["ZCARD", "k"],
            &["XLEN", "k"],
            &["OBJECT", "ENCODING", "k"],
            &["MEMORY", "USAGE", "k"],
            &["EXISTS", "k"],
            &["GET", "k"],
            &["GETRANGE", "k", "0", "65535"],
            &["HSTRLEN", "k", "f"],
            &["HGET", "k", "f"],
            &["HSCAN", "k", "0", "COUNT", "100"],
            &["SSCAN", "k", "0", "COUNT", "100"],
            &["LRANGE", "k", "0", "99"],
            &["ZRANGE", "k", "0", "99", "WITHSCORES"],
            &["ZREVRANGE", "k", "0", "99", "WITHSCORES"],
            &["XRANGE", "k", "-", "+", "COUNT", "101"],
            &["XREVRANGE", "k", "+", "-", "COUNT", "101"],
            &["XINFO", "GROUPS", "k"],
            &["CONFIG", "GET", "databases"],
            &["INFO", "keyspace"],
            &["DBSIZE"],
            &["CLUSTER", "NODES"],
            &["CLUSTER", "SLOTS"],
            &["PING"],
        ];
        for args in all {
            let mut c = redis::cmd(args[0]);
            for a in &args[1..] {
                c.arg(*a);
            }
            assert!(crate::connect::may_resend(&c, 0), "{args:?}");
        }
    }
}
