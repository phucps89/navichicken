//! Integration tests (feature `integration`, Docker) of what happens to a
//! command whose connection is lost: a write is never sent twice, a read is
//! sent again transparently. In-crate because [`RedisConnection::query`] is
//! not public (the app reaches commands only through the typed, read-only
//! guarded API of later tasks).
//!
//! A lost reply is made with `client-output-buffer-limit normal 1024 0 0`:
//! the server runs the command, then closes the connection instead of
//! sending a reply larger than 1 KiB.
//!
//! Run with `cargo test -p nc-driver-redis --features integration --lib --
//! connect::lost_reply --test-threads=1`.

use std::collections::BTreeMap;

use nc_core::kv::{KeyValueConnection, KvBytes, KvOp, KvReply};
use nc_core::{
    AuthConfig, AuthMethod, ConnectParams, Connection, ConnectionConfig, ConnectionId,
    DataSourceKind, Endpoint, Environment, ResolvedSecrets, Timeouts, TlsConfig, TlsMode, codes,
};
use nc_testkit::containers::{self, RedisOpts};

use super::RedisConnection;

fn params(host: &str, port: u16, mode: &str) -> ConnectParams {
    let mut options = BTreeMap::new();
    options.insert("mode".to_owned(), mode.to_owned());
    ConnectParams {
        config: ConnectionConfig {
            id: ConnectionId::new(),
            name: "it".into(),
            kind: DataSourceKind::Redis,
            group_id: None,
            environment: Environment::Dev,
            read_only: false,
            endpoint: Endpoint::Tcp {
                host: host.to_owned(),
                port,
            },
            auth: AuthConfig {
                username: None,
                method: AuthMethod::None,
            },
            default_database: None,
            tls: TlsConfig {
                mode: TlsMode::Disable,
                ..TlsConfig::default()
            },
            ssh: None,
            timeouts: Timeouts::default(),
            options,
        },
        tcp_override: None,
        secrets: ResolvedSecrets::default(),
        tls: None,
    }
}

async fn raw(host: &str, port: u16) -> redis::aio::MultiplexedConnection {
    redis::Client::open(format!("redis://{host}:{port}/"))
        .expect("raw client")
        .get_multiplexed_async_connection()
        .await
        .expect("raw connection")
}

async fn raw_cmd(c: &mut redis::aio::MultiplexedConnection, args: &[&str]) -> redis::Value {
    let mut cmd = redis::cmd(args[0]);
    for a in &args[1..] {
        cmd.arg(*a);
    }
    cmd.query_async(c)
        .await
        .unwrap_or_else(|e| panic!("{args:?}: {e}"))
}

async fn raw_counter(c: &mut redis::aio::MultiplexedConnection) -> Option<i64> {
    redis::cmd("GET")
        .arg("{t}n")
        .query_async(c)
        .await
        .expect("GET counter")
}

/// `EVAL` that increments `{t}n` and answers with the 100 KB `{t}big`: a
/// write whose reply the output-buffer limit throws away.
fn incr_with_big_reply() -> redis::Cmd {
    let mut cmd = redis::cmd("EVAL");
    cmd.arg("redis.call('INCR', KEYS[1]); return redis.call('GET', KEYS[2])")
        .arg(2)
        .arg("{t}n")
        .arg("{t}big");
    cmd
}

fn get(key: &str) -> redis::Cmd {
    let mut cmd = redis::cmd("GET");
    cmd.arg(key);
    cmd
}

const LIMIT_REPLIES: &[&str] = &[
    "CONFIG",
    "SET",
    "client-output-buffer-limit",
    "normal 1024 0 0",
];
const UNLIMIT_REPLIES: &[&str] = &[
    "CONFIG",
    "SET",
    "client-output-buffer-limit",
    "normal 0 0 0",
];
const KILL_OTHERS: &[&str] = &["CLIENT", "KILL", "TYPE", "normal", "SKIPME", "yes"];

#[tokio::test]
async fn standalone_lost_write_is_not_sent_again() {
    let r = containers::redis(RedisOpts::default()).await;
    let mut admin = raw(&r.host, r.port).await;
    raw_cmd(&mut admin, &["SET", "{t}big", &"x".repeat(100_000)]).await;
    let conn = RedisConnection::connect(params(&r.host, r.port, "standalone"))
        .await
        .expect("connect");

    raw_cmd(&mut admin, LIMIT_REPLIES).await;
    let err = conn
        .query::<redis::Value>(&incr_with_big_reply())
        .await
        .expect_err("the reply is lost");
    raw_cmd(&mut admin, UNLIMIT_REPLIES).await;
    // The server ran it exactly once: it was not sent again.
    assert_eq!(raw_counter(&mut admin).await, Some(1));
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST, "{err:?}");
    assert_eq!(err.params["outcome"], "unknown");
    // The connection was re-dialled: the next call just works.
    let n: Option<i64> = conn.query(&get("{t}n")).await.expect("next call");
    assert_eq!(n, Some(1));

    // A write on a connection already gone is not sent again either.
    raw_cmd(&mut admin, KILL_OTHERS).await;
    let mut incr = redis::cmd("INCR");
    incr.arg("{t}n");
    let err = conn
        .query::<i64>(&incr)
        .await
        .expect_err("connection killed");
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST, "{err:?}");
    assert_eq!(err.params["outcome"], "unknown");
    assert_eq!(raw_counter(&mut admin).await, Some(1));
    conn.close().await;
}

#[tokio::test]
async fn standalone_lost_read_is_sent_again() {
    let r = containers::redis(RedisOpts::default()).await;
    let mut admin = raw(&r.host, r.port).await;
    raw_cmd(&mut admin, &["SET", "{t}n", "7"]).await;
    let conn = RedisConnection::connect(params(&r.host, r.port, "standalone"))
        .await
        .expect("connect");
    raw_cmd(&mut admin, KILL_OTHERS).await;
    let n: Option<i64> = conn
        .query(&get("{t}n"))
        .await
        .expect("read re-sent on a new connection");
    assert_eq!(n, Some(7));
    conn.close().await;
}

async fn strings(c: &mut redis::aio::MultiplexedConnection, args: &[&str]) -> Vec<String> {
    redis::FromRedisValue::from_redis_value(raw_cmd(c, args).await).expect("strings")
}

/// The typed edits sent as a `MULTI`/`EXEC` transaction (`SetReplace`) or
/// as a Lua script (`ListSet`) are writes: a lost connection fails them with
/// an unknown outcome, and they are not sent again on the new connection.
#[tokio::test]
async fn standalone_lost_transaction_and_script_are_not_sent_again() {
    let r = containers::redis(RedisOpts::default()).await;
    let mut admin = raw(&r.host, r.port).await;
    raw_cmd(&mut admin, &["SADD", "{t}s", "a"]).await;
    raw_cmd(&mut admin, &["RPUSH", "{t}l", "x"]).await;
    let conn = RedisConnection::connect(params(&r.host, r.port, "standalone"))
        .await
        .expect("connect");
    let b = |s: &str| KvBytes(s.as_bytes().to_vec());
    let replace = KvOp::SetReplace {
        key: b("{t}s"),
        old: b("a"),
        new: b("b"),
    };
    let list_set = KvOp::ListSet {
        key: b("{t}l"),
        index: 0,
        expected: b("x"),
        value: b("y"),
    };
    for op in [&replace, &list_set] {
        raw_cmd(&mut admin, KILL_OTHERS).await;
        let err = conn.apply(0, op).await.expect_err("connection killed");
        assert_eq!(err.code, codes::SESSION_CONNECTION_LOST, "{op:?}: {err:?}");
        assert_eq!(err.params["outcome"], "unknown", "{op:?}");
    }
    // Neither ran on the re-dialled connection.
    assert_eq!(
        strings(&mut admin, &["SMEMBERS", "{t}s"]).await,
        vec!["a".to_owned()]
    );
    assert_eq!(
        strings(&mut admin, &["LRANGE", "{t}l", "0", "-1"]).await,
        vec!["x".to_owned()]
    );

    // The next calls just work.
    assert_eq!(
        conn.apply(0, &replace).await.expect("SetReplace"),
        KvReply::Array(vec![KvReply::Int(1), KvReply::Int(1)])
    );
    assert_eq!(
        conn.apply(0, &list_set).await.expect("ListSet"),
        KvReply::Simple("OK".into())
    );
    assert_eq!(
        strings(&mut admin, &["SMEMBERS", "{t}s"]).await,
        vec!["b".to_owned()]
    );
    assert_eq!(
        strings(&mut admin, &["LRANGE", "{t}l", "0", "-1"]).await,
        vec!["y".to_owned()]
    );
    conn.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cluster_lost_write_is_not_sent_again_and_read_is() {
    let cluster = containers::redis_cluster().await;
    let mut admins = Vec::new();
    for (host, port) in &cluster.seeds {
        admins.push(raw(host, *port).await);
    }
    let (host, port) = cluster.seeds[0].clone();
    let conn = RedisConnection::connect(params(&host, port, "cluster"))
        .await
        .expect("cluster connect");
    let big = "x".repeat(100_000);
    let mut set_big = redis::cmd("SET");
    set_big.arg("{t}big").arg(&big);
    conn.query::<()>(&set_big).await.expect("SET {t}big");

    for a in &mut admins {
        raw_cmd(a, LIMIT_REPLIES).await;
    }
    let err = conn
        .query::<redis::Value>(&incr_with_big_reply())
        .await
        .expect_err("the reply is lost");
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST, "{err:?}");
    assert_eq!(err.params["outcome"], "unknown");
    for a in &mut admins {
        raw_cmd(a, UNLIMIT_REPLIES).await;
    }
    // Ran exactly once (redis-rs's own retries are off).
    let n: Option<i64> = conn.query(&get("{t}n")).await.expect("read after loss");
    assert_eq!(n, Some(1));

    // A read whose connection was killed is sent again transparently.
    for a in &mut admins {
        raw_cmd(a, KILL_OTHERS).await;
    }
    let n: Option<i64> = conn.query(&get("{t}n")).await.expect("read re-sent");
    assert_eq!(n, Some(1));
    conn.close().await;
}
