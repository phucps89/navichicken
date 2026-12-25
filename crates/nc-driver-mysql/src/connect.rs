//! Connection options, TLS modes, error mapping and [`MySqlConnection`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mysql_async::prelude::Queryable;
use mysql_async::{
    ClientIdentity, Conn, DriverError, IoError, Opts, OptsBuilder, Pool, PoolConstraints, PoolOpts,
    SslOpts,
};
use nc_core::ddl::{ObjectOp, ServerVersion};
use nc_core::{
    AuthMethod, ConnectParams, Connection, Endpoint, NcError, NcResult, SchemaIntrospector,
    ServerInfo, SessionOptions, SqlConnection, SqlDialect, SqlSession, TlsMaterial, TlsMode, codes,
};
use secrecy::ExposeSecret;

use crate::dialect::MySqlDialect;
use crate::introspect::MySqlIntrospector;
use crate::session::MySqlSession;

/// Metadata pool size per connection (spec: at most 2).
const METADATA_POOL_MAX: usize = 2;
/// Server error codes.
const ER_DBACCESS_DENIED: u16 = 1044;
const ER_ACCESS_DENIED: u16 = 1045;
const ER_BAD_DB: u16 = 1049;

/// Host name presented to the certificate check in `VerifyCa` mode.
///
/// Workaround for mysql_async 0.37.1 + rustls 0.23.49: `skip_domain_validation`
/// is implemented by searching the rustls error text for `"NotValidForName"`,
/// but rustls now reports a name mismatch as "certificate not valid for name
/// \"<name>\"; ...", so the skip never applies and every certificate without a
/// matching name is rejected. rustls checks the chain *before* the name, and
/// the mismatch message quotes the name that was checked, so checking against
/// this sentinel name makes mysql_async recognise the mismatch again; any chain
/// failure (unknown issuer, expiry, bad signature) is still rejected. Only the
/// sentinel is affected: it is also sent as SNI, which MySQL ignores. Remove
/// once a mysql_async release matches the error by variant (fixed upstream in
/// commit 140226c, unreleased).
const VERIFY_CA_NAME: &str = "NotValidForName.invalid";

/// TLS settings for `mode`. `tls_name` overrides the host name checked
/// against the certificate (the configured host when dialing a tunnel).
///
/// * `Disable` → no TLS.
/// * `Prefer` / `Require` → encrypted, certificate not checked.
/// * `VerifyCa` → chain checked against the roots, host name not checked.
/// * `VerifyFull` → chain and host name checked.
///
/// When the profile supplies CA roots, only those are trusted (the built-in
/// web PKI roots are used only when no roots are given).
pub(crate) fn ssl_opts(
    mode: TlsMode,
    material: Option<&TlsMaterial>,
    tls_name: Option<&str>,
) -> Option<SslOpts> {
    let mut ssl = match mode {
        TlsMode::Disable => return None,
        TlsMode::Prefer | TlsMode::Require => {
            SslOpts::default().with_danger_accept_invalid_certs(true)
        }
        TlsMode::VerifyCa => SslOpts::default()
            .with_danger_skip_domain_validation(true)
            .with_danger_tls_hostname_override(Some(VERIFY_CA_NAME)),
        TlsMode::VerifyFull => SslOpts::default(),
    };
    if let Some(m) = material {
        if matches!(mode, TlsMode::VerifyCa | TlsMode::VerifyFull) && !m.roots_pem.is_empty() {
            ssl = ssl
                .with_root_certs(m.roots_pem.iter().cloned().map(Into::into).collect())
                .with_disable_built_in_roots(true);
        }
        if let (Some(cert), Some(key)) = (&m.client_cert_pem, &m.client_key_pem) {
            let key = key.expose_secret().as_bytes().to_vec();
            ssl = ssl
                .with_client_identity(Some(ClientIdentity::new(cert.clone().into(), key.into())));
        }
    }
    if let Some(name) = tls_name
        && mode == TlsMode::VerifyFull
    {
        ssl = ssl.with_danger_tls_hostname_override(Some(name.to_owned()));
    }
    Some(ssl)
}

/// TLS settings for a connection attempt. A Unix socket (not replaced by a
/// tunnel) is a local transport without TLS; `validate_config` has already
/// rejected the modes that require TLS there, so `Prefer` connects plainly.
fn effective_ssl_opts(params: &ConnectParams, tls_name: Option<&str>) -> Option<SslOpts> {
    if params.tcp_override.is_none() && crate::uses_socket(&params.config.endpoint) {
        return None;
    }
    ssl_opts(params.config.tls.mode, params.tls.as_ref(), tls_name)
}

/// Host name the server certificate is checked against.
fn configured_host(endpoint: &Endpoint) -> Option<String> {
    match endpoint {
        Endpoint::Tcp { host, .. } => Some(host.clone()),
        Endpoint::Uri { uri } => url::Url::parse(uri)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned)),
        Endpoint::UnixSocket { .. } => None,
    }
}

/// Builds connection options. The password only ever lives inside `Opts`.
pub(crate) fn build_opts(params: &ConnectParams, ssl: Option<SslOpts>) -> NcResult<OptsBuilder> {
    let cfg = &params.config;
    let mut b = match &cfg.endpoint {
        Endpoint::Tcp { host, port } => OptsBuilder::default()
            .ip_or_hostname(host.clone())
            .tcp_port(*port),
        Endpoint::UnixSocket { path } => {
            if cfg!(windows) {
                return Err(NcError::new(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED));
            }
            OptsBuilder::default().socket(Some(path.to_string_lossy().into_owned()))
        }
        Endpoint::Uri { uri } => {
            let opts = Opts::from_url(uri)
                .map_err(|e| NcError::new(codes::CONFIG_INVALID_URI).with_detail(e.to_string()))?;
            OptsBuilder::from_opts(opts)
        }
    };
    if let Some(addr) = params.tcp_override {
        b = b
            .socket(None::<String>)
            .ip_or_hostname(addr.ip().to_string())
            .tcp_port(addr.port());
    }
    if let Some(user) = &cfg.auth.username {
        b = b.user(Some(user.clone()));
    }
    if cfg.auth.method == AuthMethod::Password
        && let Some(pass) = &params.secrets.db_password
    {
        b = b.pass(Some(pass.expose_secret().to_owned()));
    }
    if let Some(db) = &cfg.default_database {
        b = b.db_name(Some(db.clone()));
    }
    let keepalive = cfg.timeouts.keepalive_secs;
    Ok(b.prefer_socket(false)
        .client_found_rows(true)
        .tcp_nodelay(true)
        .tcp_keepalive((keepalive > 0).then(|| Duration::from_secs(u64::from(keepalive))))
        .init(vec!["SET NAMES utf8mb4"])
        .ssl_opts(ssl))
}

/// Maps an error from connecting or authenticating. `detail` keeps the
/// server's / library's original message (never the password: neither
/// `mysql_async` errors nor server messages contain it).
pub(crate) fn connect_error(e: &mysql_async::Error) -> NcError {
    match e {
        mysql_async::Error::Server(s) => {
            let code = match s.code {
                ER_ACCESS_DENIED | ER_DBACCESS_DENIED => codes::DB_AUTH_FAILED,
                ER_BAD_DB => codes::DB_UNKNOWN_DATABASE,
                _ => codes::DB_CONNECT_FAILED,
            };
            server_error(code, s)
        }
        mysql_async::Error::Io(IoError::Tls(t)) => {
            NcError::new(codes::TLS_HANDSHAKE_FAILED).with_detail(t.to_string())
        }
        mysql_async::Error::Io(IoError::Io(io)) if is_tls_failure(io) => {
            NcError::new(codes::TLS_HANDSHAKE_FAILED).with_detail(io.to_string())
        }
        mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer) => {
            NcError::new(codes::TLS_HANDSHAKE_FAILED)
                .with_param("reason", "server_without_tls")
                .with_detail(e.to_string())
        }
        _ => NcError::new(codes::DB_CONNECT_FAILED).with_detail(e.to_string()),
    }
}

/// `tokio-rustls` reports handshake/certificate failures as `io::Error`
/// wrapping a `rustls::Error`.
fn is_tls_failure(io: &std::io::Error) -> bool {
    io.get_ref()
        .is_some_and(|inner| inner.downcast_ref::<rustls::Error>().is_some())
}

/// `NcError` for a server error, with its code/SQLSTATE and original message.
pub(crate) fn server_error(code: &str, s: &mysql_async::ServerError) -> NcError {
    NcError::new(code)
        .with_param("server_code", s.code)
        .with_param("sqlstate", &s.state)
        .with_detail(s.message.clone())
}

pub(crate) fn timeout_error(limit: Duration) -> NcError {
    NcError::new(codes::DB_TIMEOUT).with_param("secs", limit.as_secs())
}

/// Opens a dedicated connection (used for editor sessions).
pub(crate) async fn open_conn(opts: Opts, limit: Duration) -> NcResult<Conn> {
    match tokio::time::timeout(limit, Conn::new(opts)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) => Err(connect_error(&e)),
        Err(_) => Err(timeout_error(limit)),
    }
}

/// Takes a connection from the metadata pool.
pub(crate) async fn pool_conn(pool: &Pool, limit: Duration) -> NcResult<Conn> {
    match tokio::time::timeout(limit, pool.get_conn()).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) => Err(connect_error(&e)),
        Err(_) => Err(timeout_error(limit)),
    }
}

/// An open MySQL connection: a small metadata pool, plus one dedicated
/// connection per editor session (see [`MySqlConnection::open_mysql_session`]).
pub struct MySqlConnection {
    opts: Opts,
    pool: Pool,
    server: ServerInfo,
    connect_timeout: Duration,
    warnings: Vec<NcError>,
    dialect: Arc<MySqlDialect>,
    introspector: Arc<MySqlIntrospector>,
}

impl std::fmt::Debug for MySqlConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MySqlConnection")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl MySqlConnection {
    /// Connects and authenticates (bounded by the configured connect timeout).
    ///
    /// With `TlsMode::Prefer`, a server that does not offer TLS, or a TLS
    /// handshake that fails, is retried in plaintext (the latter adds a
    /// `tls.prefer_plaintext_fallback` warning, see [`Connection::warnings`]).
    ///
    /// When `tcp_override` points at a tunnel, the certificate is still
    /// checked against the configured host name, so `VerifyFull` keeps its
    /// full meaning through SSH tunnels (no degraded mode, no warning).
    pub async fn connect(params: ConnectParams) -> NcResult<Self> {
        crate::validate_config(&params.config)?;
        let limit = Duration::from_secs(u64::from(params.config.timeouts.connect_secs.max(1)));
        let mode = params.config.tls.mode;
        let tls_name = params
            .tcp_override
            .and_then(|_| configured_host(&params.config.endpoint));
        let ssl = effective_ssl_opts(&params, tls_name.as_deref());
        if ssl.is_some() {
            nc_core::tls::ensure_crypto_provider();
        }

        let mut warnings = Vec::new();
        let (pool, opts, mut conn) = match start_pool(build_opts(&params, ssl)?, limit).await {
            Ok(started) => started,
            // Prefer never verifies the certificate, so retrying in plaintext
            // gives nothing away. A server without TLS is the expected case;
            // a failed handshake (e.g. no common cipher: the stock MySQL 5.7
            // image offers no ECDHE, which rustls requires) is reported.
            Err(e) if mode == TlsMode::Prefer && e.code == codes::TLS_HANDSHAKE_FAILED => {
                if !is_server_without_tls(&e) {
                    warnings.push(
                        NcError::new(codes::TLS_PREFER_PLAINTEXT_FALLBACK)
                            .with_detail(e.detail.unwrap_or_default()),
                    );
                }
                start_pool(build_opts(&params, None)?, limit).await?
            }
            Err(e) => return Err(e),
        };
        let version = match conn.query_first::<String, _>("SELECT VERSION()").await {
            Ok(v) => v.unwrap_or_default(),
            Err(e) => {
                drop(conn);
                let _ = pool.disconnect().await;
                return Err(connect_error(&e));
            }
        };
        drop(conn);
        let server = server_info(&version);
        // An unreadable version must not fail the connection.
        let parsed = ServerVersion::parse(&server).ok();
        Ok(Self {
            introspector: Arc::new(MySqlIntrospector::new(pool.clone(), limit, parsed)),
            opts,
            pool,
            server,
            connect_timeout: limit,
            warnings,
            dialect: Arc::new(MySqlDialect),
        })
    }

    /// Opens a dedicated session (its own server connection). With
    /// `read_only`, the server itself rejects writes (`SET SESSION TRANSACTION
    /// READ ONLY`); `database` is selected with `USE`.
    pub async fn open_mysql_session(&self, opts: SessionOptions) -> NcResult<MySqlSession> {
        let conn = open_conn(self.opts.clone(), self.connect_timeout).await?;
        MySqlSession::start(conn, opts, self.pool.clone(), self.connect_timeout).await
    }
}

fn is_server_without_tls(e: &NcError) -> bool {
    e.code == codes::TLS_HANDSHAKE_FAILED
        && e.params.get("reason").map(String::as_str) == Some("server_without_tls")
}

type Started = (Pool, Opts, Conn);

/// Creates the metadata pool and checks out its first connection, which
/// proves that the server is reachable and the credentials work.
async fn start_pool(builder: OptsBuilder, limit: Duration) -> NcResult<Started> {
    let constraints = PoolConstraints::new(0, METADATA_POOL_MAX).expect("0 <= max");
    let opts: Opts = builder
        .pool_opts(PoolOpts::new().with_constraints(constraints))
        .into();
    let pool = Pool::new(opts.clone());
    match pool_conn(&pool, limit).await {
        Ok(conn) => Ok((pool, opts, conn)),
        Err(e) => {
            let _ = pool.disconnect().await;
            Err(e)
        }
    }
}

fn server_info(version: &str) -> ServerInfo {
    let product = if version.to_ascii_lowercase().contains("mariadb") {
        "MariaDB"
    } else {
        "MySQL"
    };
    ServerInfo {
        product: product.to_owned(),
        version: version.to_owned(),
    }
}

#[async_trait]
impl Connection for MySqlConnection {
    async fn ping(&self) -> NcResult<Duration> {
        let started = Instant::now();
        let mut conn = pool_conn(&self.pool, self.connect_timeout).await?;
        match tokio::time::timeout(self.connect_timeout, conn.ping()).await {
            Ok(Ok(())) => Ok(started.elapsed()),
            Ok(Err(e)) => Err(connect_error(&e)),
            Err(_) => Err(timeout_error(self.connect_timeout)),
        }
    }

    async fn server_info(&self) -> NcResult<ServerInfo> {
        Ok(self.server.clone())
    }

    async fn close(&self) {
        let _ = self.pool.clone().disconnect().await;
    }

    fn warnings(&self) -> Vec<NcError> {
        self.warnings.clone()
    }

    fn as_sql(&self) -> Option<&dyn SqlConnection> {
        Some(self)
    }
}

#[async_trait]
impl SqlConnection for MySqlConnection {
    fn dialect(&self) -> Arc<dyn SqlDialect> {
        self.dialect.clone()
    }

    fn introspector(&self) -> Arc<dyn SchemaIntrospector> {
        self.introspector.clone()
    }

    async fn open_session(&self, opts: SessionOptions) -> NcResult<Box<dyn SqlSession>> {
        Ok(Box::new(self.open_mysql_session(opts).await?))
    }

    /// `ddl.system_object` for `MySQL`, `SYS` and other spellings of the
    /// system databases when the server ignores the case of names
    /// (`lower_case_table_names` 1 or 2); read only when `op` names one.
    async fn check_object_op(&self, op: &ObjectOp) -> NcResult<()> {
        use crate::objects::{databases_of, is_system_database, system};
        let databases = databases_of(op);
        let Some(maybe) = databases.iter().find(|d| is_system_database(d, true)) else {
            return Ok(());
        };
        let mut conn = pool_conn(&self.pool, self.connect_timeout).await?;
        let rows =
            crate::introspect::query(&mut conn, "SELECT @@lower_case_table_names", vec![]).await?;
        let ignore_case = rows
            .first()
            .is_some_and(|r| crate::introspect::uint(r, 0) != 0);
        if is_system_database(maybe, ignore_case) {
            return Err(system(maybe));
        }
        Ok(())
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

    fn params(endpoint: Endpoint) -> ConnectParams {
        ConnectParams {
            config: ConnectionConfig {
                id: ConnectionId::new(),
                name: "t".into(),
                kind: DataSourceKind::MySql,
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

    fn material(mode: TlsMode) -> TlsMaterial {
        TlsMaterial {
            mode,
            roots_pem: vec![b"ROOT".to_vec()],
            client_cert_pem: Some(b"CERT".to_vec()),
            client_key_pem: Some(SecretString::from("KEY")),
        }
    }

    #[test]
    fn tls_modes_map_to_ssl_opts() {
        assert!(ssl_opts(TlsMode::Disable, None, None).is_none());

        for mode in [TlsMode::Prefer, TlsMode::Require] {
            let s = ssl_opts(mode, Some(&material(mode)), None).unwrap();
            assert!(s.accept_invalid_certs());
            // Nothing is verified, so custom roots are irrelevant.
            assert!(s.root_certs().is_empty());
            assert!(s.client_identity().is_some());
        }

        let ca = ssl_opts(TlsMode::VerifyCa, Some(&material(TlsMode::VerifyCa)), None).unwrap();
        assert!(!ca.accept_invalid_certs());
        assert!(ca.skip_domain_validation());
        assert_eq!(ca.root_certs().len(), 1);
        assert!(ca.disable_built_in_roots());
        assert_eq!(ca.tls_hostname_override(), Some(VERIFY_CA_NAME));
        let ca_tunnel = ssl_opts(TlsMode::VerifyCa, None, Some("db.internal")).unwrap();
        assert_eq!(ca_tunnel.tls_hostname_override(), Some(VERIFY_CA_NAME));

        let full = ssl_opts(TlsMode::VerifyFull, None, Some("db.internal")).unwrap();
        assert!(!full.accept_invalid_certs());
        assert!(!full.skip_domain_validation());
        assert!(!full.disable_built_in_roots(), "no custom roots → web PKI");
        assert_eq!(full.tls_hostname_override(), Some("db.internal"));
    }

    #[test]
    fn opts_always_found_rows_and_no_socket_preference() {
        let p = params(Endpoint::Tcp {
            host: "db.internal".into(),
            port: 3307,
        });
        let o: Opts = build_opts(&p, None).unwrap().into();
        assert!(o.client_found_rows());
        assert!(!o.prefer_socket());
        assert_eq!(o.ip_or_hostname(), "db.internal");
        assert_eq!(o.tcp_port(), 3307);
        assert_eq!(o.user(), Some("app"));
        assert_eq!(o.pass(), Some("s3cret"));
        assert_eq!(o.db_name(), Some("shop"));
        assert_eq!(o.tcp_keepalive(), Some(Duration::from_secs(30)));
        assert_eq!(o.init(), ["SET NAMES utf8mb4".to_owned()]);
        assert!(o.ssl_opts().is_none());
    }

    #[test]
    fn tcp_override_dials_tunnel_but_checks_configured_host() {
        let mut p = params(Endpoint::Tcp {
            host: "db.internal".into(),
            port: 3306,
        });
        p.tcp_override = Some("127.0.0.1:40123".parse().unwrap());
        let name = configured_host(&p.config.endpoint);
        let ssl = ssl_opts(TlsMode::VerifyFull, None, name.as_deref());
        let o: Opts = build_opts(&p, ssl).unwrap().into();
        assert_eq!(o.ip_or_hostname(), "127.0.0.1");
        assert_eq!(o.tcp_port(), 40123);
        assert_eq!(
            o.ssl_opts().unwrap().tls_hostname_override(),
            Some("db.internal")
        );
    }

    #[test]
    fn uri_endpoint_is_parsed_and_profile_values_win() {
        let mut p = params(Endpoint::Uri {
            uri: "mysql://other@db.example:3310/legacy".into(),
        });
        p.config.default_database = None;
        let o: Opts = build_opts(&p, None).unwrap().into();
        assert_eq!(o.ip_or_hostname(), "db.example");
        assert_eq!(o.tcp_port(), 3310);
        assert_eq!(o.user(), Some("app"));
        assert_eq!(o.db_name(), Some("legacy"));
        assert_eq!(
            configured_host(&p.config.endpoint).as_deref(),
            Some("db.example")
        );
    }

    #[test]
    fn socket_endpoints_connect_without_tls() {
        let mut p = params(Endpoint::Uri {
            uri: "mysql://app@localhost/shop?socket=%2Ftmp%2Fmysql.sock".into(),
        });
        p.config.tls.mode = TlsMode::Prefer;
        assert!(effective_ssl_opts(&p, None).is_none());
        p.config.endpoint = Endpoint::UnixSocket {
            path: "/tmp/mysql.sock".into(),
        };
        assert!(effective_ssl_opts(&p, None).is_none());
        // Over TCP, Prefer does try TLS.
        p.config.endpoint = Endpoint::Tcp {
            host: "db".into(),
            port: 3306,
        };
        assert!(effective_ssl_opts(&p, None).is_some());
    }

    #[tokio::test]
    async fn connect_rejects_required_tls_on_socket() {
        let mut p = params(Endpoint::Uri {
            uri: "mysql://app@localhost/shop?socket=%2Ftmp%2Fnc-none.sock".into(),
        });
        p.config.tls.mode = TlsMode::VerifyFull;
        let e = MySqlConnection::connect(p).await.unwrap_err();
        assert_eq!(e.code, codes::CONFIG_TLS_UNSUPPORTED_ON_SOCKET);
    }

    #[test]
    fn auth_none_sends_no_password() {
        let mut p = params(Endpoint::Tcp {
            host: "h".into(),
            port: 1,
        });
        p.config.auth.method = AuthMethod::None;
        let o: Opts = build_opts(&p, None).unwrap().into();
        assert_eq!(o.pass(), None);
    }

    #[test]
    fn server_errors_map_to_codes_with_original_message() {
        let err = |code: u16, msg: &str| {
            mysql_async::Error::Server(mysql_async::ServerError {
                code,
                message: msg.into(),
                state: "28000".into(),
            })
        };
        let e = connect_error(&err(1045, "Access denied for user 'app'@'x'"));
        assert_eq!(e.code, codes::DB_AUTH_FAILED);
        assert_eq!(
            e.detail.as_deref(),
            Some("Access denied for user 'app'@'x'")
        );
        assert_eq!(e.params["server_code"], "1045");
        assert_eq!(
            connect_error(&err(1049, "Unknown database")).code,
            codes::DB_UNKNOWN_DATABASE
        );
        assert_eq!(
            connect_error(&err(1040, "Too many connections")).code,
            codes::DB_CONNECT_FAILED
        );
        let io = mysql_async::Error::Io(IoError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "refused",
        )));
        assert_eq!(connect_error(&io).code, codes::DB_CONNECT_FAILED);
        let tls = mysql_async::Error::Io(IoError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
        )));
        assert_eq!(connect_error(&tls).code, codes::TLS_HANDSHAKE_FAILED);
        let no_tls = mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer);
        let e = connect_error(&no_tls);
        assert!(is_server_without_tls(&e));
    }

    #[test]
    fn server_info_detects_mariadb() {
        assert_eq!(server_info("8.0.36").product, "MySQL");
        assert_eq!(server_info("10.11.6-MariaDB-1:10.11.6").product, "MariaDB");
    }

    #[tokio::test]
    async fn connect_timeout_maps_to_db_timeout() {
        // A listener that never answers the MySQL handshake.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut p = params(Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port: addr.port(),
        });
        p.config.tls.mode = TlsMode::Disable;
        p.config.timeouts.connect_secs = 1;
        let e = MySqlConnection::connect(p).await.unwrap_err();
        assert_eq!(e.code, codes::DB_TIMEOUT, "{e:?}");
        drop(listener);
    }

    #[tokio::test]
    async fn connection_refused_maps_to_connect_failed() {
        let addr = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let mut p = params(Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port: addr.port(),
        });
        p.config.tls.mode = TlsMode::Disable;
        let e = MySqlConnection::connect(p).await.unwrap_err();
        assert_eq!(e.code, codes::DB_CONNECT_FAILED, "{e:?}");
        assert!(!format!("{e:?}").contains("s3cret"));
    }
}
