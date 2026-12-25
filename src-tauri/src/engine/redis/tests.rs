//! Redis commands of the engine against `FakeKv`: browsing, gated edits, the
//! console (gate, history, reopen, stop, timeout, reply cap) and closing.

use super::*;
use crate::engine::ConfirmItem;
use crate::engine::run::ConfirmReasonView;
use crate::engine::run::tests::{H, config, open_typed, typed_harness};
use nc_core::kv::{KeyType, KeyValueConnection, KvItem, NewKeyValue};
use nc_core::{ConnectionConfig, DataSourceKind, Environment};
use nc_profile::ProfileSettingsRepo;
use nc_testkit::{FakeDocs, FakeKv};

fn harness(kv: &FakeKv) -> H {
    typed_harness(kv, &FakeDocs::new())
}

fn b(s: &str) -> KvBytes {
    KvBytes(s.as_bytes().to_vec())
}

fn argv(line: &str) -> Vec<Vec<u8>> {
    line.split_whitespace()
        .map(|a| a.as_bytes().to_vec())
        .collect()
}

fn set_string(key: &str, value: &str) -> KvOp {
    KvOp::SetString {
        key: b(key),
        value: b(value),
        keep_ttl: false,
    }
}

fn needs_token<T: std::fmt::Debug>(out: &GatedOutcome<T>) -> (String, Vec<ConfirmItem>) {
    match out {
        GatedOutcome::NeedsConfirmation { token, items } => (token.clone(), items.clone()),
        other => panic!("expected NeedsConfirmation, got {other:?}"),
    }
}

fn done<T: std::fmt::Debug>(out: GatedOutcome<T>) -> T {
    match out {
        GatedOutcome::Done { value } => value,
        other => panic!("expected Done, got {other:?}"),
    }
}

fn warning_codes(reply: &ConsoleReply) -> Vec<&str> {
    reply.warnings.iter().map(|w| w.code.as_str()).collect()
}

/// Saves and opens a Redis connection with `cfg`'s settings and opens a
/// console on it in database 0.
async fn console_on(h: &H, cfg: &ConnectionConfig) -> SessionId {
    h.open(cfg).await;
    h.engine.redis_open_console(cfg.id, 0).await.unwrap()
}

async fn console(h: &H, environment: Environment) -> (ConnectionConfig, SessionId) {
    let cfg = config(DataSourceKind::Redis, environment, false);
    let sid = console_on(h, &cfg).await;
    (cfg, sid)
}

impl H {
    async fn line(
        &self,
        sid: SessionId,
        line: &str,
        token: Option<String>,
    ) -> NcResult<GatedOutcome<ConsoleReply>> {
        self.engine
            .redis_console_run(&self.ctx, sid, line.to_owned(), token)
            .await
    }

    /// Runs a line that must run without confirmation.
    async fn ok(&self, sid: SessionId, line: &str) -> ConsoleReply {
        done(self.line(sid, line, None).await.unwrap())
    }
}

// ------------------------------------------------------------------ browsing

#[tokio::test]
async fn redis_scan_passes_through_cursor() {
    let kv = (0..25).fold(FakeKv::new(), |kv, i| {
        kv.with_key(3, format!("user:{i:02}"), NewKeyValue::String(b("v")))
    });
    let h = harness(&kv);
    let conn = open_typed(&h, DataSourceKind::Redis, Environment::Dev, false).await;
    let id = conn.config.id;
    let req = |cursor: Option<String>| ScanRequest {
        db: 3,
        cursor,
        pattern: Some(b("user:*")),
        key_type: None,
        limit: 10,
    };
    let mut keys = Vec::new();
    let mut cursors = Vec::new();
    let mut cursor = None;
    loop {
        let page = h.engine.redis_scan(id, &req(cursor)).await.unwrap();
        // The engine hands the driver's page back untouched.
        assert_eq!(page, kv.scan(&req(cursors.last().cloned())).await.unwrap());
        keys.extend(page.keys.into_iter().map(|k| k.key));
        match page.cursor {
            Some(c) => {
                cursors.push(c.clone());
                cursor = Some(c);
            }
            None => break,
        }
    }
    assert_eq!(cursors, ["10", "20"]);
    assert_eq!(keys.len(), 25);
    assert_eq!(keys[0], b("user:00"));
}

#[tokio::test]
async fn redis_browser_and_server_panels_read_through_the_driver() {
    let kv = FakeKv::new()
        .with_key(0, "greeting", NewKeyValue::String(b("hello")))
        .with_key(1, "h", NewKeyValue::Hash(vec![(b("f"), b("v"))]));
    let h = harness(&kv);
    let conn = open_typed(&h, DataSourceKind::Redis, Environment::Prod, true).await;
    let id = conn.config.id;

    let overview = h.engine.redis_overview(id).await.unwrap();
    assert_eq!(overview.databases[0].keys, 1);
    assert_eq!(overview.separator, ":");

    let info = h
        .engine
        .redis_key_info(id, 0, &b("greeting"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((info.key_type, info.length), (KeyType::String, 5));
    assert_eq!(
        h.engine.redis_key_info(id, 0, &b("nope")).await.unwrap(),
        None
    );

    let page = h
        .engine
        .redis_read_value(
            id,
            1,
            &b("h"),
            &ValueRequest::HashField {
                field: b("f"),
                full: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        page,
        ValuePage::Field {
            value: KvItem {
                bytes: b("v"),
                len: 1
            }
        }
    );

    let sections = h.engine.redis_server_info(id, None).await.unwrap();
    assert_eq!(sections[0].name, "Server");
    assert_eq!(h.engine.redis_client_list(id, None).await.unwrap().len(), 1);
    assert!(
        h.engine
            .redis_slowlog(id, None, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // A connection that is not open, and one of another paradigm.
    let closed = nc_core::ConnectionId::new();
    assert_eq!(
        h.engine.redis_overview(closed).await.unwrap_err().code,
        codes::SESSION_CONNECTION_NOT_OPEN
    );
    let mongo = open_typed(&h, DataSourceKind::Mongo, Environment::Dev, false).await;
    let err = h.engine.redis_overview(mongo.config.id).await.unwrap_err();
    assert_eq!(err.code, codes::SESSION_WRONG_PARADIGM);
    assert_eq!(err.params["expected"], "key_value");
}

// ------------------------------------------------------------------- edits

#[tokio::test]
async fn redis_apply_prod_needs_confirmation_then_applies() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let conn = open_typed(&h, DataSourceKind::Redis, Environment::Prod, false).await;
    let id = conn.config.id;
    let op = set_string("k", "v");

    let out = h.engine.redis_apply(id, 2, op.clone(), None).await.unwrap();
    let (token, items) = needs_token(&out);
    assert_eq!(
        items,
        [ConfirmItem {
            statement_index: 0,
            sql_preview: op.preview(),
            reason: ConfirmReasonView::ProdWrite,
            type_name: None,
            ddl: None,
        }]
    );
    assert!(kv.ops().is_empty(), "nothing is sent before confirmation");

    // The token is bound to the database too.
    let out = h
        .engine
        .redis_apply(id, 3, op.clone(), Some(token))
        .await
        .unwrap();
    let (token, _) = needs_token(&out);
    assert!(kv.ops().is_empty());

    let out = h
        .engine
        .redis_apply(id, 3, op.clone(), Some(token))
        .await
        .unwrap();
    assert_eq!(done(out), KvReply::Simple("OK".into()));
    assert_eq!(kv.ops(), std::slice::from_ref(&op));
    let page = h
        .engine
        .redis_read_value(id, 3, &b("k"), &ValueRequest::String { full: false })
        .await
        .unwrap();
    assert!(matches!(page, ValuePage::String { value } if value.bytes == b("v")));
}

#[tokio::test]
async fn redis_apply_read_only_blocked_nothing_sent() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let conn = open_typed(&h, DataSourceKind::Redis, Environment::Dev, true).await;
    for op in [set_string("k", "v"), KvOp::Delete { keys: vec![b("k")] }] {
        let out = h
            .engine
            .redis_apply(conn.config.id, 0, op, None)
            .await
            .unwrap();
        assert_eq!(
            out,
            GatedOutcome::Blocked {
                code: codes::SAFETY_READ_ONLY_BLOCKED.into()
            }
        );
    }
    assert!(kv.ops().is_empty());
}

#[tokio::test]
async fn redis_delete_confirms_in_dev() {
    let kv = FakeKv::new().with_key(0, "a", NewKeyValue::String(b("1")));
    let h = harness(&kv);
    let conn = open_typed(&h, DataSourceKind::Redis, Environment::Dev, false).await;
    let id = conn.config.id;
    let op = KvOp::Delete {
        keys: vec![b("a"), b("b")],
    };
    let (token, items) = needs_token(&h.engine.redis_apply(id, 0, op.clone(), None).await.unwrap());
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::DeleteKeys { count: 2 }
        }
    );
    assert_eq!(items[0].sql_preview, op.preview());
    assert!(kv.ops().is_empty());

    // A plain write on Dev needs no confirmation.
    let out = h
        .engine
        .redis_apply(id, 0, set_string("c", "3"), None)
        .await
        .unwrap();
    done(out);

    let out = h
        .engine
        .redis_apply(id, 0, op.clone(), Some(token))
        .await
        .unwrap();
    assert_eq!(done(out), KvReply::Int(1));
    assert_eq!(kv.ops(), [set_string("c", "3"), op]);
}

// ----------------------------------------------------------------- console

#[tokio::test]
async fn console_records_redacted_history_with_language() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (cfg, sid) = console(&h, Environment::Dev).await;
    h.ok(sid, "SELECT 4").await;
    h.ok(sid, "CONFIG SET requirepass s3cr3t").await;

    let history = h.history();
    assert_eq!(history.len(), 2);
    let entry = &history[1];
    assert_eq!(entry.language, HistoryLanguage::Redis);
    assert_eq!(entry.connection_id, Some(cfg.id));
    assert_eq!(entry.database.as_deref(), Some("4"));
    assert!(!entry.sql.contains("s3cr3t"), "{}", entry.sql);
    assert!(
        entry.sql.starts_with("CONFIG SET requirepass"),
        "{}",
        entry.sql
    );
    assert_eq!(history[0].sql, "SELECT 4", "stored as typed");
    assert_eq!(history[0].database.as_deref(), Some("0"));
    assert!(history[0].ok);
    // The fake answers CONFIG with an error reply: recorded as failed.
    assert!(!entry.ok);
}

#[tokio::test]
async fn console_flushall_prod_type_name() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let cfg = ConnectionConfig {
        name: "orders-cache".into(),
        ..config(DataSourceKind::Redis, Environment::Prod, false)
    };
    let sid = console_on(&h, &cfg).await;
    let out = h.line(sid, "flushall", None).await.unwrap();
    let (token, items) = needs_token(&out);
    let name = h.engine.connection(cfg.id).unwrap().config.name.clone();
    assert_eq!(items[0].type_name, Some(name.clone()));
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::FlushAll { name }
        }
    );
    assert_eq!(items[0].sql_preview, "flushall");
    assert!(kv.console_lines().is_empty());

    done(h.line(sid, "flushall", Some(token)).await.unwrap());
    assert_eq!(kv.console_lines(), [argv("flushall")]);
}

#[tokio::test]
async fn console_flushdb_uses_console_db() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (_, sid) = console(&h, Environment::Dev).await;
    let reply = h.ok(sid, "SELECT 3").await;
    assert_eq!(reply.db, 3);
    let (_, items) = needs_token(&h.line(sid, "FLUSHDB", None).await.unwrap());
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::FlushDb { db: 3 }
        }
    );

    // A SELECT queued inside MULTI moves the commands queued after it.
    h.ok(sid, "MULTI").await;
    let reply = h.ok(sid, "SELECT 5").await;
    assert!(reply.in_multi);
    assert_eq!(reply.db, 5);
    let (_, items) = needs_token(&h.line(sid, "FLUSHDB", None).await.unwrap());
    assert_eq!(
        items[0].reason,
        ConfirmReasonView::Dangerous {
            reason: DangerReason::FlushDb { db: 5 }
        }
    );
    assert_eq!(
        kv.console_lines(),
        [argv("SELECT 3"), argv("MULTI"), argv("SELECT 5")]
    );
}

#[tokio::test]
async fn console_del_is_plain_write() {
    let kv = FakeKv::new().with_key(0, "k", NewKeyValue::String(b("v")));
    let h = harness(&kv);
    let (_, sid) = console(&h, Environment::Dev).await;
    let reply = h.ok(sid, "DEL k").await;
    assert_eq!(reply.reply, KvReply::Int(1));
    assert_eq!((reply.db, reply.in_multi), (0, false));
    assert!(reply.warnings.is_empty());
    assert_eq!(kv.console_lines(), [argv("DEL k")]);

    // On Prod the same line needs confirming.
    let (_, prod) = console(&h, Environment::Prod).await;
    let (_, items) = needs_token(&h.line(prod, "DEL k", None).await.unwrap());
    assert_eq!(items[0].reason, ConfirmReasonView::ProdWrite);
}

#[tokio::test]
async fn console_refused_command_errors() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (_, sid) = console(&h, Environment::Dev).await;
    for (line, command) in [("MONITOR", "MONITOR"), ("KEYS *", "KEYS")] {
        let err = h.line(sid, line, None).await.unwrap_err();
        assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED, "{line}");
        assert_eq!(err.params["command"], command);
    }
    // Lines that cannot be read, or hold nothing.
    let err = h.line(sid, "GET \"k", None).await.unwrap_err();
    assert_eq!(err.code, codes::REDIS_PARSE_ERROR);
    let err = h.line(sid, "   ", None).await.unwrap_err();
    assert_eq!(err.code, codes::RUN_NO_STATEMENT);

    assert!(kv.console_lines().is_empty(), "nothing was sent");
    assert!(h.history().is_empty(), "nothing was recorded");
}

#[tokio::test]
async fn console_token_bound_to_line_and_db() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (_, sid) = console(&h, Environment::Prod).await;

    let (t_a, _) = needs_token(&h.line(sid, "SET a 1", None).await.unwrap());
    // The token of one line does not confirm another.
    let (t_b, _) = needs_token(&h.line(sid, "SET b 1", Some(t_a.clone())).await.unwrap());
    assert_ne!(t_a, t_b);
    // Nor the same line in another database.
    let (t_a, _) = needs_token(&h.line(sid, "SET a 1", None).await.unwrap());
    h.ok(sid, "SELECT 1").await;
    let (t_a1, _) = needs_token(&h.line(sid, "SET a 1", Some(t_a.clone())).await.unwrap());
    assert_ne!(t_a, t_a1);
    // Nor the same line once it would be queued in a MULTI.
    h.ok(sid, "MULTI").await;
    let (t_queued, _) = needs_token(&h.line(sid, "SET a 1", Some(t_a1.clone())).await.unwrap());
    assert_ne!(t_a1, t_queued);
    assert_eq!(kv.console_lines(), [argv("SELECT 1"), argv("MULTI")]);

    // Its own token runs it.
    let reply = done(h.line(sid, "SET a 1", Some(t_queued)).await.unwrap());
    assert_eq!(reply.reply, KvReply::Simple("QUEUED".into()));
}

#[tokio::test]
async fn console_reopens_after_loss_with_multi_warning() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (_, sid) = console(&h, Environment::Dev).await;
    h.ok(sid, "SELECT 2").await;

    // Lost outside MULTI: the next line reopens in the same database, no warning.
    kv.drop_console_after(0);
    let err = h.line(sid, "GET k", None).await.unwrap_err();
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST);
    let reply = h.ok(sid, "DBSIZE").await;
    assert!(reply.warnings.is_empty());
    assert_eq!(reply.db, 2);

    // Lost inside MULTI (after a queued SELECT that never ran).
    h.ok(sid, "MULTI").await;
    h.ok(sid, "SELECT 7").await;
    kv.drop_console_after(0);
    let err = h.line(sid, "SET k v", None).await.unwrap_err();
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST);
    let reply = h.ok(sid, "PING").await;
    assert_eq!(
        warning_codes(&reply),
        [codes::SESSION_REOPENED_TRANSACTION_LOST]
    );
    assert_eq!((reply.db, reply.in_multi), (2, false));
    // Delivered once.
    assert!(h.ok(sid, "PING").await.warnings.is_empty());

    // The lost lines were recorded as failed; the line that died is never re-run.
    let history = h.history();
    let lost: Vec<_> = history
        .iter()
        .filter(|e| !e.ok)
        .map(|e| e.sql.as_str())
        .collect();
    assert_eq!(lost, ["GET k", "SET k v"]);
    let set_runs = kv
        .console_lines()
        .iter()
        .filter(|l| *l == &argv("SET k v"))
        .count();
    assert_eq!(set_runs, 1);
}

#[tokio::test]
async fn console_stop_does_not_wait_for_running_command() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (_, sid) = console(&h, Environment::Dev).await;
    kv.slow_console(Duration::from_millis(600));

    let started = Instant::now();
    let run = h.line(sid, "BLPOP k 0", None);
    tokio::pin!(run);
    tokio::select! {
        out = &mut run => panic!("the slow line finished early: {out:?}"),
        () = tokio::time::sleep(Duration::from_millis(50)) => {}
    }
    // The run holds the console's mutex; stopping must not wait for it.
    tokio::time::timeout(Duration::from_millis(200), h.engine.redis_console_stop(sid))
        .await
        .expect("stop returns at once")
        .unwrap();
    let err = run.await.unwrap_err();
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "it did not wait the line out"
    );

    // The next line reopens the console (no MULTI was open: no warning).
    let reply = h.ok(sid, "PING").await;
    assert_eq!(reply.reply, KvReply::Simple("PONG".into()));
    assert!(reply.warnings.is_empty());

    // Stopping an idle console: the next line still gets a working one.
    h.engine.redis_console_stop(sid).await.unwrap();
    assert_eq!(
        h.ok(sid, "PING").await.reply,
        KvReply::Simple("PONG".into())
    );

    let err = h
        .engine
        .redis_console_stop(SessionId::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::SESSION_NOT_FOUND);
}

#[tokio::test]
async fn console_timeout_abandons_the_console() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let mut cfg = config(DataSourceKind::Redis, Environment::Dev, false);
    cfg.timeouts.query_secs = Some(1);
    let sid = console_on(&h, &cfg).await;
    h.ok(sid, "MULTI").await;
    kv.slow_console(Duration::from_secs(30));

    let err = h.line(sid, "SET k v", None).await.unwrap_err();
    assert_eq!(err.code, codes::RUN_TIMEOUT);
    assert_eq!(err.params["outcome_unknown"], "true");
    assert_eq!(err.params["secs"], "1");

    // The console was abandoned (its connection closed) and is reopened by
    // the next line, with the warning since a MULTI was open.
    let entry = h.engine.console_entry(sid).unwrap();
    let mut session = entry.session.lock().await;
    assert_eq!(session.health, Health::Dead { in_multi: true });
    assert!(!session.console.is_alive().await);
    session.prepare().await.unwrap();
    assert!(session.console.is_alive().await);
    assert!(!session.console.in_multi());
    let pending: Vec<_> = session
        .pending_warnings
        .iter()
        .map(|w| w.code.as_str())
        .collect();
    assert_eq!(pending, [codes::SESSION_REOPENED_TRANSACTION_LOST]);
}

#[tokio::test]
async fn consoles_are_closed_with_their_connection() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (cfg, sid) = console(&h, Environment::Dev).await;
    let (_, other) = console(&h, Environment::Dev).await;
    let gone = |e: NcError| assert_eq!(e.code, codes::SESSION_NOT_FOUND);

    // A line running when its connection closes ends at once
    // (`connection_lost`); a line waiting for it never reopens the closed
    // console (`not_found`). Each is driven into its state before the close:
    // `run` until the server has the line, then `waiting` once, which finds
    // the console and queues behind `run`'s lock.
    kv.slow_console(Duration::from_secs(30));
    let run = h.line(sid, "BLPOP k 0", None);
    let waiting = h.line(sid, "PING", None);
    tokio::pin!(run, waiting);
    tokio::time::timeout(Duration::from_secs(5), async {
        while kv.console_lines().is_empty() {
            tokio::select! {
                biased;
                out = &mut run => panic!("the slow line finished early: {out:?}"),
                () = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        }
    })
    .await
    .expect("the slow line reaches the server");
    tokio::select! {
        biased;
        out = &mut waiting => panic!("the waiting line finished early: {out:?}"),
        () = std::future::ready(()) => {}
    }
    let (out, waited, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(&mut run, &mut waiting, h.engine.close(cfg.id))
    })
    .await
    .expect("closing does not wait for the line");
    assert_eq!(out.unwrap_err().code, codes::SESSION_CONNECTION_LOST);
    gone(waited.unwrap_err());
    assert_eq!(kv.console_lines(), [argv("BLPOP k 0")]);

    gone(h.line(sid, "PING", None).await.unwrap_err());
    gone(h.engine.redis_console_stop(sid).await.unwrap_err());
    assert!(lock(&h.engine.consoles).get(&sid).is_none());
    assert!(lock(&h.engine.console_stoppers).get(&sid).is_none());
    // The other connection's console stays.
    assert!(h.engine.console_entry(other).is_ok());
    assert!(lock(&h.engine.console_stoppers).contains_key(&other));

    // Closing every connection (a profile switch) drops the rest.
    h.engine.close_all();
    gone(h.line(other, "PING", None).await.unwrap_err());
    gone(h.engine.redis_console_stop(other).await.unwrap_err());
    assert!(lock(&h.engine.consoles).is_empty());
    assert!(lock(&h.engine.console_stoppers).is_empty());
}

#[tokio::test]
async fn closing_a_console_forgets_it() {
    let kv = FakeKv::new();
    let h = harness(&kv);
    let (cfg, sid) = console(&h, Environment::Dev).await;
    h.engine.redis_close_console(sid).await;
    let err = h.line(sid, "PING", None).await.unwrap_err();
    assert_eq!(err.code, codes::SESSION_NOT_FOUND);
    // Closing again does nothing.
    h.engine.redis_close_console(sid).await;

    // A console cannot be opened on a closed connection.
    h.engine.close(cfg.id).await;
    let err = h.engine.redis_open_console(cfg.id, 0).await.unwrap_err();
    assert_eq!(err.code, codes::SESSION_CONNECTION_NOT_OPEN);
}

// --------------------------------------------------------------- reply cap

fn bulk(len: usize) -> KvReply {
    KvReply::Bulk(KvItem {
        bytes: KvBytes(vec![b'a'; len]),
        len: len as u64,
    })
}

#[test]
fn cap_reply_keeps_small_replies_whole() {
    let reply = KvReply::Array(vec![
        bulk(10),
        KvReply::Map(vec![(bulk(1), KvReply::Int(2))]),
        KvReply::Omitted { count: 5 },
    ]);
    assert_eq!(cap_reply(reply.clone(), 1024), (reply, false));
}

/// What one element of a sequence counts for: its JSON and a comma.
fn elem(r: &KvReply) -> usize {
    1 + json_cost(r)
}

/// A container's own JSON (envelope, brackets) plus its marker reserve.
fn opened(r: &KvReply) -> usize {
    own_json_cost(r) + MARKER_RESERVE
}

#[test]
fn json_cost_never_below_serde_json() {
    let item = |bytes: &[u8], len: u64| {
        KvReply::Bulk(KvItem {
            bytes: KvBytes(bytes.to_vec()),
            len,
        })
    };
    let mut scalars = vec![
        KvReply::Nil,
        KvReply::Int(0),
        KvReply::Int(-1),
        KvReply::Int(i64::MIN),
        KvReply::Int(i64::MAX),
        KvReply::Bool(true),
        KvReply::Bool(false),
        KvReply::Simple("OK".into()),
        KvReply::Simple("\u{0}\u{1}\u{1f}\u{7f}\u{8}\t\n\u{c}\r\"\\".into()),
        KvReply::Double("-inf".into()),
        KvReply::Error("ERR \"quoted\" héllo ✓ \u{1b}[0m".into()),
        item(b"", 0),
        item(b"plain text", u64::MAX),
        item(&[0x00, 0x01, 0x1f, b'"', b'\\', b'\n'], 6),
        item("ünïcödé ✓".as_bytes(), 13),
        KvReply::Omitted { count: 0 },
        KvReply::Omitted { count: u64::MAX },
    ];
    // Binary (base64), each padding length.
    scalars.extend((0..6).map(|n| item(&vec![0xff; n], n as u64)));
    for r in &scalars {
        let actual = wire_len(r);
        let cost = json_cost(r);
        assert!(
            cost >= actual,
            "{r:?}: counted {cost}, serializes to {actual}"
        );
        assert!(
            cost <= actual + 5,
            "{r:?}: counted {cost}, serializes to {actual}"
        );
    }
    let pairs: Vec<(KvReply, KvReply)> = scalars
        .iter()
        .zip(scalars.iter().rev())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let containers = [
        KvReply::Array(vec![]),
        KvReply::Set(vec![]),
        KvReply::Map(vec![]),
        KvReply::Array(scalars.clone()),
        KvReply::Set(scalars.clone()),
        KvReply::Map(pairs.clone()),
        KvReply::Array(vec![
            KvReply::Map(pairs),
            KvReply::Set(vec![KvReply::Array(scalars.clone())]),
            KvReply::Array(vec![KvReply::Array(vec![])]),
        ]),
    ];
    for r in &containers {
        let (actual, cost) = (wire_len(r), json_cost(r));
        assert!(
            cost >= actual,
            "{r:?}: counted {cost}, serializes to {actual}"
        );
    }
    // The markers a cut container ends with fit in its reserve.
    let marker_pair = (KvReply::Omitted { count: u64::MAX }, KvReply::Nil);
    let markers = wire_len(&marker_pair) + 1 + wire_len(&KvReply::Omitted { count: u64::MAX }) + 1;
    assert!(markers <= MARKER_RESERVE, "{markers}");
}

#[test]
fn cap_reply_omits_elements_past_the_cap() {
    let b100 = bulk(100);
    let reply = KvReply::Array(vec![b100.clone(); 10]);
    let budget = MARKER_RESERVE + opened(&reply) + 3 * elem(&b100) + 50;
    let (capped, cut) = cap_reply(reply, budget);
    assert!(cut);
    assert!(wire_len(&capped) <= budget);
    let KvReply::Array(items) = capped else {
        panic!("still an array")
    };
    assert_eq!(items.len(), 4);
    assert_eq!(items[..3], [bulk(100), bulk(100), bulk(100)]);
    assert_eq!(items[3], KvReply::Omitted { count: 7 });

    // Nested: the inner array is cut, then the outer one; a driver's
    // `Omitted` left out counts all it stood for.
    let inner = KvReply::Array(vec![bulk(100), bulk(100), bulk(100)]);
    let reply = KvReply::Array(vec![inner.clone(), bulk(1), KvReply::Omitted { count: 40 }]);
    let budget = MARKER_RESERVE + opened(&reply) + 1 + opened(&inner) + elem(&b100) + 10;
    let (capped, cut) = cap_reply(reply, budget);
    assert!(cut);
    assert!(wire_len(&capped) <= budget);
    assert_eq!(
        capped,
        KvReply::Array(vec![
            KvReply::Array(vec![bulk(100), KvReply::Omitted { count: 2 }]),
            KvReply::Omitted { count: 41 },
        ])
    );

    // Maps: pairs past the cap become one `(Omitted, Nil)`; a value that
    // does not fit after its key becomes `Omitted`.
    let reply = KvReply::Map(vec![
        (bulk(10), bulk(10)),
        (bulk(10), bulk(100)),
        (bulk(10), bulk(10)),
        (bulk(10), bulk(10)),
    ]);
    let b10 = json_cost(&bulk(10));
    let budget = MARKER_RESERVE + opened(&reply) + (4 + 2 * b10) + (4 + b10) + 10;
    let (capped, cut) = cap_reply(reply, budget);
    assert!(cut);
    assert!(wire_len(&capped) <= budget);
    assert_eq!(
        capped,
        KvReply::Map(vec![
            (bulk(10), bulk(10)),
            (bulk(10), KvReply::Omitted { count: 1 }),
            (KvReply::Omitted { count: 2 }, KvReply::Nil),
        ])
    );

    // Many empty elements are bounded too.
    let reply = KvReply::Array(vec![KvReply::Nil; 100_000]);
    let kept = (1000 - MARKER_RESERVE - opened(&reply)) / elem(&KvReply::Nil);
    let (capped, cut) = cap_reply(reply, 1000);
    assert!(cut);
    assert!(wire_len(&capped) <= 1000);
    let KvReply::Array(items) = capped else {
        panic!("still an array")
    };
    assert_eq!(items.len(), kept + 1);
    assert_eq!(
        items.last(),
        Some(&KvReply::Omitted {
            count: (100_000 - kept) as u64
        })
    );

    // Even a cap too small for anything gives valid JSON within it.
    let (capped, cut) = cap_reply(bulk(10), 100);
    assert_eq!((capped, cut), (KvReply::Omitted { count: 1 }, true));
}

#[tokio::test]
async fn console_reply_capped_for_ipc() {
    // EXEC of 1100 GETs of a 64 KiB value: about 70 MB of reply.
    let value = vec![b'x'; nc_core::kv::KV_TEXT_PREVIEW];
    let kv = FakeKv::new().with_key(0, "big", NewKeyValue::String(KvBytes(value.clone())));
    let h = harness(&kv);
    // 1100 lines: spare the history writes.
    ProfileSettingsRepo::set_history_enabled(&h.ctx.profile.db, false).unwrap();
    let (_, sid) = console(&h, Environment::Dev).await;
    h.ok(sid, "MULTI").await;
    for _ in 0..1100 {
        h.ok(sid, "GET big").await;
    }
    let out = h.line(sid, "EXEC", None).await.unwrap();
    assert!(wire_len(&out) <= CONSOLE_REPLY_MAX_BYTES);
    let reply = done(out);
    assert_eq!(warning_codes(&reply), [codes::REDIS_REPLY_TRUNCATED]);
    assert_eq!(reply.warnings[0].params["limit_mb"], "64");
    let KvReply::Array(items) = &reply.reply else {
        panic!("EXEC answers an array: {:?}", reply.reply)
    };
    let per_item = elem(&KvReply::Bulk(KvItem {
        bytes: KvBytes(value),
        len: 65_536,
    }));
    let kept = (CONSOLE_REPLY_MAX_BYTES
        - CONSOLE_REPLY_ENVELOPE
        - MARKER_RESERVE
        - opened(&KvReply::Array(vec![])))
        / per_item;
    assert_eq!(items.len(), kept + 1);
    assert!(
        kept > 1000,
        "plain text is counted close to its size: {kept}"
    );
    assert!(matches!(&items[0], KvReply::Bulk(item) if item.len == 65_536));
    assert_eq!(
        items.last(),
        Some(&KvReply::Omitted {
            count: (1100 - kept) as u64
        })
    );
    // A small reply carries no warning.
    assert!(h.ok(sid, "PING").await.warnings.is_empty());
}

// ------------------------------------------- reply cap: serialized IPC size

/// Bytes of `value` as the UI receives it (Tauri sends a command's value as
/// serde_json).
fn wire_len(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value).unwrap().len()
}

#[test]
fn cap_reply_bounds_serialized_size_of_tiny_elements() {
    // An empty bulk is about 50 bytes of JSON: 1.5 million of them are over
    // 64 MiB on the wire.
    let reply = KvReply::Array(vec![bulk(0); 1_500_000]);
    assert!(wire_len(&reply) > CONSOLE_REPLY_MAX_BYTES);
    let (capped, cut) = cap_reply(reply, CONSOLE_REPLY_MAX_BYTES);
    assert!(cut);
    assert!(wire_len(&capped) <= CONSOLE_REPLY_MAX_BYTES);
    let KvReply::Array(items) = capped else {
        panic!("still an array")
    };
    let kept = items.len() - 1;
    assert_eq!(
        items.last(),
        Some(&KvReply::Omitted {
            count: (1_500_000 - kept) as u64
        })
    );
}

#[test]
fn cap_reply_bounds_serialized_size_of_escaped_and_binary_text() {
    let item = |bytes: Vec<u8>| {
        KvReply::Bulk(KvItem {
            len: bytes.len() as u64,
            bytes: KvBytes(bytes),
        })
    };
    // Control bytes (6 bytes each as \u00XX), quotes and backslashes (2),
    // multi-byte UTF-8, and binary sent as base64.
    let control = item(vec![0x01; 300]);
    let quotes = item(b"\"\\\"\\\n\t".repeat(40));
    let unicode = item("héllo wörld ✓ ".repeat(20).into_bytes());
    let binary = item(vec![0xff; 301]);
    let reply = KvReply::Array(vec![
        control.clone(),
        KvReply::Map(vec![
            (quotes.clone(), binary.clone()),
            (unicode.clone(), control.clone()),
        ]),
        KvReply::Set(vec![binary.clone(), quotes.clone()]),
        KvReply::Error("ERR \u{1}\u{2} \"bad\"".repeat(30)),
        KvReply::Simple("\u{0}".repeat(100)),
        control,
        quotes,
        unicode,
        binary,
    ]);
    let full = wire_len(&reply);
    for max in (100..full).step_by(97) {
        let (capped, cut) = cap_reply(reply.clone(), max);
        assert!(cut, "cap {max} below the {full} bytes of JSON cuts");
        let len = wire_len(&capped);
        assert!(len <= max, "cap {max}: {len} bytes of JSON");
    }
    assert_eq!(cap_reply(reply.clone(), full + 1000), (reply, false));
}

#[tokio::test]
async fn console_control_heavy_reply_capped_by_serialized_size() {
    // 64 KiB of 0x01 is valid UTF-8, sent as text with each byte escaped
    // (\u0001): 250 of them are about 96 MB of JSON.
    let value = vec![0x01; nc_core::kv::KV_TEXT_PREVIEW];
    let kv = FakeKv::new().with_key(0, "ctl", NewKeyValue::String(KvBytes(value)));
    let h = harness(&kv);
    ProfileSettingsRepo::set_history_enabled(&h.ctx.profile.db, false).unwrap();
    let (_, sid) = console(&h, Environment::Dev).await;
    h.ok(sid, "MULTI").await;
    for _ in 0..250 {
        h.ok(sid, "GET ctl").await;
    }
    let out = h.line(sid, "EXEC", None).await.unwrap();
    assert!(
        wire_len(&out) <= CONSOLE_REPLY_MAX_BYTES,
        "{} bytes",
        wire_len(&out)
    );
    let reply = done(out);
    assert_eq!(warning_codes(&reply), [codes::REDIS_REPLY_TRUNCATED]);
    let KvReply::Array(items) = &reply.reply else {
        panic!("EXEC answers an array: {:?}", reply.reply)
    };
    let kept = items.len() - 1;
    assert!(kept > 0 && kept < 250);
    assert_eq!(
        items.last(),
        Some(&KvReply::Omitted {
            count: (250 - kept) as u64
        })
    );
}
