//! MySQL driver for Navichicken, on top of `mysql_async` (rustls).
//!
//! * [`driver`]: the registered [`Driver`].
//! * [`MySqlConnection`]: metadata pool (max 2) + one dedicated connection per
//!   editor session ([`MySqlSession`]).
//! * [`values`]: column/cell mapping to [`nc_core::Value`].
//!
//! Every connection uses `CLIENT_FOUND_ROWS` (an `UPDATE` reports matched
//! rows, not changed rows), `utf8mb4`, TCP keepalive and the configured
//! connect timeout.
//!
//! Note: `mysql_async` always negotiates `CLIENT_MULTI_STATEMENTS` (it is
//! hard-coded and there is no way to send `COM_SET_OPTION`), so the server
//! would run several `;`-separated statements passed in one `execute` call.
//! The app splits scripts itself and passes one statement per call.

mod connect;
mod dialect;
mod introspect;
mod session;
pub mod values;

use std::sync::Arc;

use async_trait::async_trait;
use nc_core::{
    Capabilities, ConnectParams, Connection, ConnectionConfig, DataSourceKind, Driver, DriverInfo,
    Endpoint, NcError, NcResult, Paradigm, codes,
};

pub use connect::MySqlConnection;
pub use dialect::MySqlDialect;
pub use introspect::MySqlIntrospector;
pub use session::MySqlSession;

/// The MySQL driver.
pub fn driver() -> Arc<dyn Driver> {
    Arc::new(MySqlDriver {
        info: DriverInfo {
            kind: DataSourceKind::MySql,
            display_name: "MySQL",
            default_port: 3306,
            paradigm: Paradigm::Sql,
            capabilities: Capabilities::QUERY
                | Capabilities::BROWSE
                | Capabilities::EDIT_DATA
                | Capabilities::TRANSACTIONS
                | Capabilities::CANCEL_QUERY
                | Capabilities::READ_ONLY_GUARD,
        },
    })
}

struct MySqlDriver {
    info: DriverInfo,
}

#[async_trait]
impl Driver for MySqlDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn validate(&self, cfg: &ConnectionConfig) -> NcResult<()> {
        validate_config(cfg)
    }

    async fn connect(&self, params: ConnectParams) -> NcResult<Box<dyn Connection>> {
        Ok(Box::new(MySqlConnection::connect(params).await?))
    }
}

/// Checks the endpoint of a MySQL configuration.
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
            let url = url::Url::parse(uri)
                .map_err(|e| NcError::new(codes::CONFIG_INVALID_URI).with_detail(e.to_string()))?;
            if url.scheme() != "mysql" {
                return Err(
                    NcError::new(codes::CONFIG_INVALID_URI).with_param("scheme", url.scheme())
                );
            }
            if url.host_str().is_none_or(str::is_empty) {
                return Err(NcError::new(codes::CONFIG_MISSING_HOST));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{AuthConfig, AuthMethod, ConnectionId, Environment, Timeouts, TlsConfig};
    use std::collections::BTreeMap;

    fn cfg(endpoint: Endpoint) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "t".into(),
            kind: DataSourceKind::MySql,
            group_id: None,
            environment: Environment::Dev,
            read_only: false,
            endpoint,
            auth: AuthConfig {
                username: Some("root".into()),
                method: AuthMethod::Password,
            },
            default_database: None,
            tls: TlsConfig::default(),
            ssh: None,
            timeouts: Timeouts::default(),
            options: BTreeMap::new(),
        }
    }

    fn code(endpoint: Endpoint) -> Option<String> {
        driver().validate(&cfg(endpoint)).err().map(|e| e.code)
    }

    #[test]
    fn driver_info() {
        let d = driver();
        let info = d.info();
        assert_eq!(info.kind, DataSourceKind::MySql);
        assert_eq!(info.display_name, "MySQL");
        assert_eq!(info.default_port, 3306);
        assert_eq!(info.paradigm, Paradigm::Sql);
        assert_eq!(
            info.capabilities,
            Capabilities::QUERY
                | Capabilities::BROWSE
                | Capabilities::EDIT_DATA
                | Capabilities::TRANSACTIONS
                | Capabilities::CANCEL_QUERY
                | Capabilities::READ_ONLY_GUARD
        );
        assert!(!info.capabilities.contains(Capabilities::DDL));
    }

    #[test]
    fn validate_tcp() {
        let tcp = |host: &str, port| Endpoint::Tcp {
            host: host.into(),
            port,
        };
        assert_eq!(code(tcp("db", 3306)), None);
        assert_eq!(
            code(tcp("", 3306)).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
        assert_eq!(
            code(tcp("  ", 3306)).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
        assert_eq!(
            code(tcp("db", 0)).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
    }

    #[test]
    fn validate_unix_socket() {
        let sock = Endpoint::UnixSocket {
            path: "/tmp/mysql.sock".into(),
        };
        if cfg!(windows) {
            assert_eq!(
                code(sock).as_deref(),
                Some(codes::CONFIG_UNIX_SOCKET_UNSUPPORTED)
            );
        } else {
            assert_eq!(code(sock), None);
            assert_eq!(
                code(Endpoint::UnixSocket { path: "".into() }).as_deref(),
                Some(codes::CONFIG_MISSING_HOST)
            );
        }
    }

    #[test]
    fn validate_uri_requires_mysql_scheme() {
        let uri = |u: &str| Endpoint::Uri { uri: u.into() };
        assert_eq!(code(uri("mysql://app@db:3306/shop")), None);
        assert_eq!(
            code(uri("postgres://app@db/shop")).as_deref(),
            Some(codes::CONFIG_INVALID_URI)
        );
        assert_eq!(
            code(uri("not a uri")).as_deref(),
            Some(codes::CONFIG_INVALID_URI)
        );
        assert_eq!(
            code(uri("mysql:///shop")).as_deref(),
            Some(codes::CONFIG_MISSING_HOST)
        );
    }
}
