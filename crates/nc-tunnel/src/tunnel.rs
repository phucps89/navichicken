//! The tunnel: SSH session supervisor, loopback listener and forwarding tasks.
//!
//! One supervisor task owns the listener and the current SSH session. Each
//! accepted connection gets a `direct-tcpip` channel in a task of the
//! session's `JoinSet`. When the session drops, those tasks are aborted
//! (closing their local clients), status turns `Reconnecting`, and the
//! session is re-established (host key verified again) after 1 s, 2 s and
//! 4 s; if all three attempts fail the status is `Down` and the listener closes.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use nc_core::{NcError, NcResult, SshConfig, codes};
use russh::client::{self, Handle};
use russh::keys::PublicKeyOrCertificate;
use secrecy::SecretString;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard, WaitForCancellationFutureOwned};

use crate::auth::{self, Credentials};
use crate::known_hosts::{HostKeyInfo, HostKeyVerifier};

/// Delays before each reconnect attempt.
const RECONNECT_BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
/// Unanswered keepalives before the session is considered dead.
const KEEPALIVE_MAX: usize = 3;
/// How long `close` waits for the SSH disconnect to be flushed.
const DISCONNECT_GRACE: Duration = Duration::from_secs(1);

/// Everything needed to open a tunnel. Secrets come from the profile's SecretStore.
#[derive(Debug, Clone)]
pub struct TunnelSpec {
    pub ssh: SshConfig,
    pub target_host: String,
    pub target_port: u16,
    pub password: Option<SecretString>,
    pub key_passphrase: Option<SecretString>,
    pub private_key_pem: Option<SecretString>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelStatus {
    Up,
    Reconnecting,
    Down(NcError),
}

/// A running tunnel. Dropping it without [`Tunnel::close`] still stops every task.
pub struct Tunnel {
    local_addr: SocketAddr,
    status: watch::Receiver<TunnelStatus>,
    cancel: CancellationToken,
    supervisor: Option<JoinHandle<()>>,
}

impl Tunnel {
    /// Connects, verifies the host key (before any credential is sent),
    /// authenticates, then listens on `127.0.0.1:<random>`.
    /// `connect_timeout` bounds TCP connect + handshake + authentication,
    /// excluding the time spent inside `verifier` (it may be waiting for the user).
    pub async fn start(
        spec: TunnelSpec,
        verifier: Arc<dyn HostKeyVerifier>,
        connect_timeout: Duration,
    ) -> NcResult<Tunnel> {
        let credentials = Credentials::prepare(&spec).await?;
        let connector = Connector {
            spec,
            credentials,
            verifier,
            connect_timeout,
        };
        let session = connector.connect().await?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| NcError::new(codes::SSH_CONNECT_FAILED).with_detail(e.to_string()))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| NcError::new(codes::SSH_CONNECT_FAILED).with_detail(e.to_string()))?;

        let (status_tx, status) = watch::channel(TunnelStatus::Up);
        let cancel = CancellationToken::new();
        let supervisor = tokio::spawn(supervise(
            connector,
            session,
            listener,
            status_tx,
            cancel.clone(),
        ));
        Ok(Tunnel {
            local_addr,
            status,
            cancel,
            supervisor: Some(supervisor),
        })
    }

    /// Always a `127.0.0.1` address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn status(&self) -> watch::Receiver<TunnelStatus> {
        self.status.clone()
    }

    /// Stops the listener, aborts forwarding and disconnects the session.
    pub async fn close(mut self) {
        self.cancel.cancel();
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.await;
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(supervisor) = self.supervisor.take() {
            supervisor.abort();
        }
    }
}

/// An authenticated session plus the token cancelled when it ends.
/// Dropping it tears the SSH connection down (see [`CancellableStream`]).
struct Session {
    handle: Arc<Handle<ClientHandler>>,
    lost: CancellationToken,
    _teardown: DropGuard,
}

/// Opens sessions; kept by the supervisor for reconnects.
struct Connector {
    spec: TunnelSpec,
    credentials: Credentials,
    verifier: Arc<dyn HostKeyVerifier>,
    connect_timeout: Duration,
}

impl Connector {
    async fn connect(&self) -> NcResult<Session> {
        let ssh = &self.spec.ssh;
        let clock = Arc::new(VerifyClock::default());
        let lost = CancellationToken::new();
        // russh runs the session in its own task, which outlives this future
        // if it is dropped (timeout, close, abort) mid-handshake. Cancelling
        // `teardown` stops that task: its socket fails and the verifier is
        // skipped. It fires when this attempt fails or is dropped, or later
        // when the `Session` is dropped.
        let teardown = CancellationToken::new();
        let teardown_guard = teardown.clone().drop_guard();
        let handler = ClientHandler {
            host: ssh.host.clone(),
            port: ssh.port,
            verifier: self.verifier.clone(),
            clock: clock.clone(),
            teardown: teardown.clone(),
            _lost: lost.clone().drop_guard(),
        };
        let keepalive =
            (ssh.keepalive_secs > 0).then(|| Duration::from_secs(u64::from(ssh.keepalive_secs)));
        let config = Arc::new(client::Config {
            keepalive_interval: keepalive,
            keepalive_max: KEEPALIVE_MAX,
            nodelay: true,
            ..Default::default()
        });

        let establish = async {
            let connect_failed = |e: &dyn std::fmt::Display| {
                NcError::new(codes::SSH_CONNECT_FAILED)
                    .with_param("host", &ssh.host)
                    .with_param("port", ssh.port)
                    .with_detail(e.to_string())
            };
            // OS resolver (getaddrinfo) via tokio.
            let tcp = TcpStream::connect((ssh.host.as_str(), ssh.port))
                .await
                .map_err(|e| connect_failed(&e))?;
            let _ = tcp.set_nodelay(true);
            let stream = CancellableStream::new(tcp, teardown.clone());
            let mut handle = client::connect_stream(config, stream, handler)
                .await
                .map_err(|e| match e {
                    HandlerError::Rejected(e) => e,
                    HandlerError::Ssh(e) => connect_failed(&e),
                })?;
            auth::authenticate(&mut handle, &ssh.username, &self.credentials).await?;
            Ok::<_, NcError>(handle)
        };

        let handle = tokio::select! {
            res = establish => res?,
            () = clock.expired(self.connect_timeout) => {
                return Err(NcError::new(codes::SSH_TIMEOUT)
                    .with_param("host", &ssh.host)
                    .with_param("port", ssh.port));
            }
        };
        Ok(Session {
            handle: Arc::new(handle),
            lost,
            _teardown: teardown_guard,
        })
    }
}

/// Keeps time spent in the host key verifier out of the connect timeout.
#[derive(Default)]
struct VerifyClock {
    state: Mutex<ClockState>,
}

#[derive(Default)]
struct ClockState {
    verifying_since: Option<Instant>,
    verify_total: Duration,
}

impl VerifyClock {
    fn pause(&self) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.verifying_since = Some(Instant::now());
    }

    fn resume(&self) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(since) = s.verifying_since.take() {
            s.verify_total += since.elapsed();
        }
    }

    fn snapshot(&self) -> (bool, Duration) {
        let s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        (s.verifying_since.is_some(), s.verify_total)
    }

    /// Resolves once `budget` has elapsed outside of verification.
    async fn expired(&self, budget: Duration) {
        let start = Instant::now();
        loop {
            let (verifying, excluded) = self.snapshot();
            if verifying {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            let deadline = start + budget + excluded;
            if Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

#[derive(Debug)]
enum HandlerError {
    Ssh(russh::Error),
    /// The verifier refused the host key; returned to the caller unchanged.
    Rejected(NcError),
}

impl From<russh::Error> for HandlerError {
    fn from(e: russh::Error) -> Self {
        Self::Ssh(e)
    }
}

struct ClientHandler {
    host: String,
    port: u16,
    verifier: Arc<dyn HostKeyVerifier>,
    clock: Arc<VerifyClock>,
    /// Cancelled when the connect attempt / session is abandoned.
    teardown: CancellationToken,
    /// The session task owns the handler: when it ends, `lost` is cancelled.
    _lost: DropGuard,
}

impl client::Handler for ClientHandler {
    type Error = HandlerError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // Nobody waits for this connection any more: never prompt for it.
        if self.teardown.is_cancelled() {
            return Err(HandlerError::Ssh(russh::Error::Disconnect));
        }
        let info = HostKeyInfo::from_public_key(&server_public_key.public_key())
            .map_err(HandlerError::Rejected)?;
        self.clock.pause();
        let verdict = tokio::select! {
            v = self.verifier.verify(&self.host, self.port, &info) => Some(v),
            () = self.teardown.cancelled() => None,
        };
        self.clock.resume();
        match verdict {
            Some(v) => v.map_err(HandlerError::Rejected)?,
            None => return Err(HandlerError::Ssh(russh::Error::Disconnect)),
        }
        Ok(true)
    }
}

async fn supervise(
    connector: Connector,
    mut session: Session,
    listener: TcpListener,
    status: watch::Sender<TunnelStatus>,
    cancel: CancellationToken,
) {
    loop {
        let mut forwards = JoinSet::new();
        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    forwards.shutdown().await;
                    let _ = session
                        .handle
                        .disconnect(russh::Disconnect::ByApplication, "", "en")
                        .await;
                    // Let the session task flush the disconnect before teardown.
                    let _ = tokio::time::timeout(DISCONNECT_GRACE, session.lost.cancelled()).await;
                    return;
                }
                () = session.lost.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) => {
                        forwards.spawn(forward(
                            session.handle.clone(),
                            stream,
                            peer,
                            connector.spec.target_host.clone(),
                            connector.spec.target_port,
                        ));
                    }
                    Err(e) => tracing::warn!(error = %e, "tunnel accept failed"),
                },
                Some(_) = forwards.join_next(), if !forwards.is_empty() => {}
            }
        }

        // Session lost: close local clients, then try to come back.
        forwards.shutdown().await;
        tracing::warn!(host = %connector.spec.ssh.host, "ssh session lost, reconnecting");
        let _ = status.send(TunnelStatus::Reconnecting);
        let mut last_error = NcError::new(codes::SSH_CONNECT_FAILED);
        let mut restored = None;
        for delay in RECONNECT_BACKOFF {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            let attempt = tokio::select! {
                () = cancel.cancelled() => return,
                res = connector.connect() => res,
            };
            match attempt {
                Ok(s) => {
                    restored = Some(s);
                    break;
                }
                Err(e) => {
                    tracing::warn!(code = %e.code, "ssh reconnect attempt failed");
                    let retry = is_retryable(&e);
                    last_error = e;
                    if !retry {
                        break;
                    }
                }
            }
        }
        match restored {
            Some(s) => {
                session = s;
                let _ = status.send(TunnelStatus::Up);
            }
            None => {
                let _ = status.send(TunnelStatus::Down(last_error));
                return; // drops the listener
            }
        }
    }
}

/// Whether a failed reconnect attempt is worth repeating. A changed or
/// rejected host key (possible MITM) and refused credentials are final: no
/// repeated prompts or login attempts.
fn is_retryable(e: &NcError) -> bool {
    !matches!(
        e.code.as_str(),
        codes::SSH_HOST_KEY_MISMATCH | codes::SSH_HOST_KEY_REJECTED | codes::SSH_AUTH_FAILED
    )
}

/// A TCP stream whose I/O fails once `cancel` fires, waking a pending read,
/// so the russh session task that owns it ends even mid key exchange.
struct CancellableStream {
    inner: TcpStream,
    cancel: CancellationToken,
    cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl CancellableStream {
    fn new(inner: TcpStream, cancel: CancellationToken) -> Self {
        let cancelled = Box::pin(cancel.clone().cancelled_owned());
        Self {
            inner,
            cancel,
            cancelled,
        }
    }

    /// `Err` once cancelled; otherwise registers the task to be woken on cancel.
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.cancel.is_cancelled() || self.cancelled.as_mut().poll(cx).is_ready() {
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "ssh connection abandoned",
            ))
        } else {
            Ok(())
        }
    }
}

impl AsyncRead for CancellableStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for CancellableStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.check(cx)?;
        Pin::new(&mut this.inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Pipes one local client through a `direct-tcpip` channel.
async fn forward(
    handle: Arc<Handle<ClientHandler>>,
    mut stream: TcpStream,
    peer: SocketAddr,
    target_host: String,
    target_port: u16,
) {
    let channel = match handle
        .channel_open_direct_tcpip(
            target_host,
            u32::from(target_port),
            peer.ip().to_string(),
            u32::from(peer.port()),
        )
        .await
    {
        Ok(channel) => channel,
        Err(e) => {
            tracing::warn!(error = %e, "direct-tcpip channel open failed");
            return; // dropping `stream` closes the client
        }
    };
    let mut remote = channel.into_stream();
    if let Err(e) = tokio::io::copy_bidirectional(&mut stream, &mut remote).await {
        tracing::debug!(error = %e, "tunnel connection ended with error");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use nc_core::SshAuth;

    struct TrustAll;

    #[derive(Default)]
    struct CountingVerifier {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl HostKeyVerifier for CountingVerifier {
        async fn verify(&self, _: &str, _: u16, _: &HostKeyInfo) -> Result<(), NcError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[async_trait]
    impl HostKeyVerifier for TrustAll {
        async fn verify(&self, _: &str, _: u16, _: &HostKeyInfo) -> Result<(), NcError> {
            Ok(())
        }
    }

    fn spec_for(port: u16) -> TunnelSpec {
        TunnelSpec {
            ssh: SshConfig {
                host: "127.0.0.1".into(),
                port,
                username: "u".into(),
                auth: SshAuth::Password,
                keepalive_secs: 30,
            },
            target_host: "db".into(),
            target_port: 3306,
            password: Some(SecretString::from("p")),
            key_passphrase: None,
            private_key_pem: None,
        }
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        // Accepts TCP but never speaks SSH.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hold = tokio::spawn(async move {
            let (_s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let started = Instant::now();
        let err = Tunnel::start(
            spec_for(port),
            Arc::new(TrustAll),
            Duration::from_millis(300),
        )
        .await
        .err()
        .expect("must time out");
        assert_eq!(err.code, codes::SSH_TIMEOUT);
        assert!(started.elapsed() < Duration::from_secs(5));
        hold.abort();
    }

    #[tokio::test]
    async fn stalled_kex_is_torn_down_after_timeout() {
        // Sends an SSH banner, then never answers the key exchange.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"SSH-2.0-stall\r\n").await.unwrap();
            let mut buf = [0u8; 4096];
            // Returns once the client closes the socket.
            loop {
                match s.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
            }
        });
        let verifier = Arc::new(CountingVerifier::default());
        let err = Tunnel::start(spec_for(port), verifier.clone(), Duration::from_millis(300))
            .await
            .err()
            .expect("must time out");
        assert_eq!(err.code, codes::SSH_TIMEOUT);
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("client socket closed after the timeout")
            .unwrap();
        assert_eq!(verifier.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn fatal_errors_are_not_retried() {
        for code in [
            codes::SSH_HOST_KEY_MISMATCH,
            codes::SSH_HOST_KEY_REJECTED,
            codes::SSH_AUTH_FAILED,
        ] {
            assert!(!is_retryable(&NcError::new(code)), "{code}");
        }
        for code in [codes::SSH_CONNECT_FAILED, codes::SSH_TIMEOUT] {
            assert!(is_retryable(&NcError::new(code)), "{code}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn verify_clock_excludes_verification_time() {
        let clock = Arc::new(VerifyClock::default());
        let budget = Duration::from_secs(10);
        let c = clock.clone();
        let verifier = async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            c.pause();
            tokio::time::sleep(Duration::from_secs(60)).await; // user reading the prompt
            c.resume();
        };
        let start = Instant::now();
        tokio::join!(clock.expired(budget), verifier);
        // 10 s budget + 60 s excluded (to within the 100 ms polling step).
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_secs(70), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(71), "{elapsed:?}");
    }

    #[tokio::test]
    async fn missing_password_is_auth_failed_before_connecting() {
        let spec = TunnelSpec {
            password: None,
            ..spec_for(1)
        };
        let err = Tunnel::start(spec, Arc::new(TrustAll), Duration::from_secs(1))
            .await
            .err()
            .unwrap();
        assert_eq!(err.code, codes::SSH_AUTH_FAILED);
    }
}
