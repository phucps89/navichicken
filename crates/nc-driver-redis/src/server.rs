//! Server views: `INFO`, `CLIENT LIST` and `SLOWLOG GET` of one server.
//!
//! `node` is a [`nc_core::kv::KvNode::id`] from the overview. Standalone,
//! that is the configured `host:port` (or `None`); in a cluster, a node id
//! from `CLUSTER NODES` (`None`: the first primary, in the overview's order),
//! reached by its `CLUSTER NODES` address like the key browser's calls.
//! Every command here is a read, sent on the connection's shared path.

use nc_core::kv::{ClientEntry, InfoSection, SlowlogEntry};
use nc_core::{NcError, NcResult, codes};
use redis::cluster_routing::RoutingInfo;
use redis::{FromRedisValue, Value};

use crate::RedisMode;
use crate::browse::{by_address, cluster_nodes_text, parse_cluster_nodes};
use crate::connect::RedisConnection;
use crate::console::Secrets;

/// `INFO` text → its sections (`# Server`, …) with their `name:value`
/// lines, in order. Lines before any section header go to a section with
/// an empty name; lines without `:` are left out.
pub(crate) fn parse_info(text: &str) -> Vec<InfoSection> {
    let mut sections: Vec<InfoSection> = Vec::new();
    for line in text.lines().map(|l| l.trim_end_matches('\r')) {
        if let Some(name) = line.strip_prefix('#') {
            sections.push(InfoSection {
                name: name.trim().to_owned(),
                entries: Vec::new(),
            });
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if sections.is_empty() {
            sections.push(InfoSection {
                name: String::new(),
                entries: Vec::new(),
            });
        }
        if let Some(section) = sections.last_mut() {
            section.entries.push((key.to_owned(), value.to_owned()));
        }
    }
    sections
}

/// `CLIENT LIST` text → one entry per client, its `name=value` fields in
/// the server's order (a field without `=` has an empty value).
pub(crate) fn parse_client_list(text: &str) -> Vec<ClientEntry> {
    text.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .map(|line| ClientEntry {
            fields: line
                .split(' ')
                .filter(|f| !f.is_empty())
                .map(|f| {
                    let (k, v) = f.split_once('=').unwrap_or((f, ""));
                    (k.to_owned(), v.to_owned())
                })
                .collect(),
        })
        .collect()
}

/// `SLOWLOG GET` reply → its entries, newest first as the server sends
/// them: id, Unix time, duration in µs, arguments (as the server cut them,
/// lossy UTF-8; an argument nc-core's redaction would mask, such as a
/// `CONFIG SET requirepass` value on Redis 6.0, becomes `***`), client
/// address and name (Redis 4.0+; `None` when absent or empty). A malformed
/// entry is left out.
pub(crate) fn parse_slowlog(reply: Value) -> Vec<SlowlogEntry> {
    let Value::Array(entries) = reply else {
        return Vec::new();
    };
    entries.into_iter().filter_map(slowlog_entry).collect()
}

fn slowlog_entry(entry: Value) -> Option<SlowlogEntry> {
    let Value::Array(fields) = entry else {
        return None;
    };
    let mut fields = fields.into_iter();
    let int = |v: Option<Value>| match v {
        Some(Value::Int(i)) => Some(i),
        _ => None,
    };
    let id = u64::try_from(int(fields.next())?).ok()?;
    let timestamp = int(fields.next())?;
    let duration_us = u64::try_from(int(fields.next())?).ok()?;
    let Some(Value::Array(args)) = fields.next() else {
        return None;
    };
    let args: Vec<Vec<u8>> = args
        .into_iter()
        .map(|a| match a {
            Value::BulkString(b) => b,
            Value::SimpleString(s) => s.into_bytes(),
            Value::Int(i) => i.to_string().into_bytes(),
            _ => Vec::new(),
        })
        .collect();
    let secrets = Secrets::of(&args);
    let args = args
        .iter()
        .map(|a| {
            let text = String::from_utf8_lossy(a);
            secrets.mask(&text)
        })
        .collect();
    let mut text = || match fields.next() {
        Some(Value::BulkString(b)) if !b.is_empty() => {
            Some(String::from_utf8_lossy(&b).into_owned())
        }
        _ => None,
    };
    let client = text();
    let client_name = text();
    Some(SlowlogEntry {
        id,
        timestamp,
        duration_us,
        args,
        client,
        client_name,
    })
}

pub(crate) async fn info(conn: &RedisConnection, node: Option<&str>) -> NcResult<Vec<InfoSection>> {
    let text: String = on_node(conn, node, &redis::cmd("INFO")).await?;
    Ok(parse_info(&text))
}

pub(crate) async fn client_list(
    conn: &RedisConnection,
    node: Option<&str>,
) -> NcResult<Vec<ClientEntry>> {
    let mut cmd = redis::cmd("CLIENT");
    cmd.arg("LIST");
    let text: String = on_node(conn, node, &cmd).await?;
    Ok(parse_client_list(&text))
}

pub(crate) async fn slowlog(
    conn: &RedisConnection,
    node: Option<&str>,
    count: u32,
) -> NcResult<Vec<SlowlogEntry>> {
    let mut cmd = redis::cmd("SLOWLOG");
    cmd.arg("GET").arg(count);
    let reply: Value = on_node(conn, node, &cmd).await?;
    Ok(parse_slowlog(reply))
}

/// A node id that is not one of the deployment's nodes.
fn unknown_node(id: &str) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("prefix", "ERR")
        .with_param("reason", "unknown_node")
        .with_param("node", id)
        .with_detail(format!("ERR unknown node {id}"))
}

/// Runs the read `cmd` on `node` (see the module docs).
async fn on_node<T: FromRedisValue>(
    conn: &RedisConnection,
    node: Option<&str>,
    cmd: &redis::Cmd,
) -> NcResult<T> {
    match conn.mode() {
        RedisMode::Standalone => match node {
            Some(id) if id != conn.addr() => Err(unknown_node(id)),
            _ => conn.query(cmd).await,
        },
        RedisMode::Cluster => {
            let nodes = parse_cluster_nodes(&cluster_nodes_text(conn).await?);
            let found = match node {
                Some(id) => nodes.iter().find(|n| n.id == id),
                None => nodes.iter().find(|n| n.primary),
            };
            let addr = match (found, node) {
                (Some(n), _) => &n.addr,
                (None, Some(id)) => return Err(unknown_node(id)),
                (None, None) => {
                    return Err(NcError::new(codes::DB_SERVER_ERROR)
                        .with_param("prefix", "CLUSTERDOWN")
                        .with_detail("CLUSTERDOWN no primary"));
                }
            };
            conn.query_routed(cmd, &RoutingInfo::SingleNode(by_address(addr)?))
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = include_str!("../tests/fixtures/redis72_info.txt");
    const CLIENT_LIST: &str = include_str!("../tests/fixtures/redis72_client_list.txt");
    const SLOWLOG: &[u8] = include_bytes!("../tests/fixtures/redis72_slowlog.resp");

    fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn parse_info_sections() {
        let sections = parse_info(INFO);
        let names: Vec<&str> = sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Server",
                "Clients",
                "Memory",
                "Persistence",
                "Stats",
                "Replication",
                "CPU",
                "Modules",
                "Errorstats",
                "Cluster",
                "Keyspace"
            ]
        );
        let server = &sections[0];
        assert_eq!(server.entries.len(), 25);
        assert_eq!(server.entries[0], ("redis_version".into(), "7.2.17".into()));
        // A value with ':' or '=' in it stays whole; no '\r' is left.
        assert!(
            server
                .entries
                .contains(&("executable".into(), "/data/redis-server".into()))
        );
        assert!(server.entries.contains(&(
            "listener0".into(),
            "name=tcp,bind=*,bind=-::*,port=6379".into()
        )));
        assert!(
            server
                .entries
                .contains(&("config_file".into(), String::new()))
        );
        assert!(
            sections
                .iter()
                .flat_map(|s| &s.entries)
                .all(|(k, v)| { !k.contains('\r') && !v.contains('\r') })
        );
        assert!(sections[7].entries.is_empty(), "Modules");
        assert_eq!(
            sections[10].entries,
            pairs(&[
                ("db0", "keys=3,expires=0,avg_ttl=0"),
                ("db2", "keys=1,expires=0,avg_ttl=0")
            ])
        );
        // Lines before a header go to an unnamed section.
        assert_eq!(
            parse_info("a:1\r\n# X\r\nb:2\r\nnot a field\r\n"),
            vec![
                InfoSection {
                    name: String::new(),
                    entries: pairs(&[("a", "1")]),
                },
                InfoSection {
                    name: "X".into(),
                    entries: pairs(&[("b", "2")]),
                },
            ]
        );
        assert!(parse_info("").is_empty());
    }

    #[test]
    fn parse_client_list_fields() {
        let clients = parse_client_list(CLIENT_LIST);
        assert_eq!(clients.len(), 2);
        let blocked = &clients[0].fields;
        assert_eq!(blocked.len(), 30);
        assert_eq!(
            blocked[..5],
            pairs(&[
                ("id", "19"),
                ("addr", "127.0.0.1:41938"),
                ("laddr", "127.0.0.1:6379"),
                ("fd", "8"),
                ("name", ""),
            ])
        );
        assert!(blocked.contains(&("cmd".into(), "blpop".into())));
        assert!(blocked.contains(&("db".into(), "3".into())));
        let named = &clients[1].fields;
        assert!(named.contains(&("name".into(), "nc-browser".into())));
        assert!(named.contains(&("cmd".into(), "client|list".into())));
        assert_eq!(named.last(), Some(&("lib-ver".into(), String::new())));
        assert_eq!(
            parse_client_list("id=1 odd\n\n"),
            vec![ClientEntry {
                fields: pairs(&[("id", "1"), ("odd", "")]),
            }]
        );
    }

    #[test]
    fn parse_slowlog_entries() {
        let entries = parse_slowlog(redis::parse_redis_value(SLOWLOG).unwrap());
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, [14, 13, 12, 11]);
        let quit = &entries[0];
        assert_eq!(quit.args, ["QUIT"]);
        assert_eq!(quit.timestamp, 1_797_225_220);
        assert_eq!(quit.duration_us, 0);
        assert_eq!(quit.client.as_deref(), Some("127.0.0.1:53260"));
        assert_eq!(quit.client_name.as_deref(), Some("nc-console"));
        // The server cuts a long argument and the 33rd argument on.
        let big = &entries[1];
        assert_eq!(big.args[..2], ["SET", "big"]);
        assert!(
            big.args[2].ends_with("... (72 more bytes)"),
            "{:?}",
            big.args
        );
        let rpush = &entries[2];
        assert_eq!(rpush.duration_us, 172);
        assert_eq!(rpush.args.len(), 32);
        assert!(
            rpush.args[31].ends_with("more arguments)"),
            "{:?}",
            rpush.args
        );
        let set = &entries[3];
        assert_eq!(set.args, ["SET", "greeting", "hello world"]);
        // An unnamed client and a malformed entry.
        let reply = Value::Array(vec![
            Value::Array(vec![
                Value::Int(1),
                Value::Int(2),
                Value::Int(3),
                Value::Array(vec![Value::BulkString(b"PING".to_vec())]),
                Value::BulkString(b"127.0.0.1:1".to_vec()),
                Value::BulkString(Vec::new()),
            ]),
            Value::Array(vec![Value::Int(1)]),
            Value::Nil,
        ]);
        let entries = parse_slowlog(reply);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].client_name, None);
        assert!(parse_slowlog(Value::Nil).is_empty());
    }

    #[test]
    fn parse_slowlog_masks_secrets() {
        // Redis 6.0 logs CONFIG SET values as given (6.2+ writes
        // "(redacted)" itself).
        let arg = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let reply = Value::Array(vec![Value::Array(vec![
            Value::Int(7),
            Value::Int(1_700_000_000),
            Value::Int(12),
            Value::Array(vec![
                arg("CONFIG"),
                arg("SET"),
                arg("requirepass"),
                arg("s3cret"),
            ]),
            arg("127.0.0.1:5000"),
            arg(""),
        ])]);
        let entries = parse_slowlog(reply);
        assert_eq!(entries[0].args, ["CONFIG", "SET", "requirepass", "***"]);
    }

    #[test]
    fn unknown_node_error() {
        let e = unknown_node("abc");
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["reason"], "unknown_node");
        assert_eq!(e.params["node"], "abc");
    }
}
