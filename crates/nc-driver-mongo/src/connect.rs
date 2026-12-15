//! Connection setup and [`MongoConnection`].
//!
//! * **Endpoint**: a URI goes through `ClientOptions::parse` (the SRV/TXT
//!   lookup of `mongodb+srv://` happens there, with the driver's own
//!   resolver); a host and port becomes one `ServerAddress::Tcp`, resolved by
//!   the OS when dialled.
//! * **SSH tunnel** (`tcp_override`): the only host is the tunnel's local
//!   address, with `directConnection=true` and no replica set name. A
//!   replica-set member reached this way still reports its set name; the
//!   driver just does not go looking for the other members (which it would
//!   dial at the addresses they advertise, out of the tunnel's reach).
//! * **Credential**: the form's user name (else the URI's, which the driver
//!   percent-decodes), the stored password (`db_password`; the stored URI has
//!   none) and `authSource` (the option, else the URI's, else the driver's
//!   default).
//! * **TLS** comes from the connection's TLS mode, never from the URI's TLS
//!   options. A URI that asks for TLS (`tls=true`, or `mongodb+srv://`
//!   unless it says `tls=false`) makes `Disable` and `Prefer` a `Require`.
//!   CA roots reach the driver as a temporary file (public certificates
//!   only), kept for the connection's lifetime.
//! * **Checks**: `ping` on `admin` (which authenticates), `buildInfo` for the
//!   version, `hello` for the replica set name.

use std::fmt;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bson::{Document, doc};
use mongodb::Client;
use mongodb::error::{Error, ErrorKind};
use mongodb::event::EventHandler;
use mongodb::event::sdam::SdamEvent;
use mongodb::options::{ClientOptions, ServerAddress, Tls, TlsOptions};
use nc_core::document::DocumentConnection;
use nc_core::{
    AuthMethod, ConnectParams, Connection, NcError, NcResult, ServerInfo, TlsMaterial, TlsMode,
    codes,
};
use secrecy::{ExposeSecret, SecretString};
use tempfile::NamedTempFile;

use crate::errors::{is_tls_error, map_err};
use crate::read::Running;
use crate::{Resolved, Target};

/// The longest a `Prefer` connection waits for a TLS server before it tries
/// plaintext. MongoDB has no opportunistic TLS: the TLS attempt against a
/// plaintext server fails only when server selection gives up, so this keeps
/// such a server from costing two full connect timeouts.
const PREFER_TLS_WAIT: Duration = Duration::from_secs(5);
/// The name the server logs for this client.
const APP_NAME: &str = "Navichicken";

fn closed_error() -> NcError {
    NcError::new(codes::DB_CONNECT_FAILED).with_param("reason", "closed")
}

/// A connection to a MongoDB deployment.
pub struct MongoConnection {
    client: Client,
    read_only: bool,
    server_info: ServerInfo,
    warnings: Vec<NcError>,
    closed: AtomicBool,
    /// The tagged `find` / `aggregate` operations running now.
    running: Running,
    /// The CA roots file the driver reads; deleted when the connection goes.
    _ca_file: Option<NamedTempFile>,
}

impl fmt::Debug for MongoConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MongoConnection")
            .field("read_only", &self.read_only)
            .field("server_info", &self.server_info)
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl MongoConnection {
    /// Opens a connection and checks it (`ping` on `admin`, `buildInfo`,
    /// `hello`). A `Prefer` connection whose TLS attempt fails reconnects in
    /// plaintext with a `tls.prefer_plaintext_fallback` warning (see
    /// [`Connection::warnings`]). No error carries the password.
    pub async fn connect(params: ConnectParams) -> NcResult<Self> {
        // The driver builds its own rustls settings; a second provider
        // installed later would make other drivers' TLS setup panic.
        nc_core::tls::ensure_crypto_provider();
        let password = match params.config.auth.method {
            AuthMethod::Password => params.secrets.db_password.clone(),
            AuthMethod::None => None,
        };
        Self::connect_inner(&params, password.as_ref())
            .await
            .map_err(|e| scrub(e, password.as_ref()))
    }

    async fn connect_inner(
        params: &ConnectParams,
        password: Option<&SecretString>,
    ) -> NcResult<Self> {
        let cfg = &params.config;
        let via_ssh = cfg.ssh.is_some() || params.tcp_override.is_some();
        let resolved = crate::resolve(cfg, via_ssh)?;
        let connect_timeout = Duration::from_secs(u64::from(cfg.timeouts.connect_secs.max(1)));
        let mut options = base_options(&resolved, connect_timeout).await?;
        let uri_requires_tls = matches!(options.tls, Some(Tls::Enabled(_)));
        apply_settings(&mut options, params, &resolved, password, connect_timeout);

        let tls_mode = match cfg.tls.mode {
            TlsMode::Disable | TlsMode::Prefer if uri_requires_tls => TlsMode::Require,
            mode => mode,
        };
        let mut warnings = Vec::new();
        let mut ca_file = None;
        let (client, checked) = match tls_mode {
            TlsMode::Disable => {
                options.tls = Some(Tls::Disabled);
                open(options).await?
            }
            TlsMode::Require => {
                options.tls = Some(insecure_tls());
                open(options).await?
            }
            TlsMode::VerifyFull => {
                let mut tls = TlsOptions::default();
                if let Some(file) = ca_roots_file(params.tls.as_ref())? {
                    tls.ca_file_path = Some(file.path().to_owned());
                    ca_file = Some(file);
                }
                options.tls = Some(Tls::Enabled(tls));
                open(options).await?
            }
            TlsMode::Prefer => {
                let mut first = options.clone();
                first.tls = Some(insecure_tls());
                first.server_selection_timeout = Some(connect_timeout.min(PREFER_TLS_WAIT));
                match open(first).await {
                    Err(e) if is_no_tls_sign(&e) => {
                        warnings.push(
                            NcError::new(codes::TLS_PREFER_PLAINTEXT_FALLBACK)
                                .with_detail(e.detail.unwrap_or_default()),
                        );
                        options.tls = Some(Tls::Disabled);
                        open(options).await?
                    }
                    res => res?,
                }
            }
            // Refused by `resolve`; kept as an error rather than a panic.
            TlsMode::VerifyCa => {
                return Err(
                    NcError::new(codes::CONFIG_TLS_MODE_UNSUPPORTED).with_param("reason", "driver")
                );
            }
        };
        Ok(Self {
            client,
            read_only: cfg.read_only,
            server_info: checked,
            warnings,
            closed: AtomicBool::new(false),
            running: Running::default(),
            _ca_file: ca_file,
        })
    }

    /// Whether the connection was configured read-only (enforced by the
    /// document operations).
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// The driver's client, for the document operations.
    pub(crate) fn client(&self) -> NcResult<&Client> {
        if self.closed.load(Ordering::Acquire) {
            return Err(closed_error());
        }
        Ok(&self.client)
    }

    /// A handle on the client for work that outlives a borrow of the
    /// connection (a canceller); `None` once the connection is closed.
    pub(crate) fn client_handle(&self) -> Option<Client> {
        self.client().ok().cloned()
    }

    /// The registry of running tagged operations.
    pub(crate) fn running(&self) -> &Running {
        &self.running
    }
}

/// The driver's options from the endpoint alone: parsed from the URI (with
/// the SRV/TXT lookup of `mongodb+srv://`), or one TCP host.
async fn base_options(resolved: &Resolved, timeout: Duration) -> NcResult<ClientOptions> {
    match &resolved.target {
        Target::Tcp { host, port } => Ok(ClientOptions::builder()
            .hosts(vec![ServerAddress::Tcp {
                host: host.clone(),
                port: Some(*port),
            }])
            .build()),
        Target::Uri { uri, srv } => {
            let parsed = tokio::time::timeout(timeout, ClientOptions::parse(uri.as_str()))
                .await
                .map_err(|_| {
                    // Only the SRV/TXT lookup does I/O while parsing.
                    NcError::new(codes::MONGO_SRV_LOOKUP_FAILED)
                        .with_param("secs", timeout.as_secs())
                        .with_detail("the DNS lookup timed out")
                })?;
            parsed.map_err(|e| match e.kind.as_ref() {
                ErrorKind::DnsResolve { .. } => map_err(&e),
                ErrorKind::InvalidArgument { message, .. } => {
                    NcError::new(codes::CONFIG_INVALID_URI).with_detail(message.clone())
                }
                // A resolver failure of a `+srv` URI that the driver does
                // not report as `DnsResolve` (an I/O error, for example).
                _ if *srv => {
                    NcError::new(codes::MONGO_SRV_LOOKUP_FAILED).with_detail(e.kind.to_string())
                }
                _ => map_err(&e),
            })
        }
    }
}

/// Applies the options, the tunnel, the credential and the timeouts.
fn apply_settings(
    options: &mut ClientOptions,
    params: &ConnectParams,
    resolved: &Resolved,
    password: Option<&SecretString>,
    connect_timeout: Duration,
) {
    let opts = &resolved.options;
    if let Some(set) = &opts.replica_set {
        options.repl_set_name = Some(set.clone());
    }
    if let Some(direct) = opts.direct_connection {
        options.direct_connection = Some(direct);
    }
    if let Some(addr) = params.tcp_override {
        options.hosts = vec![ServerAddress::from(addr)];
        options.direct_connection = Some(true);
        options.repl_set_name = None;
    }

    let uri_credential = options.credential.take();
    let username = params
        .config
        .auth
        .username
        .clone()
        .filter(|u| !u.is_empty())
        .or_else(|| uri_credential.as_ref().and_then(|c| c.username.clone()));
    if username.is_some() || password.is_some() {
        // Keeps the URI's mechanism and source unless the form says otherwise.
        let mut credential = uri_credential.unwrap_or_default();
        credential.username = username;
        credential.password = password.map(|p| p.expose_secret().to_owned());
        if let Some(source) = &opts.auth_source {
            credential.source = Some(source.clone());
        }
        options.credential = Some(credential);
    }

    options.connect_timeout = Some(connect_timeout);
    options.server_selection_timeout = Some(connect_timeout);
    options.app_name = Some(APP_NAME.to_owned());
}

/// TLS without any certificate check (`Require`, and `Prefer`'s attempt).
fn insecure_tls() -> Tls {
    let mut tls = TlsOptions::default();
    tls.allow_invalid_certificates = Some(true);
    Tls::Enabled(tls)
}

/// The profile's CA roots in a temporary file for the driver, or `None` to
/// use the public web PKI roots.
fn ca_roots_file(material: Option<&TlsMaterial>) -> NcResult<Option<NamedTempFile>> {
    let Some(m) = material.filter(|m| !m.roots_pem.is_empty()) else {
        return Ok(None);
    };
    let write = || -> std::io::Result<NamedTempFile> {
        let mut file = NamedTempFile::new()?;
        for pem in &m.roots_pem {
            file.write_all(pem)?;
            file.write_all(b"\n")?;
        }
        file.flush()?;
        Ok(file)
    };
    write().map(Some).map_err(|e| {
        NcError::new(codes::TLS_INVALID_MATERIAL)
            .with_param("what", "ca")
            .with_detail(e.to_string())
    })
}

/// Whether a failed `Prefer` TLS attempt means "try plaintext": the
/// handshake failed, or no server answered in time. An authentication or
/// server error came over TLS, so it stands.
fn is_no_tls_sign(e: &NcError) -> bool {
    [
        codes::TLS_HANDSHAKE_FAILED,
        codes::DB_CONNECT_FAILED,
        codes::DB_TIMEOUT,
    ]
    .contains(&e.code.as_str())
}

/// Creates a client and checks it; shuts the client down when a check fails.
async fn open(mut options: ClientOptions) -> NcResult<(Client, ServerInfo)> {
    // The monitor's last failure: the reason behind a server selection
    // timeout (a TLS handshake that failed, for example).
    let heartbeat: Arc<StdMutex<Option<Error>>> = Arc::default();
    let slot = Arc::clone(&heartbeat);
    options.sdam_event_handler = Some(EventHandler::callback(move |ev: SdamEvent| {
        if let SdamEvent::ServerHeartbeatFailed(failed) = ev {
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(failed.failure);
        }
    }));
    // Server selection gives up after its own timeout; this bounds a server
    // that accepts the connection and then never answers.
    let limit = options.server_selection_timeout.unwrap_or(PREFER_TLS_WAIT)
        + options.connect_timeout.unwrap_or(PREFER_TLS_WAIT);
    let client = Client::with_options(options).map_err(|e| map_err(&e))?;
    let checked = match tokio::time::timeout(limit, check(&client)).await {
        Ok(Ok(info)) => return Ok((client, info)),
        Ok(Err(e)) => {
            let last = heartbeat
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            setup_error(&e, last.as_ref())
        }
        Err(_) => NcError::new(codes::DB_TIMEOUT).with_param("secs", limit.as_secs()),
    };
    client.shutdown().immediate(true).await;
    Err(checked)
}

/// `ping` on `admin` (authenticates), then `buildInfo` and `hello`.
async fn check(client: &Client) -> Result<ServerInfo, Error> {
    let admin = client.database("admin");
    admin.run_command(doc! { "ping": 1 }).await?;
    let build = admin.run_command(doc! { "buildInfo": 1 }).await?;
    let hello = admin.run_command(doc! { "hello": 1 }).await?;
    Ok(server_info(&build, &hello))
}

/// `MongoDB` and the `buildInfo` version, with the replica set name when the
/// server is a member of one (`7.0.14 (rs: rs0)`).
fn server_info(build: &Document, hello: &Document) -> ServerInfo {
    let version = build.get_str("version").unwrap_or("unknown");
    ServerInfo {
        product: "MongoDB".into(),
        version: match hello.get_str("setName") {
            Ok(set) => format!("{version} (rs: {set})"),
            Err(_) => version.to_owned(),
        },
    }
}

/// An error while connecting: a server selection timeout caused by a failed
/// TLS handshake is `tls.handshake_failed` (detail: the handshake error);
/// a connection lost during setup is a failed connect.
fn setup_error(e: &Error, last_heartbeat: Option<&Error>) -> NcError {
    if matches!(e.kind.as_ref(), ErrorKind::ServerSelection { .. })
        && let Some(hb) = last_heartbeat.filter(|hb| is_tls_error(hb))
    {
        return NcError::new(codes::TLS_HANDSHAKE_FAILED).with_detail(hb.kind.to_string());
    }
    let mut mapped = map_err(e);
    if mapped.code == codes::SESSION_CONNECTION_LOST {
        mapped.code = codes::DB_CONNECT_FAILED.to_owned();
    }
    mapped
}

/// Masks `secret` wherever it appears in `e` (detail and params).
fn scrub(mut e: NcError, secret: Option<&SecretString>) -> NcError {
    let Some(secret) = secret
        .map(ExposeSecret::expose_secret)
        .filter(|s| !s.is_empty())
    else {
        return e;
    };
    if let Some(detail) = &mut e.detail {
        *detail = detail.replace(secret, "***");
    }
    for value in e.params.values_mut() {
        *value = value.replace(secret, "***");
    }
    e
}

#[async_trait]
impl Connection for MongoConnection {
    async fn ping(&self) -> NcResult<Duration> {
        let client = self.client()?;
        let start = Instant::now();
        client
            .database("admin")
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(|e| map_err(&e))?;
        Ok(start.elapsed())
    }

    async fn server_info(&self) -> NcResult<ServerInfo> {
        self.client()?;
        Ok(self.server_info.clone())
    }

    async fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.client.clone().shutdown().immediate(true).await;
        }
    }

    fn warnings(&self) -> Vec<NcError> {
        self.warnings.clone()
    }

    fn as_document(&self) -> Option<&dyn DocumentConnection> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_info_standalone_and_replica_set() {
        let build = doc! { "version": "7.0.14", "ok": 1 };
        let info = server_info(&build, &doc! { "isWritablePrimary": true });
        assert_eq!(info.product, "MongoDB");
        assert_eq!(info.version, "7.0.14");
        let info = server_info(&build, &doc! { "setName": "rs0" });
        assert_eq!(info.version, "7.0.14 (rs: rs0)");
    }

    #[test]
    fn scrub_masks_the_password() {
        let secret = SecretString::from("hunter2".to_owned());
        let e = NcError::new(codes::DB_AUTH_FAILED)
            .with_param("user", "u:hunter2")
            .with_detail("bad password hunter2");
        let e = scrub(e, Some(&secret));
        assert_eq!(e.detail.as_deref(), Some("bad password ***"));
        assert_eq!(e.params["user"], "u:***");
        assert!(!format!("{e:?}").contains("hunter2"));
    }

    #[test]
    fn ca_roots_file_holds_every_root() {
        assert!(ca_roots_file(None).unwrap().is_none());
        let m = TlsMaterial {
            mode: TlsMode::VerifyFull,
            roots_pem: vec![b"-----A-----".to_vec(), b"-----B-----".to_vec()],
            client_cert_pem: None,
            client_key_pem: None,
        };
        let file = ca_roots_file(Some(&m)).unwrap().expect("a file");
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert_eq!(text, "-----A-----\n-----B-----\n");
    }

    #[test]
    fn prefer_falls_back_only_on_connect_failures() {
        for code in [
            codes::TLS_HANDSHAKE_FAILED,
            codes::DB_CONNECT_FAILED,
            codes::DB_TIMEOUT,
        ] {
            assert!(is_no_tls_sign(&NcError::new(code)), "{code}");
        }
        assert!(!is_no_tls_sign(&NcError::new(codes::DB_AUTH_FAILED)));
        assert!(!is_no_tls_sign(&NcError::new(codes::DB_SERVER_ERROR)));
    }
}
