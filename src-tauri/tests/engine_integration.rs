//! Engine against real containers: MySQL through the `nc-test-sshd` bastion
//! with an unknown host key, and Test Connection with a wrong password.
//! Run with `cargo test -p nc-app --features integration --test engine_integration`
//! (needs Docker and `scripts/build-test-images.sh`).
#![cfg(feature = "integration")]

use nc_app::commands::connections::{SecretUpdate, SecretsUpdate};
use nc_app::commands::profile::{self, NewProtectionInput};
use nc_app::engine::{
    ConnectionStatus, Engine, EngineCtx, HostKeyPrompt, HostKeyPrompts, PromptSink, StatusSink,
    TestStepKind,
};
use nc_app::state::AppState;
use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment,
    ExecEvent, ExecOptions, ExecSink, SecretKind, SshAuth, SshConfig, Timeouts, TlsConfig, TlsMode,
    codes,
};
use nc_profile::{AppPaths, ConnectionRepo, KnownHostRepo};
use nc_secrets::{InMemoryKeyVault, KeyVault};
use nc_testkit::containers::{self, HOST_KEY_A_FINGERPRINT};
use secrecy::SecretString;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, OnceLock};

/// Plays the UI: records each prompt and answers "trust" from another task.
#[derive(Default)]
struct TrustingUi {
    prompts: OnceLock<Arc<HostKeyPrompts>>,
    seen: Mutex<Vec<HostKeyPrompt>>,
}

impl PromptSink for TrustingUi {
    fn host_key_prompt(&self, prompt: HostKeyPrompt) {
        self.seen.lock().unwrap().push(prompt.clone());
        let prompts = self.prompts.get().expect("engine attached").clone();
        tokio::spawn(async move { prompts.answer(&prompt.prompt_id, true).unwrap() });
    }
}

struct NoStatus;

impl StatusSink for NoStatus {
    fn connection_status(&self, _event: ConnectionStatus) {}
}

struct Rows(Vec<ExecEvent>);

impl ExecSink for Rows {
    fn on_event(&mut self, ev: ExecEvent) -> ControlFlow<()> {
        self.0.push(ev);
        ControlFlow::Continue(())
    }
}

fn open_profile(dir: &std::path::Path) -> AppState {
    let vault: Arc<dyn KeyVault> = Arc::new(InMemoryKeyVault::default());
    let st = AppState::new(AppPaths::new(dir), Some(vault), Vec::new());
    let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
    profile::open(&st, meta.id, None).unwrap();
    st
}

fn ctx(st: &AppState) -> EngineCtx {
    st.engine_ctx().unwrap()
}

fn mysql_config(host: &str, port: u16, user: &str, database: &str) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name: "mysql".into(),
        kind: DataSourceKind::MySql,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint: Endpoint::Tcp {
            host: host.into(),
            port,
        },
        auth: AuthConfig {
            username: Some(user.into()),
            method: AuthMethod::Password,
        },
        default_database: Some(database.into()),
        tls: TlsConfig {
            mode: TlsMode::Disable,
            ..TlsConfig::default()
        },
        ssh: None,
        timeouts: Timeouts::default(),
        options: Default::default(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn open_mysql_through_ssh_with_unknown_host_key_prompts_then_connects() {
    nc_core::tls::ensure_crypto_provider();
    let db = containers::mysql_container("8.0").await;
    let sshd = containers::sshd().await;
    let dir = tempfile::tempdir().unwrap();
    let st = open_profile(dir.path());
    let ui = Arc::new(TrustingUi::default());
    let engine = Engine::new(ui.clone(), Arc::new(NoStatus));
    ui.prompts.set(engine.prompts().clone()).ok().unwrap();
    let ctx = engine.context(
        profile::current(&st).unwrap(),
        st.registry.clone(),
        st.rds_ca.clone(),
    );

    // The database is dialled by its name on the Docker network, through the bastion.
    let mut cfg = mysql_config(&db.network_alias, 3306, &db.user, &db.database);
    cfg.ssh = Some(SshConfig {
        host: sshd.host.clone(),
        port: sshd.port,
        username: sshd.user.clone(),
        auth: SshAuth::Password,
        keepalive_secs: 30,
    });
    ConnectionRepo::save_with_secrets(
        &ctx.profile.db,
        &cfg,
        &[
            (
                SecretKind::DbPassword,
                Some(SecretString::from(db.password.clone())),
            ),
            (
                SecretKind::SshPassword,
                Some(SecretString::from(sshd.password.clone())),
            ),
        ],
    )
    .unwrap();

    let view = engine.open(&ctx, cfg.id).await.expect("open through ssh");
    assert!(view.via_tunnel);
    assert_eq!(view.server.product, "MySQL");
    assert!(
        view.server.version.starts_with("8.0"),
        "{}",
        view.server.version
    );

    let seen = ui.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one prompt for the unknown host key");
    assert_eq!(seen[0].fingerprint, HOST_KEY_A_FINGERPRINT);
    assert!(
        seen[0].known_key_types.is_empty(),
        "a real first connection"
    );
    assert_eq!(
        (seen[0].host.as_str(), seen[0].port),
        (sshd.host.as_str(), sshd.port)
    );
    let known = KnownHostRepo::get(&ctx.profile.db, &sshd.host, sshd.port).unwrap();
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].fingerprint_sha256, HOST_KEY_A_FINGERPRINT);

    // Queries go through the tunnel.
    let sid = engine.open_editor_session(cfg.id, None).await.unwrap();
    let mut rows = Rows(Vec::new());
    engine
        .execute(sid, "SELECT 41 + 1", &ExecOptions::default(), &mut rows)
        .await
        .unwrap();
    assert!(
        rows.0
            .iter()
            .any(|e| matches!(e, ExecEvent::Rows(r) if r.len() == 1)),
        "{:?}",
        rows.0
    );
    engine.close(cfg.id).await;

    // The key is known now: opening again does not prompt.
    engine.open(&ctx, cfg.id).await.unwrap();
    assert_eq!(ui.seen.lock().unwrap().len(), 1);
    engine.close(cfg.id).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_connection_with_wrong_password_stops_at_db_auth() {
    nc_core::tls::ensure_crypto_provider();
    let db = containers::mysql_container("8.0").await;
    let dir = tempfile::tempdir().unwrap();
    let st = open_profile(dir.path());
    let cfg = mysql_config(&db.host, db.port, &db.user, &db.database);
    let wrong = SecretsUpdate {
        db_password: SecretUpdate::Set(SecretString::from("definitely-wrong".to_owned())),
        ..SecretsUpdate::default()
    };
    let report = st.engine.test(&ctx(&st), cfg.clone(), wrong).await.unwrap();
    let steps: Vec<_> = report.steps.iter().map(|s| (s.step, s.ok)).collect();
    assert_eq!(
        steps,
        [(TestStepKind::Tls, true), (TestStepKind::DbAuth, false)],
        "{report:?}"
    );
    assert_eq!(
        report.steps[1].error.as_ref().unwrap().code,
        codes::DB_AUTH_FAILED
    );
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("definitely-wrong"));

    // With the right password every step passes.
    let right = SecretsUpdate {
        db_password: SecretUpdate::Set(SecretString::from(db.password.clone())),
        ..SecretsUpdate::default()
    };
    let report = st.engine.test(&ctx(&st), cfg, right).await.unwrap();
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.steps.last().unwrap().step, TestStepKind::Ping);
    assert_eq!(report.server.unwrap().product, "MySQL");
}
