use super::export::{MAX_SSH_KEY_BYTES, encrypt, export_with_work_factor};
use super::import::decrypt_bundle;
use super::import::missing_key_path_with;
use super::key_path::expand_key_path;
use super::*;
use crate::{
    ConnectionRepo, Group, GroupRepo, HistoryEntry, HistoryLanguage, HistoryRepo, KnownHost,
    KnownHostRepo, NewProtection, OpenProfile, ProfileDb, ProfileDbSecretStore, ProfileManager,
    ProfileMeta, ProfileSettingsRepo, ProtectionKind, SavedQuery, SavedQueryRepo,
};
use chrono::Utc;
use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment,
    GroupId, ProfileId, SecretKey, SecretKind, SshAuth, SshConfig, Timeouts, TlsConfig, codes,
};
use nc_secrets::{InMemoryKeyVault, KeyVault, ProfileKey, SecretStore};
use secrecy::{ExposeSecret, SecretString};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

const PASS: &str = "correct horse battery";
/// Low scrypt work factor so tests stay fast; production uses age's default.
const TEST_WF: u8 = 2;

fn pass(s: &str) -> SecretString {
    SecretString::from(s)
}

fn profile(dir: &Path, name: &str) -> OpenProfile {
    let db = ProfileDb::create(&dir.join(format!("{name}.db")), &ProfileKey::generate()).unwrap();
    OpenProfile {
        meta: ProfileMeta {
            id: ProfileId::new(),
            name: name.into(),
            protection: ProtectionKind::OsKeychain,
            created_at: Utc::now(),
        },
        db,
    }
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
            host: "db.internal".into(),
            port: 5432,
        },
        auth: AuthConfig {
            username: Some("app".into()),
            method: AuthMethod::Password,
        },
        default_database: None,
        tls: TlsConfig::default(),
        ssh: None,
        timeouts: Timeouts::default(),
        options: BTreeMap::new(),
    }
}

fn ssh_conn(name: &str, key_path: &Path) -> ConnectionConfig {
    let mut c = conn(name);
    c.ssh = Some(SshConfig {
        host: "bastion".into(),
        port: 22,
        username: "ops".into(),
        auth: SshAuth::PrivateKeyFile {
            path: key_path.to_path_buf(),
        },
        keepalive_secs: 30,
    });
    c
}

fn key(c: ConnectionId, kind: SecretKind) -> SecretKey {
    SecretKey {
        connection_id: c,
        kind,
    }
}

fn add(p: &OpenProfile, c: &ConnectionConfig, secrets: &[(SecretKind, &str)]) {
    ConnectionRepo::upsert(&p.db, c).unwrap();
    let store = ProfileDbSecretStore::new(p.db.clone());
    for (k, v) in secrets {
        store.set(&key(c.id, *k), pass(v)).unwrap();
    }
}

fn secret(p: &OpenProfile, c: ConnectionId, kind: SecretKind) -> Option<String> {
    ProfileDbSecretStore::new(p.db.clone())
        .get(&key(c, kind))
        .unwrap()
        .map(|s| s.expose_secret().to_owned())
}

fn export(p: &OpenProfile, opts: &ExportOptions) -> Vec<u8> {
    export_with_work_factor(p, opts, &pass(PASS), Some(TEST_WF)).unwrap()
}

fn roundtrip(p: &OpenProfile, opts: &ExportOptions) -> ProfileBundle {
    read_bundle(&export(p, opts), &pass(PASS)).unwrap()
}

fn hist(sql: &str, c: Option<ConnectionId>) -> HistoryEntry {
    HistoryEntry {
        id: None,
        connection_id: c,
        database: None,
        sql: sql.into(),
        executed_at: Utc::now(),
        duration_ms: 1,
        ok: true,
        rows: None,
        language: HistoryLanguage::Sql,
    }
}

fn saved(name: &str, c: Option<ConnectionId>) -> SavedQuery {
    SavedQuery {
        id: Uuid::new_v4(),
        name: name.into(),
        connection_id: c,
        database: None,
        sql: "SELECT 1".into(),
        updated_at: Utc::now(),
    }
}

fn host(fp: &str) -> KnownHost {
    KnownHost {
        host: "bastion".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint_sha256: fp.into(),
        public_key_b64: "AAAA".into(),
    }
}

fn empty_bundle(connections: Vec<BundledConnection>) -> ProfileBundle {
    ProfileBundle {
        format_version: FORMAT_VERSION,
        app_version: "0.1.0".into(),
        exported_at: Utc::now(),
        profile: BundledProfile {
            name: "Team".into(),
            settings: BTreeMap::new(),
        },
        groups: Vec::new(),
        connections,
        known_hosts: Vec::new(),
        saved_queries: Vec::new(),
        query_history: Vec::new(),
    }
}

fn bundled(c: &ConnectionConfig, secrets: &[(SecretKind, &str)]) -> BundledConnection {
    BundledConnection {
        config: c.clone(),
        secrets: secrets.iter().map(|(k, v)| (*k, pass(v))).collect(),
    }
}

fn code_of<T: std::fmt::Debug>(r: nc_core::NcResult<T>) -> nc_core::NcError {
    r.expect_err("expected an error")
}

#[test]
fn export_rejects_short_passphrase() {
    let e = code_of(validate_export_passphrase(&pass("12345678901")));
    assert_eq!(e.code, codes::PROFILE_EXPORT_WEAK_PASSPHRASE);
    assert_eq!(e.params["min"], "12");
    // 12 characters, more than 12 bytes.
    validate_export_passphrase(&pass("mậtkhẩu12345")).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let p = profile(dir.path(), "a");
    let e = code_of(export_profile(
        &p,
        &ExportOptions::default(),
        &pass("short"),
    ));
    assert_eq!(e.code, codes::PROFILE_EXPORT_WEAK_PASSPHRASE);
}

#[test]
fn export_import_roundtrip_with_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let (c1, c2) = (conn("one"), conn("two"));
    add(&a, &c1, &[(SecretKind::DbPassword, "pw-one-Sécret")]);
    add(
        &a,
        &c2,
        &[
            (SecretKind::DbPassword, "pw-two"),
            (SecretKind::SshKeyPassphrase, "kp-two"),
        ],
    );

    let bytes = export(&a, &ExportOptions::default());
    let bundle = read_bundle(&bytes, &pass(PASS)).unwrap();
    assert_eq!(bundle.format_version, FORMAT_VERSION);
    assert_eq!(bundle.profile.name, "a");

    let b = profile(dir.path(), "b");
    let report = apply_import(bundle, &b, &HashMap::new()).unwrap();
    assert_eq!(
        report,
        ImportReport {
            imported: 2,
            ..Default::default()
        }
    );
    assert_eq!(
        ConnectionRepo::list(&b.db).unwrap(),
        vec![c1.clone(), c2.clone()]
    );
    assert_eq!(
        secret(&b, c1.id, SecretKind::DbPassword).as_deref(),
        Some("pw-one-Sécret")
    );
    assert_eq!(
        secret(&b, c2.id, SecretKind::DbPassword).as_deref(),
        Some("pw-two")
    );
    assert_eq!(
        secret(&b, c2.id, SecretKind::SshKeyPassphrase).as_deref(),
        Some("kp-two")
    );
}

#[test]
fn import_into_new_profile_via_manager() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let c = conn("one");
    add(&a, &c, &[(SecretKind::DbPassword, "pw")]);
    let bundle = roundtrip(&a, &ExportOptions::default());

    let vault = Arc::new(InMemoryKeyVault::default());
    let m = ProfileManager::new(
        crate::AppPaths::new(dir.path().join("app")),
        Some(vault as Arc<dyn KeyVault>),
    );
    let meta = m
        .create(&bundle.profile.name, NewProtection::OsKeychain)
        .unwrap();
    let fresh = m.open(meta.id, None).unwrap();
    apply_import(bundle, &fresh, &HashMap::new()).unwrap();
    assert_eq!(ConnectionRepo::list(&fresh.db).unwrap(), vec![c.clone()]);
    assert_eq!(
        secret(&fresh, c.id, SecretKind::DbPassword).as_deref(),
        Some("pw")
    );
}

#[test]
fn export_bytes_contain_no_plaintext_secret() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let c = conn("visible-name");
    add(&a, &c, &[(SecretKind::DbPassword, "hunter2-very-secret")]);
    let bytes = export(&a, &ExportOptions::default());
    assert!(bytes.starts_with(b"age-encryption.org/v1"));
    for needle in [&b"hunter2-very-secret"[..], b"visible-name", b"db.internal"] {
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "plaintext {:?} leaked",
            String::from_utf8_lossy(needle)
        );
    }
    assert!(!bytes.windows(PASS.len()).any(|w| w == PASS.as_bytes()));
}

#[test]
fn export_without_secrets_has_empty_secret_maps() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    add(&a, &conn("one"), &[(SecretKind::DbPassword, "pw")]);
    add(&a, &conn("two"), &[(SecretKind::SshPassword, "pw2")]);
    let opts = ExportOptions {
        include_secrets: false,
        ..Default::default()
    };
    let bundle = roundtrip(&a, &opts);
    assert_eq!(bundle.connections.len(), 2);
    assert!(bundle.connections.iter().all(|c| c.secrets.is_empty()));
}

#[test]
fn export_history_excluded_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let c = conn("one");
    add(&a, &c, &[]);
    HistoryRepo::record(&a.db, hist("SELECT 42", Some(c.id))).unwrap();

    assert!(ExportOptions::default().include_saved_queries);
    assert!(!ExportOptions::default().include_history);
    let bundle = roundtrip(&a, &ExportOptions::default());
    assert!(bundle.query_history.is_empty());

    let opts = ExportOptions {
        include_history: true,
        ..Default::default()
    };
    let bundle = roundtrip(&a, &opts);
    assert_eq!(bundle.query_history.len(), 1);
    let b = profile(dir.path(), "b");
    apply_import(bundle, &b, &HashMap::new()).unwrap();
    let got = HistoryRepo::search(&b.db, "", 10, None).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].sql, "SELECT 42");
    assert_eq!(got[0].connection_id, Some(c.id));
}

#[test]
fn export_embed_ssh_key_switches_auth_to_stored() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n").unwrap();
    let a = profile(dir.path(), "a");
    let c = ssh_conn("tunnel", &key_path);
    add(&a, &c, &[(SecretKind::SshKeyPassphrase, "kp")]);

    // Off by default: the path is kept and no key is embedded.
    let plain = roundtrip(&a, &ExportOptions::default());
    let bc = &plain.connections[0];
    assert!(matches!(
        bc.config.ssh.as_ref().unwrap().auth,
        SshAuth::PrivateKeyFile { .. }
    ));
    assert!(!bc.secrets.contains_key(&SecretKind::SshPrivateKey));

    let opts = ExportOptions {
        embed_ssh_keys: true,
        ..Default::default()
    };
    let bundle = roundtrip(&a, &opts);
    let bc = &bundle.connections[0];
    assert_eq!(
        bc.config.ssh.as_ref().unwrap().auth,
        SshAuth::PrivateKeyStored
    );
    assert_eq!(
        bc.secrets[&SecretKind::SshPrivateKey].expose_secret(),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n"
    );
    assert_eq!(
        bc.secrets[&SecretKind::SshKeyPassphrase].expose_secret(),
        "kp"
    );
    // The source profile is untouched.
    assert_eq!(ConnectionRepo::get(&a.db, c.id).unwrap(), Some(c.clone()));

    let b = profile(dir.path(), "b");
    apply_import(bundle, &b, &HashMap::new()).unwrap();
    assert_eq!(
        secret(&b, c.id, SecretKind::SshPrivateKey).as_deref(),
        Some("-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n")
    );
}

#[test]
fn export_embed_unreadable_ssh_key_errors_with_path() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let missing = dir.path().join("nope");
    add(&a, &ssh_conn("tunnel", &missing), &[]);
    let opts = ExportOptions {
        embed_ssh_keys: true,
        ..Default::default()
    };
    let e = code_of(export_with_work_factor(
        &a,
        &opts,
        &pass(PASS),
        Some(TEST_WF),
    ));
    assert_eq!(e.code, codes::PROFILE_EXPORT_SSH_KEY_UNREADABLE);
    assert_eq!(e.params["path"], missing.display().to_string());
}

#[test]
fn export_selected_connections_only() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let (c1, c2) = (conn("one"), conn("two"));
    add(&a, &c1, &[]);
    add(&a, &c2, &[]);
    let (q1, q2, q_free) = (
        saved("q1", Some(c1.id)),
        saved("q2", Some(c2.id)),
        saved("free", None),
    );
    for q in [&q1, &q2, &q_free] {
        SavedQueryRepo::upsert(&a.db, q).unwrap();
    }
    HistoryRepo::record(&a.db, hist("SELECT 1", Some(c1.id))).unwrap();
    HistoryRepo::record(&a.db, hist("SELECT 2", Some(c2.id))).unwrap();

    let opts = ExportOptions {
        connection_ids: Some(vec![c1.id]),
        include_history: true,
        ..Default::default()
    };
    let bundle = roundtrip(&a, &opts);
    let ids: Vec<_> = bundle.connections.iter().map(|c| c.config.id).collect();
    assert_eq!(ids, vec![c1.id]);
    let mut names: Vec<_> = bundle
        .saved_queries
        .iter()
        .map(|q| q.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["free", "q1"]);
    assert_eq!(bundle.query_history.len(), 1);
    assert_eq!(bundle.query_history[0].connection_id, Some(c1.id));

    let opts = ExportOptions {
        include_saved_queries: false,
        ..Default::default()
    };
    assert!(roundtrip(&a, &opts).saved_queries.is_empty());
}

#[test]
fn import_wrong_passphrase_errors() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    add(&a, &conn("one"), &[(SecretKind::DbPassword, "pw")]);
    let bytes = export(&a, &ExportOptions::default());
    let e = code_of(read_bundle(&bytes, &pass("wrong passphrase!")));
    assert_eq!(e.code, codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT);
}

#[test]
fn import_tampered_file_errors() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    add(&a, &conn("one"), &[(SecretKind::DbPassword, "pw")]);
    let bytes = export(&a, &ExportOptions::default());

    let mut flipped = bytes.clone();
    let mid = flipped.len() / 2;
    flipped[mid] ^= 0x01;
    let e = code_of(read_bundle(&flipped, &pass(PASS)));
    assert_eq!(e.code, codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT);

    let truncated = &bytes[..bytes.len() - 10];
    let e = code_of(read_bundle(truncated, &pass(PASS)));
    assert_eq!(e.code, codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT);

    let e = code_of(read_bundle(b"not an age file at all", &pass(PASS)));
    assert_eq!(e.code, codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT);
}

#[test]
fn import_non_json_payload_is_corrupt() {
    let bytes = encrypt(b"{ this is not json", &pass(PASS), Some(TEST_WF)).unwrap();
    let e = code_of(read_bundle(&bytes, &pass(PASS)));
    assert_eq!(e.code, codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT);
}

#[test]
fn import_excessive_work_factor_is_rejected() {
    let json = serde_json::to_vec(&empty_bundle(Vec::new()).plaintext()).unwrap();
    let bytes = encrypt(&json, &pass(PASS), Some(TEST_WF + 2)).unwrap();
    decrypt_bundle(&bytes, &pass(PASS), Some(TEST_WF + 2)).unwrap();
    let e = code_of(decrypt_bundle(&bytes, &pass(PASS), Some(TEST_WF + 1)));
    assert_eq!(e.code, codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT);
}

#[test]
fn import_newer_version_rejected() {
    // A future format may change everything else; only the version is read first.
    let json = br#"{"format_version":2,"connections":"a future shape"}"#;
    let bytes = encrypt(json, &pass(PASS), Some(TEST_WF)).unwrap();
    let e = code_of(read_bundle(&bytes, &pass(PASS)));
    assert_eq!(e.code, codes::PROFILE_IMPORT_UNSUPPORTED_VERSION);
    assert_eq!(e.params["found"], "2");

    let mut b = empty_bundle(Vec::new());
    b.format_version = 2;
    let json = serde_json::to_vec(&b.plaintext()).unwrap();
    let bytes = encrypt(&json, &pass(PASS), Some(TEST_WF)).unwrap();
    let e = code_of(read_bundle(&bytes, &pass(PASS)));
    assert_eq!(e.code, codes::PROFILE_IMPORT_UNSUPPORTED_VERSION);
}

#[test]
fn preview_flags_conflicts_and_missing_key_paths() {
    let dir = tempfile::tempdir().unwrap();
    let present_key = dir.path().join("present_key");
    std::fs::write(&present_key, "k").unwrap();
    let missing_key = dir.path().join("missing_key");

    let existing = conn("existing");
    let new_missing = ssh_conn("needs key", &missing_key);
    let new_present = ssh_conn("has key", &present_key);
    let target = profile(dir.path(), "t");
    add(&target, &existing, &[]);

    let b = empty_bundle(vec![
        bundled(&existing, &[]),
        bundled(&new_missing, &[]),
        bundled(&new_present, &[]),
    ]);
    let preview = preview_import(&b, Some(&target));
    assert_eq!(
        preview.items,
        vec![
            ImportItem {
                connection_id: existing.id,
                name: "existing".into(),
                conflict: true,
                missing_ssh_key_path: None,
            },
            ImportItem {
                connection_id: new_missing.id,
                name: "needs key".into(),
                conflict: false,
                missing_ssh_key_path: Some(missing_key.clone()),
            },
            ImportItem {
                connection_id: new_present.id,
                name: "has key".into(),
                conflict: false,
                missing_ssh_key_path: None,
            },
        ]
    );

    // Import as a new profile: nothing can conflict.
    let preview = preview_import(&b, None);
    assert!(preview.items.iter().all(|i| !i.conflict));
    assert_eq!(preview.items[1].missing_ssh_key_path, Some(missing_key));
}

#[test]
fn apply_import_conflict_policies() {
    let dir = tempfile::tempdir().unwrap();
    let target = profile(dir.path(), "t");
    let (skip, over, copy, unresolved) = (
        conn("skip me"),
        conn("overwrite me"),
        conn("copy me"),
        conn("unresolved"),
    );
    for c in [&skip, &over, &copy, &unresolved] {
        add(&target, c, &[(SecretKind::DbPassword, "target-pw")]);
    }
    let fresh = conn("fresh");

    let theirs = |c: &ConnectionConfig| {
        let mut t = c.clone();
        t.endpoint = Endpoint::Tcp {
            host: "theirs.example".into(),
            port: 6543,
        };
        t
    };
    let b = empty_bundle(vec![
        bundled(&theirs(&skip), &[(SecretKind::DbPassword, "their-pw")]),
        bundled(&theirs(&over), &[(SecretKind::SshPassword, "their-ssh")]),
        bundled(&theirs(&copy), &[(SecretKind::DbPassword, "their-pw")]),
        bundled(
            &theirs(&unresolved),
            &[(SecretKind::DbPassword, "their-pw")],
        ),
        bundled(&fresh, &[(SecretKind::DbPassword, "fresh-pw")]),
    ]);
    let resolutions = HashMap::from([
        (skip.id, ConflictResolution::Skip),
        (over.id, ConflictResolution::Overwrite),
        (copy.id, ConflictResolution::Copy),
        // A resolution for a non-conflicting connection does not change anything.
        (fresh.id, ConflictResolution::Skip),
    ]);
    let report = apply_import(b, &target, &resolutions).unwrap();
    assert_eq!(
        report,
        ImportReport {
            imported: 1,
            skipped: 2,
            overwritten: 1,
            copied: 1,
        }
    );

    // Skip (explicit and default): target version and secret kept.
    for c in [&skip, &unresolved] {
        assert_eq!(
            ConnectionRepo::get(&target.db, c.id).unwrap().as_ref(),
            Some(c)
        );
        assert_eq!(
            secret(&target, c.id, SecretKind::DbPassword).as_deref(),
            Some("target-pw")
        );
    }
    // Overwrite: config replaced; the bundle's secret kinds set, others kept.
    assert_eq!(
        ConnectionRepo::get(&target.db, over.id).unwrap(),
        Some(theirs(&over))
    );
    assert_eq!(
        secret(&target, over.id, SecretKind::DbPassword).as_deref(),
        Some("target-pw")
    );
    assert_eq!(
        secret(&target, over.id, SecretKind::SshPassword).as_deref(),
        Some("their-ssh")
    );
    // Copy: original kept, copy gets a new id, " (2)" name and the bundle's secrets.
    assert_eq!(
        ConnectionRepo::get(&target.db, copy.id).unwrap().as_ref(),
        Some(&copy)
    );
    let all = ConnectionRepo::list(&target.db).unwrap();
    let copied = all.iter().find(|c| c.name == "copy me (2)").unwrap();
    assert_ne!(copied.id, copy.id);
    assert_eq!(copied.endpoint, theirs(&copy).endpoint);
    assert_eq!(
        secret(&target, copied.id, SecretKind::DbPassword).as_deref(),
        Some("their-pw")
    );
    // No conflict: imported as is.
    assert_eq!(
        ConnectionRepo::get(&target.db, fresh.id).unwrap(),
        Some(fresh.clone())
    );
    assert_eq!(
        secret(&target, fresh.id, SecretKind::DbPassword).as_deref(),
        Some("fresh-pw")
    );
    assert_eq!(all.len(), 6);
}

#[test]
fn apply_import_copy_twice_picks_next_free_name() {
    let dir = tempfile::tempdir().unwrap();
    let target = profile(dir.path(), "t");
    let c = conn("dup");
    add(&target, &c, &[]);
    let resolutions = HashMap::from([(c.id, ConflictResolution::Copy)]);
    for _ in 0..2 {
        apply_import(empty_bundle(vec![bundled(&c, &[])]), &target, &resolutions).unwrap();
    }
    let mut names: Vec<_> = ConnectionRepo::list(&target.db)
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["dup", "dup (2)", "dup (3)"]);
}

#[test]
fn apply_import_merges_by_id_keeping_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = profile(dir.path(), "t");
    let g_shared = GroupId::new();
    GroupRepo::upsert(
        &target.db,
        &Group {
            id: g_shared,
            name: "Mine".into(),
            parent_id: None,
            sort: 0,
        },
    )
    .unwrap();
    let q_shared = saved("mine", None);
    SavedQueryRepo::upsert(&target.db, &q_shared).unwrap();
    KnownHostRepo::upsert(&target.db, &host("SHA256:mine")).unwrap();
    ProfileSettingsRepo::set_history_enabled(&target.db, true).unwrap();

    let g_new = Group {
        id: GroupId::new(),
        name: "Theirs only".into(),
        parent_id: Some(g_shared),
        sort: 1,
    };
    let q_new = saved("theirs only", None);
    let mut b = empty_bundle(Vec::new());
    b.groups = vec![
        Group {
            id: g_shared,
            name: "Theirs".into(),
            parent_id: None,
            sort: 5,
        },
        g_new.clone(),
    ];
    b.saved_queries = vec![
        SavedQuery {
            name: "theirs".into(),
            ..q_shared.clone()
        },
        q_new.clone(),
    ];
    let mut other_host = host("SHA256:other");
    other_host.key_type = "ssh-rsa".into();
    b.known_hosts = vec![host("SHA256:theirs"), other_host.clone()];
    b.profile.settings = BTreeMap::from([
        ("history_enabled".to_owned(), "false".to_owned()),
        ("new_key".to_owned(), "v".to_owned()),
    ]);
    apply_import(b, &target, &HashMap::new()).unwrap();

    let groups = GroupRepo::list(&target.db).unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups.iter().find(|g| g.id == g_shared).unwrap().name,
        "Mine"
    );
    assert!(groups.contains(&g_new));

    let qs = SavedQueryRepo::list(&target.db, None).unwrap();
    assert_eq!(qs.len(), 2);
    assert_eq!(
        qs.iter().find(|q| q.id == q_shared.id).unwrap().name,
        "mine"
    );
    assert!(qs.iter().any(|q| q.id == q_new.id));

    let hosts = KnownHostRepo::get(&target.db, "bastion", 22).unwrap();
    assert_eq!(hosts.len(), 2);
    let ed = hosts.iter().find(|h| h.key_type == "ssh-ed25519").unwrap();
    assert_eq!(ed.fingerprint_sha256, "SHA256:mine");
    assert!(hosts.contains(&other_host));

    assert!(ProfileSettingsRepo::history_enabled(&target.db).unwrap());
    let n: i64 = target
        .db
        .conn()
        .query_row(
            "SELECT count(*) FROM settings WHERE key = 'new_key'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn export_includes_groups_hosts_and_settings() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let g = Group {
        id: GroupId::new(),
        name: "G".into(),
        parent_id: None,
        sort: 0,
    };
    GroupRepo::upsert(&a.db, &g).unwrap();
    KnownHostRepo::upsert(&a.db, &host("SHA256:x")).unwrap();
    ProfileSettingsRepo::set_history_enabled(&a.db, false).unwrap();
    let b = roundtrip(&a, &ExportOptions::default());
    assert_eq!(b.groups, vec![g]);
    assert_eq!(b.known_hosts, vec![host("SHA256:x")]);
    assert_eq!(b.profile.settings["history_enabled"], "false");
}

#[test]
fn apply_import_is_all_or_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let target = profile(dir.path(), "t");
    target
        .db
        .conn()
        .execute_batch(
            "CREATE TRIGGER boom BEFORE INSERT ON saved_queries
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
    let c = conn("one");
    let mut b = empty_bundle(vec![bundled(&c, &[(SecretKind::DbPassword, "pw")])]);
    b.groups = vec![Group {
        id: GroupId::new(),
        name: "G".into(),
        parent_id: None,
        sort: 0,
    }];
    b.saved_queries = vec![saved("q", None)];

    let e = code_of(apply_import(b, &target, &HashMap::new()));
    assert_eq!(e.code, codes::PROFILE_DB);
    assert!(ConnectionRepo::list(&target.db).unwrap().is_empty());
    assert!(GroupRepo::list(&target.db).unwrap().is_empty());
    assert_eq!(secret(&target, c.id, SecretKind::DbPassword), None);
}

#[test]
fn bundle_debug_hides_secrets() {
    let b = empty_bundle(vec![bundled(
        &conn("one"),
        &[(SecretKind::DbPassword, "hunter2-debug")],
    )]);
    let d = format!("{b:?}");
    assert!(!d.contains("hunter2-debug"));
    assert!(d.contains("one"));
}

#[test]
fn bundle_json_uses_spec_shape() {
    let b = empty_bundle(vec![bundled(
        &conn("one"),
        &[(SecretKind::DbPassword, "pw")],
    )]);
    let v: serde_json::Value = serde_json::to_value(b.plaintext()).unwrap();
    assert_eq!(v["format_version"], 1);
    assert_eq!(v["connections"][0]["secrets"]["db_password"], "pw");
    for k in [
        "app_version",
        "exported_at",
        "profile",
        "groups",
        "known_hosts",
        "saved_queries",
        "query_history",
    ] {
        assert!(v.get(k).is_some(), "missing {k}");
    }
    // Escaped strings deserialize too.
    let json = br#"{"format_version":1,"app_version":"0.1.0","exported_at":"2026-12-12T10:00:00Z",
        "profile":{"name":"T"},"connections":[{"config":CONFIG,"secrets":{"db_password":"a\"b"}}]}"#;
    let json = String::from_utf8_lossy(json)
        .replace("CONFIG", &serde_json::to_string(&conn("x")).unwrap());
    let parsed: ProfileBundle = serde_json::from_str(&json).unwrap();
    assert_eq!(
        parsed.connections[0].secrets[&SecretKind::DbPassword].expose_secret(),
        "a\"b"
    );
    assert!(parsed.groups.is_empty());

    // Owned strings (e.g. from a `Value`) take the zeroizing `visit_string` path.
    let parsed: ProfileBundle = serde_json::from_value(v).unwrap();
    assert_eq!(
        parsed.connections[0].secrets[&SecretKind::DbPassword].expose_secret(),
        "pw"
    );

    // Secrets must be a map of strings.
    for bad in [r#""not a map""#, r#"{"db_password":5}"#] {
        let json = json.replace(r#"{"db_password":"a\"b"}"#, bad);
        assert!(
            serde_json::from_str::<ProfileBundle>(&json).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn overwrite_without_bundle_secrets_keeps_existing_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let target = profile(dir.path(), "t");
    let c = conn("shared");
    add(
        &target,
        &c,
        &[
            (SecretKind::DbPassword, "target-pw"),
            (SecretKind::SshPassword, "target-ssh"),
        ],
    );
    let mut theirs = c.clone();
    theirs.name = "shared (renamed)".into();
    let resolutions = HashMap::from([(c.id, ConflictResolution::Overwrite)]);

    // Exported without secrets: config replaced, every secret kept.
    let report = apply_import(
        empty_bundle(vec![bundled(&theirs, &[])]),
        &target,
        &resolutions,
    )
    .unwrap();
    assert_eq!(report.overwritten, 1);
    assert_eq!(
        ConnectionRepo::get(&target.db, c.id).unwrap(),
        Some(theirs.clone())
    );
    assert_eq!(
        secret(&target, c.id, SecretKind::DbPassword).as_deref(),
        Some("target-pw")
    );
    assert_eq!(
        secret(&target, c.id, SecretKind::SshPassword).as_deref(),
        Some("target-ssh")
    );

    // A kind present in the bundle replaces the target's value; the rest stay.
    let b = empty_bundle(vec![bundled(
        &theirs,
        &[(SecretKind::DbPassword, "their-pw")],
    )]);
    apply_import(b, &target, &resolutions).unwrap();
    assert_eq!(
        secret(&target, c.id, SecretKind::DbPassword).as_deref(),
        Some("their-pw")
    );
    assert_eq!(
        secret(&target, c.id, SecretKind::SshPassword).as_deref(),
        Some("target-ssh")
    );
}

#[test]
fn embed_ssh_keys_ignored_without_include_secrets() {
    let dir = tempfile::tempdir().unwrap();
    // The key file does not exist: reading it would fail the export.
    let key_path = dir.path().join("not_read");
    let a = profile(dir.path(), "a");
    let c = ssh_conn("tunnel", &key_path);
    add(&a, &c, &[(SecretKind::SshKeyPassphrase, "kp")]);
    let opts = ExportOptions {
        include_secrets: false,
        embed_ssh_keys: true,
        ..Default::default()
    };
    let bundle = roundtrip(&a, &opts);
    let bc = &bundle.connections[0];
    assert_eq!(
        bc.config.ssh.as_ref().unwrap().auth,
        SshAuth::PrivateKeyFile { path: key_path }
    );
    assert!(bc.secrets.is_empty());
}

#[test]
fn reimport_does_not_duplicate_history() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let c = conn("one");
    add(&a, &c, &[]);
    HistoryRepo::record(&a.db, hist("SELECT 1", Some(c.id))).unwrap();
    HistoryRepo::record(&a.db, hist("SELECT 2", None)).unwrap();
    let opts = ExportOptions {
        include_history: true,
        ..Default::default()
    };
    let bytes = export(&a, &opts);

    let b = profile(dir.path(), "b");
    // Same SQL at another time is a different entry and stays.
    HistoryRepo::record(&b.db, hist("SELECT 2", None)).unwrap();
    for _ in 0..2 {
        let bundle = read_bundle(&bytes, &pass(PASS)).unwrap();
        apply_import(bundle, &b, &HashMap::new()).unwrap();
    }
    let got = HistoryRepo::search(&b.db, "", 100, None).unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(got.iter().filter(|h| h.sql == "SELECT 1").count(), 1);
    assert_eq!(got.iter().filter(|h| h.sql == "SELECT 2").count(), 2);
}

#[test]
fn export_bundle_includes_every_language() {
    let dir = tempfile::tempdir().unwrap();
    let a = profile(dir.path(), "a");
    let c = conn("one");
    add(&a, &c, &[]);
    for (language, line) in [
        (HistoryLanguage::Sql, "SELECT 1"),
        (HistoryLanguage::Redis, "GET user:1"),
        (HistoryLanguage::Mongo, r#"{"find":"users"}"#),
    ] {
        let h = HistoryEntry {
            language,
            ..hist(line, Some(c.id))
        };
        HistoryRepo::record(&a.db, h).unwrap();
    }
    let opts = ExportOptions {
        include_history: true,
        ..Default::default()
    };
    let bytes = export(&a, &opts);
    let bundle = read_bundle(&bytes, &pass(PASS)).unwrap();
    let v = serde_json::to_value(bundle.plaintext()).unwrap();
    let langs: Vec<_> = v["query_history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["language"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(langs, ["mongo", "redis", "sql"]);

    let b = profile(dir.path(), "b");
    apply_import(bundle, &b, &HashMap::new()).unwrap();
    let got: Vec<_> = HistoryRepo::search(&b.db, "", 10, None)
        .unwrap()
        .into_iter()
        .map(|h| (h.language, h.sql))
        .collect();
    assert_eq!(
        got,
        vec![
            (HistoryLanguage::Mongo, r#"{"find":"users"}"#.to_owned()),
            (HistoryLanguage::Redis, "GET user:1".to_owned()),
            (HistoryLanguage::Sql, "SELECT 1".to_owned()),
        ]
    );
}

#[test]
fn import_phase1_bundle_without_language_defaults_sql() {
    // A Phase 1 bundle: format 1, history entries without `language`.
    let mut entry = serde_json::to_value(hist("SELECT 'phase 1'", None)).unwrap();
    entry.as_object_mut().unwrap().remove("language");
    let json = serde_json::json!({
        "format_version": 1,
        "app_version": "0.1.0",
        "exported_at": "2026-12-01T10:00:00Z",
        "profile": { "name": "Old" },
        "query_history": [entry],
    });
    let bytes = encrypt(
        &serde_json::to_vec(&json).unwrap(),
        &pass(PASS),
        Some(TEST_WF),
    )
    .unwrap();
    let bundle = read_bundle(&bytes, &pass(PASS)).unwrap();
    assert_eq!(bundle.format_version, FORMAT_VERSION);
    assert_eq!(bundle.query_history[0].language, HistoryLanguage::Sql);

    let dir = tempfile::tempdir().unwrap();
    let b = profile(dir.path(), "b");
    apply_import(bundle, &b, &HashMap::new()).unwrap();
    let got = HistoryRepo::search(&b.db, "", 10, Some(HistoryLanguage::Sql)).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].sql, "SELECT 'phase 1'");
    assert_eq!(got[0].language, HistoryLanguage::Sql);
}

/// `true` when `$t: Serialize`, decided at compile time without requiring it
/// (inherent methods win over trait methods only when their bounds hold).
macro_rules! implements_serialize {
    ($t:ty) => {{
        #[allow(dead_code)]
        trait Fallback {
            fn implemented(&self) -> bool {
                false
            }
        }
        impl<T: ?Sized> Fallback for std::marker::PhantomData<T> {}
        struct Probe<T: ?Sized>(std::marker::PhantomData<T>);
        impl<T: ?Sized> std::ops::Deref for Probe<T> {
            type Target = std::marker::PhantomData<T>;
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
        #[allow(dead_code)]
        impl<T: ?Sized + serde::Serialize> Probe<T> {
            fn implemented(&self) -> bool {
                true
            }
        }
        Probe::<$t>(std::marker::PhantomData).implemented()
    }};
}

#[test]
fn bundle_with_secrets_is_not_publicly_serializable() {
    // Only export's encrypt step may write secrets out, via the crate-private mirror.
    assert!(!implements_serialize!(ProfileBundle));
    assert!(!implements_serialize!(BundledConnection));
    // The probe itself works: secret-free parts stay serializable.
    assert!(implements_serialize!(BundledProfile));
    assert!(implements_serialize!(ImportPreview));
}

#[test]
fn export_embed_ssh_key_rejects_non_files_and_oversized_keys() {
    let dir = tempfile::tempdir().unwrap();
    let opts = ExportOptions {
        embed_ssh_keys: true,
        ..Default::default()
    };
    let not_a_file = dir.path().join("a_directory");
    std::fs::create_dir(&not_a_file).unwrap();
    let huge = dir.path().join("huge_key");
    std::fs::write(&huge, vec![b'a'; MAX_SSH_KEY_BYTES + 1]).unwrap();
    for path in [&not_a_file, &huge] {
        let a = profile(dir.path(), &format!("p{}", Uuid::new_v4().simple()));
        add(&a, &ssh_conn("tunnel", path), &[]);
        // Not `unwrap_err`: on failure, do not print the whole encrypted file.
        let Err(e) = export_with_work_factor(&a, &opts, &pass(PASS), Some(TEST_WF)) else {
            panic!("export of {} must fail", path.display());
        };
        assert_eq!(e.code, codes::PROFILE_EXPORT_SSH_KEY_UNREADABLE);
        assert_eq!(e.params["path"], path.display().to_string());
    }

    // Exactly at the limit is fine.
    let max = dir.path().join("max_key");
    std::fs::write(&max, vec![b'k'; MAX_SSH_KEY_BYTES]).unwrap();
    let a = profile(dir.path(), "max");
    add(&a, &ssh_conn("tunnel", &max), &[]);
    let bundle = roundtrip(&a, &opts);
    assert_eq!(
        bundle.connections[0].secrets[&SecretKind::SshPrivateKey]
            .expose_secret()
            .len(),
        MAX_SSH_KEY_BYTES
    );
}

#[test]
fn key_paths_expand_home_like_the_tunnel() {
    let home = std::env::home_dir().unwrap();
    assert_eq!(
        expand_key_path(Path::new("~/.ssh/id_ed25519")),
        Some(home.join(".ssh").join("id_ed25519"))
    );
    assert_eq!(
        expand_key_path(Path::new(r"~\.ssh\id")),
        cfg!(windows).then(|| home.join(".ssh").join("id")),
        "a backslash separates components only on Windows"
    );
    let abs = std::env::temp_dir().join("k");
    assert_eq!(expand_key_path(&abs), Some(abs.clone()));
    assert_eq!(expand_key_path(Path::new("keys/id")), None);
    assert_eq!(expand_key_path(Path::new("~other/id")), None);
}

#[test]
fn preview_never_probes_unc_or_verbatim_key_paths() {
    let mut probed = Vec::new();
    for raw in [
        r"\\server\share\id_rsa",
        r"\\?\UNC\server\share\id_rsa",
        r"\\?\C:\keys\id_rsa",
        r"\\.\pipe\x",
        "//server/share/id_rsa",
    ] {
        let path = Path::new(raw);
        let c = ssh_conn("remote key", path);
        let got = missing_key_path_with(&c, |p| {
            probed.push(p.to_path_buf());
            true
        });
        assert_eq!(got.as_deref(), Some(path), "{raw}");
    }
    assert!(probed.is_empty(), "probed {probed:?}");

    // A local path is probed (after `~` expansion) and reported only if missing.
    let home = std::env::home_dir().unwrap();
    let c = ssh_conn("home key", Path::new("~/.ssh/id_ed25519"));
    let got = missing_key_path_with(&c, |p| {
        probed.push(p.to_path_buf());
        false
    });
    assert_eq!(got.as_deref(), Some(Path::new("~/.ssh/id_ed25519")));
    assert_eq!(probed, vec![home.join(".ssh").join("id_ed25519")]);
    assert_eq!(missing_key_path_with(&c, |_| true), None);
}
