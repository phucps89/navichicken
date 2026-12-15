use nc_core::kv::{
    KV_FULL_VALUE_MAX, KeyType, KeyValueConnection, KvBytes, KvOp, KvReply, NewKeyValue,
    ScanRequest, ValuePage, ValueRequest,
};
use nc_core::{
    AuthConfig, AuthMethod, ConnectParams, ConnectionConfig, ConnectionId, DangerReason,
    DataSourceKind, Driver, Endpoint, Environment, Paradigm, ResolvedSecrets, StatementKind,
    TlsConfig, codes,
};
use nc_testkit::FakeKv;
use std::time::{Duration, Instant};

fn b(s: &[u8]) -> KvBytes {
    KvBytes(s.to_vec())
}

fn params(read_only: bool) -> ConnectParams {
    ConnectParams {
        config: ConnectionConfig {
            id: ConnectionId::new(),
            name: "fake-redis".into(),
            kind: DataSourceKind::Redis,
            group_id: None,
            environment: Environment::Dev,
            read_only,
            endpoint: Endpoint::Tcp {
                host: "localhost".into(),
                port: 6379,
            },
            auth: AuthConfig {
                username: None,
                method: AuthMethod::None,
            },
            default_database: None,
            tls: TlsConfig::default(),
            ssh: None,
            timeouts: Default::default(),
            options: Default::default(),
        },
        tcp_override: None,
        secrets: ResolvedSecrets::default(),
        tls: None,
    }
}

fn scan(cursor: Option<String>, limit: u32) -> ScanRequest {
    ScanRequest {
        db: 0,
        cursor,
        pattern: None,
        key_type: None,
        limit,
    }
}

#[tokio::test]
async fn fake_kv_scan_pages_and_records_ops() {
    let mut kv = FakeKv::new();
    for i in 0..25 {
        kv = kv.with_key(
            0,
            format!("user:{i:02}").as_bytes(),
            NewKeyValue::String(b(b"v")),
        );
    }
    kv = kv
        .with_key(
            0,
            b"\xff\xfe:\x00k",
            NewKeyValue::Hash(vec![(b(b"f"), b(b"v"))]),
        )
        .with_key(1, b"other", NewKeyValue::List(vec![b(b"a")]));

    // Pages of ten keys, cursor until the keyspace is done.
    let first = kv.scan(&scan(None, 10)).await.unwrap();
    assert_eq!(first.keys.len(), 10);
    let second = kv.scan(&scan(first.cursor.clone(), 10)).await.unwrap();
    assert_eq!(second.keys.len(), 10);
    let third = kv.scan(&scan(second.cursor.clone(), 10)).await.unwrap();
    assert_eq!(third.keys.len(), 6);
    assert_eq!(third.cursor, None);
    let all: Vec<_> = [first.keys, second.keys, third.keys].concat();
    assert!(
        all.iter()
            .any(|e| e.key == b(b"\xff\xfe:\x00k") && e.key_type == KeyType::Hash)
    );

    // A pattern and a type filter; one call reads up to `limit` matches.
    let req = ScanRequest {
        pattern: Some(b(b"user:1?")),
        key_type: Some(KeyType::String),
        ..scan(None, 1000)
    };
    let page = kv.scan(&req).await.unwrap();
    assert_eq!(page.keys.len(), 10);
    assert_eq!(page.cursor, None);

    // Writes are applied and recorded.
    let op = KvOp::SetString {
        key: b(b"user:00"),
        value: b(b"new"),
        keep_ttl: false,
    };
    assert_eq!(
        kv.apply(0, &op).await.unwrap(),
        KvReply::Simple("OK".into())
    );
    let page = kv
        .read_value(0, b"user:00", &ValueRequest::String { full: true })
        .await
        .unwrap();
    assert!(matches!(page, ValuePage::String { value } if value.bytes == b(b"new")));
    let rename = KvOp::Rename {
        key: b(b"user:00"),
        new_key: b(b"user:01"),
    };
    assert_eq!(
        kv.apply(0, &rename).await.unwrap_err().code,
        codes::REDIS_KEY_EXISTS
    );
    let delete = KvOp::Delete {
        keys: vec![b(b"user:00"), b(b"missing")],
    };
    assert_eq!(kv.apply(0, &delete).await.unwrap(), KvReply::Int(1));
    assert_eq!(kv.ops(), vec![op, rename, delete]);
    assert!(kv.key_info(0, b"user:00").await.unwrap().is_none());
}

#[tokio::test]
async fn fake_kv_read_value_windows_and_types() {
    let kv = FakeKv::new()
        .with_key(0, b"big", NewKeyValue::String(b(&vec![b'a'; 70_000])))
        .with_key(
            0,
            b"l",
            NewKeyValue::List((0..5).map(|i| b(format!("{i}").as_bytes())).collect()),
        )
        .with_key(
            0,
            b"z",
            NewKeyValue::ZSet(vec![(b(b"b"), "2".into()), (b(b"a"), "1".into())]),
        )
        .with_key(0, b"h", NewKeyValue::Hash(vec![(b(b"f"), b(b"\xff"))]));
    let ValuePage::String { value } = kv
        .read_value(0, b"big", &ValueRequest::String { full: false })
        .await
        .unwrap()
    else {
        panic!("string page");
    };
    assert_eq!((value.bytes.0.len(), value.len), (65_536, 70_000));
    let ValuePage::List {
        start,
        items,
        total,
    } = kv
        .read_value(0, b"l", &ValueRequest::List { start: 1, count: 2 })
        .await
        .unwrap()
    else {
        panic!("list page");
    };
    assert_eq!((start, total), (1, 5));
    assert_eq!(
        items.iter().map(|i| i.bytes.clone()).collect::<Vec<_>>(),
        [b(b"1"), b(b"2")]
    );
    let ValuePage::ZSet { items, total, .. } = kv
        .read_value(
            0,
            b"z",
            &ValueRequest::ZSet {
                start: 0,
                count: 10,
                rev: false,
            },
        )
        .await
        .unwrap()
    else {
        panic!("zset page");
    };
    assert_eq!(total, 2);
    assert_eq!(items[0].member.bytes, b(b"a"));
    assert_eq!(
        kv.read_value(0, b"h", &ValueRequest::List { start: 0, count: 1 })
            .await
            .unwrap_err()
            .code,
        codes::REDIS_WRONG_TYPE
    );
    assert_eq!(
        kv.read_value(
            0,
            b"h",
            &ValueRequest::HashField {
                field: b(b"nope"),
                full: false
            }
        )
        .await
        .unwrap_err()
        .code,
        codes::REDIS_KEY_NOT_FOUND
    );
    // A list element changed since it was read is not overwritten.
    let op = KvOp::ListSet {
        key: b(b"l"),
        index: 0,
        expected: b(b"stale"),
        value: b(b"x"),
    };
    assert_eq!(
        kv.apply(0, &op).await.unwrap_err().code,
        codes::REDIS_LIST_CHANGED
    );
    let create = KvOp::Create {
        key: b(b"h"),
        value: NewKeyValue::String(b(b"x")),
        ttl_ms: None,
    };
    assert_eq!(
        kv.apply(0, &create).await.unwrap_err().code,
        codes::REDIS_KEY_EXISTS
    );
}

#[tokio::test]
async fn fake_kv_hash_field_full_reads_the_whole_value_up_to_the_cap() {
    let kv = FakeKv::new()
        .with_key(
            0,
            b"h",
            NewKeyValue::Hash(vec![(b(b"f"), b(&vec![b'v'; 200_000]))]),
        )
        .with_key(
            0,
            b"huge",
            NewKeyValue::Hash(vec![(b(b"f"), b(&vec![b'w'; KV_FULL_VALUE_MAX + 1]))]),
        );
    let field = |full| ValueRequest::HashField {
        field: b(b"f"),
        full,
    };
    let ValuePage::Field { value } = kv.read_value(0, b"h", &field(false)).await.unwrap() else {
        panic!("field page");
    };
    assert_eq!((value.bytes.0.len(), value.len), (65_536, 200_000));
    let ValuePage::Field { value } = kv.read_value(0, b"h", &field(true)).await.unwrap() else {
        panic!("field page");
    };
    assert_eq!((value.bytes.0.len(), value.len), (200_000, 200_000));
    let err = kv.read_value(0, b"huge", &field(true)).await.unwrap_err();
    assert_eq!(err.code, codes::RUN_CELL_TOO_LARGE);
    assert_eq!(err.params["len"], (KV_FULL_VALUE_MAX + 1).to_string());
}

#[tokio::test]
async fn fake_kv_driver_connects_and_refuses_writes_when_read_only() {
    let kv = FakeKv::new().with_key(0, b"k", NewKeyValue::String(b(b"v")));
    assert_eq!(Driver::info(&kv).kind, DataSourceKind::Redis);
    assert_eq!(Driver::info(&kv).paradigm, Paradigm::KeyValue);
    let conn = kv.connect(params(true)).await.unwrap();
    let kvc = conn.as_key_value().expect("key-value connection");
    assert!(conn.as_sql().is_none());
    let op = KvOp::Persist { key: b(b"k") };
    assert_eq!(
        kvc.apply(0, &op).await.unwrap_err().code,
        codes::SAFETY_READ_ONLY_BLOCKED
    );
    assert!(kv.ops().is_empty());
    let mut console = kvc.open_console(0).await.unwrap();
    let set = vec![b"SET".to_vec(), b"k".to_vec(), b"x".to_vec()];
    assert_eq!(
        console.run(&set).await.unwrap_err().code,
        codes::SAFETY_READ_ONLY_BLOCKED
    );
    // The writable connection works.
    let conn = kv.connect(params(false)).await.unwrap();
    let kvc = conn.as_key_value().unwrap();
    assert_eq!(kvc.apply(0, &op).await.unwrap(), KvReply::Int(0));
}

#[tokio::test]
async fn fake_kv_console_runs_records_and_drops() {
    let kv = FakeKv::new().with_key(0, b"k", NewKeyValue::String(b(b"v")));
    let mut console = kv.open_console(0).await.unwrap();
    let line = |parts: &[&str]| {
        parts
            .iter()
            .map(|p| p.as_bytes().to_vec())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        console.run(&line(&["GET", "k"])).await.unwrap(),
        KvReply::Bulk(nc_core::kv::KvItem::from_prefix(b"v".to_vec(), 1))
    );
    assert_eq!(
        console.run(&line(&["select", "2"])).await.unwrap(),
        KvReply::Simple("OK".into())
    );
    assert_eq!(console.db(), 2);
    assert_eq!(
        console.run(&line(&["GET", "k"])).await.unwrap(),
        KvReply::Nil
    );
    assert_eq!(
        console.run(&line(&["MULTI"])).await.unwrap(),
        KvReply::Simple("OK".into())
    );
    assert!(console.in_multi());
    assert_eq!(
        console.run(&line(&["SET", "k", "2"])).await.unwrap(),
        KvReply::Simple("QUEUED".into())
    );
    assert_eq!(
        console.run(&line(&["EXEC"])).await.unwrap(),
        KvReply::Array(vec![KvReply::Simple("OK".into())])
    );
    assert!(!console.in_multi());
    assert_eq!(kv.console_lines().len(), 6);
    assert_eq!(kv.console_lines()[1], line(&["select", "2"]));

    kv.drop_console_after(1);
    assert_eq!(
        console.run(&line(&["PING"])).await.unwrap(),
        KvReply::Simple("PONG".into())
    );
    assert_eq!(
        console.run(&line(&["PING"])).await.unwrap_err().code,
        codes::SESSION_CONNECTION_LOST
    );
    assert!(!console.is_alive().await);
    assert_eq!(
        console.run(&line(&["PING"])).await.unwrap_err().code,
        codes::SESSION_CONNECTION_LOST
    );
}

#[tokio::test]
async fn fake_kv_console_stopper_ends_slow_run() {
    let kv = FakeKv::new();
    kv.slow_console(Duration::from_secs(10));
    let mut console = kv.open_console(0).await.unwrap();
    let stopper = console.stopper();
    let started = Instant::now();
    let stop = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        stopper.cancel().await.unwrap();
    });
    let err = console
        .run(&[b"BLPOP".to_vec(), b"k".to_vec(), b"0".to_vec()])
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::SESSION_CONNECTION_LOST);
    assert!(started.elapsed() < Duration::from_secs(5));
    stop.await.unwrap();
    assert!(!console.is_alive().await);
}

fn argv(line: &str) -> Vec<Vec<u8>> {
    nc_core::kv::parse_command_line(line).unwrap()
}

#[tokio::test]
async fn fake_kv_classify_uses_core_table() {
    let kv = FakeKv::new();
    assert_eq!(
        kv.classify(0, &argv("GET k")).await.unwrap(),
        StatementKind::Read
    );
    assert_eq!(
        kv.classify(0, &argv("set k v")).await.unwrap(),
        StatementKind::Write
    );
    let err = kv.classify(0, &argv("MONITOR")).await.unwrap_err();
    assert_eq!(err.code, "redis.command_refused");
    assert_eq!(err.params["command"], "MONITOR");
    // Commands outside the table count as writes.
    assert_eq!(
        kv.classify(0, &argv("JSON.GET k")).await.unwrap(),
        StatementKind::Write
    );
    assert_eq!(
        kv.classify(4, &argv("flushdb")).await.unwrap(),
        StatementKind::Dangerous(DangerReason::FlushDb { db: 4 })
    );
    // FLUSHALL names the connection it was opened as.
    let conn = kv.connect(params(false)).await.unwrap();
    let kvc = conn.as_key_value().unwrap();
    assert_eq!(
        kvc.classify(0, &argv("FLUSHALL")).await.unwrap(),
        StatementKind::Dangerous(DangerReason::FlushAll {
            name: "fake-redis".into()
        })
    );
}

#[tokio::test]
async fn fake_kv_console_judges_commands_with_core_table() {
    let kv = FakeKv::new().with_key(0, b"k", NewKeyValue::String(b(b"v")));
    let conn = kv.connect(params(true)).await.unwrap();
    let kvc = conn.as_key_value().unwrap();
    let mut console = kvc.open_console(0).await.unwrap();
    // Reads pass on a read-only console, writes (also queued ones) do not.
    assert_eq!(
        console.run(&argv("get k")).await.unwrap(),
        KvReply::Bulk(nc_core::kv::KvItem::from_prefix(b"v".to_vec(), 1))
    );
    assert_eq!(
        console.run(&argv("MULTI")).await.unwrap(),
        KvReply::Simple("OK".into())
    );
    assert_eq!(
        console.run(&argv("SeT k x")).await.unwrap_err().code,
        codes::SAFETY_READ_ONLY_BLOCKED
    );
    assert_eq!(
        console.run(&argv("EXEC")).await.unwrap(),
        KvReply::Array(vec![])
    );
    // Refused commands are refused on a writable console too.
    let conn = kv.connect(params(false)).await.unwrap();
    let mut console = conn.as_key_value().unwrap().open_console(0).await.unwrap();
    let err = console.run(&argv("keys *")).await.unwrap_err();
    assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED);
    assert_eq!(err.params["command"], "KEYS");
}

#[tokio::test]
async fn fake_kv_console_db_follows_queued_select() {
    let kv = FakeKv::new();
    let conn = kv.connect(params(false)).await.unwrap();
    let kvc = conn.as_key_value().unwrap();
    let mut console = kvc.open_console(0).await.unwrap();
    let flushdb = |db| StatementKind::Dangerous(DangerReason::FlushDb { db });

    // A queued SELECT moves the commands queued after it; DISCARD undoes it.
    console.run(&argv("MULTI")).await.unwrap();
    console.run(&argv("SELECT 9")).await.unwrap();
    assert_eq!(console.db(), 9);
    assert_eq!(
        kvc.classify(console.db(), &argv("FLUSHDB")).await.unwrap(),
        flushdb(9)
    );
    console.run(&argv("DISCARD")).await.unwrap();
    assert_eq!(console.db(), 0);

    // A queued SELECT the server would reject at EXEC is refused up front:
    // nothing is queued and the db stays, so FLUSHDB names the real db.
    console.run(&argv("MULTI")).await.unwrap();
    let err = console.run(&argv("SELECT 16")).await.unwrap_err();
    assert_eq!(err.code, codes::DB_UNKNOWN_DATABASE);
    for bad in ["SELECT 01", "SELECT +1", "SELECT -1"] {
        let err = console.run(&argv(bad)).await.unwrap_err();
        assert_eq!(err.code, codes::REDIS_COMMAND_REFUSED, "{bad}");
        assert_eq!(err.params["command"], "SELECT", "{bad}");
    }
    assert_eq!(console.db(), 0);
    assert_eq!(
        kvc.classify(console.db(), &argv("FLUSHDB")).await.unwrap(),
        flushdb(0)
    );
    console.run(&argv("DISCARD")).await.unwrap();

    // After EXEC the session is in the last queued SELECT, and the queued
    // commands ran where their SELECT put them.
    console.run(&argv("MULTI")).await.unwrap();
    console.run(&argv("SELECT 3")).await.unwrap();
    console.run(&argv("SET k v")).await.unwrap();
    console.run(&argv("SELECT 15")).await.unwrap();
    assert_eq!(console.db(), 15);
    let reply = console.run(&argv("EXEC")).await.unwrap();
    assert!(
        matches!(&reply, KvReply::Array(r) if r.len() == 3),
        "{reply:?}"
    );
    assert_eq!(console.db(), 15);
    console.run(&argv("SELECT 3")).await.unwrap();
    assert_eq!(
        console.run(&argv("GET k")).await.unwrap(),
        KvReply::Bulk(nc_core::kv::KvItem::from_prefix(b"v".to_vec(), 1))
    );
}
