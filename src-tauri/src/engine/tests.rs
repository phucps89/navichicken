//! Engine tests with `FakeDriver` (no network, except a refused local port).

use super::host_keys::tests::FakeVerifierSink;
use super::*;
use crate::commands::connections::{SecretUpdate, SecretsUpdate};
use crate::commands::profile::{self, NewProtectionInput};
use crate::commands::testutil::state;
use crate::state::AppState;
use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, DataSourceKind, Endpoint, Environment, ExecEvent,
    ExecOptions, ExecSink, NcError, SecretKind, SshAuth, SshConfig, Timeouts, TlsConfig, codes,
};
use nc_profile::ConnectionRepo;
use nc_testkit::{FakeDocs, FakeDriver, FakeKv};
use secrecy::{ExposeSecret, SecretString};
use std::ops::ControlFlow;
use std::sync::Mutex;
use std::time::Duration;

const DB_PW: &str = "db-hunter2-Ünïcode";

#[derive(Default)]
struct RecordingStatus(Mutex<Vec<ConnectionStatus>>);

impl StatusSink for RecordingStatus {
    fn connection_status(&self, event: ConnectionStatus) {
        self.0.lock().unwrap().push(event);
    }
}

impl RecordingStatus {
    fn seen(&self) -> Vec<ConnectionStatus> {
        self.0.lock().unwrap().clone()
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    _st: AppState,
    fake: FakeDriver,
    engine: Engine,
    ctx: EngineCtx,
    status: Arc<RecordingStatus>,
}

fn config() -> ConnectionConfig {
    ConnectionConfig {
        id: nc_core::ConnectionId::new(),
        name: "fake".into(),
        kind: DataSourceKind::MySql,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint: Endpoint::Tcp {
            host: "db.internal".into(),
            port: 3306,
        },
        auth: AuthConfig {
            username: Some("app".into()),
            method: AuthMethod::Password,
        },
        default_database: None,
        tls: TlsConfig::default(),
        ssh: None,
        timeouts: Timeouts::default(),
        options: Default::default(),
    }
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
    profile::open(&st, meta.id, None).unwrap();
    let fake = FakeDriver::new();
    let mut registry = nc_core::DriverRegistry::new();
    registry.register(Arc::new(fake.clone()));
    registry.register(Arc::new(FakeKv::new()));
    registry.register(Arc::new(FakeDocs::new()));
    let status = Arc::new(RecordingStatus::default());
    let engine = Engine::new(Arc::new(FakeVerifierSink::default()), status.clone());
    let ctx = engine.context(
        profile::current(&st).unwrap(),
        registry,
        Arc::new(Vec::new()),
    );
    Harness {
        _dir: dir,
        _st: st,
        fake,
        engine,
        ctx,
        status,
    }
}

impl Harness {
    /// Saves `cfg` with a stored DB password.
    fn save(&self, cfg: &ConnectionConfig) {
        ConnectionRepo::save_with_secrets(
            &self.ctx.profile.db,
            cfg,
            &[(
                SecretKind::DbPassword,
                Some(SecretString::from(DB_PW.to_owned())),
            )],
        )
        .unwrap();
    }

    async fn open_saved(&self, cfg: &ConnectionConfig) -> ConnectionStatusView {
        self.save(cfg);
        self.engine.open(&self.ctx, cfg.id).await.unwrap()
    }
}

/// Collects nothing; statements' results are not under test here.
struct Discard;

impl ExecSink for Discard {
    fn on_event(&mut self, _ev: ExecEvent) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }
}

async fn run(h: &Harness, id: nc_core::SessionId, sql: &str) -> nc_core::NcResult<Vec<NcError>> {
    h.engine
        .execute(id, sql, &ExecOptions::default(), &mut Discard)
        .await
}

fn codes_of(warnings: &[NcError]) -> Vec<&str> {
    warnings.iter().map(|w| w.code.as_str()).collect()
}

/// Waits for background work (close_all's shutdown task).
async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..200 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached");
}

#[tokio::test]
async fn open_and_close_connection_with_fake_driver() {
    let h = harness();
    let cfg = config();
    let view = h.open_saved(&cfg).await;
    assert_eq!(view.conn_id, cfg.id);
    assert_eq!(view.server.product, "Fake");
    assert_eq!(view.server.version, "1.0.0");
    assert!(!view.via_tunnel);
    assert!(view.warnings.is_empty());

    // The stored secret reached the driver, which was dialled directly (no tunnel).
    let params = h.fake.connect_params();
    assert_eq!(params.len(), 1);
    assert_eq!(
        params[0]
            .secrets
            .db_password
            .as_ref()
            .map(|p| p.expose_secret().to_owned()),
        Some(DB_PW.to_owned())
    );
    assert_eq!(params[0].tcp_override, None);

    // Opening again returns the same connection.
    assert_eq!(h.engine.open(&h.ctx, cfg.id).await.unwrap(), view);
    assert_eq!(h.fake.connect_params().len(), 1);

    let sid = h.engine.open_editor_session(cfg.id, None).await.unwrap();
    h.engine.close(cfg.id).await;
    assert!(h.engine.connection(cfg.id).is_none());
    assert_eq!(h.fake.closed_connections(), 1);
    // Its editor sessions went with it.
    assert_eq!(
        h.engine.editor_session(sid).err().unwrap().code,
        codes::SESSION_NOT_FOUND
    );
    assert_eq!(
        h.status.seen(),
        vec![ConnectionStatus {
            conn_id: cfg.id,
            status: ConnectionState::Closed
        }]
    );
    // Closing again is a no-op.
    h.engine.close(cfg.id).await;
    assert_eq!(h.fake.closed_connections(), 1);
}

#[tokio::test]
async fn open_unknown_connection_fails() {
    let h = harness();
    let e = h
        .engine
        .open(&h.ctx, nc_core::ConnectionId::new())
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::CONFIG_CONNECTION_NOT_FOUND);
}

#[tokio::test]
async fn open_surfaces_connection_warnings() {
    let h = harness();
    h.fake
        .connect_warnings(vec![NcError::new(codes::TLS_PREFER_PLAINTEXT_FALLBACK)]);
    let view = h.open_saved(&config()).await;
    assert_eq!(view.warnings.len(), 1);
    assert_eq!(view.warnings[0].code, codes::TLS_PREFER_PLAINTEXT_FALLBACK);
}

#[tokio::test(start_paused = true)]
async fn connect_timeout_maps_to_db_timeout() {
    let h = harness();
    let mut cfg = config();
    cfg.timeouts.connect_secs = 3;
    h.save(&cfg);
    h.fake.slow_connect(Duration::from_secs(60));
    let started = tokio::time::Instant::now();
    let e = h.engine.open(&h.ctx, cfg.id).await.unwrap_err();
    assert_eq!(e.code, codes::DB_TIMEOUT);
    assert_eq!(e.params["secs"], "3");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(3) && elapsed < Duration::from_secs(4),
        "{elapsed:?}"
    );
    assert!(h.engine.connection(cfg.id).is_none());
}

#[tokio::test]
async fn test_connection_stops_at_first_failed_step() {
    let h = harness();
    h.fake
        .fail_next_connect(NcError::new(codes::DB_AUTH_FAILED).with_detail("Access denied"));
    let report = h
        .engine
        .test(&h.ctx, config(), SecretsUpdate::default())
        .await
        .unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(
        steps,
        [(TestStepKind::Tls, true), (TestStepKind::DbAuth, false)],
        "no Ping after the failed DbAuth"
    );
    let err = report.steps[1].error.as_ref().unwrap();
    assert_eq!(err.code, codes::DB_AUTH_FAILED);
    assert_eq!(err.detail.as_deref(), Some("Access denied"));
    assert!(!report.ok());
    assert_eq!(report.server, None);

    // A network or TLS failure stops at the Tls step.
    h.fake
        .fail_next_connect(NcError::new(codes::TLS_HANDSHAKE_FAILED));
    let report = h
        .engine
        .test(&h.ctx, config(), SecretsUpdate::default())
        .await
        .unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(steps, [(TestStepKind::Tls, false)]);
}

#[tokio::test]
async fn test_connection_runs_every_step_and_reports_warnings() {
    let h = harness();
    h.fake
        .connect_warnings(vec![NcError::new(codes::TLS_PREFER_PLAINTEXT_FALLBACK)]);
    let report = h
        .engine
        .test(&h.ctx, config(), SecretsUpdate::default())
        .await
        .unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(
        steps,
        [
            (TestStepKind::Tls, true),
            (TestStepKind::DbAuth, true),
            (TestStepKind::Ping, true)
        ]
    );
    assert_eq!(
        report.steps[0]
            .warnings
            .iter()
            .map(|w| w.code.as_str())
            .collect::<Vec<_>>(),
        [codes::TLS_PREFER_PLAINTEXT_FALLBACK]
    );
    assert!(report.ok());
    assert_eq!(report.server.unwrap().product, "Fake");
    // The test connection was closed and nothing was kept open.
    assert_eq!(h.fake.closed_connections(), 1);
    assert!(h.engine.connection(nc_core::ConnectionId::new()).is_none());
}

#[tokio::test(start_paused = true)]
async fn test_connection_ping_shares_the_connect_budget() {
    let h = harness();
    let mut cfg = config();
    cfg.timeouts.connect_secs = 3;
    // 2 s to connect leaves 1 s: a 2 s ping no longer fits.
    h.fake.slow_connect(Duration::from_secs(2));
    h.fake.slow_ping(Duration::from_secs(2));
    let started = tokio::time::Instant::now();
    let report = h
        .engine
        .test(&h.ctx, cfg, SecretsUpdate::default())
        .await
        .unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(
        steps,
        [
            (TestStepKind::Tls, true),
            (TestStepKind::DbAuth, true),
            (TestStepKind::Ping, false)
        ]
    );
    assert_eq!(
        report.steps[2].error.as_ref().unwrap().code,
        codes::DB_TIMEOUT
    );
    assert!(
        started.elapsed() < Duration::from_millis(3500),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn test_connection_uses_typed_secrets_and_keeps_saved_ones() {
    let h = harness();
    let cfg = config();
    h.save(&cfg);
    let password_seen = |i: usize| {
        h.fake.connect_params()[i]
            .secrets
            .db_password
            .as_ref()
            .map(|p| p.expose_secret().to_owned())
    };

    // Keep → the saved password.
    h.engine
        .test(&h.ctx, cfg.clone(), SecretsUpdate::default())
        .await
        .unwrap();
    assert_eq!(password_seen(0).as_deref(), Some(DB_PW));
    // Set → the typed one; nothing is saved.
    let typed = SecretsUpdate {
        db_password: SecretUpdate::Set(SecretString::from("typed-pw".to_owned())),
        ..SecretsUpdate::default()
    };
    let report = h.engine.test(&h.ctx, cfg.clone(), typed).await.unwrap();
    assert_eq!(password_seen(1).as_deref(), Some("typed-pw"));
    // Clear → none.
    let cleared = SecretsUpdate {
        db_password: SecretUpdate::Clear,
        ..SecretsUpdate::default()
    };
    h.engine.test(&h.ctx, cfg.clone(), cleared).await.unwrap();
    assert_eq!(password_seen(2), None);

    // The saved secret is unchanged, and no report carries a password.
    let stored = super::connect::stored_secrets(&h.ctx.profile.db, cfg.id).unwrap();
    assert_eq!(stored.db_password.unwrap().expose_secret(), DB_PW);
    let json = serde_json::to_string(&report).unwrap();
    assert!(
        !json.contains("typed-pw") && !json.contains(DB_PW),
        "{json}"
    );
}

#[tokio::test]
async fn test_connection_with_unreachable_ssh_stops_at_ssh_connect() {
    let h = harness();
    // A local port with nothing listening.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut cfg = config();
    cfg.ssh = Some(SshConfig {
        host: "127.0.0.1".into(),
        port,
        username: "ops".into(),
        auth: SshAuth::Password,
        keepalive_secs: 30,
    });
    let with_pw = SecretsUpdate {
        ssh_password: SecretUpdate::Set(SecretString::from("ssh-pw".to_owned())),
        ..SecretsUpdate::default()
    };
    let report = h.engine.test(&h.ctx, cfg.clone(), with_pw).await.unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(steps, [(TestStepKind::SshConnect, false)]);
    assert_eq!(
        report.steps[0].error.as_ref().unwrap().code,
        codes::SSH_CONNECT_FAILED
    );

    // Without an SSH password the credentials fail before connecting.
    let report = h
        .engine
        .test(&h.ctx, cfg, SecretsUpdate::default())
        .await
        .unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(steps, [(TestStepKind::SshAuth, false)]);
    assert!(
        h.fake.connect_params().is_empty(),
        "the driver was never reached"
    );
}

#[tokio::test]
async fn ssh_over_unix_socket_is_a_config_error() {
    let h = harness();
    let mut cfg = config();
    cfg.endpoint = Endpoint::UnixSocket {
        path: "/tmp/mysql.sock".into(),
    };
    cfg.ssh = Some(SshConfig {
        host: "bastion".into(),
        port: 22,
        username: "ops".into(),
        auth: SshAuth::Agent,
        keepalive_secs: 30,
    });
    let e = h
        .engine
        .test(&h.ctx, cfg, SecretsUpdate::default())
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::CONFIG_SSH_NEEDS_TCP);
}

#[tokio::test]
async fn lost_session_reports_and_does_not_rerun() {
    let h = harness();
    let cfg = config();
    h.open_saved(&cfg).await;
    let sid = h.engine.open_editor_session(cfg.id, None).await.unwrap();
    h.fake.drop_connection_after(1);

    assert!(run(&h, sid, "SELECT 1").await.unwrap().is_empty());
    let e = run(&h, sid, "UPDATE t SET x = 1").await.unwrap_err();
    assert_eq!(e.code, codes::SESSION_CONNECTION_LOST);
    assert_eq!(e.params["transaction_lost"], "false");
    assert_eq!(
        h.fake.executed(),
        ["SELECT 1"],
        "the lost statement was not re-run"
    );
    assert_eq!(h.fake.sessions_opened().len(), 1);

    // The next run opens a new session and runs there.
    let warnings = run(&h, sid, "SELECT 2").await.unwrap();
    assert!(warnings.is_empty());
    assert_eq!(h.fake.executed(), ["SELECT 1", "SELECT 2"]);
    assert_eq!(h.fake.sessions_opened().len(), 2);
}

#[tokio::test]
async fn refused_local_infile_ends_the_session_like_a_lost_connection() {
    let h = harness();
    let cfg = config();
    h.open_saved(&cfg).await;
    let sid = h.engine.open_editor_session(cfg.id, None).await.unwrap();
    h.fake
        .fail_next_execute(NcError::new(codes::RUN_LOCAL_INFILE_UNSUPPORTED));
    let e = run(&h, sid, "LOAD DATA LOCAL INFILE '/etc/passwd' INTO TABLE t")
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::RUN_LOCAL_INFILE_UNSUPPORTED);
    assert_eq!(h.fake.sessions_opened().len(), 1);
    // The driver left that session mid-protocol: the next run uses a new one.
    run(&h, sid, "SELECT 1").await.unwrap();
    assert_eq!(h.fake.sessions_opened().len(), 2);
}

#[tokio::test]
async fn reopened_session_warns_when_transaction_was_lost() {
    let h = harness();
    let cfg = config();
    h.open_saved(&cfg).await;
    let sid = h
        .engine
        .open_editor_session(cfg.id, Some("shop".into()))
        .await
        .unwrap();
    run(&h, sid, "BEGIN").await.unwrap();
    h.fake.drop_connection_after(0);
    let e = run(&h, sid, "UPDATE t SET x = 1").await.unwrap_err();
    assert_eq!(e.code, codes::SESSION_CONNECTION_LOST);
    assert_eq!(e.params["transaction_lost"], "true");
    {
        let session = h.engine.editor_session(sid).unwrap();
        let mut session = session.lock().await;
        assert!(session.is_dead());
        assert!(!session.in_transaction());
        // Without prepare_run, a dead session never reaches the server.
        let again = session
            .execute("SELECT 1", &ExecOptions::default(), &mut Discard)
            .await
            .unwrap_err();
        assert_eq!(again.code, codes::SESSION_CONNECTION_LOST);
    }
    let warnings = run(&h, sid, "SELECT 1").await.unwrap();
    assert_eq!(
        codes_of(&warnings),
        [codes::SESSION_REOPENED_TRANSACTION_LOST]
    );
    assert_eq!(h.fake.executed(), ["BEGIN", "SELECT 1"]);
    // The new session uses the same database.
    let opened = h.fake.sessions_opened();
    assert_eq!(opened[1].database.as_deref(), Some("shop"));
    // A canceller taken before the reopen still works.
    h.engine.canceller(sid).unwrap().cancel().await.unwrap();
}

#[tokio::test]
async fn read_only_flag_passed_to_session() {
    let h = harness();
    let mut cfg = config();
    cfg.read_only = true;
    h.open_saved(&cfg).await;
    let sid = h
        .engine
        .open_editor_session(cfg.id, Some("shop".into()))
        .await
        .unwrap();
    let opened = h.fake.sessions_opened();
    assert_eq!(opened.len(), 1);
    assert!(opened[0].read_only);
    assert_eq!(opened[0].database.as_deref(), Some("shop"));
    let e = run(&h, sid, "DELETE FROM t").await.unwrap_err();
    assert_eq!(e.code, codes::READ_ONLY_TRANSACTION);

    let rw = config();
    h.open_saved(&rw).await;
    h.engine.open_editor_session(rw.id, None).await.unwrap();
    assert!(!h.fake.sessions_opened()[1].read_only);
}

#[tokio::test]
async fn editor_sessions_need_an_open_connection() {
    let h = harness();
    let cfg = config();
    let e = h
        .engine
        .open_editor_session(cfg.id, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::SESSION_CONNECTION_NOT_OPEN);
    let e = run(&h, nc_core::SessionId::new(), "SELECT 1")
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::SESSION_NOT_FOUND);

    h.open_saved(&cfg).await;
    let sid = h.engine.open_editor_session(cfg.id, None).await.unwrap();
    h.engine.close_editor_session(sid).await;
    assert_eq!(
        h.engine.editor_session(sid).err().unwrap().code,
        codes::SESSION_NOT_FOUND
    );
    // The connection stays open.
    assert!(h.engine.connection(cfg.id).is_some());
}

#[tokio::test]
async fn close_all_closes_everything_in_the_background() {
    let h = harness();
    let a = config();
    let b = config();
    h.open_saved(&a).await;
    h.open_saved(&b).await;
    let sid = h.engine.open_editor_session(a.id, None).await.unwrap();

    h.engine.close_all();
    // Gone from the maps at once.
    assert!(h.engine.connection(a.id).is_none() && h.engine.connection(b.id).is_none());
    assert!(h.engine.editor_session(sid).is_err());
    // Closed in the background.
    eventually(|| h.fake.closed_connections() == 2).await;
    eventually(|| h.status.seen().len() == 2).await;
    assert!(
        h.status
            .seen()
            .iter()
            .all(|e| e.status == ConnectionState::Closed)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn close_all_signals_when_the_connections_are_shut_down() {
    let h = harness();
    let cfg = config();
    h.open_saved(&cfg).await;
    let sid = h.engine.open_editor_session(cfg.id, None).await.unwrap();
    let done = h.engine.close_all();
    let finished = tokio::task::spawn_blocking(move || done.wait(Duration::from_secs(10)))
        .await
        .unwrap();
    assert!(finished);
    // Everything was closed (and dropped) before the signal.
    assert_eq!(h.fake.closed_connections(), 1);
    assert_eq!(h.status.seen().len(), 1);
    assert!(h.engine.editor_session(sid).is_err());
    // Nothing open: done at once.
    assert!(h.engine.close_all().wait(Duration::ZERO));
}

#[tokio::test(start_paused = true)]
async fn close_all_abandons_a_connection_being_opened() {
    let h = Arc::new(harness());
    let cfg = config();
    h.save(&cfg);
    h.fake.slow_connect(Duration::from_secs(5));
    let opener = {
        let h = h.clone();
        let id = cfg.id;
        tokio::spawn(async move { h.engine.open(&h.ctx, id).await })
    };
    // Let the attempt reach the driver.
    eventually(|| !h.fake.connect_params().is_empty()).await;
    h.engine.close_all();
    let e = opener.await.unwrap().unwrap_err();
    assert_eq!(e.code, codes::SESSION_CLOSED);
    assert!(h.engine.connection(cfg.id).is_none());
}

#[tokio::test]
async fn a_context_from_before_a_profile_switch_opens_nothing() {
    let h = harness();
    let cfg = config();
    h.save(&cfg);
    h.engine.close_all();
    let e = h.engine.open(&h.ctx, cfg.id).await.unwrap_err();
    assert_eq!(e.code, codes::SESSION_CLOSED);
    assert!(h.fake.connect_params().is_empty());
}

#[tokio::test]
async fn close_all_drops_pending_host_key_prompts() {
    let h = harness();
    let (id, _rx) = {
        // Register a prompt the way a verification would.
        let prompts = h.engine.prompts().clone();
        let v = AppHostKeyVerifier::new(
            h.ctx.profile.db.clone(),
            prompts.clone(),
            Arc::new(FakeVerifierSink::default()),
            Duration::from_secs(120),
        );
        let key =
            nc_tunnel::HostKeyInfo::from_openssh(super::host_keys::tests::HOST_KEY_A_PUB).unwrap();
        let waiting = tokio::spawn(async move { v.verify("bastion", 22, &key).await });
        eventually(|| !prompts.pending_ids().is_empty()).await;
        (prompts.pending_ids()[0].clone(), waiting)
    };
    h.engine.close_all();
    let e = h.engine.answer_host_key(&id, true).unwrap_err();
    assert_eq!(e.code, codes::SSH_HOST_KEY_PROMPT_EXPIRED);
    let verdict = _rx.await.unwrap().unwrap_err();
    assert_eq!(verdict.code, codes::SSH_HOST_KEY_REJECTED);
}

use nc_tunnel::HostKeyVerifier as _;

fn kv_config() -> ConnectionConfig {
    ConnectionConfig {
        name: "cache".into(),
        kind: DataSourceKind::Redis,
        endpoint: Endpoint::Tcp {
            host: "cache.internal".into(),
            port: 6379,
        },
        auth: AuthConfig {
            username: None,
            method: AuthMethod::Password,
        },
        ..config()
    }
}

fn doc_config() -> ConnectionConfig {
    ConnectionConfig {
        name: "docs".into(),
        kind: DataSourceKind::Mongo,
        endpoint: Endpoint::Uri {
            uri: "mongodb://app@h1:27017,h2:27017/shop".into(),
        },
        ..config()
    }
}

fn paradigm_error(e: &NcError) -> (&str, &str) {
    (e.code.as_str(), e.params["expected"].as_str())
}

#[tokio::test]
async fn open_and_test_fake_kv_connection_reports_steps() {
    let h = harness();
    let cfg = kv_config();
    let report = h
        .engine
        .test(&h.ctx, cfg.clone(), SecretsUpdate::default())
        .await
        .unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(
        steps,
        [
            (TestStepKind::Tls, true),
            (TestStepKind::DbAuth, true),
            (TestStepKind::Ping, true)
        ]
    );
    assert_eq!(report.server.unwrap().product, "Redis");

    let view = h.open_saved(&cfg).await;
    assert_eq!(view.server.product, "Redis");
    let conn = h.engine.connection(cfg.id).unwrap();
    assert!(conn.kv().is_ok());
    let sql = conn.sql().err().unwrap();
    assert_eq!(paradigm_error(&sql), (codes::SESSION_WRONG_PARADIGM, "sql"));
    let doc = conn.doc().err().unwrap();
    assert_eq!(
        paradigm_error(&doc),
        (codes::SESSION_WRONG_PARADIGM, "document")
    );
    // The key-value API answers.
    let overview = conn.kv().unwrap().overview().await.unwrap();
    assert_eq!(overview.separator, ":");

    // A document connection gives only the document API.
    let cfg = doc_config();
    let view = h.open_saved(&cfg).await;
    assert_eq!(view.server.product, "MongoDB");
    let conn = h.engine.connection(cfg.id).unwrap();
    assert!(conn.doc().unwrap().list_databases().await.is_ok());
    let kv = conn.kv().err().unwrap();
    assert_eq!(
        paradigm_error(&kv),
        (codes::SESSION_WRONG_PARADIGM, "key_value")
    );
}

#[tokio::test]
async fn sql_commands_on_kv_connection_return_wrong_paradigm() {
    use crate::commands::explorer;
    use crate::ipc::error::IpcError;
    use nc_core::{ObjectKind, ObjectScope, PageRequest, TableRef};

    let h = harness();
    for cfg in [kv_config(), doc_config()] {
        h.open_saved(&cfg).await;
        let id = cfg.id;
        let wrong =
            |e: NcError| assert_eq!(paradigm_error(&e), (codes::SESSION_WRONG_PARADIGM, "sql"));
        let wrong_ipc = |e: IpcError| {
            assert_eq!(
                (e.code.as_str(), e.params["expected"].as_str()),
                (codes::SESSION_WRONG_PARADIGM, "sql")
            );
        };

        // Editor session.
        wrong(h.engine.open_editor_session(id, None).await.unwrap_err());

        // Explorer.
        let table = TableRef {
            database: "db".into(),
            schema: None,
            name: "t".into(),
        };
        wrong_ipc(explorer::databases(&h.engine, id).await.unwrap_err());
        wrong_ipc(explorer::schemas(&h.engine, id, "db").await.unwrap_err());
        let scope = ObjectScope {
            database: "db".into(),
            schema: None,
            kind: ObjectKind::Table,
        };
        wrong_ipc(explorer::objects(&h.engine, id, &scope).await.unwrap_err());
        wrong_ipc(explorer::columns(&h.engine, id, &table).await.unwrap_err());
        wrong_ipc(
            explorer::completion(&h.engine, id, "db", None)
                .await
                .unwrap_err(),
        );

        // Table data.
        let page = PageRequest {
            offset: 0,
            limit: 10,
            sort: Vec::new(),
            filters: Vec::new(),
            raw_where: None,
        };
        wrong(
            h.engine
                .open_table_page(id, &table, page)
                .await
                .unwrap_err(),
        );
        wrong(
            h.engine
                .count_rows(id, &table, &[], None)
                .await
                .unwrap_err(),
        );
        wrong(
            h.engine
                .preview_edits(id, &table, &[], false)
                .await
                .unwrap_err(),
        );
        wrong(
            h.engine
                .apply_edits(id, &table, &[], false, None)
                .await
                .unwrap_err(),
        );
    }
}

#[tokio::test]
async fn a_password_left_in_a_stored_uri_is_refused_not_dropped() {
    let h = harness();
    for uri in [
        "redis://:hunter2@cache.internal/0",
        "mongodb://app:hunter2@h1,h2/shop",
        "mysql://app@db.internal/shop?password=hunter2",
    ] {
        let kind = match uri.split_once(':').unwrap().0 {
            "redis" => DataSourceKind::Redis,
            "mongodb" => DataSourceKind::Mongo,
            _ => DataSourceKind::MySql,
        };
        // Written straight to the profile (as an imported file could), past
        // `save_connection`, which would have moved the password out.
        let cfg = ConnectionConfig {
            kind,
            endpoint: Endpoint::Uri { uri: uri.into() },
            ..config()
        };
        h.save(&cfg);
        let e = h.engine.open(&h.ctx, cfg.id).await.unwrap_err();
        assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
        assert_eq!(e.params["reason"], "password_in_uri", "{uri}");
        assert!(!format!("{e:?}").contains("hunter2"), "{uri}");
        let e = h
            .engine
            .test(&h.ctx, cfg.clone(), SecretsUpdate::default())
            .await
            .unwrap_err();
        assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
    }
    // Nothing reached a driver.
    assert!(h.fake.connect_params().is_empty());
}

#[tokio::test]
async fn closing_connection_releases_connection_results() {
    let h = harness();
    let (kv, docs) = (kv_config(), doc_config());
    h.open_saved(&kv).await;
    h.open_saved(&docs).await;
    let result = || nc_core::BufferedResult {
        columns: vec![nc_core::ColumnMeta {
            name: "value".into(),
            db_type: "string".into(),
            nullable: None,
            is_primary_key: false,
            source_table: None,
            source_column: None,
        }],
        rows: vec![vec![nc_core::Value::Text("v".into())]],
        ..Default::default()
    };
    let owned = h.engine.results.insert_for_connection(kv.id, result());
    let kept = h.engine.results.insert_for_connection(docs.id, result());
    assert_eq!(h.engine.fetch_page(owned, 0, 10).unwrap().len(), 1);

    h.engine.close(kv.id).await;
    assert_eq!(
        h.engine.fetch_page(owned, 0, 10).unwrap_err().code,
        codes::RUN_RESULT_NOT_FOUND
    );
    assert_eq!(h.engine.fetch_page(kept, 0, 10).unwrap().len(), 1);

    // Closing every connection releases the rest.
    h.engine.close_all();
    assert_eq!(
        h.engine.fetch_page(kept, 0, 10).unwrap_err().code,
        codes::RUN_RESULT_NOT_FOUND
    );
}
