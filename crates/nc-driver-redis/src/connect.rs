//! Connection setup and [`RedisConnection`].
//!
//! * **Standalone**: the driver dials TCP itself (the tunnel's local address
//!   when `tcp_override` is set, otherwise the configured host through the OS
//!   resolver), runs TLS with `tokio_rustls` and [`nc_core::tls::client_config`]
//!   against the **configured** host name (so `VerifyFull` keeps its meaning
//!   through an SSH tunnel), then hands the stream to redis-rs's
//!   [`MultiplexedConnection`] (RESP2; `AUTH` and `SELECT` on setup).
//! * **Cluster**: the seed is first checked with the standalone path (exact
//!   auth/TLS errors, and the `Prefer` decision); then a redis-rs cluster
//!   client connects with TLS `Secure` (`VerifyFull`) or `Insecure`
//!   (`Require`, `Prefer`). Never tunnelled.
//! * **Console**: every console gets a connection of its own, opened the
//!   same way (a standalone [`Target`], or a new cluster connection from the
//!   same [`redis::cluster::ClusterClient`]); see `crate::console`.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nc_core::kv::{
    Classified, ClientEntry, InfoSection, KeyInfo, KeyValueConnection, KvConsole, KvOp, KvOverview,
    KvReply, ScanPage, ScanRequest, SlowlogEntry, ValuePage, ValueRequest, classify_command,
};
use nc_core::{
    AuthMethod, ConnectParams, Connection, NcError, NcResult, ServerInfo, StatementKind,
    TlsMaterial, TlsMode, codes,
};
use redis::aio::MultiplexedConnection;
use redis::cluster::{ClusterClient, ClusterClientBuilder};
use redis::cluster_async::ClusterConnection;
use redis::cluster_routing::{RoutingInfo, SingleNodeRoutingInfo};
use redis::io::tcp::TcpSettings;
use redis::{
    AsyncConnectionConfig, ClientTlsConfig, ConnectionAddr, FromRedisValue, ProtocolVersion,
    RedisConnectionInfo, RedisResult, TlsCertificates, Value,
};
use rustls::pki_types::ServerName;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::task::AbortHandle;
use tokio_rustls::TlsConnector;

use crate::console::{Classifier, ConsoleConn, RedisConsole};
use crate::errors::{connect_err, dial_err, map_err, not_run};
use crate::{RedisMode, Resolved};

/// How long a `Prefer` connection waits for the server's answer to its TLS
/// hello. A plaintext Redis does not answer a TLS hello at all, so the wait,
/// not an error, is the only sign of "no TLS here". (Other modes wait for
/// the rest of the connect timeout.)
const PREFER_TLS_WAIT: Duration = Duration::from_secs(3);
/// TCP keepalive probe interval after the idle time.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// Attempts of one cluster call that the server refused without running it
/// (`MOVED`, `ASK`, `TRYAGAIN`, `CLUSTERDOWN`, no connection to the slot's
/// node yet), and of a lost read.
const CLUSTER_ATTEMPTS: u32 = 5;
/// Pause before the n-th cluster retry: n × this.
const CLUSTER_RETRY_PAUSE: Duration = Duration::from_millis(100);

/// Whether `cmd` may be sent again after its connection was lost: only
/// commands nc-core classifies as reads. A write the server may already have
/// run is never repeated (it would push, increment or move twice); anything
/// that cannot be classified counts as a write.
pub(crate) fn may_resend(cmd: &redis::Cmd, db: u32) -> bool {
    let argv: Vec<Vec<u8>> = cmd
        .args_iter()
        .filter_map(|a| match a {
            redis::Arg::Simple(bytes) => Some(bytes.to_vec()),
            _ => None,
        })
        .collect();
    // Commands that change the connection's own state mean nothing on a new
    // connection (and a lone MULTI there would queue every later call).
    let connection_state = argv.first().is_some_and(|name| {
        ["MULTI", "EXEC", "DISCARD", "WATCH", "UNWATCH", "SELECT"]
            .iter()
            .any(|c| name.eq_ignore_ascii_case(c.as_bytes()))
    });
    !connection_state
        && matches!(
            classify_command(&argv, db, ""),
            Classified::Kind(StatementKind::Read)
        )
}

/// Whether a pipeline may be sent again after its connection was lost: only
/// when every command in it may ([`may_resend`]). One write, `MULTI`, `EXEC`
/// or unknown command makes the whole pipeline a send-once.
pub(crate) fn pipeline_may_resend(cmds: &[redis::Cmd], db: u32) -> bool {
    cmds.iter().all(|c| may_resend(c, db))
}

/// A reply as `T`; an error reply (also one nested in an array) as its
/// [`NcError`].
pub(crate) fn convert<T: FromRedisValue>(v: Value) -> NcResult<T> {
    let v = v.extract_error().map_err(|e| map_err(&e))?;
    T::from_redis_value(v).map_err(|e| map_err(&e.into()))
}

/// A lost connection after a command that is not resent: the server may or
/// may not have run it.
fn outcome_unknown(err: NcError) -> NcError {
    err.with_param("outcome", "unknown")
}

fn timeout_error(limit: Duration) -> NcError {
    NcError::new(codes::DB_TIMEOUT).with_param("secs", limit.as_secs())
}

fn closed_error() -> NcError {
    NcError::new(codes::DB_CONNECT_FAILED).with_param("reason", "closed")
}

/// redis-rs handshake settings: database, ACL user and password, RESP2, and
/// no `CLIENT SETINFO` (unknown before Redis 7.2).
fn connection_info(db: u32, username: Option<&str>, password: Option<&str>) -> RedisConnectionInfo {
    let mut info = RedisConnectionInfo::default()
        .set_db(i64::from(db))
        .set_protocol(ProtocolVersion::RESP2)
        .set_skip_set_lib_name();
    if let Some(user) = username {
        info = info.set_username(user);
    }
    if let Some(password) = password {
        info = info.set_password(password);
    }
    info
}

/// Connection-wide settings read from the configuration.
struct Settings {
    connect_timeout: Duration,
    response_timeout: Option<Duration>,
    keepalive: Option<Duration>,
    username: Option<String>,
    /// Never printed.
    password: Option<String>,
    /// The TLS mode in effect (a `rediss://` URI makes it at least `Require`).
    tls_mode: TlsMode,
}

impl Settings {
    fn new(params: &ConnectParams, resolved: &Resolved) -> Self {
        let cfg = &params.config;
        let tls_mode = match cfg.tls.mode {
            TlsMode::Disable | TlsMode::Prefer if resolved.uri_requires_tls => TlsMode::Require,
            mode => mode,
        };
        Self {
            connect_timeout: Duration::from_secs(u64::from(cfg.timeouts.connect_secs.max(1))),
            response_timeout: cfg
                .timeouts
                .query_secs
                .map(|s| Duration::from_secs(u64::from(s))),
            keepalive: (cfg.timeouts.keepalive_secs > 0)
                .then(|| Duration::from_secs(u64::from(cfg.timeouts.keepalive_secs))),
            username: cfg
                .auth
                .username
                .clone()
                .filter(|u| !u.is_empty())
                .or_else(|| resolved.uri_username.clone()),
            password: match cfg.auth.method {
                AuthMethod::Password => params
                    .secrets
                    .db_password
                    .as_ref()
                    .map(|p| p.expose_secret().to_owned()),
                AuthMethod::None => None,
            },
            tls_mode,
        }
    }

    fn keepalive(&self) -> Option<socket2::TcpKeepalive> {
        self.keepalive.map(|idle| {
            socket2::TcpKeepalive::new()
                .with_time(idle)
                .with_interval(KEEPALIVE_INTERVAL)
        })
    }
}

/// What a standalone connection dials.
#[derive(Debug, Clone)]
enum Dial {
    /// An SSH tunnel's local address.
    Addr(SocketAddr),
    /// The configured host, through the OS resolver.
    Host(String, u16),
}

/// The TLS step of a standalone connection.
#[derive(Clone)]
struct TlsStep {
    connector: TlsConnector,
    /// The configured host: what the certificate is checked against.
    server_name: ServerName<'static>,
    /// `Prefer`: a failed handshake means "try plaintext" to the caller.
    prefer: bool,
}

/// Everything needed to open one standalone server connection (the browser
/// connection, its re-dials, the cluster seed check).
#[derive(Clone)]
pub(crate) struct Target {
    dial: Dial,
    tls: Option<TlsStep>,
    /// db, username, password (never printed), RESP2.
    info: RedisConnectionInfo,
    connect_timeout: Duration,
    response_timeout: Option<Duration>,
    keepalive: Option<socket2::TcpKeepalive>,
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("dial", &self.dial)
            .field(
                "tls_name",
                &self
                    .tls
                    .as_ref()
                    .map(|t| t.server_name.to_str().into_owned()),
            )
            .field("db", &self.info.db())
            .field("username", &self.info.username())
            .field("connect_timeout", &self.connect_timeout)
            .finish_non_exhaustive()
    }
}

/// A live multiplexed connection and the task that drives it (aborting the
/// task closes the connection).
pub(crate) struct Live {
    pub(crate) conn: MultiplexedConnection,
    pub(crate) task: AbortHandle,
}

impl Target {
    fn new(
        params: &ConnectParams,
        resolved: &Resolved,
        settings: &Settings,
        db: u32,
    ) -> NcResult<Self> {
        let tls = match settings.tls_mode {
            TlsMode::Disable => None,
            mode => {
                let config = nc_core::tls::client_config(mode, params.tls.as_ref())?;
                let server_name = ServerName::try_from(resolved.host.clone()).map_err(|e| {
                    NcError::new(codes::TLS_HANDSHAKE_FAILED)
                        .with_param("reason", "invalid_server_name")
                        .with_detail(e.to_string())
                })?;
                Some(TlsStep {
                    connector: TlsConnector::from(std::sync::Arc::new(config)),
                    server_name,
                    prefer: mode == TlsMode::Prefer,
                })
            }
        };
        Ok(Self {
            dial: match params.tcp_override {
                Some(addr) => Dial::Addr(addr),
                None => Dial::Host(resolved.host.clone(), resolved.port),
            },
            tls,
            info: connection_info(
                db,
                settings.username.as_deref(),
                settings.password.as_deref(),
            ),
            connect_timeout: settings.connect_timeout,
            response_timeout: settings.response_timeout,
            keepalive: settings.keepalive(),
        })
    }

    /// The same server, user and TLS settings for database `db`.
    fn with_db(&self, db: u32) -> Self {
        let mut t = self.clone();
        t.info = t.info.set_db(i64::from(db));
        t
    }

    fn prefers_tls(&self) -> bool {
        self.tls.as_ref().is_some_and(|t| t.prefer)
    }

    /// Opens a first connection. A `Prefer` target whose TLS handshake fails
    /// switches to plaintext for good (Redis has no STARTTLS) and adds a
    /// `tls.prefer_plaintext_fallback` warning.
    async fn open_first(&mut self, warnings: &mut Vec<NcError>) -> NcResult<Live> {
        match self.open().await {
            Err(e) if self.prefers_tls() && e.code == codes::TLS_HANDSHAKE_FAILED => {
                warnings.push(
                    NcError::new(codes::TLS_PREFER_PLAINTEXT_FALLBACK)
                        .with_detail(e.detail.unwrap_or_default()),
                );
                self.tls = None;
                self.open().await
            }
            res => res,
        }
    }

    /// Dials, runs TLS, authenticates, selects the database and checks the
    /// result with a `PING` (a server that wants a password answers it with
    /// `NOAUTH`), all within the connect timeout.
    async fn open(&self) -> NcResult<Live> {
        let deadline = tokio::time::Instant::now() + self.connect_timeout;
        let timeout = || timeout_error(self.connect_timeout);
        let tcp = tokio::time::timeout_at(deadline, self.dial_tcp())
            .await
            .map_err(|_| timeout())??;
        match &self.tls {
            None => tokio::time::timeout_at(deadline, self.start(tcp))
                .await
                .map_err(|_| timeout())?,
            Some(tls) => {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                let wait = if tls.prefer {
                    left.min(PREFER_TLS_WAIT)
                } else {
                    left
                };
                let handshake = tls.connector.connect(tls.server_name.clone(), tcp);
                let stream = match tokio::time::timeout(wait, handshake).await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(e)) => {
                        return Err(
                            NcError::new(codes::TLS_HANDSHAKE_FAILED).with_detail(e.to_string())
                        );
                    }
                    // The TCP connection is up but no TLS answer came: a
                    // plaintext Redis stays silent on a TLS hello.
                    Err(_) => {
                        return Err(NcError::new(codes::TLS_HANDSHAKE_FAILED)
                            .with_param("reason", "timeout")
                            .with_param("secs", wait.as_secs()));
                    }
                };
                tokio::time::timeout_at(deadline, self.start(stream))
                    .await
                    .map_err(|_| timeout())?
            }
        }
    }

    async fn dial_tcp(&self) -> NcResult<TcpStream> {
        let tcp = match &self.dial {
            Dial::Addr(addr) => TcpStream::connect(addr).await,
            Dial::Host(host, port) => TcpStream::connect((host.as_str(), *port)).await,
        }
        .map_err(|e| dial_err(&e))?;
        // Best effort: a socket without these options still works.
        let _ = tcp.set_nodelay(true);
        if let Some(keepalive) = &self.keepalive {
            let _ = socket2::SockRef::from(&tcp).set_tcp_keepalive(keepalive);
        }
        Ok(tcp)
    }

    /// Redis handshake on an open stream; spawns the connection's driver task.
    async fn start<S>(&self, stream: S) -> NcResult<Live>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let config = AsyncConnectionConfig::new().set_response_timeout(self.response_timeout);
        let (mut conn, driver) = MultiplexedConnection::new_with_config(&self.info, stream, config)
            .await
            .map_err(|e| connect_err(&e))?;
        let task = tokio::spawn(driver).abort_handle();
        if let Err(e) = redis::cmd("PING")
            .query_async::<redis::Value>(&mut conn)
            .await
        {
            task.abort();
            return Err(connect_err(&e));
        }
        Ok(Live { conn, task })
    }
}

/// The standalone browser connection: one multiplexed connection shared by
/// every call. A call that finds it lost re-dials once and is sent again;
/// after [`Browser::close`] every call fails.
pub(crate) struct Browser {
    target: Target,
    state: Mutex<BrowserState>,
}

struct BrowserState {
    live: Option<Live>,
    /// Bumped on every re-dial, so concurrent callers that saw the same lost
    /// connection re-dial only once.
    generation: u64,
    closed: bool,
}

impl Browser {
    fn new(target: Target, live: Option<Live>) -> Self {
        Self {
            target,
            state: Mutex::new(BrowserState {
                live,
                generation: 0,
                closed: false,
            }),
        }
    }

    /// The current connection (dialled if a re-dial failed earlier).
    async fn current(&self) -> NcResult<(MultiplexedConnection, u64)> {
        let mut st = self.state.lock().await;
        if st.closed {
            return Err(closed_error());
        }
        if st.live.is_none() {
            st.live = Some(self.target.open().await?);
            st.generation += 1;
        }
        let conn = st.live.as_ref().map(|l| l.conn.clone()).expect("set above");
        Ok((conn, st.generation))
    }

    /// Replaces the connection of `generation`, which was found lost. When
    /// another caller already replaced it, its replacement is used.
    async fn redial(&self, generation: u64) -> NcResult<MultiplexedConnection> {
        let mut st = self.state.lock().await;
        if st.closed {
            return Err(closed_error());
        }
        if st.generation == generation || st.live.is_none() {
            if let Some(old) = st.live.take() {
                old.task.abort();
            }
            st.generation += 1;
            st.live = Some(self.target.open().await?);
        }
        Ok(st.live.as_ref().map(|l| l.conn.clone()).expect("set above"))
    }

    /// Runs `cmd`. When its connection turns out lost, the connection is
    /// re-dialled so the next call works; `cmd` itself is sent again only
    /// when `resend` (a read). Otherwise the call fails with
    /// `session.connection_lost` and `outcome = unknown`.
    async fn query<T: FromRedisValue>(&self, cmd: &redis::Cmd, resend: bool) -> NcResult<T> {
        self.run(resend, |mut conn| async move {
            cmd.query_async::<T>(&mut conn).await
        })
        .await
    }

    /// Sends `pipe` (a plain pipeline or a `MULTI`/`EXEC` transaction) as
    /// one round trip; `resend` as for [`Browser::query`] (see
    /// [`pipeline_may_resend`]; a transaction is never sent again).
    async fn query_pipeline(&self, pipe: &redis::Pipeline, resend: bool) -> NcResult<Vec<Value>> {
        self.run(resend, |mut conn| async move {
            pipe.query_async::<Vec<Value>>(&mut conn).await
        })
        .await
    }

    /// The lost-connection rule of [`Browser::query`] around one `send`.
    async fn run<T, F, Fut>(&self, resend: bool, send: F) -> NcResult<T>
    where
        F: Fn(MultiplexedConnection) -> Fut,
        Fut: Future<Output = redis::RedisResult<T>>,
    {
        let (conn, generation) = self.current().await?;
        let err = match send(conn).await {
            Ok(v) => return Ok(v),
            Err(e) => map_err(&e),
        };
        if err.code != codes::SESSION_CONNECTION_LOST {
            return Err(err);
        }
        if !resend {
            // Best effort: a failed re-dial is tried again by the next call.
            let _ = self.redial(generation).await;
            return Err(outcome_unknown(err));
        }
        let conn = self.redial(generation).await?;
        send(conn).await.map_err(|e| map_err(&e))
    }

    async fn close(&self) {
        let mut st = self.state.lock().await;
        st.closed = true;
        if let Some(live) = st.live.take() {
            live.task.abort();
        }
    }

    async fn is_closed(&self) -> bool {
        self.state.lock().await.closed
    }
}

/// A standalone server: one browser connection per database. The configured
/// database's connection is opened by `connect`; another database's on its
/// first call (the key browser can show every database).
struct Standalone {
    db: u32,
    main: Arc<Browser>,
    others: StdMutex<OtherDbs>,
}

#[derive(Default)]
struct OtherDbs {
    closed: bool,
    by_db: HashMap<u32, Arc<Browser>>,
}

impl Standalone {
    fn new(db: u32, main: Browser) -> Self {
        Self {
            db,
            main: Arc::new(main),
            others: StdMutex::default(),
        }
    }

    /// The browser connection of database `db` (not dialled yet when new;
    /// an unknown database fails its first call with `db.unknown_database`).
    fn browser(&self, db: u32) -> NcResult<Arc<Browser>> {
        if db == self.db {
            return Ok(self.main.clone());
        }
        let mut others = self.others.lock().unwrap_or_else(PoisonError::into_inner);
        if others.closed {
            return Err(closed_error());
        }
        Ok(others
            .by_db
            .entry(db)
            .or_insert_with(|| Arc::new(Browser::new(self.main.target.with_db(db), None)))
            .clone())
    }

    async fn close(&self) {
        self.main.close().await;
        let others: Vec<Arc<Browser>> = {
            let mut others = self.others.lock().unwrap_or_else(PoisonError::into_inner);
            others.closed = true;
            others.by_db.drain().map(|(_, b)| b).collect()
        };
        for b in others {
            b.close().await;
        }
    }
}

/// A Redis Cluster connection. redis-rs routes by key and reconnects lost
/// nodes, but its own retries are off (`retries(0)`): it would send a write
/// again after an I/O error. [`ClusterLink::query`] retries instead, and only
/// what is safe.
pub(crate) struct ClusterLink {
    conn: StdMutex<Option<ClusterConnection>>,
    /// What `conn` was built from: a console's own connection comes from it
    /// too, so it has the same TLS, auth, timeouts and `retries(0)`.
    client: ClusterClient,
    connect_timeout: Duration,
}

impl ClusterLink {
    /// A new cluster connection of its own (for a console), from the same
    /// client settings, within the connect timeout.
    async fn open_another(&self) -> NcResult<ClusterConnection> {
        self.conn()?;
        tokio::time::timeout(self.connect_timeout, self.client.get_async_connection())
            .await
            .map_err(|_| timeout_error(self.connect_timeout))?
            .map_err(|e| connect_err(&e))
    }

    fn conn(&self) -> NcResult<ClusterConnection> {
        self.conn
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(closed_error)
    }

    /// Runs `cmd`, retrying (up to [`CLUSTER_ATTEMPTS`]) when the server
    /// refused it without running it (redirection, cluster down, no node
    /// connection yet; redis-rs refreshes its slot map meanwhile), and when
    /// the connection was lost under a `resend` command (a read). A lost
    /// write fails with `session.connection_lost`, `outcome = unknown`.
    async fn query<T: FromRedisValue>(&self, cmd: &redis::Cmd, resend: bool) -> NcResult<T> {
        self.run(resend, |mut conn| async move {
            cmd.query_async::<T>(&mut conn).await
        })
        .await
    }

    /// Like [`ClusterLink::query`], sent where `routing` says.
    async fn route(
        &self,
        cmd: &redis::Cmd,
        routing: &RoutingInfo,
        resend: bool,
    ) -> NcResult<Value> {
        self.run(resend, |mut conn| async move {
            conn.route_command(cmd.clone(), routing.clone()).await
        })
        .await
    }

    /// Sends `pipe` (never a transaction) to one node as one round trip;
    /// `resend` as for [`ClusterLink::query`] (see [`pipeline_may_resend`]).
    async fn route_pipeline(
        &self,
        pipe: &redis::Pipeline,
        count: usize,
        node: &SingleNodeRoutingInfo,
        resend: bool,
    ) -> NcResult<Vec<Value>> {
        self.run(resend, |mut conn| async move {
            conn.route_pipeline(pipe.clone(), 0, count, node.clone())
                .await
        })
        .await
    }

    /// Sends the `MULTI`/`EXEC` transaction `pipe` to the node its keys hash
    /// to, never sending it again after a lost connection; only a refusal
    /// that ran nothing ([`not_run`]) is retried, as by [`ClusterLink::query`].
    async fn transaction(&self, pipe: &redis::Pipeline) -> NcResult<Vec<Value>> {
        self.run(false, |mut conn| async move {
            pipe.query_async::<Vec<Value>>(&mut conn).await
        })
        .await
    }

    /// The retry rule of [`ClusterLink::query`] around one `send`.
    async fn run<T, F, Fut>(&self, resend: bool, send: F) -> NcResult<T>
    where
        F: Fn(ClusterConnection) -> Fut,
        Fut: Future<Output = RedisResult<T>>,
    {
        let conn = self.conn()?;
        cluster_retry(true, resend, || send(conn.clone()))
            .await
            .map_err(|e| {
                let err = map_err(&e);
                if err.code == codes::SESSION_CONNECTION_LOST && !resend {
                    outcome_unknown(err)
                } else {
                    err
                }
            })
    }
}

/// Sends a cluster call, and again (up to [`CLUSTER_ATTEMPTS`]) when
/// `retry_not_run` and the server refused it without running it
/// (redirection, cluster down, no node connection yet; redis-rs refreshes
/// its slot map meanwhile), or when `resend_lost` and the connection was
/// lost. A call that fans out to several nodes can be refused by one after
/// another ran its part, so only reads may set `retry_not_run` unless the
/// call goes to one node.
pub(crate) async fn cluster_retry<T, F, Fut>(
    retry_not_run: bool,
    resend_lost: bool,
    send: F,
) -> RedisResult<T>
where
    F: Fn() -> Fut,
    Fut: Future<Output = RedisResult<T>>,
{
    let mut attempt = 1;
    loop {
        let e = match send().await {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        let lost = map_err(&e).code == codes::SESSION_CONNECTION_LOST;
        let again = (retry_not_run && not_run(&e)) || (resend_lost && lost);
        if attempt >= CLUSTER_ATTEMPTS || !again {
            return Err(e);
        }
        tokio::time::sleep(CLUSTER_RETRY_PAUSE * attempt).await;
        attempt += 1;
    }
}

/// Asks the server something on a connection's shared path (the browser
/// connection, or the cluster client): `COMMAND INFO` for the classifier,
/// which consoles share with their connection.
#[derive(Clone)]
pub(crate) enum Asker {
    Standalone(Arc<Browser>),
    Cluster(Arc<ClusterLink>),
}

impl Asker {
    /// Runs the read `cmd` (sent again after a lost connection).
    pub(crate) async fn read<T: FromRedisValue>(&self, cmd: &redis::Cmd) -> NcResult<T> {
        match self {
            Self::Standalone(b) => b.query(cmd, true).await,
            Self::Cluster(c) => c.query(cmd, true).await,
        }
    }
}

enum Link {
    Standalone(Box<Standalone>),
    Cluster(Arc<ClusterLink>),
}

/// An open Redis connection: a standalone server or a Redis Cluster.
pub struct RedisConnection {
    link: Link,
    warnings: Vec<NcError>,
    read_only: bool,
    /// Judges console commands; shared with the consoles (its `COMMAND
    /// INFO` cache is per connection).
    classifier: Arc<Classifier>,
    db: u32,
    key_separator: String,
    /// The configured `host:port` (IPv6 hosts in brackets).
    addr: String,
    /// Bounds `ping` and `server_info` (the connect timeout).
    timeout: Duration,
}

impl fmt::Debug for RedisConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("RedisConnection");
        match &self.link {
            Link::Standalone(s) => d.field("target", &s.main.target),
            Link::Cluster(_) => d.field("mode", &RedisMode::Cluster),
        };
        d.field("db", &self.db)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

impl RedisConnection {
    /// Connects and authenticates (bounded by the configured connect timeout).
    ///
    /// TLS: `Require`/`VerifyCa`/`VerifyFull` fail with `tls.handshake_failed`
    /// rather than ever connecting without TLS. `Prefer` tries TLS first and,
    /// when the handshake fails, connects in plaintext and adds a
    /// `tls.prefer_plaintext_fallback` warning (see [`Connection::warnings`]).
    pub async fn connect(params: ConnectParams) -> NcResult<Self> {
        // redis-rs's cluster TLS builds its own rustls config from the process
        // default provider; install it before anything else.
        nc_core::tls::ensure_crypto_provider();
        let resolved = crate::resolve(&params.config)?;
        let settings = Settings::new(&params, &resolved);
        let mut warnings = Vec::new();
        let link = match resolved.mode {
            RedisMode::Standalone => {
                let mut target = Target::new(&params, &resolved, &settings, resolved.db)?;
                let live = target.open_first(&mut warnings).await?;
                Link::Standalone(Box::new(Standalone::new(
                    resolved.db,
                    Browser::new(target, Some(live)),
                )))
            }
            RedisMode::Cluster => Link::Cluster(Arc::new(
                connect_cluster(&params, &resolved, &settings, &mut warnings).await?,
            )),
        };
        let asker = match &link {
            Link::Standalone(s) => Asker::Standalone(s.main.clone()),
            Link::Cluster(c) => Asker::Cluster(c.clone()),
        };
        Ok(Self {
            link,
            warnings,
            read_only: params.config.read_only,
            classifier: Arc::new(Classifier::new(params.config.name.clone(), asker)),
            db: resolved.db,
            addr: if resolved.host.contains(':') {
                format!("[{}]:{}", resolved.host, resolved.port)
            } else {
                format!("{}:{}", resolved.host, resolved.port)
            },
            key_separator: resolved.key_separator,
            timeout: settings.connect_timeout,
        })
    }

    /// Whether the connection is read-only: the driver itself refuses
    /// writes then (typed edits and console commands).
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// The configured database index (always 0 for a cluster).
    pub fn db(&self) -> u32 {
        self.db
    }

    /// Standalone server or Redis Cluster.
    pub fn mode(&self) -> RedisMode {
        match self.link {
            Link::Standalone(_) => RedisMode::Standalone,
            Link::Cluster(_) => RedisMode::Cluster,
        }
    }

    /// What the key tree splits key names on.
    pub fn key_separator(&self) -> &str {
        &self.key_separator
    }

    /// Runs one command: on the browser connection or routed by the cluster
    /// client. After a lost connection only a read is sent again
    /// ([`may_resend`]); a write fails with `session.connection_lost` and
    /// `params.outcome = unknown`, and the next call gets a new connection.
    pub(crate) async fn query<T: FromRedisValue>(&self, cmd: &redis::Cmd) -> NcResult<T> {
        self.query_in(self.db, cmd).await
    }

    /// [`RedisConnection::query`] in database `db`: on that database's
    /// browser connection, or routed by key in a cluster (database 0 only).
    pub(crate) async fn query_in<T: FromRedisValue>(
        &self,
        db: u32,
        cmd: &redis::Cmd,
    ) -> NcResult<T> {
        let resend = may_resend(cmd, db);
        match &self.link {
            Link::Standalone(s) => s.browser(db)?.query(cmd, resend).await,
            Link::Cluster(c) => {
                cluster_db(db)?;
                c.query(cmd, resend).await
            }
        }
    }

    /// Sends the write `cmd` in database `db`, like
    /// [`RedisConnection::query_in`] but never again after a lost
    /// connection, whatever `cmd` is (the typed edits, their `EVAL` scripts
    /// included).
    pub(crate) async fn write_in<T: FromRedisValue>(
        &self,
        db: u32,
        cmd: &redis::Cmd,
    ) -> NcResult<T> {
        match &self.link {
            Link::Standalone(s) => s.browser(db)?.query(cmd, false).await,
            Link::Cluster(c) => {
                cluster_db(db)?;
                c.query(cmd, false).await
            }
        }
    }

    /// Runs `cmds` in database `db` as one `MULTI`/`EXEC` transaction and
    /// returns the replies of `EXEC`. Never sent again after a lost
    /// connection (`session.connection_lost`, `outcome = unknown`). In a
    /// cluster every command must touch the same slot.
    pub(crate) async fn transaction_in(
        &self,
        db: u32,
        cmds: &[redis::Cmd],
    ) -> NcResult<Vec<Value>> {
        let mut pipe = redis::pipe();
        pipe.atomic();
        for c in cmds {
            pipe.add_command(c.clone());
        }
        match &self.link {
            Link::Standalone(s) => s.browser(db)?.query_pipeline(&pipe, false).await,
            Link::Cluster(c) => {
                cluster_db(db)?;
                c.transaction(&pipe).await
            }
        }
    }

    /// Cluster only: runs `cmd` where `routing` says (one node by address, a
    /// random node, every primary...), with the retry and lost-connection
    /// rules of [`RedisConnection::query`].
    pub(crate) async fn query_routed<T: FromRedisValue>(
        &self,
        cmd: &redis::Cmd,
        routing: &RoutingInfo,
    ) -> NcResult<T> {
        match &self.link {
            Link::Cluster(c) => convert(c.route(cmd, routing, may_resend(cmd, 0)).await?),
            Link::Standalone(_) => Err(NcError::new(codes::APP_INTERNAL)
                .with_detail("routed command on a standalone connection")),
        }
    }

    /// Sends `cmds` in database `db` as one pipeline (one round trip, never
    /// a `MULTI`/`EXEC` transaction): standalone on the database's browser
    /// connection, cluster to `node` (required there). Each reply is
    /// returned as is, error replies included.
    ///
    /// After a lost connection the pipeline is sent again only when every
    /// command in it is a read ([`pipeline_may_resend`]); otherwise it fails
    /// with `session.connection_lost`, `outcome = unknown`. Writes and
    /// transactions must keep that rule (they are never sent twice).
    pub(crate) async fn query_pipeline(
        &self,
        db: u32,
        node: Option<&SingleNodeRoutingInfo>,
        cmds: &[redis::Cmd],
    ) -> NcResult<Vec<Value>> {
        if cmds.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for c in cmds {
            pipe.add_command(c.clone());
        }
        // The replies are checked one by one by the caller.
        pipe.ignore_errors();
        let resend = pipeline_may_resend(cmds, db);
        match (&self.link, node) {
            (Link::Standalone(s), _) => s.browser(db)?.query_pipeline(&pipe, resend).await,
            (Link::Cluster(c), Some(node)) => {
                cluster_db(db)?;
                c.route_pipeline(&pipe, cmds.len(), node, resend).await
            }
            (Link::Cluster(_), None) => {
                Err(NcError::new(codes::APP_INTERNAL)
                    .with_detail("cluster pipeline without a node"))
            }
        }
    }

    /// The configured `host:port`.
    pub(crate) fn addr(&self) -> &str {
        &self.addr
    }

    async fn bounded<T>(&self, fut: impl Future<Output = NcResult<T>>) -> NcResult<T> {
        tokio::time::timeout(self.timeout, fut)
            .await
            .map_err(|_| timeout_error(self.timeout))?
    }
}

/// A Redis Cluster has database 0 only (`config.redis_cluster_single_db`).
pub(crate) fn cluster_db(db: u32) -> NcResult<()> {
    if db == 0 {
        Ok(())
    } else {
        Err(NcError::new(codes::CONFIG_REDIS_CLUSTER_SINGLE_DB))
    }
}

/// Connects to a Redis Cluster through `resolved`'s seed node.
async fn connect_cluster(
    params: &ConnectParams,
    resolved: &Resolved,
    settings: &Settings,
    warnings: &mut Vec<NcError>,
) -> NcResult<ClusterLink> {
    if params.tcp_override.is_some() {
        return Err(NcError::new(
            codes::CONFIG_REDIS_CLUSTER_VIA_SSH_UNSUPPORTED,
        ));
    }
    // The cluster client reports connect failures as plain text; checking
    // the seed with the standalone path first gives the exact error (wrong
    // password, bad certificate...) and decides `Prefer`.
    let mut seed = Target::new(params, resolved, settings, 0)?;
    seed.open_first(warnings).await?.task.abort();
    let client = cluster_client(params, resolved, settings, seed.tls.is_some())?;
    let conn = tokio::time::timeout(settings.connect_timeout, client.get_async_connection())
        .await
        .map_err(|_| timeout_error(settings.connect_timeout))?
        .map_err(|e| connect_err(&e))?;
    Ok(ClusterLink {
        conn: StdMutex::new(Some(conn)),
        client,
        connect_timeout: settings.connect_timeout,
    })
}

/// The cluster client every cluster connection of a configuration comes
/// from (the browser's and each console's): seed node, TLS (`tls`: after
/// the seed check's `Prefer` decision), user and password, timeouts, TCP
/// keepalive, RESP2, and `retries(0)`.
fn cluster_client(
    params: &ConnectParams,
    resolved: &Resolved,
    settings: &Settings,
    tls: bool,
) -> NcResult<ClusterClient> {
    let addr = if tls {
        ConnectionAddr::TcpTls {
            host: resolved.host.clone(),
            port: resolved.port,
            insecure: settings.tls_mode != TlsMode::VerifyFull,
            tls_params: None,
        }
    } else {
        ConnectionAddr::Tcp(resolved.host.clone(), resolved.port)
    };
    let mut tcp = TcpSettings::default().set_nodelay(true);
    if let Some(keepalive) = settings.keepalive() {
        tcp = tcp.set_keepalive(keepalive);
    }
    let mut builder = ClusterClientBuilder::new(vec![addr])
        .connection_timeout(settings.connect_timeout)
        .tcp_settings(tcp)
        // No resend inside redis-rs (it would repeat a write after an I/O
        // error); `ClusterLink::query` retries what is safe.
        .retries(0)
        .use_protocol(ProtocolVersion::RESP2);
    if let Some(user) = &settings.username {
        builder = builder.username(user);
    }
    if let Some(password) = &settings.password {
        builder = builder.password(password);
    }
    if let Some(limit) = settings.response_timeout {
        builder = builder.response_timeout(limit);
    }
    if tls {
        let verify = settings.tls_mode == TlsMode::VerifyFull;
        builder = builder.tls(if verify {
            redis::TlsMode::Secure
        } else {
            redis::TlsMode::Insecure
        });
        let client_tls = client_identity(params.tls.as_ref());
        if verify || client_tls.is_some() {
            builder = builder.certs(TlsCertificates {
                client_tls,
                root_cert: params
                    .tls
                    .as_ref()
                    .filter(|m| verify && !m.roots_pem.is_empty())
                    .map(|m| m.roots_pem.join(&b"\n"[..])),
            });
        }
    }
    builder.build().map_err(|e| connect_err(&e))
}

/// The TLS client certificate and key, when both are configured.
fn client_identity(m: Option<&TlsMaterial>) -> Option<ClientTlsConfig> {
    let m = m?;
    match (&m.client_cert_pem, &m.client_key_pem) {
        (Some(cert), Some(key)) => Some(ClientTlsConfig {
            client_cert: cert.clone(),
            client_key: key.expose_secret().as_bytes().to_vec(),
        }),
        _ => None,
    }
}

/// `INFO server` text → product (`Redis`, or `Valkey` when
/// `server_name:valkey`) and version (`redis_version`; Valkey's own
/// `valkey_version` when it reports one).
pub(crate) fn parse_server_info(info: &str) -> ServerInfo {
    let field = |name: &str| {
        info.lines().find_map(|line| {
            line.trim_end_matches('\r')
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(':'))
                .map(str::to_owned)
        })
    };
    let valkey = field("server_name").is_some_and(|n| n.eq_ignore_ascii_case("valkey"));
    let version = valkey
        .then(|| field("valkey_version"))
        .flatten()
        .or_else(|| field("redis_version"))
        .unwrap_or_default();
    ServerInfo {
        product: if valkey { "Valkey" } else { "Redis" }.to_owned(),
        version,
    }
}

#[async_trait]
impl Connection for RedisConnection {
    async fn ping(&self) -> NcResult<Duration> {
        let started = Instant::now();
        self.bounded(self.query::<redis::Value>(&redis::cmd("PING")))
            .await?;
        Ok(started.elapsed())
    }

    async fn server_info(&self) -> NcResult<ServerInfo> {
        let mut cmd = redis::cmd("INFO");
        cmd.arg("server");
        let text: String = match &self.link {
            Link::Standalone(_) => self.bounded(self.query(&cmd)).await?,
            // INFO goes to every primary by default; one node is enough.
            Link::Cluster(c) => {
                let mut conn = c.conn()?;
                let reply = self
                    .bounded(async {
                        conn.route_command(
                            cmd,
                            RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random),
                        )
                        .await
                        .map_err(|e| map_err(&e))
                    })
                    .await?;
                String::from_redis_value(reply).map_err(|e| map_err(&e.into()))?
            }
        };
        Ok(parse_server_info(&text))
    }

    async fn close(&self) {
        match &self.link {
            Link::Standalone(s) => s.close().await,
            Link::Cluster(c) => {
                c.conn.lock().unwrap_or_else(PoisonError::into_inner).take();
            }
        }
    }

    fn warnings(&self) -> Vec<NcError> {
        self.warnings.clone()
    }

    fn as_key_value(&self) -> Option<&dyn KeyValueConnection> {
        Some(self)
    }
}

#[async_trait]
impl KeyValueConnection for RedisConnection {
    async fn overview(&self) -> NcResult<KvOverview> {
        crate::browse::overview(self).await
    }

    async fn scan(&self, req: &ScanRequest) -> NcResult<ScanPage> {
        crate::browse::scan(self, req).await
    }

    async fn key_info(&self, db: u32, key: &[u8]) -> NcResult<Option<KeyInfo>> {
        crate::browse::key_info(self, db, key).await
    }

    async fn read_value(&self, db: u32, key: &[u8], req: &ValueRequest) -> NcResult<ValuePage> {
        crate::browse::read_value(self, db, key, req).await
    }

    async fn apply(&self, db: u32, op: &KvOp) -> NcResult<KvReply> {
        crate::write::apply(self, db, op).await
    }

    async fn classify(&self, db: u32, argv: &[Vec<u8>]) -> NcResult<StatementKind> {
        self.classifier.classify(db, argv).await
    }

    /// A console on a connection of its own: standalone, a new connection
    /// to the same server (same TLS and auth path) in database `db`;
    /// cluster, a new cluster connection from the same client (database 0
    /// only).
    async fn open_console(&self, db: u32) -> NcResult<Box<dyn KvConsole>> {
        let conn = match &self.link {
            Link::Standalone(s) => {
                if s.main.is_closed().await {
                    return Err(closed_error());
                }
                ConsoleConn::Standalone(s.main.target.with_db(db).open().await?)
            }
            Link::Cluster(c) => {
                cluster_db(db)?;
                ConsoleConn::Cluster(c.open_another().await?)
            }
        };
        Ok(Box::new(RedisConsole::new(
            conn,
            db,
            self.read_only,
            self.classifier.clone(),
        )))
    }

    async fn info(&self, node: Option<&str>) -> NcResult<Vec<InfoSection>> {
        crate::server::info(self, node).await
    }

    async fn client_list(&self, node: Option<&str>) -> NcResult<Vec<ClientEntry>> {
        crate::server::client_list(self, node).await
    }

    async fn slowlog(&self, node: Option<&str>, count: u32) -> NcResult<Vec<SlowlogEntry>> {
        crate::server::slowlog(self, node, count).await
    }
}

#[cfg(all(test, feature = "integration"))]
#[path = "connect_lost_reply_tests.rs"]
mod lost_reply;

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(args: &[&str]) -> redis::Cmd {
        let mut c = redis::cmd(args[0]);
        for a in &args[1..] {
            c.arg(*a);
        }
        c
    }

    #[test]
    fn only_reads_may_be_sent_again() {
        for read in [
            &["PING"][..],
            &["GET", "k"],
            &["get", "k"],
            &["INFO", "server"],
            &["HGET", "h", "f"],
            &["SCAN", "0", "COUNT", "10"],
        ] {
            assert!(may_resend(&cmd(read), 0), "{read:?}");
        }
        for write in [
            &["INCR", "k"][..],
            &["RPUSH", "l", "a"],
            &["SET", "k", "v"],
            &["EVAL", "return 1", "0"],
            &["LMOVE", "a", "b", "LEFT", "RIGHT"],
            &["SORT", "k", "STORE", "d"],
            &["NOSUCHCOMMAND", "x"],
            &["MULTI"],
            &["watch", "k"],
            &["SELECT", "1"],
            &["FLUSHDB"],
        ] {
            assert!(!may_resend(&cmd(write), 0), "{write:?}");
        }
    }

    #[test]
    fn pipeline_resent_only_when_every_command_is_a_read() {
        let reads = [cmd(&["TYPE", "a"]), cmd(&["TYPE", "b"]), cmd(&["GET", "c"])];
        assert!(pipeline_may_resend(&reads, 0));
        assert!(pipeline_may_resend(&[], 0));
        for odd in [
            cmd(&["SET", "k", "v"]),
            cmd(&["MULTI"]),
            cmd(&["EXEC"]),
            cmd(&["NOSUCHCOMMAND"]),
        ] {
            let mut cmds = reads.to_vec();
            cmds.insert(1, odd);
            assert!(!pipeline_may_resend(&cmds, 0), "{cmds:?}");
        }
    }

    /// Task 7 N1: a cluster call refused without running it is sent again
    /// only when the caller allows it (reads, single-node calls); a write
    /// that fans out could run twice on the nodes that took it. A lost
    /// connection only when `resend_lost`.
    #[tokio::test]
    async fn cluster_retry_only_when_allowed() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let calls = AtomicU32::new(0);
        let count = |retry_not_run, resend_lost, err: fn() -> redis::RedisError| {
            let calls = &calls;
            async move {
                calls.store(0, Ordering::SeqCst);
                let res = cluster_retry(retry_not_run, resend_lost, || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err::<(), _>(err())
                })
                .await;
                assert!(res.is_err());
                calls.load(Ordering::SeqCst)
            }
        };
        assert!(not_run(&moved_err()));
        assert_eq!(count(false, false, moved_err).await, 1);
        assert_eq!(count(false, false, lost_err).await, 1);
        assert_eq!(count(true, false, moved_err).await, CLUSTER_ATTEMPTS);
        assert_eq!(count(true, false, lost_err).await, 1);
        assert_eq!(count(false, true, lost_err).await, CLUSTER_ATTEMPTS);
        assert_eq!(count(false, true, moved_err).await, 1);
    }

    fn moved_err() -> redis::RedisError {
        match redis::parse_redis_value(b"-MOVED 3999 127.0.0.1:6381\r\n").unwrap() {
            Value::ServerError(e) => e.into(),
            other => panic!("{other:?}"),
        }
    }

    fn lost_err() -> redis::RedisError {
        redis::RedisError::from((redis::ErrorKind::Io, "connection dropped"))
    }

    #[test]
    fn server_info_redis_and_valkey() {
        let redis7 = "# Server\r\nredis_version:7.2.5\r\nredis_git_sha1:00000000\r\nredis_mode:standalone\r\n";
        assert_eq!(
            parse_server_info(redis7),
            ServerInfo {
                product: "Redis".into(),
                version: "7.2.5".into()
            }
        );
        let valkey =
            "# Server\r\nredis_version:7.2.4\r\nserver_name:valkey\r\nvalkey_version:8.0.1\r\n";
        assert_eq!(
            parse_server_info(valkey),
            ServerInfo {
                product: "Valkey".into(),
                version: "8.0.1".into()
            }
        );
        // Valkey 7.2 has no valkey_version.
        let valkey72 = "redis_version:7.2.4\nserver_name:valkey\n";
        assert_eq!(parse_server_info(valkey72).version, "7.2.4");
        // A field name that merely starts like another one is not taken.
        let odd = "redis_version_extra:1\nredis_version:6.2.14\n";
        assert_eq!(parse_server_info(odd).version, "6.2.14");
    }

    #[test]
    fn target_debug_hides_password() {
        let target = Target {
            dial: Dial::Host("cache".into(), 6379),
            tls: None,
            info: connection_info(2, Some("alice"), Some("hunter2-secret")),
            connect_timeout: Duration::from_secs(10),
            response_timeout: None,
            keepalive: None,
        };
        let shown = format!("{target:?}");
        assert!(shown.contains("alice"), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}
