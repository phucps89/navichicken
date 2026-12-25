//! Connection settings, error mapping and [`PgConnection`].

use std::collections::VecDeque;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use deadpool_postgres::{Manager, ManagerConfig, Pool, PoolError, RecyclingMethod, Runtime};
use nc_core::ddl::ObjectOp;
use nc_core::{
    AuthMethod, ConnectParams, Connection, Endpoint, NcError, NcResult, SchemaIntrospector,
    ServerInfo, SessionOptions, SqlConnection, SqlDialect, SqlSession, TlsMode, codes,
};
use secrecy::ExposeSecret;
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::error::{DbError, ErrorPosition};
use tokio_postgres::{Client, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::dialect::PgDialect;
use crate::introspect::PgIntrospector;
use crate::session::PgSession;

/// Metadata pool size per database (spec: at most 2 per connection; a
/// Postgres connection is bound to one database, so this applies per
/// database).
const METADATA_POOL_MAX: usize = 2;
/// Databases that keep a metadata pool at the same time.
const METADATA_POOL_DATABASES: usize = 2;
/// Sent as `application_name` (visible in `pg_stat_activity`).
pub(crate) const APPLICATION_NAME: &str = "navichicken";
const DEFAULT_PORT: u16 = 5432;
/// TCP keepalive probe interval and count after the idle time.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
const KEEPALIVE_RETRIES: u32 = 3;

/// Where a cancel request is sent: the same place the session dialled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dial {
    /// `addr` is dialled (the tunnel / `hostaddr` when set); `tls_name` is
    /// the name the certificate is checked against.
    Tcp {
        addr: String,
        port: u16,
        tls_name: String,
    },
    /// Socket file `<dir>/.s.PGSQL.<port>`. Unix only: elsewhere a socket
    /// endpoint is rejected before a `Dial` is built.
    #[cfg(unix)]
    Unix { dir: PathBuf, port: u16 },
}

/// Everything needed to open a server connection: sessions, the metadata
/// pool and cancel requests all use the same settings and TLS connector.
#[derive(Clone)]
pub(crate) struct Target {
    /// Includes the password; never printed (see the `Debug` impl).
    pub config: tokio_postgres::Config,
    pub tls: MakeRustlsConnect,
    pub dial: Dial,
    /// Connect timeout; also bounds cancel requests and session setup.
    pub timeout: Duration,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("hosts", &self.config.get_hosts())
            .field("hostaddrs", &self.config.get_hostaddrs())
            .field("ports", &self.config.get_ports())
            .field("user", &self.config.get_user())
            .field("dbname", &self.config.get_dbname())
            .field("ssl_mode", &self.config.get_ssl_mode())
            .field("dial", &self.dial)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Builds the `tokio-postgres` settings (without `ssl_mode`) and the cancel
/// destination. The password only ever lives inside the returned `Config`.
///
/// With `tcp_override` (an SSH tunnel), `host` stays the configured host name
/// (checked against the server certificate) while `hostaddr`/`port` point at
/// the tunnel.
pub(crate) fn pg_config(params: &ConnectParams) -> NcResult<(tokio_postgres::Config, Dial)> {
    let cfg = &params.config;
    let mut hosts: Vec<Host> = Vec::new();
    let mut hostaddrs = Vec::new();
    let mut ports = Vec::new();
    let mut user = None;
    let mut dbname = None;
    let mut options = None;
    match &cfg.endpoint {
        Endpoint::Tcp { host, port } => {
            hosts.push(Host::Tcp(host.clone()));
            ports.push(*port);
        }
        Endpoint::UnixSocket { path } => {
            #[cfg(unix)]
            hosts.push(Host::Unix(path.clone()));
            #[cfg(not(unix))]
            {
                let _ = path;
                return Err(NcError::new(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED));
            }
        }
        Endpoint::Uri { uri } => {
            let parsed = crate::parse_uri(uri)?;
            hosts = parsed.get_hosts().to_vec();
            hostaddrs = parsed.get_hostaddrs().to_vec();
            ports = parsed.get_ports().to_vec();
            user = parsed.get_user().map(str::to_owned);
            dbname = parsed.get_dbname().map(str::to_owned);
            options = parsed.get_options().map(str::to_owned);
        }
    }

    let mut c = tokio_postgres::Config::new();
    let dial = if let Some(addr) = params.tcp_override {
        let name = match hosts.first() {
            Some(Host::Tcp(h)) => h.clone(),
            _ => addr.ip().to_string(),
        };
        c.host(&name).hostaddr(addr.ip()).port(addr.port());
        Dial::Tcp {
            addr: addr.ip().to_string(),
            port: addr.port(),
            tls_name: name,
        }
    } else {
        for h in &hosts {
            match h {
                Host::Tcp(h) => c.host(h),
                #[cfg(unix)]
                Host::Unix(p) => c.host_path(p),
            };
        }
        for a in &hostaddrs {
            c.hostaddr(*a);
        }
        for p in &ports {
            c.port(*p);
        }
        let port = ports.first().copied().unwrap_or(DEFAULT_PORT);
        match (hosts.first(), hostaddrs.first()) {
            (Some(Host::Tcp(h)), addr) => Dial::Tcp {
                addr: addr.map_or_else(|| h.clone(), ToString::to_string),
                port,
                tls_name: h.clone(),
            },
            #[cfg(unix)]
            (Some(Host::Unix(dir)), _) => Dial::Unix {
                dir: dir.clone(),
                port,
            },
            (None, Some(addr)) => Dial::Tcp {
                addr: addr.to_string(),
                port,
                tls_name: addr.to_string(),
            },
            (None, None) => return Err(NcError::new(codes::CONFIG_MISSING_HOST)),
        }
    };

    if let Some(u) = cfg.auth.username.clone().filter(|u| !u.is_empty()).or(user) {
        c.user(u);
    }
    if cfg.auth.method == AuthMethod::Password
        && let Some(pass) = &params.secrets.db_password
    {
        c.password(pass.expose_secret().as_bytes());
    }
    if let Some(db) = cfg
        .default_database
        .clone()
        .filter(|d| !d.is_empty())
        .or(dbname)
    {
        c.dbname(db);
    }
    if let Some(o) = options {
        c.options(o);
    }
    let keepalive = cfg.timeouts.keepalive_secs;
    c.application_name(APPLICATION_NAME)
        .connect_timeout(connect_timeout(params))
        .keepalives(keepalive > 0);
    if keepalive > 0 {
        // A black-holed link is noticed after idle + interval * retries.
        c.keepalives_idle(Duration::from_secs(u64::from(keepalive)))
            .keepalives_interval(KEEPALIVE_INTERVAL)
            .keepalives_retries(KEEPALIVE_RETRIES);
    }
    Ok((c, dial))
}

fn connect_timeout(params: &ConnectParams) -> Duration {
    Duration::from_secs(u64::from(params.config.timeouts.connect_secs.max(1)))
}

/// `SslMode` for the configured TLS mode. A Unix socket (not replaced by a
/// tunnel) never uses TLS; `validate_config` has already rejected the modes
/// that require it there.
fn ssl_mode(params: &ConnectParams) -> SslMode {
    if params.tcp_override.is_none() && crate::uses_socket(&params.config.endpoint) {
        return SslMode::Disable;
    }
    match params.config.tls.mode {
        TlsMode::Disable => SslMode::Disable,
        TlsMode::Prefer => SslMode::Prefer,
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => SslMode::Require,
    }
}

/// `tokio_postgres::Error` text: its kind plus the underlying cause (never
/// contains the password: neither the library nor the server echo it).
pub(crate) fn error_text(e: &tokio_postgres::Error) -> String {
    match std::error::Error::source(e) {
        Some(src) => format!("{e}: {src}"),
        None => e.to_string(),
    }
}

/// `NcError` for a server error: SQLSTATE, severity and the server's message
/// (plus its `DETAIL` / `HINT` lines) as `detail`; the 1-based character
/// position in the statement as `position` when the server reports one.
pub(crate) fn db_error(code: &str, db: &DbError) -> NcError {
    let mut detail = db.message().to_owned();
    if let Some(d) = db.detail() {
        detail.push_str("\nDETAIL: ");
        detail.push_str(d);
    }
    if let Some(h) = db.hint() {
        detail.push_str("\nHINT: ");
        detail.push_str(h);
    }
    let mut e = NcError::new(code)
        .with_param("sqlstate", db.code().code())
        .with_param("severity", db.severity())
        .with_detail(detail);
    if let Some(ErrorPosition::Original(pos)) = db.position() {
        e = e.with_param("position", pos);
    }
    e
}

/// Maps an error from connecting / authenticating.
pub(crate) fn connect_error(e: &tokio_postgres::Error) -> NcError {
    if let Some(db) = e.as_db_error() {
        return db_error(connect_code(db.code().code()), db);
    }
    let detail = error_text(e);
    // `tokio_postgres::Error` hides its kind; its `Display` is the kind's name.
    match e.to_string().as_str() {
        "error performing TLS handshake" => {
            let mut err = NcError::new(codes::TLS_HANDSHAKE_FAILED);
            if detail.ends_with("server does not support TLS") {
                err = err.with_param("reason", "server_without_tls");
            }
            err.with_detail(detail)
        }
        "authentication error" => NcError::new(codes::DB_AUTH_FAILED).with_detail(detail),
        "timeout waiting for server" => NcError::new(codes::DB_TIMEOUT).with_detail(detail),
        _ if io_timed_out(e) => NcError::new(codes::DB_TIMEOUT).with_detail(detail),
        _ => NcError::new(codes::DB_CONNECT_FAILED).with_detail(detail),
    }
}

/// Code for a server error while connecting, by SQLSTATE.
fn connect_code(sqlstate: &str) -> &'static str {
    match sqlstate {
        // invalid_password, invalid_authorization_specification (pg_hba).
        "28P01" | "28000" => codes::DB_AUTH_FAILED,
        "3D000" => codes::DB_UNKNOWN_DATABASE,
        _ => codes::DB_CONNECT_FAILED,
    }
}

fn io_timed_out(e: &tokio_postgres::Error) -> bool {
    std::error::Error::source(e)
        .and_then(|s| s.downcast_ref::<std::io::Error>())
        .is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut)
}

pub(crate) fn timeout_error(limit: Duration) -> NcError {
    NcError::new(codes::DB_TIMEOUT).with_param("secs", limit.as_secs())
}

/// Opens one server connection (bounded by the connect timeout) and drives
/// it on a background task, which ends when the client is dropped or the
/// server goes away. `dbname` overrides the configured database.
pub(crate) async fn open_client(target: &Target, dbname: Option<&str>) -> NcResult<Client> {
    let mut config = target.config.clone();
    if let Some(db) = dbname {
        config.dbname(db);
    }
    match tokio::time::timeout(target.timeout, config.connect(target.tls.clone())).await {
        Ok(Ok((client, connection))) => {
            tokio::spawn(async move {
                // An error here means the connection is gone; the client
                // reports it on its next call.
                let _ = connection.await;
            });
            Ok(client)
        }
        Ok(Err(e)) => Err(connect_error(&e)),
        Err(_) => Err(timeout_error(target.timeout)),
    }
}

/// Runs `sql` (simple protocol), bounded by `limit`, mapping errors as
/// connection errors. Used while setting a connection up.
pub(crate) async fn setup_query(
    client: &Client,
    sql: &str,
    limit: Duration,
) -> NcResult<Vec<SimpleQueryMessage>> {
    match tokio::time::timeout(limit, client.simple_query(sql)).await {
        Ok(Ok(rows)) => Ok(rows),
        Ok(Err(e)) => Err(connect_error(&e)),
        Err(_) => Err(timeout_error(limit)),
    }
}

/// Metadata pools, one per database: a Postgres connection is bound to one
/// database, so reading another database's catalog needs a connection to it.
/// Pools for at most [`METADATA_POOL_DATABASES`] databases are kept (least
/// recently used evicted, and closed); each has at most [`METADATA_POOL_MAX`]
/// connections. A pool connects lazily, on first use.
pub(crate) struct MetadataPools {
    target: Target,
    /// The database the profile connects to (resolved by the server when the
    /// profile names none); used for an empty database name.
    default_db: String,
    state: Mutex<PoolsState>,
}

#[derive(Default)]
struct PoolsState {
    /// Most recently used first.
    pools: VecDeque<(String, Pool)>,
    closed: bool,
}

impl std::fmt::Debug for MetadataPools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetadataPools")
            .field("default_db", &self.default_db)
            .field("databases", &self.databases())
            .finish_non_exhaustive()
    }
}

impl MetadataPools {
    pub(crate) fn new(target: Target, default_db: String) -> Self {
        Self {
            target,
            default_db,
            state: Mutex::new(PoolsState::default()),
        }
    }

    pub(crate) fn default_database(&self) -> &str {
        &self.default_db
    }

    fn state(&self) -> MutexGuard<'_, PoolsState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Databases that currently have a pool, most recently used first.
    pub(crate) fn databases(&self) -> Vec<String> {
        self.state()
            .pools
            .iter()
            .map(|(db, _)| db.clone())
            .collect()
    }

    fn resolve<'a>(&'a self, database: &'a str) -> &'a str {
        if database.is_empty() {
            &self.default_db
        } else {
            database
        }
    }

    /// The pool for `database` (already resolved): the kept one, marked most
    /// recently used (`true`), or a new one that is not kept yet (`false`,
    /// see [`Self::keep`]).
    fn pool(&self, database: &str) -> NcResult<(Pool, bool)> {
        let mut st = self.state();
        if st.closed {
            return Err(NcError::new(codes::DB_CONNECT_FAILED).with_param("reason", "closed"));
        }
        if let Some(i) = st.pools.iter().position(|(db, _)| db == database) {
            let entry = st.pools.remove(i).expect("index from position");
            let pool = entry.1.clone();
            st.pools.push_front(entry);
            return Ok((pool, true));
        }
        drop(st);
        Ok((self.build_pool(database)?, false))
    }

    /// Keeps `pool` as the most recently used pool of `database`, evicting
    /// (and closing) the least recently used beyond
    /// [`METADATA_POOL_DATABASES`]. Called only once the pool has handed out
    /// a connection, so a database that does not answer never evicts a
    /// working pool. When another caller kept a pool for `database` first,
    /// `pool` is not kept (its connection returns nowhere and closes).
    fn keep(&self, database: &str, pool: Pool) {
        let mut st = self.state();
        if st.closed || st.pools.iter().any(|(db, _)| db == database) {
            pool.close();
            return;
        }
        st.pools.push_front((database.to_owned(), pool));
        while st.pools.len() > METADATA_POOL_DATABASES {
            if let Some((_, evicted)) = st.pools.pop_back() {
                // Idle connections close now; ones in use when returned.
                evicted.close();
            }
        }
    }

    /// Drops (and closes) the kept pool of `database`.
    pub(crate) fn forget(&self, database: &str) {
        let mut st = self.state();
        if let Some(i) = st.pools.iter().position(|(db, _)| db == database)
            && let Some((_, p)) = st.pools.remove(i)
        {
            p.close();
        }
    }

    fn build_pool(&self, database: &str) -> NcResult<Pool> {
        let mut config = self.target.config.clone();
        config.dbname(database);
        let manager = Manager::from_config(
            config,
            self.target.tls.clone(),
            ManagerConfig {
                // Runs a test query before handing out a pooled connection,
                // so a connection dropped by the network is replaced.
                recycling_method: RecyclingMethod::Verified,
            },
        );
        let timeout = self.target.timeout;
        Pool::builder(manager)
            .max_size(METADATA_POOL_MAX)
            .runtime(Runtime::Tokio1)
            .wait_timeout(Some(timeout))
            .create_timeout(Some(timeout))
            .recycle_timeout(Some(timeout))
            .build()
            .map_err(|e| NcError::new(codes::DB_CONNECT_FAILED).with_detail(e.to_string()))
    }

    /// A connection to `database` (empty: the default database), bounded by
    /// the connect timeout. A database the server does not know does not
    /// keep a pool (it would only evict a useful one). A pool closed by an
    /// eviction between taking it and getting a connection is retried once
    /// with a fresh pool.
    pub(crate) async fn client(&self, database: &str) -> NcResult<deadpool_postgres::Object> {
        let database = self.resolve(database).to_owned();
        let first = self.pool(&database)?;
        self.client_or_retry(&database, first).await
    }

    async fn client_or_retry(
        &self,
        database: &str,
        (pool, kept): (Pool, bool),
    ) -> NcResult<deadpool_postgres::Object> {
        match self.client_from(database, &pool, kept).await {
            Err(_) if pool.is_closed() && !self.state().closed => {
                let (pool, kept) = self.pool(database)?;
                self.client_from(database, &pool, kept).await
            }
            res => res,
        }
    }

    /// One attempt at a connection from `pool` (the pool of `database`;
    /// `kept` when it is in the LRU).
    async fn client_from(
        &self,
        database: &str,
        pool: &Pool,
        kept: bool,
    ) -> NcResult<deadpool_postgres::Object> {
        let res = pool_client(pool, self.target.timeout).await;
        match &res {
            Ok(_) if !kept => self.keep(database, pool.clone()),
            Err(e) if e.code == codes::DB_UNKNOWN_DATABASE && kept => self.forget(database),
            Err(_) if !kept => pool.close(),
            _ => {}
        }
        res
    }

    /// Closes every pool; later calls fail.
    pub(crate) fn close(&self) {
        let mut st = self.state();
        st.closed = true;
        for (_, pool) in st.pools.drain(..) {
            pool.close();
        }
    }
}

/// Takes a connection from the metadata pool (bounded by `limit`).
pub(crate) async fn pool_client(
    pool: &Pool,
    limit: Duration,
) -> NcResult<deadpool_postgres::Object> {
    match tokio::time::timeout(limit, pool.get()).await {
        Ok(Ok(client)) => Ok(client),
        Ok(Err(PoolError::Backend(e))) => Err(connect_error(&e)),
        Ok(Err(PoolError::Timeout(_))) | Err(_) => Err(timeout_error(limit)),
        Ok(Err(other)) => {
            Err(NcError::new(codes::DB_CONNECT_FAILED).with_detail(other.to_string()))
        }
    }
}

/// An open PostgreSQL connection: small metadata pools (see
/// [`MetadataPools`]), plus one dedicated server connection per editor
/// session (see [`PgConnection::open_pg_session`]).
pub struct PgConnection {
    target: Target,
    pools: Arc<MetadataPools>,
    server: ServerInfo,
    warnings: Vec<NcError>,
    dialect: Arc<PgDialect>,
    pub(crate) introspector: Arc<PgIntrospector>,
}

impl std::fmt::Debug for PgConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgConnection")
            .field("target", &self.target)
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl PgConnection {
    /// Connects and authenticates (bounded by the configured connect timeout).
    ///
    /// TLS: `Require`/`VerifyCa`/`VerifyFull` fail with `tls.handshake_failed`
    /// rather than ever connecting without TLS. `Prefer` connects in plaintext
    /// when the server offers no TLS, and when a TLS handshake fails it
    /// retries in plaintext and adds a `tls.prefer_plaintext_fallback` warning
    /// (see [`Connection::warnings`]).
    pub async fn connect(params: ConnectParams) -> NcResult<Self> {
        crate::validate_config(&params.config)?;
        let timeout = connect_timeout(&params);
        let (mut config, dial) = pg_config(&params)?;
        let ssl_mode = ssl_mode(&params);
        config.ssl_mode(ssl_mode);
        // With SslMode::Disable the connector is never used.
        let tls_mode = match ssl_mode {
            SslMode::Disable => TlsMode::Require,
            _ => params.config.tls.mode,
        };
        let tls = crate::tls::connector(tls_mode, params.tls.as_ref())?;
        let mut target = Target {
            config,
            tls,
            dial,
            timeout,
        };

        let mut warnings = Vec::new();
        let client = match open_client(&target, None).await {
            Ok(client) => client,
            // Prefer never verifies the certificate, so retrying in plaintext
            // gives nothing away (it is what libpq does too).
            Err(e) if ssl_mode == SslMode::Prefer && e.code == codes::TLS_HANDSHAKE_FAILED => {
                warnings.push(
                    NcError::new(codes::TLS_PREFER_PLAINTEXT_FALLBACK)
                        .with_detail(e.detail.unwrap_or_default()),
                );
                target.config.ssl_mode(SslMode::Disable);
                open_client(&target, None).await?
            }
            Err(e) => return Err(e),
        };
        let rows = setup_query(
            &client,
            "SELECT pg_catalog.current_setting('server_version'), pg_catalog.current_database()",
            timeout,
        )
        .await?;
        drop(client);
        let (version, database) = rows
            .iter()
            .find_map(|m| match m {
                SimpleQueryMessage::Row(r) => Some((
                    r.get(0).unwrap_or_default().to_owned(),
                    r.get(1).unwrap_or_default().to_owned(),
                )),
                _ => None,
            })
            .unwrap_or_default();

        let pools = Arc::new(MetadataPools::new(target.clone(), database));
        Ok(Self {
            target,
            introspector: Arc::new(PgIntrospector::new(pools.clone())),
            pools,
            server: ServerInfo {
                product: "PostgreSQL".to_owned(),
                version,
            },
            warnings,
            dialect: Arc::new(PgDialect),
        })
    }

    /// Opens a dedicated session (its own server connection) on
    /// `opts.database` (default: the configured database). With `read_only`
    /// the server itself rejects writes (`default_transaction_read_only`).
    pub async fn open_pg_session(&self, opts: SessionOptions) -> NcResult<PgSession> {
        PgSession::start(
            self.target.clone(),
            opts,
            self.pools.default_database().to_owned(),
        )
        .await
    }
}

#[async_trait]
impl Connection for PgConnection {
    async fn ping(&self) -> NcResult<Duration> {
        let started = Instant::now();
        let client = self.pools.client("").await?;
        setup_query(&client, "SELECT 1", self.target.timeout).await?;
        Ok(started.elapsed())
    }

    async fn server_info(&self) -> NcResult<ServerInfo> {
        Ok(self.server.clone())
    }

    async fn close(&self) {
        self.pools.close();
    }

    fn warnings(&self) -> Vec<NcError> {
        self.warnings.clone()
    }

    fn as_sql(&self) -> Option<&dyn SqlConnection> {
        Some(self)
    }
}

#[async_trait]
impl SqlConnection for PgConnection {
    fn dialect(&self) -> Arc<dyn SqlDialect> {
        self.dialect.clone()
    }

    fn introspector(&self) -> Arc<dyn SchemaIntrospector> {
        self.introspector.clone()
    }

    async fn open_session(&self, opts: SessionOptions) -> NcResult<Box<dyn SqlSession>> {
        Ok(Box::new(self.open_pg_session(opts).await?))
    }

    /// Closes the metadata pool of a database to drop, or of the template
    /// to copy: its idle connections would make the server refuse with
    /// "being accessed by other users". The server waits up to 5 s for the
    /// closed connections to go.
    fn release_for_object_op(&self, op: &ObjectOp) {
        match op {
            ObjectOp::DropDatabase { name } => self.pools.forget(name),
            ObjectOp::CreateDatabase { template, .. } => self.pools.forget(
                template
                    .as_deref()
                    .unwrap_or(crate::objects::DEFAULT_TEMPLATE),
            ),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{
        AuthConfig, ConnectionConfig, ConnectionId, DataSourceKind, Environment, ResolvedSecrets,
        Timeouts, TlsConfig,
    };
    use secrecy::SecretString;
    use std::collections::BTreeMap;
    use std::net::IpAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn params(endpoint: Endpoint) -> ConnectParams {
        ConnectParams {
            config: ConnectionConfig {
                id: ConnectionId::new(),
                name: "t".into(),
                kind: DataSourceKind::Postgres,
                group_id: None,
                environment: Environment::Dev,
                read_only: false,
                endpoint,
                auth: AuthConfig {
                    username: Some("app".into()),
                    method: AuthMethod::Password,
                },
                default_database: Some("shop".into()),
                tls: TlsConfig::default(),
                ssh: None,
                timeouts: Timeouts::default(),
                options: BTreeMap::new(),
            },
            tcp_override: None,
            secrets: ResolvedSecrets {
                db_password: Some(SecretString::from("s3cret")),
                ..ResolvedSecrets::default()
            },
            tls: None,
        }
    }

    fn tcp(host: &str, port: u16) -> Endpoint {
        Endpoint::Tcp {
            host: host.into(),
            port,
        }
    }

    #[test]
    fn config_for_tcp_endpoint() {
        let (c, dial) = pg_config(&params(tcp("db.internal", 5433))).unwrap();
        assert_eq!(c.get_hosts(), [Host::Tcp("db.internal".into())]);
        assert!(c.get_hostaddrs().is_empty());
        assert_eq!(c.get_ports(), [5433]);
        assert_eq!(c.get_user(), Some("app"));
        assert_eq!(c.get_password(), Some(&b"s3cret"[..]));
        assert_eq!(c.get_dbname(), Some("shop"));
        assert_eq!(c.get_application_name(), Some("navichicken"));
        assert_eq!(c.get_connect_timeout(), Some(&Duration::from_secs(10)));
        assert!(c.get_keepalives());
        assert_eq!(c.get_keepalives_idle(), Duration::from_secs(30));
        assert_eq!(c.get_keepalives_interval(), Some(Duration::from_secs(10)));
        assert_eq!(c.get_keepalives_retries(), Some(3));
        assert_eq!(
            dial,
            Dial::Tcp {
                addr: "db.internal".into(),
                port: 5433,
                tls_name: "db.internal".into()
            }
        );
    }

    #[test]
    fn tcp_override_dials_tunnel_but_keeps_configured_host() {
        let mut p = params(tcp("db.internal", 5432));
        p.tcp_override = Some("127.0.0.1:40123".parse().unwrap());
        let (c, dial) = pg_config(&p).unwrap();
        assert_eq!(c.get_hosts(), [Host::Tcp("db.internal".into())]);
        assert_eq!(c.get_hostaddrs(), ["127.0.0.1".parse::<IpAddr>().unwrap()]);
        assert_eq!(c.get_ports(), [40123]);
        assert_eq!(
            dial,
            Dial::Tcp {
                addr: "127.0.0.1".into(),
                port: 40123,
                tls_name: "db.internal".into()
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_host_is_the_socket_directory() {
        let mut p = params(Endpoint::UnixSocket {
            path: "/var/run/postgresql".into(),
        });
        p.config.tls.mode = TlsMode::Prefer;
        let (c, dial) = pg_config(&p).unwrap();
        assert_eq!(c.get_hosts(), [Host::Unix("/var/run/postgresql".into())]);
        assert_eq!(
            dial,
            Dial::Unix {
                dir: "/var/run/postgresql".into(),
                port: 5432
            }
        );
        assert_eq!(ssl_mode(&p), SslMode::Disable, "no TLS on a socket");
    }

    #[test]
    fn uri_endpoint_is_parsed_and_profile_values_win() {
        let mut p = params(Endpoint::Uri {
            uri: "postgresql://other@db.example:6432/legacy?options=-c%20search_path%3Dx".into(),
        });
        p.config.default_database = None;
        let (c, dial) = pg_config(&p).unwrap();
        assert_eq!(c.get_hosts(), [Host::Tcp("db.example".into())]);
        assert_eq!(c.get_ports(), [6432]);
        assert_eq!(c.get_user(), Some("app"), "profile user wins");
        assert_eq!(
            c.get_dbname(),
            Some("legacy"),
            "URI database when none configured"
        );
        assert_eq!(c.get_options(), Some("-c search_path=x"));
        assert_eq!(c.get_application_name(), Some("navichicken"));
        assert!(matches!(dial, Dial::Tcp { port: 6432, .. }));
    }

    #[test]
    fn tls_modes_map_to_ssl_modes() {
        let mut p = params(tcp("db", 5432));
        for (mode, want) in [
            (TlsMode::Disable, SslMode::Disable),
            (TlsMode::Prefer, SslMode::Prefer),
            (TlsMode::Require, SslMode::Require),
            (TlsMode::VerifyCa, SslMode::Require),
            (TlsMode::VerifyFull, SslMode::Require),
        ] {
            p.config.tls.mode = mode;
            assert_eq!(ssl_mode(&p), want, "{mode:?}");
        }
    }

    #[test]
    fn auth_none_and_zero_keepalive() {
        let mut p = params(tcp("h", 1));
        p.config.auth.method = AuthMethod::None;
        p.config.timeouts.keepalive_secs = 0;
        let (c, _) = pg_config(&p).unwrap();
        assert_eq!(c.get_password(), None);
        assert!(!c.get_keepalives());
    }

    #[test]
    fn target_debug_hides_password() {
        let (config, dial) = pg_config(&params(tcp("db", 5432))).unwrap();
        let t = Target {
            config,
            tls: crate::tls::connector(TlsMode::Require, None).unwrap(),
            dial,
            timeout: Duration::from_secs(1),
        };
        let d = format!("{t:?}");
        assert!(!d.contains("s3cret"), "{d}");
        assert!(d.contains("db"));
    }

    fn pools_for(endpoint: Endpoint) -> MetadataPools {
        let (config, dial) = pg_config(&params(endpoint)).unwrap();
        let target = Target {
            config,
            tls: crate::tls::connector(TlsMode::Require, None).unwrap(),
            dial,
            timeout: Duration::from_secs(1),
        };
        MetadataPools::new(target, "shop".into())
    }

    /// The pool `pool` gives for `database`, kept as if it had connected.
    fn kept(pools: &MetadataPools, database: &str) -> Pool {
        let (pool, kept) = pools.pool(database).unwrap();
        if !kept {
            pools.keep(database, pool.clone());
        }
        pool
    }

    #[tokio::test]
    async fn metadata_pools_keep_two_databases_lru() {
        let pools = pools_for(tcp("db", 5432));
        assert!(pools.databases().is_empty(), "pools are created on use");
        let (a, was_kept) = pools.pool("a").unwrap();
        assert!(!was_kept);
        assert!(
            pools.databases().is_empty(),
            "a pool is kept only once it connects"
        );
        pools.keep("a", a.clone());
        let b = kept(&pools, "b");
        assert_eq!(pools.databases(), ["b", "a"]);
        assert_eq!(a.status().max_size, 2);
        assert!(pools.pool("a").unwrap().1);
        assert_eq!(pools.databases(), ["a", "b"]);
        // A third database evicts (and closes) the least recently used one.
        let shop = kept(&pools, pools.resolve(""));
        assert_eq!(pools.databases(), ["shop", "a"]);
        assert!(b.is_closed());
        assert!(!a.is_closed() && !shop.is_closed());
        // The default database by name is the same pool as the empty name.
        assert!(pools.pool("shop").unwrap().1);
        assert_eq!(pools.databases(), ["shop", "a"]);
        // A second pool for a kept database is not kept.
        let dup = pools.build_pool("a").unwrap();
        pools.keep("a", dup.clone());
        assert!(dup.is_closed() && !a.is_closed());
        assert_eq!(pools.databases(), ["shop", "a"]);
        pools.close();
        assert!(a.is_closed() && shop.is_closed());
        assert!(pools.databases().is_empty());
        assert_eq!(pools.pool("a").unwrap_err().code, codes::DB_CONNECT_FAILED);
    }

    fn refused_port() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }

    #[tokio::test]
    async fn failing_database_never_evicts_a_kept_pool() {
        let pools = pools_for(tcp("127.0.0.1", refused_port()));
        let a = kept(&pools, "a");
        let b = kept(&pools, "b");
        let e = pools.client("missing").await.unwrap_err();
        // Windows retries a refused TCP connect, which can outlast the 1 s
        // timeout, so a closed port may surface as a timeout instead.
        assert!(
            [codes::DB_CONNECT_FAILED, codes::DB_TIMEOUT].contains(&e.code.as_str()),
            "{e:?}"
        );
        assert_eq!(pools.databases(), ["b", "a"]);
        assert!(!a.is_closed() && !b.is_closed());
    }

    #[tokio::test]
    async fn pool_closed_by_eviction_is_retried_with_a_fresh_one() {
        let pools = pools_for(tcp("127.0.0.1", refused_port()));
        let a = kept(&pools, "a");
        // Another caller evicts `a` after this one took its pool.
        kept(&pools, "b");
        kept(&pools, "c");
        assert!(a.is_closed());
        let once = pools.client_from("a", &a, true).await.unwrap_err();
        assert!(
            once.detail.as_deref().unwrap_or("").contains("closed"),
            "{once:?}"
        );
        // The retry dials with a fresh pool: the error is the server's.
        let e = pools.client_or_retry("a", (a, true)).await.unwrap_err();
        // Windows retries a refused TCP connect, which can outlast the 1 s
        // timeout, so a closed port may surface as a timeout instead.
        assert!(
            [codes::DB_CONNECT_FAILED, codes::DB_TIMEOUT].contains(&e.code.as_str()),
            "{e:?}"
        );
        assert!(
            !e.detail.as_deref().unwrap_or("").contains("closed"),
            "{e:?}"
        );
        assert_eq!(
            pools.databases(),
            ["c", "b"],
            "the failed retry keeps nothing"
        );
    }

    fn local_params(port: u16, mode: TlsMode) -> ConnectParams {
        let mut p = params(tcp("127.0.0.1", port));
        p.config.tls.mode = mode;
        p.config.timeouts.connect_secs = 1;
        p
    }

    #[tokio::test]
    async fn connect_timeout_maps_to_db_timeout() {
        // A listener that never answers the startup message.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let started = Instant::now();
        let e = PgConnection::connect(local_params(port, TlsMode::Disable))
            .await
            .unwrap_err();
        assert_eq!(e.code, codes::DB_TIMEOUT, "{e:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(listener);
    }

    #[tokio::test]
    async fn connection_refused_maps_to_connect_failed() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let e = PgConnection::connect(local_params(port, TlsMode::Disable))
            .await
            .unwrap_err();
        // Windows retries a refused TCP connect, which can outlast the 1 s
        // timeout, so a closed port may surface as a timeout instead.
        assert!(
            [codes::DB_CONNECT_FAILED, codes::DB_TIMEOUT].contains(&e.code.as_str()),
            "{e:?}"
        );
        assert!(!format!("{e:?}").contains("s3cret"));
    }

    /// Answers the first `SSLRequest` with `reply`, then (for `S`) sends junk
    /// instead of a TLS handshake.
    async fn fake_tls_server(reply: u8) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut req = [0u8; 8];
                    if s.read_exact(&mut req).await.is_err() {
                        return;
                    }
                    let _ = s.write_all(&[reply]).await;
                    if reply == b'S' {
                        let _ = s.write_all(b"this is not a TLS server hello").await;
                    }
                    // Then hang up (plaintext startup is never answered).
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn required_tls_never_falls_back_to_plaintext() {
        let no_tls = fake_tls_server(b'N').await;
        let broken_tls = fake_tls_server(b'S').await;
        for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
            let e = PgConnection::connect(local_params(no_tls, mode))
                .await
                .unwrap_err();
            assert_eq!(e.code, codes::TLS_HANDSHAKE_FAILED, "{mode:?}: {e:?}");
            assert_eq!(
                e.params.get("reason").map(String::as_str),
                Some("server_without_tls")
            );
            let e = PgConnection::connect(local_params(broken_tls, mode))
                .await
                .unwrap_err();
            assert_eq!(e.code, codes::TLS_HANDSHAKE_FAILED, "{mode:?}: {e:?}");
        }
        // Prefer retries in plaintext (which this fake server then drops).
        let e = PgConnection::connect(local_params(broken_tls, TlsMode::Prefer))
            .await
            .unwrap_err();
        assert_ne!(e.code, codes::TLS_HANDSHAKE_FAILED, "{e:?}");
    }

    #[test]
    fn connect_sqlstates_map_to_codes() {
        assert_eq!(connect_code("28P01"), codes::DB_AUTH_FAILED);
        assert_eq!(connect_code("28000"), codes::DB_AUTH_FAILED);
        assert_eq!(connect_code("3D000"), codes::DB_UNKNOWN_DATABASE);
        assert_eq!(connect_code("53300"), codes::DB_CONNECT_FAILED);
    }
}
