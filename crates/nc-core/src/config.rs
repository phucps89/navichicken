//! Connection configuration (spec §8.1). Contains no secret values.

use crate::error::{NcError, NcResult, codes};
use crate::ids::{ConnectionId, GroupId};
use percent_encoding::percent_decode_str;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum DataSourceKind {
    MySql,
    Postgres,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum Environment {
    Dev,
    Staging,
    Prod,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum Endpoint {
    Tcp {
        host: String,
        port: u16,
    },
    UnixSocket {
        path: PathBuf,
    },
    /// URI with the password removed (see [`split_uri_password`]).
    Uri {
        uri: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum AuthMethod {
    Password,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct AuthConfig {
    pub username: Option<String>,
    pub method: AuthMethod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum TlsMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct TlsConfig {
    pub mode: TlsMode,
    pub ca_cert_path: Option<PathBuf>,
    pub use_rds_bundle: bool,
    pub client_cert_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub enum SshAuth {
    Password,
    PrivateKeyFile { path: PathBuf },
    PrivateKeyStored,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuth,
    pub keepalive_secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Timeouts {
    pub connect_secs: u32,
    pub query_secs: Option<u32>,
    pub keepalive_secs: u32,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect_secs: 10,
            query_secs: None,
            keepalive_secs: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ConnectionConfig {
    pub id: ConnectionId,
    pub name: String,
    pub kind: DataSourceKind,
    pub group_id: Option<GroupId>,
    pub environment: Environment,
    pub read_only: bool,
    pub endpoint: Endpoint,
    pub auth: AuthConfig,
    pub default_database: Option<String>,
    pub tls: TlsConfig,
    pub ssh: Option<SshConfig>,
    pub timeouts: Timeouts,
    pub options: BTreeMap<String, String>,
}

/// Query parameters that carry a secret the app has no place for (no matching
/// [`crate::SecretKind`]): a URI holding one is refused rather than stored.
const UNSUPPORTED_SECRET_PARAMS: &[&str] = &["sslpassword"];

/// Splits the password out of a URI: the user-info password and every
/// `password=` query parameter are removed. Returns the URI without them and
/// the percent-decoded password, if any (the user-info one wins; an empty
/// value counts as none). A URI carrying another secret parameter
/// (`sslpassword`) is refused with `config.uri_secret_param_unsupported`.
pub fn split_uri_password(uri: &str) -> NcResult<(String, Option<SecretString>)> {
    let invalid = |e: &dyn std::fmt::Display| {
        NcError::new(codes::CONFIG_INVALID_URI).with_detail(e.to_string())
    };
    let mut url = url::Url::parse(uri).map_err(|e| invalid(&e))?;
    if let Some((k, _)) = url
        .query_pairs()
        .find(|(k, _)| UNSUPPORTED_SECRET_PARAMS.contains(&k.as_ref()))
    {
        return Err(NcError::new(codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED).with_param("param", k));
    }
    let in_query = url.query_pairs().any(|(k, _)| k == "password");
    let Some(raw) = url.password().map(str::to_owned) else {
        if !in_query {
            return Ok((uri.to_owned(), None));
        }
        return strip_query_password(url, None);
    };
    let decoded = percent_decode_str(&raw)
        .decode_utf8()
        .map_err(|e| invalid(&e))?
        .into_owned();
    url.set_password(None)
        .map_err(|()| NcError::new(codes::CONFIG_INVALID_URI))?;
    strip_query_password(url, Some(decoded))
}

/// Removes every `password=` pair; the first non-empty one is the password
/// unless `password` already holds the user-info one.
fn strip_query_password(
    mut url: url::Url,
    password: Option<String>,
) -> NcResult<(String, Option<SecretString>)> {
    let mut password = password.filter(|p| !p.is_empty());
    let mut kept = Vec::new();
    for (k, v) in url.query_pairs() {
        if k == "password" {
            if password.is_none() && !v.is_empty() {
                password = Some(v.into_owned());
            }
        } else {
            kept.push((k.into_owned(), v.into_owned()));
        }
    }
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(&kept);
    }
    Ok((url.into(), password.map(SecretString::from)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    fn full_config() -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: "prod db".into(),
            kind: DataSourceKind::Postgres,
            group_id: Some(GroupId::new()),
            environment: Environment::Prod,
            read_only: true,
            endpoint: Endpoint::Tcp {
                host: "db.internal".into(),
                port: 5432,
            },
            auth: AuthConfig {
                username: Some("app".into()),
                method: AuthMethod::Password,
            },
            default_database: Some("shop".into()),
            tls: TlsConfig {
                mode: TlsMode::VerifyFull,
                ca_cert_path: Some("/etc/ca.pem".into()),
                use_rds_bundle: false,
                client_cert_path: Some("/etc/client.pem".into()),
            },
            ssh: Some(SshConfig {
                host: "bastion".into(),
                port: 22,
                username: "ops".into(),
                auth: SshAuth::PrivateKeyFile {
                    path: "/home/k".into(),
                },
                keepalive_secs: 30,
            }),
            timeouts: Timeouts {
                connect_secs: 5,
                query_secs: Some(60),
                keepalive_secs: 15,
            },
            options: BTreeMap::from([("application_name".into(), "nc".into())]),
        }
    }

    #[test]
    fn config_serde_roundtrip() {
        let c = full_config();
        let back: ConnectionConfig =
            serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(c, back);
    }

    #[test]
    fn timeouts_default_values() {
        assert_eq!(
            Timeouts::default(),
            Timeouts {
                connect_secs: 10,
                query_secs: None,
                keepalive_secs: 30
            }
        );
        assert_eq!(TlsMode::default(), TlsMode::Prefer);
    }

    #[test]
    fn split_uri_password_mysql() {
        let (u, p) = split_uri_password("mysql://app:p%40ss@db.example:3306/shop").unwrap();
        assert_eq!(u, "mysql://app@db.example:3306/shop");
        assert_eq!(p.unwrap().expose_secret(), "p@ss");
    }

    #[test]
    fn split_uri_password_mongo_srv_no_password() {
        let (u, p) = split_uri_password("mongodb+srv://u@cluster0.x.net/db").unwrap();
        assert_eq!(u, "mongodb+srv://u@cluster0.x.net/db");
        assert!(p.is_none());
    }

    #[test]
    fn split_uri_password_strips_password_query_parameter() {
        let (u, p) =
            split_uri_password("postgres://u@h1,h2/db?password=q%26s&application_name=x").unwrap();
        assert_eq!(u, "postgres://u@h1,h2/db?application_name=x");
        assert_eq!(p.unwrap().expose_secret(), "q&s");

        // The user-info password wins; every `password=` is removed anyway.
        let (u, p) = split_uri_password("postgres://u:info@h/db?password=q&password=r").unwrap();
        assert_eq!(u, "postgres://u@h/db");
        assert_eq!(p.unwrap().expose_secret(), "info");

        let (u, p) = split_uri_password("mysql://u@h/db?password=").unwrap();
        assert_eq!(u, "mysql://u@h/db");
        assert!(p.is_none());
    }

    #[test]
    fn split_uri_password_rejects_sslpassword() {
        let e = split_uri_password("postgres://u@h/db?sslpassword=k").unwrap_err();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
        assert_eq!(e.params["param"], "sslpassword");
    }

    #[test]
    fn split_uri_password_invalid() {
        let e = split_uri_password("not a uri").unwrap_err();
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
        assert_eq!(e.code, "config.invalid_uri");
    }
}
