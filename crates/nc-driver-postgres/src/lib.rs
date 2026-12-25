//! PostgreSQL driver for Navichicken, on top of `tokio-postgres` (rustls).
//!
//! * [`driver`]: the registered [`Driver`].
//! * [`PgConnection`]: metadata pools (`deadpool-postgres`; one per
//!   database, max 2 connections each, for at most 2 databases at a time) +
//!   one dedicated server connection per editor session ([`PgSession`]).
//! * [`PgDialect`]: identifier quoting and literals that do not depend on
//!   `standard_conforming_strings`, and the table designer's DDL (`ddl`).
//! * [`PgIntrospector`]: catalog lists, keys, DDL, completion data and the
//!   normalized table model (`model`).
//! * [`tls`]: rustls settings per [`TlsMode`].
//! * [`values`]: text cells → [`nc_core::Value`] by column type.
//!
//! Every connection sends `application_name = navichicken` and uses TCP
//! keepalive and the configured connect timeout. Through an SSH tunnel the
//! driver dials the tunnel (`hostaddr`) while `host` stays the configured
//! name, so certificates are checked against the real server name and
//! `VerifyFull` keeps its meaning.
//!
//! Known limitations:
//! * Unix sockets never use TLS (the server refuses it there):
//!   `Disable`/`Prefer` connect without it, `Require`/`VerifyCa`/`VerifyFull`
//!   are rejected with `config.tls_unsupported_on_socket`.
//! * A URI listing several hosts connects to the first one that answers, but
//!   cancel requests always go to the first host.
//! * TLS settings inside a URI (`sslmode=..`) are ignored; the profile's TLS
//!   mode applies.

mod connect;
mod ddl;
mod dialect;
mod introspect;
mod model;
mod objects;
mod session;
pub mod tls;
pub mod values;

use std::sync::Arc;

use async_trait::async_trait;
use nc_core::{
    Capabilities, ConnectParams, Connection, ConnectionConfig, DataSourceKind, Driver, DriverInfo,
    Endpoint, NcError, NcResult, Paradigm, TlsMode, codes,
};

pub use connect::PgConnection;
pub use dialect::PgDialect;
pub use introspect::PgIntrospector;
pub use objects::pg_signature_types;
pub use session::PgSession;

/// The PostgreSQL driver.
pub fn driver() -> Arc<dyn Driver> {
    Arc::new(PgDriver {
        info: DriverInfo {
            kind: DataSourceKind::Postgres,
            display_name: "PostgreSQL",
            default_port: 5432,
            paradigm: Paradigm::Sql,
            capabilities: Capabilities::QUERY
                | Capabilities::BROWSE
                | Capabilities::EDIT_DATA
                | Capabilities::TRANSACTIONS
                | Capabilities::CANCEL_QUERY
                | Capabilities::READ_ONLY_GUARD
                | Capabilities::DDL,
        },
    })
}

struct PgDriver {
    info: DriverInfo,
}

#[async_trait]
impl Driver for PgDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn validate(&self, cfg: &ConnectionConfig) -> NcResult<()> {
        validate_config(cfg)
    }

    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>> {
        Ok(Box::new(PgConnection::connect(params).await?))
    }
}

/// Parses a `postgres://` / `postgresql://` URI (libpq syntax, as
/// `tokio-postgres` understands it).
pub(crate) fn parse_uri(uri: &str) -> NcResult<tokio_postgres::Config> {
    let url = url::Url::parse(uri)
        .map_err(|e| NcError::new(codes::CONFIG_INVALID_URI).with_detail(e.to_string()))?;
    if !matches!(url.scheme(), "postgres" | "postgresql") {
        return Err(NcError::new(codes::CONFIG_INVALID_URI).with_param("scheme", url.scheme()));
    }
    uri.parse::<tokio_postgres::Config>()
        .map_err(|e| NcError::new(codes::CONFIG_INVALID_URI).with_detail(e.to_string()))
}

/// Whether the endpoint connects over a Unix socket (`UnixSocket`, or a URI
/// whose host is a socket directory).
pub(crate) fn uses_socket(endpoint: &Endpoint) -> bool {
    match endpoint {
        Endpoint::UnixSocket { .. } => true,
        Endpoint::Uri { uri } => parse_uri(uri).is_ok_and(|c| {
            c.get_hosts()
                .iter()
                .any(|h| !matches!(h, tokio_postgres::config::Host::Tcp(_)))
        }),
        Endpoint::Tcp { .. } => false,
    }
}

/// Checks the endpoint of a Postgres configuration.
pub(crate) fn validate_config(cfg: &ConnectionConfig) -> NcResult<()> {
    match &cfg.endpoint {
        Endpoint::Tcp { host, port } => {
            if host.trim().is_empty() || *port == 0 {
                return Err(NcError::new(codes::CONFIG_MISSING_HOST));
            }
        }
        Endpoint::UnixSocket { path } => {
            if cfg!(windows) {
                return Err(NcError::new(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED));
            }
            if path.as_os_str().is_empty() {
                return Err(NcError::new(codes::CONFIG_MISSING_HOST));
            }
        }
        Endpoint::Uri { uri } => {
            let parsed = parse_uri(uri)?;
            if parsed.get_hosts().is_empty() && parsed.get_hostaddrs().is_empty() {
                return Err(NcError::new(codes::CONFIG_MISSING_HOST));
            }
        }
    }
    // The server refuses TLS on a socket: Disable/Prefer simply connect
    // without it, but a mode that demands TLS cannot be honoured.
    if uses_socket(&cfg.endpoint)
        && matches!(
            cfg.tls.mode,
            TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull
        )
    {
        return Err(NcError::new(codes::CONFIG_TLS_UNSUPPORTED_ON_SOCKET));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{
        AuthConfig, AuthMethod, Capabilities, ConnectionConfig, ConnectionId, DataSourceKind,
        Endpoint, Environment, Paradigm, Timeouts, TlsConfig, TlsMode, codes,
    };
    use std::collections::BTreeMap;

    fn cfg(endpoint: Endpoint) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "t".into(),
            kind: DataSourceKind::Postgres,
            group_id: None,
            environment: Environment::Dev,
            read_only: false,
            endpoint,
            auth: AuthConfig {
                username: Some("postgres".into()),
                method: AuthMethod::Password,
            },
            default_database: None,
            tls: TlsConfig::default(),
            ssh: None,
            timeouts: Timeouts::default(),
            options: BTreeMap::new(),
        }
    }

    fn code_with_tls(endpoint: Endpoint, mode: TlsMode) -> Option<String> {
        let mut c = cfg(endpoint);
        c.tls.mode = mode;
        driver().validate(&c).err().map(|e| e.code)
    }

    fn code(endpoint: Endpoint) -> Option<String> {
        code_with_tls(endpoint, TlsMode::Prefer)
    }

    #[test]
    fn driver_info() {
        let d = driver();
        let info = d.info();
        assert_eq!(info.kind, DataSourceKind::Postgres);
        assert_eq!(info.display_name, "PostgreSQL");
        assert_eq!(info.default_port, 5432);
        assert_eq!(info.paradigm, Paradigm::Sql);
        assert_eq!(
            info.capabilities,
            Capabilities::QUERY
                | Capabilities::BROWSE
                | Capabilities::EDIT_DATA
                | Capabilities::TRANSACTIONS
                | Capabilities::CANCEL_QUERY
                | Capabilities::READ_ONLY_GUARD
                | Capabilities::DDL
        );
    }

    #[test]
    fn validate_tcp() {
        let tcp = |host: &str, port| Endpoint::Tcp {
            host: host.into(),
            port,
        };
        assert_eq!(code(tcp("db", 5432)), None);
        for bad in [tcp("", 5432), tcp(" ", 5432), tcp("db", 0)] {
            assert_eq!(code(bad).as_deref(), Some(codes::CONFIG_MISSING_HOST));
        }
    }

    #[test]
    fn validate_unix_socket() {
        let sock = || Endpoint::UnixSocket {
            path: "/var/run/postgresql".into(),
        };
        if cfg!(windows) {
            assert_eq!(
                code(sock()).as_deref(),
                Some(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED)
            );
            return;
        }
        assert_eq!(code(sock()), None);
        assert_eq!(
            code(Endpoint::UnixSocket { path: "".into() }).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
        // The server never offers TLS on a socket.
        for mode in [TlsMode::Require, TlsMode::VerifyCa, TlsMode::VerifyFull] {
            assert_eq!(
                code_with_tls(sock(), mode).as_deref(),
                Some(codes::CONFIG_TLS_UNSUPPORTED_ON_SOCKET),
                "{mode:?}"
            );
        }
        for mode in [TlsMode::Disable, TlsMode::Prefer] {
            assert_eq!(code_with_tls(sock(), mode), None, "{mode:?}");
        }
    }

    #[test]
    fn validate_uri_requires_postgres_scheme() {
        let uri = |u: &str| Endpoint::Uri { uri: u.into() };
        assert_eq!(code(uri("postgres://app@db:5432/shop")), None);
        assert_eq!(code(uri("postgresql://app@db/shop?sslmode=require")), None);
        for bad in ["mysql://app@db/shop", "not a uri", "http://db/x"] {
            assert_eq!(
                code(uri(bad)).as_deref(),
                Some(codes::CONFIG_INVALID_URI),
                "{bad}"
            );
        }
        assert_eq!(
            code(uri("postgres:///shop")).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
        if !cfg!(windows) {
            // libpq style socket directory in the query string.
            let sock = uri("postgresql:///shop?host=%2Fvar%2Frun%2Fpostgresql");
            assert_eq!(code_with_tls(sock.clone(), TlsMode::Prefer), None);
            assert_eq!(
                code_with_tls(sock, TlsMode::VerifyFull).as_deref(),
                Some(codes::CONFIG_TLS_UNSUPPORTED_ON_SOCKET)
            );
        }
    }
}
