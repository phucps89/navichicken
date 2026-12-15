//! The connect pipeline shared by "open connection" and "test connection":
//! SSH tunnel (host key, authentication) → TLS material → driver connect,
//! bounded by the connection's connect timeout. Each phase is recorded as a
//! [`TestStep`] so Test Connection can say which one failed.

use crate::commands::connections::{SecretUpdate, SecretsUpdate};
use crate::commands::uri::{is_mongo_socket, mongo_host_port};
use crate::ipc::error::IpcError;
use async_trait::async_trait;
use nc_core::{
    ConnectParams, Connection, ConnectionConfig, ConnectionId, Driver, Endpoint, NcError, NcResult,
    ResolvedSecrets, SecretKey, SecretKind, ServerInfo, TlsMaterial, codes, split_mongo_uri,
    split_uri_password,
};
use nc_profile::{ProfileDb, ProfileDbSecretStore};
use nc_secrets::SecretStore;
use nc_tunnel::{HostKeyInfo, HostKeyVerifier, Tunnel, TunnelSpec};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use specta::Type;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

/// One phase of a connection attempt, in the order they run. The SSH phases
/// only appear for connections with an SSH tunnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum TestStepKind {
    /// TCP connection and SSH handshake with the bastion.
    SshConnect,
    /// The bastion's host key against the profile's known hosts.
    SshHostKey,
    /// SSH authentication (password, key or agent).
    SshAuth,
    /// Reaching the database server and the TLS handshake (or the
    /// plaintext connection when TLS is off).
    Tls,
    /// Logging in to the database.
    DbAuth,
    /// A round trip on the new connection.
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TestStep {
    pub step: TestStepKind,
    pub ok: bool,
    /// Time spent in this phase. `Tls` and `DbAuth` happen inside one driver
    /// call: its time is reported on `DbAuth` (or on the phase that failed).
    pub elapsed_ms: u64,
    pub error: Option<IpcError>,
    /// Non-fatal problems, e.g. `tls.prefer_plaintext_fallback` on `Tls`.
    pub warnings: Vec<IpcError>,
}

/// Result of Test Connection: the phases that ran, stopping at the first
/// one that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TestReport {
    pub steps: Vec<TestStep>,
    /// Product and version, when every step passed.
    pub server: Option<ServerInfo>,
}

impl TestReport {
    pub fn ok(&self) -> bool {
        self.steps.iter().all(|s| s.ok)
    }
}

/// Steps recorded during one attempt.
#[derive(Debug, Default)]
pub(crate) struct StepLog(Vec<TestStep>);

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

impl StepLog {
    pub(crate) fn ok(&mut self, step: TestStepKind, elapsed: Duration, warnings: Vec<NcError>) {
        self.0.push(TestStep {
            step,
            ok: true,
            elapsed_ms: millis(elapsed),
            error: None,
            warnings: warnings.into_iter().map(IpcError::from).collect(),
        });
    }

    pub(crate) fn fail(&mut self, step: TestStepKind, elapsed: Duration, error: &NcError) {
        self.0.push(TestStep {
            step,
            ok: false,
            elapsed_ms: millis(elapsed),
            error: Some(IpcError::from(error.clone())),
            warnings: Vec::new(),
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn into_report(self, server: Option<ServerInfo>) -> TestReport {
        TestReport {
            steps: self.0,
            server,
        }
    }
}

/// Secrets saved for a connection.
pub(crate) fn stored_secrets(db: &ProfileDb, id: ConnectionId) -> NcResult<ResolvedSecrets> {
    input_secrets(db, id, SecretsUpdate::default())
}

/// Secrets for a test run: typed values win, `Keep` reads the saved one,
/// `Clear` (or an empty value) means none.
pub(crate) fn input_secrets(
    db: &ProfileDb,
    id: ConnectionId,
    input: SecretsUpdate,
) -> NcResult<ResolvedSecrets> {
    let store = ProfileDbSecretStore::new(db.clone());
    let pick = |kind, update: SecretUpdate| -> NcResult<Option<SecretString>> {
        match update {
            SecretUpdate::Keep => store.get(&SecretKey {
                connection_id: id,
                kind,
            }),
            SecretUpdate::Set(v) if !v.expose_secret().is_empty() => Ok(Some(v)),
            SecretUpdate::Set(_) | SecretUpdate::Clear => Ok(None),
        }
    };
    Ok(ResolvedSecrets {
        db_password: pick(SecretKind::DbPassword, input.db_password)?,
        ssh_password: pick(SecretKind::SshPassword, input.ssh_password)?,
        ssh_key_passphrase: pick(SecretKind::SshKeyPassphrase, input.ssh_key_passphrase)?,
        ssh_private_key: pick(SecretKind::SshPrivateKey, input.ssh_private_key)?,
        tls_client_key: pick(SecretKind::TlsClientKey, input.tls_client_key)?,
    })
}

/// Host and port the SSH tunnel forwards to: the configured TCP endpoint, or
/// the single host of a URI endpoint. A `mongodb://` URI is read with
/// [`split_mongo_uri`] (the `url` crate rejects its host lists); a host list,
/// a `mongodb+srv://` name or a socket is `config.ssh_needs_tcp`.
pub(crate) fn tunnel_target(endpoint: &Endpoint, default_port: u16) -> NcResult<(String, u16)> {
    let unsupported = || NcError::new(codes::CONFIG_SSH_NEEDS_TCP);
    match endpoint {
        Endpoint::Tcp { host, port } => Ok((host.clone(), *port)),
        Endpoint::UnixSocket { .. } => Err(unsupported()),
        Endpoint::Uri { uri } if is_mongo_uri(uri) => {
            let parts = split_mongo_uri(uri)?;
            let [entry] = parts.hosts.as_slice() else {
                return Err(unsupported());
            };
            if parts.srv {
                return Err(unsupported());
            }
            let (host, port) = mongo_host_port(entry)?;
            if host.is_empty() || is_mongo_socket(&host) {
                return Err(unsupported());
            }
            Ok((host, port.unwrap_or(default_port)))
        }
        Endpoint::Uri { uri } => {
            let url = url::Url::parse(uri)
                .map_err(|e| NcError::new(codes::CONFIG_INVALID_URI).with_detail(e.to_string()))?;
            let host = match url.host() {
                Some(url::Host::Domain(d)) => d.to_owned(),
                Some(url::Host::Ipv4(a)) => a.to_string(),
                Some(url::Host::Ipv6(a)) => a.to_string(),
                None => return Err(unsupported()),
            };
            // Several hosts (`h1,h2`) cannot share one forwarded port.
            if host.is_empty() || host.contains(',') {
                return Err(unsupported());
            }
            Ok((host, url.port().unwrap_or(default_port)))
        }
    }
}

/// Whether `uri` is a `mongodb://` or `mongodb+srv://` URI (any case).
fn is_mongo_uri(uri: &str) -> bool {
    uri.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("mongodb") || scheme.eq_ignore_ascii_case("mongodb+srv")
    })
}

/// Refuses a URI endpoint that still holds a password. Saving and Test
/// Connection move such a password to the secret store, but a configuration
/// written another way (an imported file) could keep one, which the drivers
/// would ignore: `config.invalid_uri` with `params.reason = password_in_uri`
/// (saving the connection again moves it out).
fn refuse_uri_password(endpoint: &Endpoint) -> NcResult<()> {
    if let Endpoint::Uri { uri } = endpoint
        && split_uri_password(uri)?.1.is_some()
    {
        return Err(NcError::new(codes::CONFIG_INVALID_URI).with_param("reason", "password_in_uri"));
    }
    Ok(())
}

/// How far the tunnel's host key check got.
#[derive(Debug, Clone, Copy, Default)]
struct ProbeState {
    started: Option<Instant>,
    /// When verification finished, and whether the key was accepted.
    finished: Option<(Instant, bool)>,
    /// Time spent inside the verifier (the user reading a prompt).
    waited: Duration,
}

/// Wraps the real verifier to see when the host key check runs and how
/// long it waits for the user.
struct HostKeyProbe {
    inner: Arc<dyn HostKeyVerifier>,
    state: Mutex<ProbeState>,
}

impl HostKeyProbe {
    fn state(&self) -> ProbeState {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, f: impl FnOnce(&mut ProbeState)) {
        f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

#[async_trait]
impl HostKeyVerifier for HostKeyProbe {
    async fn verify(&self, host: &str, port: u16, key: &HostKeyInfo) -> Result<(), NcError> {
        let start = Instant::now();
        self.update(|s| s.started = s.started.or(Some(start)));
        let res = self.inner.verify(host, port, key).await;
        let end = Instant::now();
        self.update(|s| {
            s.waited += end - start;
            s.finished = s.finished.or(Some((end, res.is_ok())));
        });
        res
    }
}

/// The connect timeout, not counting time spent waiting for the user to
/// answer a host key prompt.
pub(crate) struct Budget {
    started: Instant,
    limit: Duration,
    probe: Option<Arc<HostKeyProbe>>,
}

impl Budget {
    pub(crate) fn remaining(&self) -> Duration {
        let waited = self
            .probe
            .as_ref()
            .map_or(Duration::ZERO, |p| p.state().waited);
        (self.limit + waited).saturating_sub(self.started.elapsed())
    }
}

pub(crate) struct ConnectInput {
    pub config: ConnectionConfig,
    pub secrets: ResolvedSecrets,
    pub driver: Arc<dyn Driver>,
    pub rds_ca: Arc<Vec<u8>>,
    pub verifier: Arc<dyn HostKeyVerifier>,
}

/// A connection that is up, with its tunnel.
pub(crate) struct Established {
    pub conn: Box<dyn Connection>,
    pub tunnel: Option<Tunnel>,
    pub budget: Budget,
}

/// How long closing a connection may take before it is abandoned.
pub(crate) const CLOSE_GRACE: Duration = Duration::from_secs(5);

impl Established {
    pub(crate) async fn shutdown(self) {
        let _ = tokio::time::timeout(CLOSE_GRACE, self.conn.close()).await;
        if let Some(t) = self.tunnel {
            t.close().await;
        }
    }
}

pub(crate) fn db_timeout(config: &ConnectionConfig) -> NcError {
    NcError::new(codes::DB_TIMEOUT).with_param("secs", config.timeouts.connect_secs)
}

/// Errors raised before any credential reaches the SSH server (reading the
/// key, asking the agent, a missing password): they belong to `SshAuth`.
fn is_ssh_credential_error(e: &NcError) -> bool {
    matches!(
        e.code.as_str(),
        codes::SSH_AUTH_FAILED
            | codes::SSH_KEY_PARSE_FAILED
            | codes::SSH_KEY_PASSPHRASE_REQUIRED
            | codes::SSH_AGENT_UNAVAILABLE
    )
}

/// Driver errors raised before the server checked the credentials.
fn fails_before_db_auth(e: &NcError) -> bool {
    e.code.starts_with("tls.")
        || e.code.starts_with("config.")
        || matches!(
            e.code.as_str(),
            codes::DB_CONNECT_FAILED | codes::DB_TIMEOUT
        )
}

/// Records the SSH steps of a tunnel attempt that ended with `outcome`.
fn log_tunnel(
    log: &mut StepLog,
    started: Instant,
    probe: &HostKeyProbe,
    outcome: Option<&NcError>,
) {
    use TestStepKind::{SshAuth, SshConnect, SshHostKey};
    let state = probe.state();
    let now = Instant::now();
    let Some(verify_start) = state.started else {
        // The handshake never reached the host key.
        match outcome {
            Some(e) if is_ssh_credential_error(e) => log.fail(SshAuth, now - started, e),
            Some(e) => log.fail(SshConnect, now - started, e),
            None => log.ok(SshConnect, now - started, Vec::new()),
        }
        return;
    };
    log.ok(SshConnect, verify_start - started, Vec::new());
    match state.finished {
        Some((verify_end, true)) => {
            log.ok(SshHostKey, verify_end - verify_start, Vec::new());
            match outcome {
                Some(e) => log.fail(SshAuth, now - verify_end, e),
                None => log.ok(SshAuth, now - verify_end, Vec::new()),
            }
        }
        _ => {
            let e = outcome
                .cloned()
                .unwrap_or_else(|| NcError::new(codes::SSH_HOST_KEY_REJECTED));
            log.fail(SshHostKey, now - verify_start, &e);
        }
    }
}

/// Opens the tunnel (if any) and the driver connection, recording each
/// phase in `log`. Configuration errors found before any phase starts are
/// returned without a step.
pub(crate) async fn establish(input: ConnectInput, log: &mut StepLog) -> NcResult<Established> {
    let ConnectInput {
        config,
        secrets,
        driver,
        rds_ca,
        verifier,
    } = input;
    refuse_uri_password(&config.endpoint)?;
    let limit = Duration::from_secs(u64::from(config.timeouts.connect_secs.max(1)));
    let started = Instant::now();
    let mut budget = Budget {
        started,
        limit,
        probe: None,
    };

    let tunnel = match &config.ssh {
        None => None,
        Some(ssh) => {
            let (target_host, target_port) =
                tunnel_target(&config.endpoint, driver.info().default_port)?;
            let probe = Arc::new(HostKeyProbe {
                inner: verifier,
                state: Mutex::default(),
            });
            budget.probe = Some(probe.clone());
            let spec = TunnelSpec {
                ssh: ssh.clone(),
                target_host,
                target_port,
                password: secrets.ssh_password.clone(),
                key_passphrase: secrets.ssh_key_passphrase.clone(),
                private_key_pem: secrets.ssh_private_key.clone(),
            };
            match Tunnel::start(spec, probe.clone(), limit).await {
                Ok(t) => {
                    log_tunnel(log, started, &probe, None);
                    Some(t)
                }
                Err(e) => {
                    log_tunnel(log, started, &probe, Some(&e));
                    return Err(e);
                }
            }
        }
    };

    let tls_started = Instant::now();
    let rds = (!rds_ca.is_empty()).then_some(rds_ca.as_slice());
    let tls = match TlsMaterial::load(&config.tls, rds, secrets.tls_client_key.clone()) {
        Ok(tls) => tls,
        Err(e) => {
            log.fail(TestStepKind::Tls, tls_started.elapsed(), &e);
            if let Some(t) = tunnel {
                t.close().await;
            }
            return Err(e);
        }
    };
    let params = ConnectParams {
        config: config.clone(),
        tcp_override: tunnel.as_ref().map(Tunnel::local_addr),
        secrets,
        tls,
    };
    let connect_started = Instant::now();
    let res = match tokio::time::timeout(budget.remaining(), driver.connect(params)).await {
        Ok(res) => res,
        Err(_) => Err(db_timeout(&config)),
    };
    match res {
        Ok(conn) => {
            let (tls_warnings, other): (Vec<_>, Vec<_>) = conn
                .warnings()
                .into_iter()
                .partition(|w| w.code.starts_with("tls."));
            log.ok(
                TestStepKind::Tls,
                connect_started - tls_started,
                tls_warnings,
            );
            log.ok(TestStepKind::DbAuth, connect_started.elapsed(), other);
            Ok(Established {
                conn,
                tunnel,
                budget,
            })
        }
        Err(e) => {
            if fails_before_db_auth(&e) {
                log.fail(TestStepKind::Tls, tls_started.elapsed(), &e);
            } else {
                log.ok(TestStepKind::Tls, connect_started - tls_started, Vec::new());
                log.fail(TestStepKind::DbAuth, connect_started.elapsed(), &e);
            }
            if let Some(t) = tunnel {
                t.close().await;
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_target_from_tcp_and_single_host_uri() {
        let tcp = Endpoint::Tcp {
            host: "db.internal".into(),
            port: 3307,
        };
        assert_eq!(
            tunnel_target(&tcp, 3306).unwrap(),
            ("db.internal".into(), 3307)
        );
        let uri = |u: &str| Endpoint::Uri { uri: u.into() };
        assert_eq!(
            tunnel_target(&uri("postgres://app@db.internal/shop"), 5432).unwrap(),
            ("db.internal".into(), 5432)
        );
        assert_eq!(
            tunnel_target(&uri("mysql://[::1]:3310/x"), 3306).unwrap(),
            ("::1".into(), 3310)
        );
        for bad in [
            Endpoint::UnixSocket {
                path: "/tmp/mysql.sock".into(),
            },
            uri("postgres://h1,h2/db"),
            uri("postgres:///db?host=/tmp"),
        ] {
            assert_eq!(
                tunnel_target(&bad, 5432).unwrap_err().code,
                codes::CONFIG_SSH_NEEDS_TCP,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn tunnel_target_multi_host_mongo_needs_tcp() {
        let uri = |u: &str| Endpoint::Uri { uri: u.into() };
        for bad in [
            uri("mongodb://u@h1:27017,h2:27017/db?replicaSet=rs0"),
            uri("mongodb://h1,h2"),
            uri("mongodb+srv://cluster0.example.net/shop"),
            uri("mongodb://%2Ftmp%2Fmongodb-27017.sock/"),
        ] {
            assert_eq!(
                tunnel_target(&bad, 27017).unwrap_err().code,
                codes::CONFIG_SSH_NEEDS_TCP,
                "{bad:?}"
            );
        }
        assert_eq!(
            tunnel_target(&uri("MongoDB://u@[::1]:27018/db?w=1"), 27017).unwrap(),
            ("::1".into(), 27018)
        );
        assert_eq!(
            tunnel_target(&uri("mongodb://u:p%40ss@h1,h2/"), 27017)
                .unwrap_err()
                .code,
            codes::CONFIG_SSH_NEEDS_TCP
        );
    }

    #[test]
    fn tunnel_target_uses_driver_default_ports() {
        let uri = |u: &str| Endpoint::Uri { uri: u.into() };
        let redis_port = nc_driver_redis::driver().info().default_port;
        let mongo_port = nc_driver_mongo::driver().info().default_port;
        assert_eq!((redis_port, mongo_port), (6379, 27017));
        assert_eq!(
            tunnel_target(&uri("rediss://u@cache.internal/2"), redis_port).unwrap(),
            ("cache.internal".into(), 6379)
        );
        assert_eq!(
            tunnel_target(&uri("mongodb://u@mongo.internal/shop"), mongo_port).unwrap(),
            ("mongo.internal".into(), 27017)
        );
    }

    #[test]
    fn report_ok_only_when_every_step_passed() {
        let mut log = StepLog::default();
        log.ok(TestStepKind::Tls, Duration::from_millis(3), Vec::new());
        assert!(log.into_report(None).ok());
        let mut log = StepLog::default();
        log.fail(
            TestStepKind::DbAuth,
            Duration::ZERO,
            &NcError::new(codes::DB_AUTH_FAILED),
        );
        assert!(!log.into_report(None).ok());
    }
}
