use super::*;
use chrono::Utc;
use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment,
    GroupId, SecretKey, SecretKind, Timeouts, TlsConfig,
};
use nc_secrets::{ProfileKey, SecretStore};
use secrecy::{ExposeSecret, SecretString};
use std::collections::BTreeMap;

fn db() -> (tempfile::TempDir, ProfileDb) {
    let dir = tempfile::tempdir().unwrap();
    let db = ProfileDb::create(&dir.path().join("p.db"), &ProfileKey::generate()).unwrap();
    (dir, db)
}

fn conn(name: &str) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: name.into(),
        kind: DataSourceKind::Postgres,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint: Endpoint::Tcp {
            host: "localhost".into(),
            port: 5432,
        },
        auth: AuthConfig {
            username: Some("u".into()),
            method: AuthMethod::Password,
        },
        default_database: None,
        tls: TlsConfig::default(),
        ssh: None,
        timeouts: Timeouts::default(),
        options: BTreeMap::new(),
    }
}

fn key(c: ConnectionId, kind: SecretKind) -> SecretKey {
    SecretKey {
        connection_id: c,
        kind,
    }
}

fn hist(sql: &str) -> HistoryEntry {
    HistoryEntry {
        id: None,
        connection_id: None,
        database: None,
        sql: sql.into(),
        executed_at: Utc::now(),
        duration_ms: 3,
        ok: true,
        rows: Some(1),
        language: HistoryLanguage::Sql,
    }
}

fn hist_in(language: HistoryLanguage, text: &str) -> HistoryEntry {
    HistoryEntry {
        language,
        ..hist(text)
    }
}

#[test]
fn connection_upsert_list_get_delete() {
    let (_d, db) = db();
    let mut c = conn("a");
    ConnectionRepo::upsert(&db, &c).unwrap();
    assert_eq!(ConnectionRepo::list(&db).unwrap(), vec![c.clone()]);
    c.name = "renamed".into();
    ConnectionRepo::upsert(&db, &c).unwrap();
    assert_eq!(ConnectionRepo::list(&db).unwrap().len(), 1);
    assert_eq!(ConnectionRepo::get(&db, c.id).unwrap(), Some(c.clone()));
    ConnectionRepo::delete(&db, c.id).unwrap();
    assert_eq!(ConnectionRepo::get(&db, c.id).unwrap(), None);
    assert!(ConnectionRepo::list(&db).unwrap().is_empty());
}

#[test]
fn delete_connection_removes_secrets() {
    let (_d, db) = db();
    let c = conn("a");
    ConnectionRepo::upsert(&db, &c).unwrap();
    let store = ProfileDbSecretStore::new(db.clone());
    let k = key(c.id, SecretKind::DbPassword);
    store.set(&k, SecretString::from("pw")).unwrap();
    ConnectionRepo::delete(&db, c.id).unwrap();
    assert!(!store.has(&k).unwrap());
}

#[test]
fn duplicate_connection_copies_secrets_and_renames() {
    let (_d, db) = db();
    let c = conn("a");
    ConnectionRepo::upsert(&db, &c).unwrap();
    let store = ProfileDbSecretStore::new(db.clone());
    store
        .set(&key(c.id, SecretKind::DbPassword), SecretString::from("pw"))
        .unwrap();
    let d2 = ConnectionRepo::duplicate(&db, c.id).unwrap();
    assert_eq!(d2.name, "a (2)");
    assert_ne!(d2.id, c.id);
    let d3 = ConnectionRepo::duplicate(&db, c.id).unwrap();
    assert_eq!(d3.name, "a (3)");
    let got = store
        .get(&key(d2.id, SecretKind::DbPassword))
        .unwrap()
        .unwrap();
    assert_eq!(got.expose_secret(), "pw");
    assert!(store.has(&key(c.id, SecretKind::DbPassword)).unwrap());
    assert_eq!(ConnectionRepo::list(&db).unwrap().len(), 3);
}

#[test]
fn delete_group_reparents_children() {
    let (_d, db) = db();
    let root = Group {
        id: GroupId::new(),
        name: "root".into(),
        parent_id: None,
        sort: 0,
    };
    let mid = Group {
        id: GroupId::new(),
        name: "mid".into(),
        parent_id: Some(root.id),
        sort: 1,
    };
    let leaf = Group {
        id: GroupId::new(),
        name: "leaf".into(),
        parent_id: Some(mid.id),
        sort: 2,
    };
    for g in [&root, &mid, &leaf] {
        GroupRepo::upsert(&db, g).unwrap();
    }
    let mut c = conn("c");
    c.group_id = Some(mid.id);
    ConnectionRepo::upsert(&db, &c).unwrap();

    GroupRepo::delete(&db, mid.id).unwrap();
    let groups = GroupRepo::list(&db).unwrap();
    assert_eq!(groups.len(), 2);
    let leaf_now = groups.iter().find(|g| g.id == leaf.id).unwrap();
    assert_eq!(leaf_now.parent_id, Some(root.id));
    assert_eq!(
        ConnectionRepo::get(&db, c.id).unwrap().unwrap().group_id,
        Some(root.id)
    );

    GroupRepo::delete(&db, root.id).unwrap();
    let groups = GroupRepo::list(&db).unwrap();
    assert_eq!(groups[0].parent_id, None);
    assert_eq!(
        ConnectionRepo::get(&db, c.id).unwrap().unwrap().group_id,
        None
    );
}

#[test]
fn delete_group_reports_an_unreadable_parent_instead_of_moving_to_root() {
    let (_d, db) = db();
    let root = Group {
        id: GroupId::new(),
        name: "root".into(),
        parent_id: None,
        sort: 0,
    };
    let mid = Group {
        id: GroupId::new(),
        name: "mid".into(),
        parent_id: Some(root.id),
        sort: 1,
    };
    for g in [&root, &mid] {
        GroupRepo::upsert(&db, g).unwrap();
    }
    // A parent id that cannot be read as text: the lookup fails.
    {
        let conn = db.conn();
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        conn.execute(
            "UPDATE groups SET parent_id = X'00FF' WHERE id = ?1",
            [mid.id.to_string()],
        )
        .unwrap();
    }
    let e = GroupRepo::delete(&db, mid.id).unwrap_err();
    assert_eq!(e.code, nc_core::codes::PROFILE_DB);
    let left: i64 = db
        .conn()
        .query_row("SELECT count(*) FROM groups", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 2, "nothing deleted");
}

#[test]
fn secret_store_set_get_has_delete() {
    let (_d, db) = db();
    let store = ProfileDbSecretStore::new(db);
    let c = ConnectionId::new();
    let k1 = key(c, SecretKind::DbPassword);
    let k2 = key(c, SecretKind::SshPassword);
    assert!(!store.has(&k1).unwrap());
    assert!(store.get(&k1).unwrap().is_none());
    store.set(&k1, SecretString::from("one")).unwrap();
    store.set(&k1, SecretString::from("päss")).unwrap();
    store.set(&k2, SecretString::from("two")).unwrap();
    assert!(store.has(&k1).unwrap());
    assert_eq!(store.get(&k1).unwrap().unwrap().expose_secret(), "päss");
    store.delete(&k1).unwrap();
    assert!(!store.has(&k1).unwrap());
    assert!(store.has(&k2).unwrap());
    store.delete_all_for(c).unwrap();
    assert!(!store.has(&k2).unwrap());
}

#[test]
fn known_hosts_import_openssh_skips_hashed_and_markers() {
    let (_d, db) = db();
    let key_b64 = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
    let content = format!(
        "# comment\n\
         example.com,10.0.0.1 ssh-ed25519 {key_b64} me@box\n\
         [git.example.com]:2222 ssh-ed25519 {key_b64}\n\
         |1|abc=|def= ssh-ed25519 {key_b64}\n\
         @cert-authority *.x.com ssh-ed25519 {key_b64}\n\
         @revoked bad.com ssh-ed25519 {key_b64}\n\
         \n\
         garbage\n"
    );
    let n = KnownHostRepo::import_openssh(&db, &content).unwrap();
    assert_eq!(n, 3);
    let h = KnownHostRepo::get(&db, "example.com", 22).unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].key_type, "ssh-ed25519");
    assert_eq!(h[0].public_key_b64, key_b64);
    assert!(h[0].fingerprint_sha256.starts_with("SHA256:"));
    assert!(!h[0].fingerprint_sha256.ends_with('='));
    assert_eq!(KnownHostRepo::get(&db, "10.0.0.1", 22).unwrap().len(), 1);
    assert_eq!(
        KnownHostRepo::get(&db, "git.example.com", 2222)
            .unwrap()
            .len(),
        1
    );
    assert!(KnownHostRepo::get(&db, "bad.com", 22).unwrap().is_empty());
    // upsert: re-import does not duplicate
    KnownHostRepo::import_openssh(&db, &content).unwrap();
    assert_eq!(KnownHostRepo::get(&db, "example.com", 22).unwrap().len(), 1);
}

#[test]
fn known_hosts_list_and_delete_one_key() {
    let (_d, db) = db();
    let mk = |host: &str, port: u16, key_type: &str| KnownHost {
        host: host.into(),
        port,
        key_type: key_type.into(),
        fingerprint_sha256: format!("SHA256:{host}{port}{key_type}"),
        public_key_b64: "AAAA".into(),
    };
    let a = mk("b.example", 22, "ssh-ed25519");
    let b = mk("a.example", 2222, "ssh-rsa");
    let c = mk("a.example", 2222, "ssh-ed25519");
    for h in [&a, &b, &c] {
        KnownHostRepo::upsert(&db, h).unwrap();
    }
    assert_eq!(
        KnownHostRepo::list(&db).unwrap(),
        vec![c.clone(), b.clone(), a.clone()]
    );
    KnownHostRepo::delete(&db, "a.example", 2222, "ssh-rsa").unwrap();
    assert_eq!(KnownHostRepo::list(&db).unwrap(), vec![c, a]);
    // Deleting a key that is not stored is not an error.
    KnownHostRepo::delete(&db, "nope", 22, "ssh-rsa").unwrap();
}

#[test]
fn saved_queries_crud_and_filter() {
    let (_d, db) = db();
    let c1 = ConnectionId::new();
    let mk = |name: &str, c: Option<ConnectionId>| SavedQuery {
        id: uuid::Uuid::new_v4(),
        name: name.into(),
        connection_id: c,
        database: Some("d".into()),
        sql: "select 1".into(),
        updated_at: Utc::now(),
    };
    let a = mk("a", Some(c1));
    let b = mk("b", None);
    let c = mk("c", Some(ConnectionId::new()));
    for q in [&a, &b, &c] {
        SavedQueryRepo::upsert(&db, q).unwrap();
    }
    assert_eq!(SavedQueryRepo::list(&db, None).unwrap().len(), 3);
    let mine = SavedQueryRepo::list(&db, Some(c1)).unwrap();
    let names: Vec<_> = mine.iter().map(|q| q.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b"]);
    SavedQueryRepo::delete(&db, a.id).unwrap();
    assert_eq!(SavedQueryRepo::list(&db, Some(c1)).unwrap().len(), 1);
}

#[test]
fn history_redacts_passwords() {
    let (_d, db) = db();
    HistoryRepo::record(&db, hist("CREATE USER x IDENTIFIED BY 'pw123'")).unwrap();
    let found = HistoryRepo::search(&db, "create user", 10, None).unwrap();
    assert_eq!(found.len(), 1);
    assert!(!found[0].sql.contains("pw123"));
    assert!(found[0].id.is_some());
    assert!(
        HistoryRepo::search(&db, "pw123", 10, None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn history_search_escapes_wildcards_and_orders_newest_first() {
    let (_d, db) = db();
    HistoryRepo::record(&db, hist("select 100%")).unwrap();
    HistoryRepo::record(&db, hist("select 1000")).unwrap();
    HistoryRepo::record(&db, hist("SELECT 2")).unwrap();
    assert_eq!(HistoryRepo::search(&db, "100%", 10, None).unwrap().len(), 1);
    assert_eq!(HistoryRepo::search(&db, "_", 10, None).unwrap().len(), 0);
    let all = HistoryRepo::search(&db, "select", 2, None).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].sql, "SELECT 2");
    HistoryRepo::clear(&db).unwrap();
    assert!(HistoryRepo::search(&db, "", 10, None).unwrap().is_empty());
}

#[test]
fn history_search_folds_vietnamese_case() {
    let (_d, db) = db();
    HistoryRepo::record(&db, hist("SELECT * FROM khach WHERE ten = 'Đức Ánh'")).unwrap();
    HistoryRepo::record(&db, hist("SELECT 'ĐƯỜNG'")).unwrap();
    for q in ["đức", "ĐỨC", "đức ánh", "Ánh", "đường"] {
        assert_eq!(
            HistoryRepo::search(&db, q, 10, None).unwrap().len(),
            1,
            "{q}"
        );
    }
    assert!(
        HistoryRepo::search(&db, "duc", 10, None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn history_search_filters_by_language() {
    let (_d, db) = db();
    HistoryRepo::record(&db, hist_in(HistoryLanguage::Sql, "SELECT 'get'")).unwrap();
    HistoryRepo::record(&db, hist_in(HistoryLanguage::Redis, "GET user:1")).unwrap();
    HistoryRepo::record(
        &db,
        hist_in(
            HistoryLanguage::Mongo,
            r#"{"find":"users","filter":{"get":1}}"#,
        ),
    )
    .unwrap();
    let langs = |language: Option<HistoryLanguage>| -> Vec<HistoryLanguage> {
        HistoryRepo::search(&db, "get", 10, language)
            .unwrap()
            .into_iter()
            .map(|h| h.language)
            .collect()
    };
    // `None` is every language, newest first; each language stored as given.
    assert_eq!(
        langs(None),
        vec![
            HistoryLanguage::Mongo,
            HistoryLanguage::Redis,
            HistoryLanguage::Sql
        ]
    );
    for l in [
        HistoryLanguage::Sql,
        HistoryLanguage::Redis,
        HistoryLanguage::Mongo,
    ] {
        assert_eq!(langs(Some(l)), vec![l]);
    }
    // The text filter still applies within a language.
    assert!(
        HistoryRepo::search(&db, "user:1", 10, Some(HistoryLanguage::Sql))
            .unwrap()
            .is_empty()
    );
    let stored: Vec<String> = db
        .conn()
        .prepare("SELECT language FROM query_history ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored, ["sql", "redis", "mongo"]);
}

#[test]
fn history_redis_line_is_redacted() {
    let (_d, db) = db();
    HistoryRepo::record(
        &db,
        hist_in(
            HistoryLanguage::Redis,
            "CONFIG SET maxmemory 1gb requirepass s3cr3t",
        ),
    )
    .unwrap();
    let found = HistoryRepo::search(&db, "config set", 10, Some(HistoryLanguage::Redis)).unwrap();
    assert_eq!(found.len(), 1);
    assert!(!found[0].sql.contains("s3cr3t"), "{}", found[0].sql);
    assert!(found[0].sql.contains("maxmemory 1gb"), "{}", found[0].sql);
    assert!(
        HistoryRepo::search(&db, "s3cr3t", 10, None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn history_redis_line_is_redacted_as_one_command() {
    // The console reads `\n` and a lone `\r` as spaces, so a Redis line that
    // holds them is still one command; a SQL entry stays line by line.
    let (_d, db) = db();
    for line in [
        "CONFIG SET maxmemory 1gb\nrequirepass s3cr3t",
        "ACL SETUSER bob on\n>s3cr3t",
        "CONFIG SET requirepass s3\u{a0}cr3t",
    ] {
        HistoryRepo::record(&db, hist_in(HistoryLanguage::Redis, line)).unwrap();
    }
    HistoryRepo::record(
        &db,
        hist_in(HistoryLanguage::Sql, "SELECT 1\nrequirepass x"),
    )
    .unwrap();
    let all = HistoryRepo::search(&db, "", 10, None).unwrap();
    assert_eq!(all.len(), 4);
    for e in &all {
        assert!(!e.sql.contains("cr3t"), "{:?}", e.sql);
    }
    assert!(all.iter().any(|e| e.sql == "SELECT 1\nrequirepass x"));
    assert!(all.iter().any(|e| e.sql == "ACL SETUSER bob on\n>***"));
}

#[test]
fn history_disabled_records_nothing() {
    let (_d, db) = db();
    assert!(ProfileSettingsRepo::history_enabled(&db).unwrap());
    ProfileSettingsRepo::set_history_enabled(&db, false).unwrap();
    assert!(!ProfileSettingsRepo::history_enabled(&db).unwrap());
    HistoryRepo::record(&db, hist("select 1")).unwrap();
    assert!(HistoryRepo::search(&db, "", 10, None).unwrap().is_empty());
    ProfileSettingsRepo::set_history_enabled(&db, true).unwrap();
    HistoryRepo::record(&db, hist("select 1")).unwrap();
    assert_eq!(HistoryRepo::search(&db, "", 10, None).unwrap().len(), 1);
}

#[test]
fn continue_on_error_defaults_off_and_persists() {
    let (_d, db) = db();
    assert!(!ProfileSettingsRepo::continue_on_error(&db).unwrap());
    ProfileSettingsRepo::set_continue_on_error(&db, true).unwrap();
    assert!(ProfileSettingsRepo::continue_on_error(&db).unwrap());
    ProfileSettingsRepo::set_continue_on_error(&db, false).unwrap();
    assert!(!ProfileSettingsRepo::continue_on_error(&db).unwrap());
    // Stored under its documented key, next to the history switch.
    ProfileSettingsRepo::set_history_enabled(&db, false).unwrap();
    let all = ProfileSettingsRepo::all_on(&db.conn()).unwrap();
    assert_eq!(all["run.continue_on_error"], "false");
    assert_eq!(all["history_enabled"], "false");
}

#[test]
fn lock_timeout_setting_defaults_and_bounds() {
    let (_d, db) = db();
    assert_eq!(ProfileSettingsRepo::ddl_lock_timeout_secs(&db).unwrap(), 5);
    for bad in [0, 601] {
        let e = ProfileSettingsRepo::set_ddl_lock_timeout_secs(&db, bad).unwrap_err();
        assert_eq!(e.code, nc_core::codes::SETTINGS_INVALID_LOCK_TIMEOUT);
        assert_eq!(
            (e.params["min"].as_str(), e.params["max"].as_str()),
            ("1", "600")
        );
    }
    assert_eq!(ProfileSettingsRepo::ddl_lock_timeout_secs(&db).unwrap(), 5);
    ProfileSettingsRepo::set_ddl_lock_timeout_secs(&db, 30).unwrap();
    assert_eq!(ProfileSettingsRepo::ddl_lock_timeout_secs(&db).unwrap(), 30);
    for edge in [1, 600] {
        ProfileSettingsRepo::set_ddl_lock_timeout_secs(&db, edge).unwrap();
        assert_eq!(
            ProfileSettingsRepo::ddl_lock_timeout_secs(&db).unwrap(),
            edge
        );
    }
    let all = ProfileSettingsRepo::all_on(&db.conn()).unwrap();
    assert_eq!(all["ddl.lock_timeout_secs"], "600");
}

#[test]
fn tabs_save_all_replaces_previous() {
    let (_d, db) = db();
    let tab = |id: &str, pos: i32| EditorTab {
        id: id.into(),
        position: pos,
        title: format!("t{id}"),
        connection_id: None,
        database: None,
        content: "select 'é'".into(),
        cursor: 4,
        saved_query_id: (id == "c").then(|| "q-1".to_owned()),
        missing_database: (id == "c").then(|| "gone".to_owned()),
        missing_dismissed: id == "c",
        kind: EditorTabKind::Sql,
    };
    TabRepo::save_all(&db, &[tab("a", 1), tab("b", 0)], &[]).unwrap();
    let ids: Vec<_> = TabRepo::load_all(&db)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, vec!["b", "a"]);
    TabRepo::save_all(&db, &[tab("c", 0)], &[]).unwrap();
    let loaded = TabRepo::load_all(&db).unwrap();
    assert_eq!(loaded, vec![tab("c", 0)]);
    TabRepo::save_all(&db, &[], &[]).unwrap();
    assert!(TabRepo::load_all(&db).unwrap().is_empty());
}

#[test]
fn tabs_save_all_leaves_kept_rows_untouched() {
    let (_d, db) = db();
    let tab = |id: &str, content: &str| EditorTab {
        id: id.into(),
        position: 0,
        title: format!("t{id}"),
        connection_id: Some(ConnectionId::new()),
        database: Some("shop".into()),
        content: content.into(),
        cursor: 0,
        saved_query_id: None,
        missing_database: None,
        missing_dismissed: false,
        kind: EditorTabKind::TableDesign,
    };
    let bad = tab("bad", "{garbled");
    TabRepo::save_all(&db, &[bad.clone(), tab("old", "{}")], &[]).unwrap();
    let new = tab("new", "{}");
    // A kept id that is not stored is ignored.
    let keep = ["bad".to_owned(), "absent".to_owned()];
    TabRepo::save_all(&db, std::slice::from_ref(&new), &keep).unwrap();
    assert_eq!(TabRepo::load_all(&db).unwrap(), [bad.clone(), new]);
    TabRepo::save_all(&db, &[], &keep).unwrap();
    assert_eq!(TabRepo::load_all(&db).unwrap(), [bad]);
}

#[test]
fn tabs_roundtrip_mongo_query_and_collection_kinds() {
    let (_d, db) = db();
    let tab = |id: &str, position: i32, kind: EditorTabKind, content: &str| EditorTab {
        id: id.into(),
        position,
        title: format!("t{id}"),
        connection_id: Some(ConnectionId::new()),
        database: Some("shop".into()),
        content: content.into(),
        cursor: 0,
        saved_query_id: None,
        missing_database: None,
        missing_dismissed: false,
        kind,
    };
    let tabs = vec![
        tab("a", 0, EditorTabKind::Sql, "SELECT 1"),
        tab(
            "b",
            1,
            EditorTabKind::MongoQuery,
            r#"{"op":"find","collection":"users","filter":"{}"}"#,
        ),
        tab(
            "c",
            2,
            EditorTabKind::MongoCollection,
            r#"{"collection":"orders","filter":"{\"total\":{\"$gt\":10}}","projection":"","sort":"{\"_id\":-1}","skip":0,"limit":500}"#,
        ),
    ];
    TabRepo::save_all(&db, &tabs, &[]).unwrap();
    assert_eq!(TabRepo::load_all(&db).unwrap(), tabs);
    let stored: Vec<String> = db
        .conn()
        .prepare("SELECT kind FROM editor_tabs ORDER BY position")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored, ["sql", "mongo_query", "mongo_collection"]);
    // The IPC/bundle spelling matches the stored one, and a tab without a
    // kind (written before Phase 2) is a SQL tab.
    assert_eq!(
        serde_json::to_value(EditorTabKind::MongoCollection).unwrap(),
        "mongo_collection"
    );
    let mut old = serde_json::to_value(&tabs[0]).unwrap();
    old.as_object_mut().unwrap().remove("kind");
    let old: EditorTab = serde_json::from_value(old).unwrap();
    assert_eq!(old.kind, EditorTabKind::Sql);
}

#[test]
fn tabs_roundtrip_table_design_and_object_edit_kinds() {
    let (_d, db) = db();
    let tab = |id: &str, position: i32, kind: EditorTabKind| EditorTab {
        id: id.into(),
        position,
        title: format!("t{id}"),
        connection_id: Some(ConnectionId::new()),
        database: Some("shop".into()),
        content: "{}".into(),
        cursor: 0,
        saved_query_id: None,
        missing_database: None,
        missing_dismissed: false,
        kind,
    };
    let tabs = vec![
        tab("a", 0, EditorTabKind::TableDesign),
        tab("b", 1, EditorTabKind::ObjectEdit),
    ];
    TabRepo::save_all(&db, &tabs, &[]).unwrap();
    assert_eq!(TabRepo::load_all(&db).unwrap(), tabs);
    let stored: Vec<String> = db
        .conn()
        .prepare("SELECT kind FROM editor_tabs ORDER BY position")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored, ["table_design", "object_edit"]);
    // The IPC spelling matches the stored one.
    assert_eq!(
        serde_json::to_value([EditorTabKind::TableDesign, EditorTabKind::ObjectEdit]).unwrap(),
        serde_json::json!(stored)
    );
}

#[test]
fn unknown_stored_language_or_kind_is_a_db_error() {
    let (_d, db) = db();
    HistoryRepo::record(&db, hist("SELECT 1")).unwrap();
    TabRepo::save_all(
        &db,
        &[EditorTab {
            id: "a".into(),
            position: 0,
            title: "t".into(),
            connection_id: None,
            database: None,
            content: String::new(),
            cursor: 0,
            saved_query_id: None,
            missing_database: None,
            missing_dismissed: false,
            kind: EditorTabKind::Sql,
        }],
        &[],
    )
    .unwrap();
    db.conn()
        .execute_batch(
            "UPDATE query_history SET language = 'cql'; UPDATE editor_tabs SET kind = 'cql';",
        )
        .unwrap();
    let e = HistoryRepo::search(&db, "", 10, None).unwrap_err();
    assert_eq!(e.code, nc_core::codes::PROFILE_DB);
    assert_eq!(
        TabRepo::load_all(&db).unwrap_err().code,
        nc_core::codes::PROFILE_DB
    );
}

#[test]
fn save_with_secrets_sets_clears_and_keeps_in_one_go() {
    let (_d, db) = db();
    let store = ProfileDbSecretStore::new(db.clone());
    let mut c = conn("a");
    let pw = |s: &str| Some(SecretString::from(s.to_owned()));
    ConnectionRepo::save_with_secrets(
        &db,
        &c,
        &[
            (SecretKind::DbPassword, pw("db-pass")),
            (SecretKind::SshPassword, pw("ssh-pass")),
        ],
    )
    .unwrap();
    assert_eq!(ConnectionRepo::get(&db, c.id).unwrap(), Some(c.clone()));

    // Not listed = kept; `None` = deleted; `Some` = replaced.
    c.name = "b".into();
    ConnectionRepo::save_with_secrets(
        &db,
        &c,
        &[
            (SecretKind::SshPassword, None),
            (SecretKind::TlsClientKey, pw("pem")),
        ],
    )
    .unwrap();
    assert_eq!(ConnectionRepo::get(&db, c.id).unwrap().unwrap().name, "b");
    let get = |k| {
        store
            .get(&key(c.id, k))
            .unwrap()
            .map(|s| s.expose_secret().to_owned())
    };
    assert_eq!(get(SecretKind::DbPassword).as_deref(), Some("db-pass"));
    assert_eq!(get(SecretKind::SshPassword), None);
    assert_eq!(get(SecretKind::TlsClientKey).as_deref(), Some("pem"));
}
