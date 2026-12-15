use super::*;
use crate::commands::profile::{self, NewProtectionInput, current, view};
use crate::commands::testutil::{state, state_and_keychain};
use nc_core::ProfileId;
use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, DataSourceKind, Endpoint, Environment, SecretKey,
    SecretKind, Timeouts, TlsConfig,
};
use nc_profile::AppPaths;
use nc_profile::{ProfileDbSecretStore, ProtectionKind};
use nc_secrets::KeyVault;
use nc_secrets::SecretStore;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;

const EXPORT_PASS: &str = "correct horse battery";
const DB_PASSWORD: &str = "hunter2-db-password";

fn secret(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

fn config(name: &str) -> ConnectionConfig {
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

/// Opens a keychain profile `name` holding one connection with a password.
fn open_profile_with_connection(st: &AppState, name: &str) -> ConnectionConfig {
    let meta = profile::create(st, name, NewProtectionInput::Os).unwrap();
    profile::open(st, meta.id, None).unwrap();
    let c = config("orders-db");
    ConnectionRepo::save_with_secrets(
        &current(st).unwrap().db,
        &c,
        &[(SecretKind::DbPassword, Some(secret(DB_PASSWORD)))],
    )
    .unwrap();
    c
}

fn stored_secret(st: &AppState, id: ConnectionId, kind: SecretKind) -> Option<String> {
    ProfileDbSecretStore::new(current(st).unwrap().db.clone())
        .get(&SecretKey {
            connection_id: id,
            kind,
        })
        .unwrap()
        .map(|s| s.expose_secret().to_owned())
}

/// Exports the open profile (defaults) to `dir/team.ncprofile`.
fn export_file(st: &AppState, dir: &Path) -> PathBuf {
    let path = dir.join("team.ncprofile");
    let n = export(st, &ExportOptions::default(), &secret(EXPORT_PASS), &path).unwrap();
    assert_eq!(n, 1);
    path
}

fn new_profile(name: &str, passphrase: Option<&str>) -> ImportTargetInput {
    ImportTargetInput::NewProfile {
        name: name.into(),
        protection: match passphrase {
            None => NewProtectionInput::Os,
            Some(p) => NewProtectionInput::Passphrase {
                passphrase: secret(p),
            },
        },
    }
}

#[test]
fn read_import_token_expires() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = state(dir.path());
    st.import_sessions = ImportSessions::new(Duration::from_millis(100));
    open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());

    let session = read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    assert_eq!(session.profile_name, "Team");
    assert_eq!(session.preview.items.len(), 1);
    assert!(
        session.preview.items[0].conflict,
        "same id as the open profile's"
    );
    assert_eq!(st.import_sessions.len(), 1);

    // The timer drops the bundle on expiry without anyone asking for it.
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.import_sessions.len() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(st.import_sessions.len(), 0, "expired bundle was dropped");
    let e = apply(
        &st,
        &session.token,
        ImportTargetInput::Current,
        &HashMap::new(),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_SESSION_EXPIRED);

    // An expired entry is also refused when its timer has not run yet.
    let sessions = ImportSessions::new(Duration::ZERO);
    let bundle =
        nc_profile::read_bundle(&std::fs::read(&file).unwrap(), &secret(EXPORT_PASS)).unwrap();
    let token = sessions.insert(bundle, sessions.generation()).unwrap();
    assert_eq!(
        sessions.take(&token).unwrap_err().code,
        codes::PROFILE_IMPORT_SESSION_EXPIRED
    );
}

#[test]
fn apply_import_new_profile_creates_and_imports() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let c = open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());
    let before = view(&st).profiles.len();

    let session = read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    let report = apply(
        &st,
        &session.token,
        new_profile("  Team (laptop) ", Some("master pass")),
        &HashMap::new(),
    )
    .unwrap()
    .report;
    assert_eq!(report.imported, 1);
    assert_eq!(report.skipped + report.overwritten + report.copied, 0);

    // Created, protected as asked, and opened.
    let v = view(&st);
    assert_eq!(v.profiles.len(), before + 1);
    let created = v
        .profiles
        .iter()
        .find(|p| p.name == "Team (laptop)")
        .expect("new profile listed");
    assert_eq!(created.protection, ProtectionKind::Passphrase);
    assert_eq!(v.active, Some(created.id));
    assert_eq!(st.settings.read().unwrap().last_profile, Some(created.id));

    // Connections and secrets work without retyping a password.
    assert_eq!(
        ConnectionRepo::list(&current(&st).unwrap().db).unwrap(),
        vec![c.clone()]
    );
    assert_eq!(
        stored_secret(&st, c.id, SecretKind::DbPassword).as_deref(),
        Some(DB_PASSWORD)
    );
    // The new profile opens with the chosen passphrase.
    st.profiles
        .open(created.id, Some(secret("master pass")))
        .unwrap();
}

#[test]
fn import_session_zeroized_after_apply() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let c = open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());

    // Success: the token cannot be used again.
    let s = read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    let copy = HashMap::from([(c.id, ConflictResolution::Copy)]);
    let report = apply(&st, &s.token, ImportTargetInput::Current, &copy)
        .unwrap()
        .report;
    assert_eq!(report.copied, 1);
    assert_eq!(st.import_sessions.len(), 0);
    let e = apply(&st, &s.token, ImportTargetInput::Current, &copy).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_SESSION_EXPIRED);
    assert_eq!(
        ConnectionRepo::list(&current(&st).unwrap().db)
            .unwrap()
            .len(),
        2
    );

    // Failure (no name for the new profile): the bundle is gone all the same.
    let s = read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    let e = apply(&st, &s.token, new_profile(" ", None), &HashMap::new()).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_NAME_REQUIRED);
    assert_eq!(st.import_sessions.len(), 0);
    let e = apply(&st, &s.token, ImportTargetInput::Current, &HashMap::new()).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_SESSION_EXPIRED);

    // Unknown token.
    let e = apply(
        &st,
        "not-a-token",
        ImportTargetInput::Current,
        &HashMap::new(),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_SESSION_EXPIRED);
}

#[test]
fn failed_new_profile_import_deletes_the_new_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (st, keychain) = state_and_keychain(dir.path());
    open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());
    let before = view(&st);

    let s = read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    let created: Cell<Option<ProfileId>> = Cell::new(None);
    let e = apply_with(
        &st,
        &s.token,
        new_profile("Broken", None),
        &HashMap::new(),
        |_, target, _| {
            created.set(Some(target.meta.id));
            // Its key really was stored before the import failed.
            assert!(keychain.load(target.meta.id).unwrap().is_some());
            Err(NcError::new(codes::PROFILE_DB))
        },
    )
    .unwrap_err();
    assert_eq!(e.code, codes::PROFILE_DB);
    let after = view(&st);
    assert_eq!(after.profiles, before.profiles, "no orphan profile");
    assert_eq!(after.active, before.active, "the open profile stays open");
    assert_eq!(
        st.settings.read().unwrap().profiles.len(),
        before.profiles.len()
    );
    assert_eq!(st.import_sessions.len(), 0);
    // Its keychain entry and its files are gone too.
    let id = created
        .get()
        .expect("the import ran against the new profile");
    assert!(
        keychain.load(id).unwrap().is_none(),
        "keychain entry deleted"
    );
    assert!(!AppPaths::new(dir.path()).profile_dir(id).exists());
}

#[test]
fn discard_import_drops_the_bundle_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());
    let keep = read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    let s = read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    assert_eq!(st.import_sessions.len(), 2);

    discard(&st, &s.token);
    assert_eq!(st.import_sessions.len(), 1, "only that bundle is dropped");
    let e = apply(&st, &s.token, ImportTargetInput::Current, &HashMap::new()).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_SESSION_EXPIRED);
    // Unknown, already discarded or applied tokens: nothing to do, no error.
    discard(&st, &s.token);
    discard(&st, "not-a-token");
    assert_eq!(st.import_sessions.len(), 1);
    apply(
        &st,
        &keep.token,
        ImportTargetInput::Current,
        &HashMap::new(),
    )
    .unwrap();
}

#[test]
fn bundle_read_before_a_profile_switch_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());
    let bytes = std::fs::read(&file).unwrap();

    // `read` takes the generation, then a switch clears the sessions while it
    // is still decrypting / previewing: the bundle must not be stored.
    let generation = st.import_sessions.generation();
    let other = profile::create(&st, "Other", NewProtectionInput::Os).unwrap();
    profile::open(&st, other.id, None).unwrap();
    let bundle = nc_profile::read_bundle(&bytes, &secret(EXPORT_PASS)).unwrap();
    let e = st.import_sessions.insert(bundle, generation).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_SESSION_EXPIRED);
    assert_eq!(st.import_sessions.len(), 0);

    // A read that starts after the switch is kept.
    read(&st, &file, &secret(EXPORT_PASS)).unwrap();
    assert_eq!(st.import_sessions.len(), 1);
}

#[test]
fn profile_switch_drops_pending_imports() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());
    let s = read(&st, &file, &secret(EXPORT_PASS)).unwrap();

    let other = profile::create(&st, "Other", NewProtectionInput::Os).unwrap();
    profile::open(&st, other.id, None).unwrap();
    assert_eq!(st.import_sessions.len(), 0);
    let e = apply(&st, &s.token, ImportTargetInput::Current, &HashMap::new()).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_SESSION_EXPIRED);
}

#[test]
fn read_import_wrong_passphrase_or_missing_file_keeps_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    open_profile_with_connection(&st, "Team");
    let file = export_file(&st, dir.path());

    let e = read(&st, &file, &secret("wrong passphrase!")).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT);
    let missing = dir.path().join("missing.ncprofile");
    let e = read(&st, &missing, &secret(EXPORT_PASS)).unwrap_err();
    assert_eq!(e.code, codes::PROFILE_IMPORT_FILE_UNREADABLE);
    assert_eq!(e.params["path"], missing.display().to_string());
    assert_eq!(st.import_sessions.len(), 0);
}

#[test]
fn export_checks_passphrase_and_path_and_writes_only_ciphertext() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let c = open_profile_with_connection(&st, "Team");
    let target = dir.path().join("out.ncprofile");

    let e = export(
        &st,
        &ExportOptions::default(),
        &secret("11 chars..."),
        &target,
    )
    .unwrap_err();
    assert_eq!(e.code, codes::PROFILE_EXPORT_WEAK_PASSPHRASE);
    let e = export(
        &st,
        &ExportOptions::default(),
        &secret(EXPORT_PASS),
        Path::new("relative.ncprofile"),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::EXPORT_INVALID_PATH);
    assert!(!target.exists());

    // Only the selected connections are counted; nothing but the file is left.
    let none = ExportOptions {
        connection_ids: Some(vec![ConnectionId::new()]),
        ..Default::default()
    };
    assert_eq!(
        export(&st, &none, &secret(EXPORT_PASS), &target).unwrap(),
        0
    );
    let one = ExportOptions {
        connection_ids: Some(vec![c.id]),
        ..Default::default()
    };
    assert_eq!(export(&st, &one, &secret(EXPORT_PASS), &target).unwrap(), 1);
    let bytes = std::fs::read(&target).unwrap();
    assert!(bytes.starts_with(b"age-encryption.org/v1"));
    assert!(
        !bytes
            .windows(DB_PASSWORD.len())
            .any(|w| w == DB_PASSWORD.as_bytes())
    );
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("ncprofile"))
        .collect();
    assert_eq!(names, vec!["out.ncprofile"]);
}

#[test]
fn import_inputs_debug_hides_passphrases() {
    let d = format!("{:?}", new_profile("P", Some("hunter2-master")));
    assert!(!d.contains("hunter2-master"), "{d}");
    let parsed: ImportTargetInput = serde_json::from_str(
        r#"{ "kind": "new_profile", "name": "P", "protection": { "kind": "passphrase", "passphrase": "pw" } }"#,
    )
    .unwrap();
    assert!(matches!(parsed, ImportTargetInput::NewProfile { .. }));
    let parsed: ImportTargetInput = serde_json::from_str(r#"{ "kind": "current" }"#).unwrap();
    assert!(matches!(parsed, ImportTargetInput::Current));
}

/// Importing into the open profile with `Overwrite` rewrites a connection that
/// may be open: a changed environment or read-only flag closes it (console
/// included), as saving it would; a name-only overwrite and a skipped
/// conflict leave theirs open.
#[tokio::test]
async fn import_overwriting_safety_settings_of_an_open_connection_closes_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = state(dir.path());
    let mut registry = nc_core::DriverRegistry::new();
    registry.register(Arc::new(nc_testkit::FakeKv::new()));
    st.registry = registry;
    let meta = profile::create(&st, "Team", NewProtectionInput::Os).unwrap();
    profile::open(&st, meta.id, None).unwrap();
    let redis = |name: &str| ConnectionConfig {
        kind: DataSourceKind::Redis,
        endpoint: Endpoint::Tcp {
            host: "cache.internal".into(),
            port: 6379,
        },
        auth: AuthConfig {
            username: None,
            method: AuthMethod::Password,
        },
        ..config(name)
    };
    let save = |c: &ConnectionConfig| {
        ConnectionRepo::save_with_secrets(&current(&st).unwrap().db, c, &[]).unwrap();
    };
    let to_prod = redis("cache");
    let renamed = redis("sessions");
    let skipped = redis("queue");

    // The file holds the changed versions…
    let in_file = [
        ConnectionConfig {
            environment: Environment::Prod,
            ..to_prod.clone()
        },
        ConnectionConfig {
            name: "sessions-2".into(),
            ..renamed.clone()
        },
        ConnectionConfig {
            read_only: true,
            ..skipped.clone()
        },
    ];
    in_file.iter().for_each(save);
    let path = dir.path().join("team.ncprofile");
    let n = export(&st, &ExportOptions::default(), &secret(EXPORT_PASS), &path).unwrap();
    assert_eq!(n, 3);
    // …while the profile holds and runs the old ones.
    for c in [&to_prod, &renamed, &skipped] {
        save(c);
        crate::commands::session::open(&st, c.id).await.unwrap();
    }
    let console = st.engine.redis_open_console(to_prod.id, 0).await.unwrap();

    let s = read(&st, &path, &secret(EXPORT_PASS)).unwrap();
    let resolutions = HashMap::from([
        (to_prod.id, ConflictResolution::Overwrite),
        (renamed.id, ConflictResolution::Overwrite),
        (skipped.id, ConflictResolution::Skip),
    ]);
    let applied = apply(&st, &s.token, ImportTargetInput::Current, &resolutions).unwrap();
    assert_eq!(applied.report.overwritten, 2);
    assert_eq!(applied.report.skipped, 1);
    let closed = close_changed(&st, &applied.overwritten).await;

    assert_eq!(closed, [to_prod.id]);
    assert!(st.engine.connection(to_prod.id).is_none());
    assert_eq!(
        st.engine
            .redis_console_stop(console)
            .await
            .unwrap_err()
            .code,
        codes::SESSION_NOT_FOUND
    );
    for c in [&renamed, &skipped] {
        assert!(st.engine.connection(c.id).is_some(), "{}", c.name);
    }
    // Opened again, it runs under the imported settings.
    crate::commands::session::open(&st, to_prod.id)
        .await
        .unwrap();
    assert_eq!(
        st.engine.connection(to_prod.id).unwrap().config.environment,
        Environment::Prod
    );
}
