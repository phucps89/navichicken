//! Typed key edits ([`KvOp`]) from the key browser and the value viewers.
//!
//! * Read-only (spec §10, the driver's own layer): on a read-only connection
//!   every op is refused with `safety.read_only_blocked` before anything is
//!   sent.
//! * Every command here is a write, sent through
//!   [`RedisConnection::write_in`] / [`RedisConnection::transaction_in`]:
//!   after a lost connection the op fails with `session.connection_lost`,
//!   `outcome = unknown`, and is never sent again (the `MULTI`/`EXEC`
//!   transactions and the Lua scripts included). Scripts go as `EVAL` with
//!   their (short) source: no `EVALSHA`/`NOSCRIPT` round trip to get right.
//! * Cluster: each op touches one key (`Rename` a pair of keys; two slots
//!   give the server's `CROSSSLOT`, `redis.crossslot`), so each command goes
//!   to one node; `Delete` sends one `UNLINK` per key there.
//! * Scripts get their key through `KEYS[1]` (so a cluster routes them) and
//!   every value as a binary-safe `ARGV` string.
//! * Sorted-set scores are checked (and written in Rust's shortest exact
//!   form) before anything is sent, so a bad score never leaves a
//!   transaction or a created key half done.

use nc_core::kv::{KvItem, KvOp, KvReply, NewKeyValue};
use nc_core::{NcError, NcResult, codes};
use redis::Value;

use crate::RedisMode;
use crate::connect::{RedisConnection, cluster_db, convert};

/// The check before a list edit: `KEYS[1]` is a list whose element
/// `ARGV[1]` still is `ARGV[2]`.
///
/// The scripts' own errors are `NC_<CODE> <text>` ([`translate`] maps the
/// code): Redis 7 turns an error reply of one word into `ERR <word>`.
macro_rules! list_check {
    () => {
        "local t = redis.call('TYPE', KEYS[1])['ok']
if t == 'none' then return redis.error_reply('NC_KEY_NOT_FOUND no such key') end
if t ~= 'list' then
  return redis.error_reply('WRONGTYPE Operation against a key holding the wrong kind of value')
end
if redis.call('LINDEX', KEYS[1], ARGV[1]) ~= ARGV[2] then
  return redis.error_reply('NC_LIST_CHANGED the element is not the one expected')
end
"
    };
}

/// `ListSet`: `LSET KEYS[1] ARGV[1] ARGV[3]` after the check.
const LIST_SET: &str = concat!(
    list_check!(),
    "return redis.call('LSET', KEYS[1], ARGV[1], ARGV[3])\n"
);

/// `ListRemoveAt`: after the check, marks the element with the sentinel
/// `ARGV[3]` and removes the (first, so this) sentinel: Redis has no
/// remove-by-index.
const LIST_REMOVE_AT: &str = concat!(
    list_check!(),
    "redis.call('LSET', KEYS[1], ARGV[1], ARGV[3])
return redis.call('LREM', KEYS[1], 1, ARGV[3])\n"
);

/// `Create` of a collection: fails with `NC_KEY_EXISTS` when `KEYS[1]`
/// exists, otherwise writes `ARGV[3..]` as `ARGV[1]` (`hash`, `list`, `set`,
/// `zset`: in batches; `stream`: one entry, id `*`) and sets the TTL
/// `ARGV[2]` (milliseconds, `''` for none), all in one atomic call. No
/// values: the server refuses the first write (an empty key cannot exist).
const CREATE: &str = "if redis.call('EXISTS', KEYS[1]) == 1 then
  return redis.error_reply('NC_KEY_EXISTS the key exists')
end
local kind, n = ARGV[1], #ARGV
if kind == 'stream' then
  redis.call('XADD', KEYS[1], '*', unpack(ARGV, 3, n))
else
  local cmd, width = 'RPUSH', 1
  if kind == 'hash' then cmd, width = 'HSET', 2
  elseif kind == 'set' then cmd = 'SADD'
  elseif kind == 'zset' then cmd, width = 'ZADD', 2
  end
  local i = 3
  repeat
    local last = math.min(i + 500 * width - 1, n)
    redis.call(cmd, KEYS[1], unpack(ARGV, i, last))
    i = last + 1
  until i > n
end
if ARGV[2] ~= '' then redis.call('PEXPIRE', KEYS[1], ARGV[2]) end
return redis.status_reply('OK')
";

/// How a reply reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// `OK`.
    Ok,
    Int,
    /// A bulk string (a stream id).
    Bulk,
    /// `SET … NX`: `OK`, or nil when the key exists (`redis.key_exists`).
    Created,
    /// `RENAMENX`: `1`, or `0` when the new name exists (`redis.key_exists`).
    Renamed,
}

/// What an op is sent as.
#[derive(Debug)]
enum Plan {
    Command(redis::Cmd, Expect),
    /// `MULTI` … `EXEC`; each queued command answers an integer.
    Transaction(Vec<redis::Cmd>),
    /// A Lua script on one key.
    Script {
        src: &'static str,
        key: Vec<u8>,
        args: Vec<Vec<u8>>,
        expect: Expect,
    },
    /// `UNLINK` (one call per key in a cluster).
    Unlink(Vec<Vec<u8>>),
}

/// Applies `op` in database `db` (see the module docs).
pub(crate) async fn apply(conn: &RedisConnection, db: u32, op: &KvOp) -> NcResult<KvReply> {
    if conn.read_only() {
        return Err(NcError::new(codes::SAFETY_READ_ONLY_BLOCKED));
    }
    if conn.mode() == RedisMode::Cluster {
        cluster_db(db)?;
    }
    let plan = plan(op)?;
    execute(conn, db, plan).await.map_err(translate)
}

fn cmd(name: &str, key: &[u8], args: &[&[u8]]) -> redis::Cmd {
    let mut c = redis::cmd(name);
    c.arg(key);
    for a in args {
        c.arg(*a);
    }
    c
}

fn plan(op: &KvOp) -> NcResult<Plan> {
    use Expect::{Bulk, Int};
    let many = |name: &str, key: &[u8], rest: &[nc_core::kv::KvBytes]| {
        let mut c = redis::cmd(name);
        c.arg(key);
        for a in rest {
            c.arg(a.0.as_slice());
        }
        c
    };
    Ok(match op {
        KvOp::SetString {
            key,
            value,
            keep_ttl,
        } => {
            let mut c = cmd("SET", &key.0, &[&value.0]);
            if *keep_ttl {
                c.arg("KEEPTTL");
            }
            Plan::Command(c, Expect::Ok)
        }
        KvOp::HashSet { key, field, value } => {
            Plan::Command(cmd("HSET", &key.0, &[&field.0, &value.0]), Int)
        }
        KvOp::HashDel { key, fields } => Plan::Command(many("HDEL", &key.0, fields), Int),
        KvOp::ListSet {
            key,
            index,
            expected,
            value,
        } => Plan::Script {
            src: LIST_SET,
            key: key.0.clone(),
            args: vec![
                index.to_string().into_bytes(),
                expected.0.clone(),
                value.0.clone(),
            ],
            expect: Expect::Ok,
        },
        KvOp::ListPush { key, values, head } => Plan::Command(
            many(if *head { "LPUSH" } else { "RPUSH" }, &key.0, values),
            Int,
        ),
        KvOp::ListRemoveAt {
            key,
            index,
            expected,
        } => Plan::Script {
            src: LIST_REMOVE_AT,
            key: key.0.clone(),
            args: vec![
                index.to_string().into_bytes(),
                expected.0.clone(),
                sentinel(),
            ],
            expect: Int,
        },
        KvOp::SetAdd { key, members } => Plan::Command(many("SADD", &key.0, members), Int),
        KvOp::SetRem { key, members } => Plan::Command(many("SREM", &key.0, members), Int),
        KvOp::SetReplace { key, old, new } => Plan::Transaction(vec![
            cmd("SREM", &key.0, &[&old.0]),
            cmd("SADD", &key.0, &[&new.0]),
        ]),
        KvOp::ZAdd { key, member, score } => Plan::Command(
            cmd("ZADD", &key.0, &[score_arg(score)?.as_bytes(), &member.0]),
            Int,
        ),
        KvOp::ZRem { key, members } => Plan::Command(many("ZREM", &key.0, members), Int),
        KvOp::ZReplace {
            key,
            old,
            new,
            score,
        } => {
            let score = score_arg(score)?;
            Plan::Transaction(vec![
                cmd("ZREM", &key.0, &[&old.0]),
                cmd("ZADD", &key.0, &[score.as_bytes(), &new.0]),
            ])
        }
        KvOp::StreamAdd { key, id, fields } => {
            let mut c = cmd("XADD", &key.0, &[id.as_deref().unwrap_or("*").as_bytes()]);
            for (f, v) in fields {
                c.arg(f.0.as_slice()).arg(v.0.as_slice());
            }
            Plan::Command(c, Bulk)
        }
        KvOp::StreamDel { key, ids } => {
            let mut c = cmd("XDEL", &key.0, &[]);
            for id in ids {
                c.arg(id.as_str());
            }
            Plan::Command(c, Int)
        }
        KvOp::Expire { key, ttl_ms } => Plan::Command(
            cmd("PEXPIRE", &key.0, &[ttl_ms.to_string().as_bytes()]),
            Int,
        ),
        KvOp::Persist { key } => Plan::Command(cmd("PERSIST", &key.0, &[]), Int),
        KvOp::Rename { key, new_key } => {
            Plan::Command(cmd("RENAMENX", &key.0, &[&new_key.0]), Expect::Renamed)
        }
        KvOp::Delete { keys } => Plan::Unlink(keys.iter().map(|k| k.0.clone()).collect()),
        KvOp::Create { key, value, ttl_ms } => create(&key.0, value, *ttl_ms)?,
    })
}

fn create(key: &[u8], value: &NewKeyValue, ttl_ms: Option<u64>) -> NcResult<Plan> {
    let pairs = |p: &[(nc_core::kv::KvBytes, nc_core::kv::KvBytes)]| {
        p.iter()
            .flat_map(|(a, b)| [a.0.clone(), b.0.clone()])
            .collect::<Vec<_>>()
    };
    let (kind, values) = match value {
        NewKeyValue::String(v) => {
            let mut c = cmd("SET", key, &[&v.0, b"NX"]);
            if let Some(ttl) = ttl_ms {
                c.arg("PX").arg(ttl);
            }
            return Ok(Plan::Command(c, Expect::Created));
        }
        NewKeyValue::Hash(p) => ("hash", pairs(p)),
        NewKeyValue::List(items) => ("list", items.iter().map(|i| i.0.clone()).collect()),
        NewKeyValue::Set(members) => ("set", members.iter().map(|m| m.0.clone()).collect()),
        NewKeyValue::ZSet(members) => {
            let mut values = Vec::with_capacity(members.len() * 2);
            for (member, score) in members {
                values.push(score_arg(score)?.into_bytes());
                values.push(member.0.clone());
            }
            ("zset", values)
        }
        NewKeyValue::Stream(fields) => ("stream", pairs(fields)),
    };
    let mut args = vec![
        kind.as_bytes().to_vec(),
        ttl_ms
            .map(|t| t.to_string())
            .unwrap_or_default()
            .into_bytes(),
    ];
    args.extend(values);
    Ok(Plan::Script {
        src: CREATE,
        key: key.to_vec(),
        args,
        expect: Expect::Ok,
    })
}

/// A random 16-byte value that stands in for the element `ListRemoveAt`
/// removes.
fn sentinel() -> Vec<u8> {
    uuid::Uuid::new_v4().as_bytes().to_vec()
}

fn not_a_float() -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("prefix", "ERR")
        .with_detail("ERR value is not a valid float")
}

/// A sorted-set score as sent: `inf` / `-inf`, otherwise the finite number
/// in Rust's shortest exact form. What Redis would refuse (not a number,
/// `nan`, out of the `double` range) fails as the server says it.
fn score_arg(text: &str) -> NcResult<String> {
    match text.to_ascii_lowercase().as_str() {
        "inf" | "+inf" | "infinity" | "+infinity" => Ok("inf".into()),
        "-inf" | "-infinity" => Ok("-inf".into()),
        t => t
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|f| f.to_string())
            .ok_or_else(not_a_float),
    }
}

fn key_exists() -> NcError {
    NcError::new(codes::REDIS_KEY_EXISTS)
}

fn unexpected(reply: &Value) -> NcError {
    NcError::new(codes::DB_SERVER_ERROR)
        .with_param("prefix", "type error")
        .with_detail(format!("unexpected reply {reply:?}"))
}

fn read(v: Value, expect: Expect) -> NcResult<KvReply> {
    Ok(match (expect, v) {
        (Expect::Ok | Expect::Created, Value::Okay) => KvReply::Simple("OK".into()),
        (Expect::Ok, Value::SimpleString(s)) => KvReply::Simple(s),
        (Expect::Created, Value::Nil) => return Err(key_exists()),
        (Expect::Int, Value::Int(n)) => KvReply::Int(n),
        (Expect::Renamed, Value::Int(1)) => KvReply::Int(1),
        (Expect::Renamed, Value::Int(0)) => return Err(key_exists()),
        (Expect::Bulk, Value::BulkString(b)) => {
            let len = b.len() as u64;
            KvReply::Bulk(KvItem::from_prefix(b, len))
        }
        (_, other) => return Err(unexpected(&other)),
    })
}

async fn execute(conn: &RedisConnection, db: u32, plan: Plan) -> NcResult<KvReply> {
    match plan {
        Plan::Command(c, expect) => read(conn.write_in::<Value>(db, &c).await?, expect),
        Plan::Transaction(cmds) => {
            let replies = conn.transaction_in(db, &cmds).await?;
            replies
                .into_iter()
                .map(|v| read(v, Expect::Int))
                .collect::<NcResult<Vec<_>>>()
                .map(KvReply::Array)
        }
        Plan::Script {
            src,
            key,
            args,
            expect,
        } => read(
            convert(
                conn.write_in::<Value>(db, &eval_cmd(src, &key, &args))
                    .await?,
            )?,
            expect,
        ),
        Plan::Unlink(keys) => unlink(conn, db, &keys).await,
    }
}

/// `EVAL src 1 key args…`.
fn eval_cmd(src: &str, key: &[u8], args: &[Vec<u8>]) -> redis::Cmd {
    let mut c = redis::cmd("EVAL");
    c.arg(src).arg(1).arg(key);
    for a in args {
        c.arg(a.as_slice());
    }
    c
}

/// `UNLINK` of `keys`: one call, or one per key in a cluster (keys of
/// different slots). The reply is the number of keys removed.
async fn unlink(conn: &RedisConnection, db: u32, keys: &[Vec<u8>]) -> NcResult<KvReply> {
    if keys.is_empty() {
        return Ok(KvReply::Int(0));
    }
    let calls: Vec<redis::Cmd> = match conn.mode() {
        RedisMode::Standalone => {
            let mut c = redis::cmd("UNLINK");
            for k in keys {
                c.arg(k.as_slice());
            }
            vec![c]
        }
        RedisMode::Cluster => keys.iter().map(|k| cmd("UNLINK", k, &[])).collect(),
    };
    let mut removed = 0;
    for c in &calls {
        removed += conn.write_in::<i64>(db, c).await?;
    }
    Ok(KvReply::Int(removed))
}

/// The scripts' own errors and `RENAMENX`'s missing key as `redis.*` codes.
fn translate(e: NcError) -> NcError {
    if e.code != codes::DB_SERVER_ERROR {
        return e;
    }
    let code = match e.params.get("prefix").map(String::as_str) {
        Some("NC_LIST_CHANGED") => codes::REDIS_LIST_CHANGED,
        Some("NC_KEY_EXISTS") => codes::REDIS_KEY_EXISTS,
        Some("NC_KEY_NOT_FOUND") => codes::REDIS_KEY_NOT_FOUND,
        Some("ERR") if e.detail.as_deref() == Some("ERR no such key") => codes::REDIS_KEY_NOT_FOUND,
        _ => return e,
    };
    NcError::new(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::{may_resend, pipeline_may_resend};
    use nc_core::kv::KvBytes;

    fn b(s: &[u8]) -> KvBytes {
        KvBytes(s.to_vec())
    }

    fn args(c: &redis::Cmd) -> Vec<Vec<u8>> {
        c.args_iter()
            .filter_map(|a| match a {
                redis::Arg::Simple(bytes) => Some(bytes.to_vec()),
                _ => None,
            })
            .collect()
    }

    fn command(op: &KvOp) -> (Vec<Vec<u8>>, Expect) {
        match plan(op).expect("plan") {
            Plan::Command(c, expect) => (args(&c), expect),
            other => panic!("{other:?}"),
        }
    }

    fn v(parts: &[&[u8]]) -> Vec<Vec<u8>> {
        parts.iter().map(|p| p.to_vec()).collect()
    }

    #[test]
    fn commands_of_single_command_ops() {
        let set = KvOp::SetString {
            key: b(b"k"),
            value: b(b"\x00v"),
            keep_ttl: true,
        };
        assert_eq!(
            command(&set),
            (v(&[b"SET", b"k", b"\x00v", b"KEEPTTL"]), Expect::Ok)
        );
        let push = KvOp::ListPush {
            key: b(b"l"),
            values: vec![b(b"a"), b(b"b")],
            head: true,
        };
        assert_eq!(command(&push).0, v(&[b"LPUSH", b"l", b"a", b"b"]));
        let zadd = KvOp::ZAdd {
            key: b(b"z"),
            member: b(b"m"),
            score: "+1e3".into(),
        };
        assert_eq!(command(&zadd).0, v(&[b"ZADD", b"z", b"1000", b"m"]));
        let xadd = KvOp::StreamAdd {
            key: b(b"x"),
            id: None,
            fields: vec![(b(b"f"), b(b"v"))],
        };
        assert_eq!(
            command(&xadd),
            (v(&[b"XADD", b"x", b"*", b"f", b"v"]), Expect::Bulk)
        );
        let expire = KvOp::Expire {
            key: b(b"k"),
            ttl_ms: 1500,
        };
        assert_eq!(command(&expire).0, v(&[b"PEXPIRE", b"k", b"1500"]));
        let rename = KvOp::Rename {
            key: b(b"a"),
            new_key: b(b"b"),
        };
        assert_eq!(
            command(&rename),
            (v(&[b"RENAMENX", b"a", b"b"]), Expect::Renamed)
        );
        let create = KvOp::Create {
            key: b(b"k"),
            value: NewKeyValue::String(b(b"v")),
            ttl_ms: Some(10),
        };
        assert_eq!(
            command(&create),
            (
                v(&[b"SET", b"k", b"v", b"NX", b"PX", b"10"]),
                Expect::Created
            )
        );
    }

    #[test]
    fn create_script_arguments() {
        let create = KvOp::Create {
            key: b(b"z"),
            value: NewKeyValue::ZSet(vec![(b(b"m"), "2.50".into()), (b(b"n"), "-inf".into())]),
            ttl_ms: None,
        };
        match plan(&create).expect("plan") {
            Plan::Script { src, key, args, .. } => {
                assert_eq!(src, CREATE);
                assert_eq!(key, b"z");
                assert_eq!(args, v(&[b"zset", b"", b"2.5", b"m", b"-inf", b"n"]));
            }
            other => panic!("{other:?}"),
        }
        let create = KvOp::Create {
            key: b(b"h"),
            value: NewKeyValue::Hash(vec![(b(b"f"), b(b"\xff"))]),
            ttl_ms: Some(5),
        };
        match plan(&create).expect("plan") {
            Plan::Script { args, .. } => assert_eq!(args, v(&[b"hash", b"5", b"f", b"\xff"])),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn list_remove_at_uses_a_fresh_random_sentinel() {
        let op = KvOp::ListRemoveAt {
            key: b(b"l"),
            index: -2,
            expected: b(b"e"),
        };
        let sentinel = |p: Plan| match p {
            Plan::Script { src, args, .. } => {
                assert_eq!(src, LIST_REMOVE_AT);
                assert_eq!(&args[..2], &v(&[b"-2", b"e"])[..]);
                assert_eq!(args[2].len(), 16);
                args[2].clone()
            }
            other => panic!("{other:?}"),
        };
        assert_ne!(
            sentinel(plan(&op).expect("plan")),
            sentinel(plan(&op).expect("plan"))
        );
    }

    /// Belt and braces next to `write_in` / `transaction_in` (which never
    /// re-send): every command an edit sends is also one the lost-connection
    /// rule counts as a write, the transactions and scripts included.
    #[test]
    fn edit_commands_are_never_resendable() {
        let ops = [
            KvOp::SetReplace {
                key: b(b"s"),
                old: b(b"a"),
                new: b(b"b"),
            },
            KvOp::ZReplace {
                key: b(b"z"),
                old: b(b"a"),
                new: b(b"b"),
                score: "1".into(),
            },
            KvOp::ListSet {
                key: b(b"l"),
                index: 0,
                expected: b(b"a"),
                value: b(b"b"),
            },
            KvOp::Create {
                key: b(b"h"),
                value: NewKeyValue::Hash(vec![(b(b"f"), b(b"v"))]),
                ttl_ms: None,
            },
            KvOp::HashSet {
                key: b(b"h"),
                field: b(b"f"),
                value: b(b"v"),
            },
            KvOp::Persist { key: b(b"k") },
            KvOp::Rename {
                key: b(b"a"),
                new_key: b(b"b"),
            },
        ];
        for op in &ops {
            match plan(op).expect("plan") {
                Plan::Command(c, _) => assert!(!may_resend(&c, 0), "{op:?}"),
                Plan::Transaction(cmds) => {
                    let mut all = vec![redis::cmd("MULTI")];
                    all.extend(cmds);
                    all.push(redis::cmd("EXEC"));
                    assert!(!pipeline_may_resend(&all, 0), "{op:?}");
                }
                Plan::Script { src, key, args, .. } => {
                    assert!(!may_resend(&eval_cmd(src, &key, &args), 0), "{op:?}");
                }
                Plan::Unlink(_) => unreachable!(),
            }
        }
        let mut unlink = redis::cmd("UNLINK");
        unlink.arg("k");
        assert!(!may_resend(&unlink, 0));
    }

    #[test]
    fn scores_as_sent() {
        for (text, sent) in [
            ("1", "1"),
            ("2.5", "2.5"),
            ("2.50", "2.5"),
            ("+3", "3"),
            ("-0.125", "-0.125"),
            ("1e3", "1000"),
            ("inf", "inf"),
            ("+inf", "inf"),
            ("-inf", "-inf"),
            ("-INF", "-inf"),
            ("Infinity", "inf"),
        ] {
            assert_eq!(score_arg(text).expect(text), sent, "{text}");
        }
        for bad in ["", "abc", "nan", "NaN", "1e400", " 1", "1 2"] {
            let e = score_arg(bad).expect_err(bad);
            assert_eq!(e.code, codes::DB_SERVER_ERROR, "{bad}");
            assert_eq!(e.detail.as_deref(), Some("ERR value is not a valid float"));
        }
    }

    #[test]
    fn replies_read_as_the_op_expects() {
        assert_eq!(
            read(Value::Okay, Expect::Ok).unwrap(),
            KvReply::Simple("OK".into())
        );
        assert_eq!(read(Value::Int(3), Expect::Int).unwrap(), KvReply::Int(3));
        assert_eq!(
            read(Value::Nil, Expect::Created).unwrap_err().code,
            codes::REDIS_KEY_EXISTS
        );
        assert_eq!(
            read(Value::Int(0), Expect::Renamed).unwrap_err().code,
            codes::REDIS_KEY_EXISTS
        );
        assert_eq!(
            read(Value::BulkString(b"1-1".to_vec()), Expect::Bulk).unwrap(),
            KvReply::Bulk(KvItem::from_prefix(b"1-1".to_vec(), 3))
        );
        assert_eq!(
            read(Value::Nil, Expect::Int).unwrap_err().code,
            codes::DB_SERVER_ERROR
        );
    }

    #[test]
    fn script_errors_translate_to_redis_codes() {
        let server = |prefix: &str, detail: &str| {
            NcError::new(codes::DB_SERVER_ERROR)
                .with_param("prefix", prefix)
                .with_detail(detail)
        };
        for (prefix, detail, code) in [
            (
                "NC_LIST_CHANGED",
                "NC_LIST_CHANGED",
                codes::REDIS_LIST_CHANGED,
            ),
            ("NC_KEY_EXISTS", "NC_KEY_EXISTS", codes::REDIS_KEY_EXISTS),
            (
                "NC_KEY_NOT_FOUND",
                "NC_KEY_NOT_FOUND",
                codes::REDIS_KEY_NOT_FOUND,
            ),
            ("ERR", "ERR no such key", codes::REDIS_KEY_NOT_FOUND),
            (
                "ERR",
                "ERR value is not a valid float",
                codes::DB_SERVER_ERROR,
            ),
            ("BUSY", "BUSY Redis is busy", codes::DB_SERVER_ERROR),
        ] {
            assert_eq!(translate(server(prefix, detail)).code, code, "{detail}");
        }
        let lost = NcError::new(codes::SESSION_CONNECTION_LOST).with_param("outcome", "unknown");
        assert_eq!(translate(lost.clone()), lost);
    }
}
