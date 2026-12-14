//! MongoDB driver for Navichicken, on top of the official `mongodb` 3.x crate
//! (rustls, BSON 2).
//!
//! * [`driver`]: the registered [`Driver`].
//! * [`MongoConnection`]: one client (a standalone server, a replica set, a
//!   sharded cluster or, through an SSH tunnel, one node with
//!   `directConnection=true`), and its
//!   [`DocumentConnection`](nc_core::document::DocumentConnection) API.
//! * [`MongoOptions`]: the connection's `options` (`authSource`,
//!   `replicaSet`, `directConnection`).
//! * [`guard`]: detects `$out`/`$merge` write stages in aggregation pipelines.
//! * [`shell_json`]: the shell-JSON users type into the filter, projection,
//!   sort, pipeline and document editors (Extended JSON v2 plus the mongosh
//!   constructors), parsed to BSON and formatted back without loss.

mod connect;
mod errors;
pub mod guard;
mod read;
pub mod shell_json;
mod write;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use nc_core::{
    Capabilities, ConnectParams, Connection, ConnectionConfig, DataSourceKind, Driver, DriverInfo,
    Endpoint, NcError, NcResult, Paradigm, TlsMode, codes,
};

pub use connect::MongoConnection;
pub use guard::{classify_pipeline, pipeline_write_stage};

/// Port of a MongoDB server unless the configuration says otherwise.
pub const DEFAULT_PORT: u16 = 27017;

/// The MongoDB driver.
pub fn driver() -> Arc<dyn Driver> {
    Arc::new(MongoDriver {
        info: DriverInfo {
            kind: DataSourceKind::Mongo,
            display_name: "MongoDB",
            default_port: DEFAULT_PORT,
            paradigm: Paradigm::Document,
            capabilities: Capabilities::QUERY
                | Capabilities::BROWSE
                | Capabilities::EDIT_DATA
                | Capabilities::CANCEL_QUERY,
        },
    })
}

struct MongoDriver {
    info: DriverInfo,
}

#[async_trait]
impl Driver for MongoDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn validate(&self, cfg: &ConnectionConfig) -> NcResult<()> {
        validate_config(cfg)
    }

    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>> {
        Ok(Box::new(MongoConnection::connect(params).await?))
    }
}

/// The `options` of a MongoDB connection. Each one, when set, wins over the
/// same parameter in a URI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MongoOptions {
    /// `authSource`: the database the user is defined in.
    pub auth_source: Option<String>,
    /// `replicaSet`: the replica set name the servers must report.
    pub replica_set: Option<String>,
    /// `directConnection`: `true` talks to the one configured node only (no
    /// discovery of the other members); `false` forces discovery.
    pub direct_connection: Option<bool>,
}

impl MongoOptions {
    /// Reads `options`. An unknown key or a malformed value fails with
    /// `config.invalid_option` (`params.key`, `params.value`).
    pub fn parse(options: &BTreeMap<String, String>) -> NcResult<Self> {
        let mut out = Self::default();
        for (key, value) in options {
            let bad = || invalid_option(key, value);
            match key.as_str() {
                "authSource" | "replicaSet" if value.trim().is_empty() => return Err(bad()),
                "authSource" => out.auth_source = Some(value.clone()),
                "replicaSet" => out.replica_set = Some(value.clone()),
                "directConnection" => {
                    out.direct_connection = Some(match value.as_str() {
                        "true" => true,
                        "false" => false,
                        _ => return Err(bad()),
                    });
                }
                _ => return Err(bad()),
            }
        }
        Ok(out)
    }
}

fn invalid_option(key: &str, value: &str) -> NcError {
    NcError::new(codes::CONFIG_INVALID_OPTION)
        .with_param("key", key)
        .with_param("value", value)
}

/// Where a connection goes, read from its endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// One server, dialled through the OS resolver.
    Tcp { host: String, port: u16 },
    /// A `mongodb://` or `mongodb+srv://` URI without password (rebuilt from
    /// its parts, so the scheme is lower case).
    Uri { uri: String, srv: bool },
}

/// A configuration read into what a connection needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub target: Target,
    pub options: MongoOptions,
}

/// Reads and checks a configuration. `via_ssh` is true when the connection
/// goes through an SSH tunnel (configured, or a `tcp_override` given).
pub(crate) fn resolve(cfg: &ConnectionConfig, via_ssh: bool) -> NcResult<Resolved> {
    let options = MongoOptions::parse(&cfg.options)?;
    let mut uri_direct = None;
    let (target, hosts) = match &cfg.endpoint {
        Endpoint::Tcp { host, port } => {
            if host.trim().is_empty() || *port == 0 {
                return Err(NcError::new(codes::CONFIG_MISSING_HOST));
            }
            let target = Target::Tcp {
                host: host.clone(),
                port: *port,
            };
            (target, 1)
        }
        Endpoint::UnixSocket { .. } => {
            return Err(NcError::new(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED));
        }
        Endpoint::Uri { uri } => {
            // Takes the URI apart without any DNS lookup (the SRV/TXT lookup
            // happens at connect). Error details never quote the URI.
            let parts = nc_core::split_mongo_uri(uri)?;
            // The mongodb crate reads a host ending in `.sock` as a Unix
            // domain socket.
            if parts.hosts.iter().any(|h| h.ends_with(".sock")) {
                return Err(NcError::new(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED));
            }
            for (name, value) in &parts.query {
                let key = name.to_ascii_lowercase();
                // The driver would read the client certificate's key from a
                // plain file (spec §2).
                if key == "tlscertificatekeyfile" {
                    return Err(NcError::new(codes::CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED));
                }
                // A SOCKS5 proxy would bypass the app's SSH and TLS settings
                // (its password is refused by `split_mongo_uri`).
                if matches!(key.as_str(), "proxyhost" | "proxyport" | "proxyusername") {
                    return Err(invalid_option(name, value));
                }
                if key == "directconnection" {
                    uri_direct = Some(value.eq_ignore_ascii_case("true"));
                }
            }
            let hosts = parts.hosts.len();
            let target = Target::Uri {
                uri: parts.to_uri(),
                srv: parts.srv,
            };
            (target, hosts)
        }
    };
    let srv = matches!(target, Target::Uri { srv: true, .. });
    if cfg.tls.client_cert_path.is_some() {
        return Err(NcError::new(codes::CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED));
    }
    // The rustls build of the mongodb crate checks the chain and the host
    // name together, or nothing.
    if cfg.tls.mode == TlsMode::VerifyCa {
        return Err(NcError::new(codes::CONFIG_TLS_MODE_UNSUPPORTED).with_param("reason", "driver"));
    }
    let direct = options.direct_connection.or(uri_direct);
    // The SSH rules come first: through a tunnel, an SRV name or a host list
    // is `config.ssh_needs_tcp` whatever `directConnection` says.
    if via_ssh {
        // A tunnel forwards one port of one host.
        if srv || hosts > 1 {
            return Err(NcError::new(codes::CONFIG_SSH_NEEDS_TCP));
        }
        // Through the tunnel the driver dials 127.0.0.1, which the server
        // certificate cannot name.
        if cfg.tls.mode == TlsMode::VerifyFull {
            return Err(
                NcError::new(codes::CONFIG_TLS_MODE_UNSUPPORTED).with_param("reason", "via_ssh")
            );
        }
        // Discovered members would be dialled at the addresses they
        // advertise, which the tunnel does not forward.
        if direct != Some(true) {
            return Err(NcError::new(
                codes::CONFIG_MONGO_SSH_NEEDS_DIRECT_CONNECTION,
            ));
        }
    }
    if direct == Some(true) && (srv || hosts > 1) {
        return Err(invalid_option("directConnection", "true"));
    }
    Ok(Resolved { target, options })
}

/// Checks a MongoDB configuration before it is saved or used: options
/// (`config.invalid_option`), endpoint (`config.missing_host`,
/// `config.invalid_uri`, `config.unix_socket_unsupported`), TLS
/// (`config.mongo_client_cert_unsupported`, `config.tls_mode_unsupported`)
/// and the SSH rules (`config.ssh_needs_tcp`,
/// `config.mongo_ssh_needs_direct_connection`).
pub(crate) fn validate_config(cfg: &ConnectionConfig) -> NcResult<()> {
    resolve(cfg, cfg.ssh.is_some()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{
        AuthConfig, AuthMethod, ConnectionId, Environment, SshAuth, SshConfig, Timeouts, TlsConfig,
    };

    fn cfg(endpoint: Endpoint) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "t".into(),
            kind: DataSourceKind::Mongo,
            group_id: None,
            environment: Environment::Dev,
            read_only: false,
            endpoint,
            auth: AuthConfig {
                username: None,
                method: AuthMethod::None,
            },
            default_database: None,
            tls: TlsConfig::default(),
            ssh: None,
            timeouts: Timeouts::default(),
            options: BTreeMap::new(),
        }
    }

    fn tcp() -> Endpoint {
        Endpoint::Tcp {
            host: "docs".into(),
            port: 27017,
        }
    }

    fn uri(u: &str) -> Endpoint {
        Endpoint::Uri { uri: u.into() }
    }

    fn with_options(mut c: ConnectionConfig, opts: &[(&str, &str)]) -> ConnectionConfig {
        for (k, v) in opts {
            c.options.insert((*k).to_owned(), (*v).to_owned());
        }
        c
    }

    fn with_ssh(mut c: ConnectionConfig) -> ConnectionConfig {
        c.ssh = Some(SshConfig {
            host: "bastion".into(),
            port: 22,
            username: "me".into(),
            auth: SshAuth::Agent,
            keepalive_secs: 30,
        });
        c
    }

    fn direct(c: ConnectionConfig) -> ConnectionConfig {
        with_options(c, &[("directConnection", "true")])
    }

    fn code(c: &ConnectionConfig) -> Option<String> {
        driver().validate(c).err().map(|e| e.code)
    }

    #[test]
    fn driver_info() {
        let d = driver();
        let info = d.info();
        assert_eq!(info.kind, DataSourceKind::Mongo);
        assert_eq!(info.display_name, "MongoDB");
        assert_eq!(info.default_port, 27017);
        assert_eq!(info.paradigm, Paradigm::Document);
        assert_eq!(
            info.capabilities,
            Capabilities::QUERY
                | Capabilities::BROWSE
                | Capabilities::EDIT_DATA
                | Capabilities::CANCEL_QUERY
        );
    }

    #[test]
    fn options_parse_defaults_and_values() {
        assert_eq!(
            MongoOptions::parse(&BTreeMap::new()).unwrap(),
            MongoOptions::default()
        );
        let c = with_options(
            cfg(tcp()),
            &[
                ("authSource", "admin"),
                ("replicaSet", "rs0"),
                ("directConnection", "false"),
            ],
        );
        assert_eq!(
            MongoOptions::parse(&c.options).unwrap(),
            MongoOptions {
                auth_source: Some("admin".into()),
                replica_set: Some("rs0".into()),
                direct_connection: Some(false),
            }
        );
    }

    #[test]
    fn validate_accepts_plain_configs() {
        assert_eq!(code(&cfg(tcp())), None);
        for u in [
            "mongodb://docs",
            "mongodb://u@h1:27017,h2:27018/db?replicaSet=rs0&authSource=admin",
            "mongodb+srv://u@cluster0.example.net/",
            "mongodb://[::1]:27017/?directConnection=true",
        ] {
            assert_eq!(code(&cfg(uri(u))), None, "{u}");
        }
        // Through SSH: one host, directConnection (as an option or in the
        // URI), any TLS mode but VerifyCa / VerifyFull.
        for mode in [TlsMode::Disable, TlsMode::Prefer, TlsMode::Require] {
            let mut c = direct(with_ssh(cfg(tcp())));
            c.tls.mode = mode;
            assert_eq!(code(&c), None, "{mode:?}");
        }
        let c = with_ssh(cfg(uri("mongodb://docs:27018/?directConnection=true")));
        assert_eq!(code(&c), None);
    }

    #[test]
    fn validate_rejects_client_cert() {
        let mut c = cfg(tcp());
        c.tls.mode = TlsMode::Require;
        c.tls.client_cert_path = Some("/certs/client.pem".into());
        assert_eq!(
            code(&c).as_deref(),
            Some(codes::CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED)
        );
        // The same file named in the URI.
        let c = cfg(uri(
            "mongodb://docs/?tls=true&tlsCertificateKeyFile=%2Fc.pem",
        ));
        assert_eq!(
            code(&c).as_deref(),
            Some(codes::CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED)
        );
    }

    #[test]
    fn validate_rejects_proxy_options() {
        for (u, key) in [
            ("mongodb://docs/?proxyHost=p.example", "proxyHost"),
            ("mongodb://a,b/?PROXYPORT=1080", "PROXYPORT"),
            (
                "mongodb+srv://c.example/?proxyUsername=bob",
                "proxyUsername",
            ),
        ] {
            let err = driver().validate(&cfg(uri(u))).expect_err(u);
            assert_eq!(err.code, codes::CONFIG_INVALID_OPTION, "{u}");
            assert_eq!(err.params["key"], key, "{u}");
        }
        let err = driver()
            .validate(&cfg(uri("mongodb://docs/?proxyPassword=x")))
            .expect_err("proxyPassword");
        assert_eq!(err.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
    }

    #[test]
    fn validate_rejects_verify_ca() {
        let mut c = cfg(tcp());
        c.tls.mode = TlsMode::VerifyCa;
        let err = driver().validate(&c).expect_err("VerifyCa");
        assert_eq!(err.code, codes::CONFIG_TLS_MODE_UNSUPPORTED);
        assert_eq!(err.params["reason"], "driver");
        for mode in [
            TlsMode::Disable,
            TlsMode::Prefer,
            TlsMode::Require,
            TlsMode::VerifyFull,
        ] {
            c.tls.mode = mode;
            assert_eq!(code(&c), None, "{mode:?}");
        }
    }

    #[test]
    fn validate_rejects_ssh_verify_full() {
        let mut c = direct(with_ssh(cfg(tcp())));
        c.tls.mode = TlsMode::VerifyFull;
        let err = driver().validate(&c).expect_err("VerifyFull via SSH");
        assert_eq!(err.code, codes::CONFIG_TLS_MODE_UNSUPPORTED);
        assert_eq!(err.params["reason"], "via_ssh");
    }

    #[test]
    fn validate_rejects_ssh_srv_and_multi_host() {
        for u in [
            "mongodb+srv://cluster0.example.net/",
            "mongodb://h1:27017,h2:27017/?replicaSet=rs0",
        ] {
            let c = with_ssh(cfg(uri(u)));
            assert_eq!(
                code(&c).as_deref(),
                Some(codes::CONFIG_SSH_NEEDS_TCP),
                "{u}"
            );
        }
    }

    #[test]
    fn validate_rejects_ssh_srv_and_multi_host_with_direct_connection() {
        // The form sets directConnection=true whenever SSH is on: the SSH
        // rule still decides, as an option or in the URI.
        for u in [
            "mongodb+srv://cluster0.example.net/",
            "mongodb://h1:27017,h2:27017/?replicaSet=rs0",
        ] {
            let c = direct(with_ssh(cfg(uri(u))));
            assert_eq!(
                code(&c).as_deref(),
                Some(codes::CONFIG_SSH_NEEDS_TCP),
                "{u}"
            );
        }
        let c = with_ssh(cfg(uri("mongodb://h1,h2/?directConnection=true")));
        assert_eq!(code(&c).as_deref(), Some(codes::CONFIG_SSH_NEEDS_TCP));
    }

    #[test]
    fn validate_requires_direct_connection_with_ssh() {
        let needs = Some(codes::CONFIG_MONGO_SSH_NEEDS_DIRECT_CONNECTION);
        assert_eq!(code(&with_ssh(cfg(tcp()))).as_deref(), needs);
        let c = with_options(with_ssh(cfg(tcp())), &[("directConnection", "false")]);
        assert_eq!(code(&c).as_deref(), needs);
        // The option wins over the URI parameter.
        let c = with_options(
            with_ssh(cfg(uri("mongodb://docs/?directConnection=true"))),
            &[("directConnection", "false")],
        );
        assert_eq!(code(&c).as_deref(), needs);
        assert_eq!(code(&direct(with_ssh(cfg(tcp())))), None);
    }

    #[test]
    fn validate_rejects_unknown_option() {
        for (key, value) in [
            ("authSource", ""),
            ("replicaSet", " "),
            ("directConnection", "yes"),
            ("directConnection", "TRUE"),
            ("authsource", "admin"),
            ("tls", "true"),
            ("db", "0"),
        ] {
            let c = with_options(cfg(tcp()), &[(key, value)]);
            let err = driver().validate(&c).expect_err(key);
            assert_eq!(err.code, codes::CONFIG_INVALID_OPTION, "{key}={value}");
            assert_eq!(err.params["key"], key);
            assert_eq!(err.params["value"], value);
        }
    }

    #[test]
    fn validate_rejects_direct_connection_to_several_hosts() {
        for u in [
            "mongodb+srv://cluster0.example.net/",
            "mongodb://h1,h2/",
            "mongodb://h1,h2/?directConnection=true",
        ] {
            let c = direct(cfg(uri(u)));
            let err = driver().validate(&c).expect_err(u);
            assert_eq!(err.code, codes::CONFIG_INVALID_OPTION, "{u}");
            assert_eq!(err.params["key"], "directConnection");
        }
    }

    #[test]
    fn validate_endpoint_host_port_and_uri() {
        let tcp = |host: &str, port| Endpoint::Tcp {
            host: host.into(),
            port,
        };
        for bad in [tcp("", 27017), tcp(" ", 27017), tcp("docs", 0)] {
            assert_eq!(code(&cfg(bad)).as_deref(), Some(codes::CONFIG_MISSING_HOST));
        }
        for bad in [
            "redis://docs",
            "not a uri",
            "mongodb://",
            "mongodb+srv://h1,h2/",
        ] {
            assert_eq!(
                code(&cfg(uri(bad))).as_deref(),
                Some(codes::CONFIG_INVALID_URI),
                "{bad}"
            );
        }
        for socket in [
            cfg(Endpoint::UnixSocket {
                path: "/tmp/mongodb-27017.sock".into(),
            }),
            cfg(uri("mongodb://%2Ftmp%2Fmongodb-27017.sock/")),
        ] {
            assert_eq!(
                code(&socket).as_deref(),
                Some(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED)
            );
        }
    }
}
