//! Redis driver for Navichicken, on top of redis-rs (rustls).
//!
//! * [`driver`]: the registered [`Driver`].
//! * [`RedisConnection`]: one standalone server (its own TCP/TLS stream, so
//!   the certificate is checked against the configured host even through an
//!   SSH tunnel) or a Redis Cluster (redis-rs cluster client, never tunnelled).
//! * [`RedisOptions`]: the connection's `options` (`db`, `mode`,
//!   `key_separator`).
//! * Key browsing and value reads (`browse`): `SCAN` only, values in windows.
//! * Typed key edits (`write`): refused on a read-only connection before
//!   anything is sent; never sent twice.
//! * The console (`console`): command lines on a connection of its own,
//!   judged by nc-core's table and `COMMAND INFO`; never re-dialled or sent
//!   twice; error texts without the secrets typed in the line.
//! * Server views (`server`): `INFO`, `CLIENT LIST`, `SLOWLOG GET` per node.

mod browse;
mod connect;
mod console;
mod errors;
mod server;
mod write;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use nc_core::{
    Capabilities, ConnectParams, Connection, ConnectionConfig, DataSourceKind, Driver, DriverInfo,
    Endpoint, NcError, NcResult, Paradigm, TlsMode, codes,
};

pub use connect::RedisConnection;

/// Port of a Redis server unless the configuration says otherwise.
pub const DEFAULT_PORT: u16 = 6379;

/// The Redis driver.
pub fn driver() -> Arc<dyn Driver> {
    Arc::new(RedisDriver {
        info: DriverInfo {
            kind: DataSourceKind::Redis,
            display_name: "Redis",
            default_port: DEFAULT_PORT,
            paradigm: Paradigm::KeyValue,
            capabilities: Capabilities::QUERY | Capabilities::BROWSE | Capabilities::EDIT_DATA,
        },
    })
}

struct RedisDriver {
    info: DriverInfo,
}

#[async_trait]
impl Driver for RedisDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn validate(&self, cfg: &ConnectionConfig) -> NcResult<()> {
        validate_config(cfg)
    }

    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>> {
        Ok(Box::new(RedisConnection::connect(params).await?))
    }
}

/// One server, or a Redis Cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedisMode {
    Standalone,
    Cluster,
}

/// The `options` of a Redis connection (spec §8.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisOptions {
    /// `db`: the database index (default 0).
    pub db: Option<u32>,
    /// `mode`: `standalone` (default) or `cluster`.
    pub mode: RedisMode,
    /// `key_separator`: 1 to 8 characters (default `:`).
    pub key_separator: String,
}

impl RedisOptions {
    /// Reads `options`. An unknown key or a malformed value fails with
    /// `config.invalid_option` (`params.key`, `params.value`).
    pub fn parse(options: &BTreeMap<String, String>) -> NcResult<Self> {
        let mut out = Self {
            db: None,
            mode: RedisMode::Standalone,
            key_separator: nc_core::kv::DEFAULT_KEY_SEPARATOR.to_owned(),
        };
        for (key, value) in options {
            let bad = || invalid_option(key, value);
            match key.as_str() {
                "db" => out.db = Some(parse_db(value).ok_or_else(bad)?),
                "mode" => {
                    out.mode = match value.as_str() {
                        "standalone" => RedisMode::Standalone,
                        "cluster" => RedisMode::Cluster,
                        _ => return Err(bad()),
                    }
                }
                "key_separator" => {
                    if !(1..=8).contains(&value.chars().count()) {
                        return Err(bad());
                    }
                    out.key_separator.clone_from(value);
                }
                _ => return Err(bad()),
            }
        }
        Ok(out)
    }
}

/// A database index: ASCII digits only, within `u32`.
fn parse_db(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn invalid_option(key: &str, value: &str) -> NcError {
    NcError::new(codes::CONFIG_INVALID_OPTION)
        .with_param("key", key)
        .with_param("value", value)
}

/// A configuration read into what a connection needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// The configured host: dialled unless a tunnel replaces it, and always
    /// the name a TLS certificate is checked against.
    pub host: String,
    pub port: u16,
    /// From the URI's user info (the form's username wins).
    pub uri_username: Option<String>,
    /// The `db` option, else the URI path, else 0.
    pub db: u32,
    pub mode: RedisMode,
    pub key_separator: String,
    /// A `rediss://` URI: TLS is required whatever the TLS mode says.
    pub uri_requires_tls: bool,
}

/// Reads and checks a configuration (see [`validate_config`]).
pub(crate) fn resolve(cfg: &ConnectionConfig) -> NcResult<Resolved> {
    let options = RedisOptions::parse(&cfg.options)?;
    let ep = match &cfg.endpoint {
        Endpoint::Tcp { host, port } => {
            if host.trim().is_empty() || *port == 0 {
                return Err(NcError::new(codes::CONFIG_MISSING_HOST));
            }
            EndpointParts {
                host: host.clone(),
                port: *port,
                username: None,
                db: None,
                tls: false,
            }
        }
        Endpoint::UnixSocket { .. } => {
            return Err(NcError::new(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED));
        }
        Endpoint::Uri { uri } => parse_uri(uri)?,
    };
    let db = options.db.or(ep.db).unwrap_or(0);
    if options.mode == RedisMode::Cluster {
        if cfg.ssh.is_some() {
            return Err(NcError::new(
                codes::CONFIG_REDIS_CLUSTER_VIA_SSH_UNSUPPORTED,
            ));
        }
        if db != 0 {
            return Err(NcError::new(codes::CONFIG_REDIS_CLUSTER_SINGLE_DB));
        }
        // redis-rs cluster TLS either checks chain and host name, or nothing.
        if cfg.tls.mode == TlsMode::VerifyCa {
            return Err(
                NcError::new(codes::CONFIG_TLS_MODE_UNSUPPORTED).with_param("reason", "cluster")
            );
        }
    }
    Ok(Resolved {
        host: ep.host,
        port: ep.port,
        uri_username: ep.username,
        db,
        mode: options.mode,
        key_separator: options.key_separator,
        uri_requires_tls: ep.tls,
    })
}

/// Host, port and what a URI adds (user name, database, `rediss`).
struct EndpointParts {
    host: String,
    port: u16,
    username: Option<String>,
    db: Option<u32>,
    tls: bool,
}

/// Takes a `redis://` / `rediss://` URI apart. The password has already been
/// split out (`split_uri_password`); error details never quote the URI.
fn parse_uri(uri: &str) -> NcResult<EndpointParts> {
    let invalid = |why: &str| NcError::new(codes::CONFIG_INVALID_URI).with_detail(why);
    let url = url::Url::parse(uri).map_err(|e| invalid(&e.to_string()))?;
    let tls = match url.scheme() {
        "redis" => false,
        "rediss" => true,
        other => return Err(NcError::new(codes::CONFIG_INVALID_URI).with_param("scheme", other)),
    };
    let host = match url.host() {
        Some(url::Host::Ipv6(ip)) => ip.to_string(),
        Some(h) => h.to_string(),
        None => String::new(),
    };
    if host.is_empty() {
        return Err(NcError::new(codes::CONFIG_MISSING_HOST));
    }
    let username = (!url.username().is_empty())
        .then(|| {
            percent_encoding::percent_decode_str(url.username())
                .decode_utf8()
                .map(|u| u.into_owned())
        })
        .transpose()
        .map_err(|_| invalid("the user name is not UTF-8"))?;
    let db = match url.path().trim_start_matches('/') {
        "" => None,
        path => Some(parse_db(path).ok_or_else(|| invalid("the path must be a database number"))?),
    };
    Ok(EndpointParts {
        host,
        port: url.port().unwrap_or(DEFAULT_PORT),
        username,
        db,
        tls,
    })
}

/// Checks a Redis configuration before it is saved or used: options
/// (`config.invalid_option`), endpoint (`config.missing_host`,
/// `config.invalid_uri`, `config.unix_socket_unsupported`) and the cluster
/// rules (no SSH, database 0 only, no `VerifyCa`).
pub(crate) fn validate_config(cfg: &ConnectionConfig) -> NcResult<()> {
    resolve(cfg).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{
        AuthConfig, AuthMethod, ConnectionId, Endpoint, Environment, SshAuth, SshConfig, Timeouts,
        TlsConfig, TlsMode,
    };

    fn cfg(endpoint: Endpoint) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "t".into(),
            kind: DataSourceKind::Redis,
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
            host: "cache".into(),
            port: 6379,
        }
    }

    fn with_options(mut c: ConnectionConfig, opts: &[(&str, &str)]) -> ConnectionConfig {
        for (k, v) in opts {
            c.options.insert((*k).to_owned(), (*v).to_owned());
        }
        c
    }

    fn code(c: &ConnectionConfig) -> Option<String> {
        driver().validate(c).err().map(|e| e.code)
    }

    fn ssh() -> SshConfig {
        SshConfig {
            host: "bastion".into(),
            port: 22,
            username: "me".into(),
            auth: SshAuth::Agent,
            keepalive_secs: 30,
        }
    }

    #[test]
    fn driver_info() {
        let d = driver();
        let info = d.info();
        assert_eq!(info.kind, DataSourceKind::Redis);
        assert_eq!(info.display_name, "Redis");
        assert_eq!(info.default_port, 6379);
        assert_eq!(info.paradigm, Paradigm::KeyValue);
        assert_eq!(
            info.capabilities,
            Capabilities::QUERY | Capabilities::BROWSE | Capabilities::EDIT_DATA
        );
    }

    #[test]
    fn options_parse_defaults_and_values() {
        let o = RedisOptions::parse(&BTreeMap::new()).unwrap();
        assert_eq!(o.db, None);
        assert_eq!(o.mode, RedisMode::Standalone);
        assert_eq!(o.key_separator, ":");

        let c = with_options(
            cfg(tcp()),
            &[("db", "15"), ("mode", "cluster"), ("key_separator", "::")],
        );
        let o = RedisOptions::parse(&c.options).unwrap();
        assert_eq!(o.db, Some(15));
        assert_eq!(o.mode, RedisMode::Cluster);
        assert_eq!(o.key_separator, "::");

        // Eight characters (not bytes) is the longest separator.
        let c = with_options(cfg(tcp()), &[("key_separator", "éééééééé")]);
        assert_eq!(
            RedisOptions::parse(&c.options)
                .unwrap()
                .key_separator
                .chars()
                .count(),
            8
        );
    }

    #[test]
    fn validate_accepts_plain_configs() {
        assert_eq!(code(&cfg(tcp())), None);
        assert_eq!(code(&with_options(cfg(tcp()), &[("db", "3")])), None);
        let mut c = cfg(tcp());
        c.ssh = Some(ssh());
        c.tls.mode = TlsMode::VerifyCa;
        assert_eq!(code(&c), None, "standalone takes every TLS mode and SSH");
        let c = with_options(cfg(tcp()), &[("mode", "cluster"), ("db", "0")]);
        assert_eq!(code(&c), None);
        for uri in [
            "redis://cache",
            "redis://cache:6380/2",
            "rediss://alice@cache/",
            "redis://[::1]:6379",
        ] {
            assert_eq!(code(&cfg(Endpoint::Uri { uri: uri.into() })), None, "{uri}");
        }
    }

    #[test]
    fn validate_rejects_cluster_via_ssh() {
        let mut c = with_options(cfg(tcp()), &[("mode", "cluster")]);
        c.ssh = Some(ssh());
        assert_eq!(
            code(&c).as_deref(),
            Some(codes::CONFIG_REDIS_CLUSTER_VIA_SSH_UNSUPPORTED)
        );
    }

    #[test]
    fn validate_rejects_cluster_db_nonzero() {
        let c = with_options(cfg(tcp()), &[("mode", "cluster"), ("db", "1")]);
        assert_eq!(
            code(&c).as_deref(),
            Some(codes::CONFIG_REDIS_CLUSTER_SINGLE_DB)
        );
        // A database in the URI path counts too.
        let c = with_options(
            cfg(Endpoint::Uri {
                uri: "redis://cache:7000/4".into(),
            }),
            &[("mode", "cluster")],
        );
        assert_eq!(
            code(&c).as_deref(),
            Some(codes::CONFIG_REDIS_CLUSTER_SINGLE_DB)
        );
    }

    #[test]
    fn validate_rejects_bad_options() {
        for (key, value) in [
            ("db", ""),
            ("db", "-1"),
            ("db", "+1"),
            ("db", "1.5"),
            ("db", "x"),
            ("db", "4294967296"),
            ("mode", "sentinel"),
            ("mode", "Cluster "),
            ("key_separator", ""),
            ("key_separator", "123456789"),
            ("database", "1"),
        ] {
            let c = with_options(cfg(tcp()), &[(key, value)]);
            let err = driver().validate(&c).expect_err(key);
            assert_eq!(err.code, codes::CONFIG_INVALID_OPTION, "{key}={value}");
            assert_eq!(err.params["key"], key);
            assert_eq!(err.params["value"], value);
        }
    }

    #[test]
    fn validate_rejects_verify_ca_in_cluster() {
        let mut c = with_options(cfg(tcp()), &[("mode", "cluster")]);
        c.tls.mode = TlsMode::VerifyCa;
        let err = driver().validate(&c).expect_err("VerifyCa");
        assert_eq!(err.code, codes::CONFIG_TLS_MODE_UNSUPPORTED);
        assert_eq!(err.params["reason"], "cluster");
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
    fn validate_rejects_unix_socket() {
        let c = cfg(Endpoint::UnixSocket {
            path: "/tmp/redis.sock".into(),
        });
        assert_eq!(
            code(&c).as_deref(),
            Some(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED)
        );
    }

    #[test]
    fn validate_endpoint_host_port_and_uri() {
        let tcp = |host: &str, port| Endpoint::Tcp {
            host: host.into(),
            port,
        };
        assert_eq!(
            code(&cfg(tcp("", 6379))).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
        assert_eq!(
            code(&cfg(tcp(" ", 6379))).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
        assert_eq!(
            code(&cfg(tcp("cache", 0))).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
        let uri = |u: &str| cfg(Endpoint::Uri { uri: u.into() });
        for bad in [
            "mysql://cache",
            "not a uri",
            "redis://cache/abc",
            "redis://cache/1/2",
        ] {
            assert_eq!(
                code(&uri(bad)).as_deref(),
                Some(codes::CONFIG_INVALID_URI),
                "{bad}"
            );
        }
        assert_eq!(
            code(&uri("redis:///0")).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
    }
}
