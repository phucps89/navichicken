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
    Redis,
    Mongo,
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
/// Names are compared ASCII case-insensitively. (`proxyPassword`: MongoDB's
/// SOCKS5 proxy, which the app does not support.)
const UNSUPPORTED_SECRET_PARAMS: &[&str] = &[
    "sslpassword",
    "tlsCertificateKeyFilePassword",
    "proxyPassword",
];

/// The `authMechanismProperties` entry of a Mongo URI that holds an AWS
/// session token (refused, see [`split_mongo_uri`]).
const AWS_SESSION_TOKEN: &str = "AWS_SESSION_TOKEN";

/// The raw `key=value` segments of the query, each with its key
/// percent-decoded (for comparison only).
fn query_segments(url: &url::Url) -> Vec<(String, String)> {
    url.query()
        .unwrap_or("")
        .split('&')
        .filter(|seg| !seg.is_empty())
        .map(|seg| {
            let key = seg.split_once('=').map_or(seg, |(k, _)| k);
            (
                percent_decode_str(key).decode_utf8_lossy().into_owned(),
                seg.to_owned(),
            )
        })
        .collect()
}

/// Whether the query has a parameter named `name` (ASCII case-insensitive).
pub fn has_query_param(url: &url::Url, name: &str) -> bool {
    query_segments(url)
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case(name))
}

/// Removes every query parameter named `name` (ASCII case-insensitive) and
/// returns their raw, still percent-encoded values. All other segments are kept
/// byte for byte (no re-encoding: libpq would read `+` differently from `%20`),
/// and the URI is left untouched when there is nothing to remove.
pub fn remove_query_param(url: &mut url::Url, name: &str) -> Vec<String> {
    let (removed, kept): (Vec<_>, Vec<_>) = query_segments(url)
        .into_iter()
        .partition(|(k, _)| k.eq_ignore_ascii_case(name));
    if removed.is_empty() {
        return Vec::new();
    }
    let kept: Vec<String> = kept.into_iter().map(|(_, seg)| seg).collect();
    url.set_query((!kept.is_empty()).then(|| kept.join("&")).as_deref());
    removed
        .into_iter()
        .map(|(_, seg)| seg.split_once('=').map_or("", |(_, v)| v).to_owned())
        .collect()
}

fn unsupported_secret_param(name: &str) -> NcError {
    NcError::new(codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED).with_param("param", name)
}

/// Splits the password out of a URI: the user-info password and every
/// `password=` query parameter (any case) are removed, the rest of the URI is
/// kept as written. Returns that URI and the percent-decoded password, if any
/// (the user-info one wins; an empty value counts as none). A URI carrying
/// another secret parameter (`sslpassword`, `tlsCertificateKeyFilePassword`,
/// `proxyPassword`) is refused with `config.uri_secret_param_unsupported`. `mongodb://` and
/// `mongodb+srv://` URIs go through [`split_mongo_uri`], since the `url` crate
/// rejects their multi-host form.
pub fn split_uri_password(uri: &str) -> NcResult<(String, Option<SecretString>)> {
    if mongo_scheme(uri).is_some() {
        let parts = split_mongo_uri(uri)?;
        return Ok((parts.to_uri(), parts.password));
    }
    let invalid = |e: &dyn std::fmt::Display| {
        NcError::new(codes::CONFIG_INVALID_URI).with_detail(e.to_string())
    };
    let mut url = url::Url::parse(uri).map_err(|e| invalid(&e))?;
    if let Some(name) = UNSUPPORTED_SECRET_PARAMS
        .iter()
        .find(|n| has_query_param(&url, n))
    {
        return Err(unsupported_secret_param(name));
    }
    let user_info = url.password().map(str::to_owned);
    let in_query = remove_query_param(&mut url, "password");
    if user_info.is_none() && in_query.is_empty() {
        return Ok((uri.to_owned(), None));
    }
    if user_info.is_some() {
        url.set_password(None)
            .map_err(|()| NcError::new(codes::CONFIG_INVALID_URI))?;
    }
    let mut password = None;
    for raw in user_info.iter().chain(&in_query) {
        let decoded = percent_decode_str(raw)
            .decode_utf8()
            .map_err(|e| invalid(&e))?;
        if !decoded.is_empty() {
            password = Some(decoded.into_owned());
            break;
        }
    }
    Ok((url.into(), password.map(SecretString::from)))
}

/// A `mongodb://` or `mongodb+srv://` URI taken apart by hand (the `url` crate
/// rejects multi-host authorities such as `h1:27017,h2:27017`). Every part but
/// the password is kept as written, still percent-encoded.
#[derive(Debug)]
pub struct MongoUriParts {
    pub srv: bool,
    /// The user-info name as written; `None` when absent or empty.
    pub username: Option<String>,
    /// The percent-decoded password; `None` when absent or empty.
    pub password: Option<SecretString>,
    /// `host[:port]` entries as written, in order.
    pub hosts: Vec<String>,
    /// From the `/` after the hosts up to `?` (`""` when there is none).
    pub path: String,
    /// The raw `(key, value)` query pairs, in order, without `password`.
    pub query: Vec<(String, String)>,
}

impl MongoUriParts {
    /// The URI without its password; every other byte as written (the scheme is
    /// lower-cased, empty query segments are dropped).
    pub fn to_uri(&self) -> String {
        let mut uri = String::from(if self.srv {
            MONGO_SRV_SCHEME
        } else {
            MONGO_SCHEME
        });
        if let Some(user) = &self.username {
            uri.push_str(user);
            uri.push('@');
        }
        uri.push_str(&self.hosts.join(","));
        uri.push_str(&self.path);
        for (i, (k, v)) in self.query.iter().enumerate() {
            uri.push(if i == 0 { '?' } else { '&' });
            uri.push_str(k);
            uri.push('=');
            uri.push_str(v);
        }
        uri
    }
}

const MONGO_SCHEME: &str = "mongodb://";
const MONGO_SRV_SCHEME: &str = "mongodb+srv://";

/// `Some((srv, rest after "://"))` for a `mongodb` / `mongodb+srv` URI (any case).
fn mongo_scheme(uri: &str) -> Option<(bool, &str)> {
    [(true, MONGO_SRV_SCHEME), (false, MONGO_SCHEME)]
        .into_iter()
        .find_map(|(srv, scheme)| {
            let head = uri.get(..scheme.len())?;
            head.eq_ignore_ascii_case(scheme)
                .then(|| (srv, &uri[scheme.len()..]))
        })
}

/// `host`, `host:port`, `[v6]` or `[v6]:port`, with a port in 1..=65535.
fn valid_mongo_host(host: &str, srv: bool) -> bool {
    if host.contains(['?', '#']) || host.contains(char::is_whitespace) {
        return false;
    }
    let (name, port) = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((ip, "")) => (ip, None),
            Some((ip, after)) => match after.strip_prefix(':') {
                Some(port) => (ip, Some(port)),
                None => return false,
            },
            None => return false,
        },
        None => match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host, None),
        },
    };
    let port_ok = |p: &str| {
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|n| n != 0)
    };
    // An SRV name has no port: the record supplies it.
    !name.is_empty() && port.is_none_or(|p| !srv && port_ok(p))
}

/// Takes a `mongodb://` or `mongodb+srv://` URI apart. User info runs to the last
/// `@` before the first `/` after `://`, so an unencoded `@` or `?` in the
/// password stays in it (options therefore need the `/`: `mongodb://h/?w=1`);
/// the password is what follows its first `:`, percent-decoded. A `password=`
/// query parameter (any case) is a password too: it is removed from the query
/// and used when the user info has none. A secret parameter the app has no
/// place for (also an `AWS_SESSION_TOKEN` in `authMechanismProperties`) is
/// refused with `config.uri_secret_param_unsupported`; bad syntax
/// (no host, an empty or malformed host, a port on or several hosts in a `+srv`
/// URI, a query segment without `=`, a raw `@` after the hosts) with
/// `config.invalid_uri`, whose `params.reason` names the cause: `scheme`,
/// `unencoded_char` (with `params.at` = `%40` and `params.slash` = `%2F`, how
/// to write `@` and `/` in the user info), `host`, `srv_hosts`,
/// `option_without_value` or `password_encoding`. Neither params nor details
/// ever quote the URI.
pub fn split_mongo_uri(uri: &str) -> NcResult<MongoUriParts> {
    let invalid = |reason: &str, why: &str| {
        NcError::new(codes::CONFIG_INVALID_URI)
            .with_param("reason", reason)
            .with_detail(why)
    };
    let (srv, rest) = mongo_scheme(uri)
        .ok_or_else(|| invalid("scheme", "not a mongodb:// or mongodb+srv:// URI"))?;
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let (user_info, host_list) = match authority.rfind('@') {
        Some(at) => (Some(&authority[..at]), &authority[at + 1..]),
        None => (None, authority),
    };
    let (path, query) = match tail.split_once('?') {
        Some((path, query)) => (path, query),
        None => (tail, ""),
    };
    // Reached when the password held an unencoded `/` (the rest of it then sits
    // in the path or, after a `?`, in the query): refuse rather than keep part
    // of it in the stored URI. A raw `@` in a query value must be `%40`.
    if tail.contains('@') {
        return Err(invalid(
            "unencoded_char",
            "'@' after the host list; percent-encode '@' (%40) and a slash (%2F) in the user info, '@' in options",
        )
        .with_param("at", "%40")
        .with_param("slash", "%2F"));
    }

    let hosts: Vec<String> = host_list.split(',').map(str::to_owned).collect();
    if hosts.iter().any(|h| !valid_mongo_host(h, srv)) {
        return Err(invalid("host", "missing or malformed host"));
    }
    if srv && hosts.len() != 1 {
        return Err(invalid(
            "srv_hosts",
            "a mongodb+srv:// URI names exactly one host",
        ));
    }

    let mut pairs = Vec::new();
    for seg in query.split('&').filter(|seg| !seg.is_empty()) {
        let (k, v) = seg
            .split_once('=')
            .ok_or_else(|| invalid("option_without_value", "query option without '='"))?;
        pairs.push((k.to_owned(), v.to_owned()));
    }
    let key_is = |k: &str, name: &str| {
        percent_decode_str(k)
            .decode_utf8_lossy()
            .eq_ignore_ascii_case(name)
    };
    if let Some(name) = UNSUPPORTED_SECRET_PARAMS
        .iter()
        .find(|name| pairs.iter().any(|(k, _)| key_is(k, name)))
    {
        return Err(unsupported_secret_param(name));
    }
    // MONGODB-AWS (not supported by the app) takes its session token as an
    // `authMechanismProperties` entry: refused like the parameters above.
    if pairs.iter().any(|(k, v)| {
        key_is(k, "authMechanismProperties")
            && percent_decode_str(v)
                .decode_utf8_lossy()
                .to_ascii_uppercase()
                .contains(AWS_SESSION_TOKEN)
    }) {
        return Err(unsupported_secret_param(AWS_SESSION_TOKEN));
    }
    let (in_query, query): (Vec<_>, Vec<_>) =
        pairs.into_iter().partition(|(k, _)| key_is(k, "password"));

    let (username, user_password) = match user_info {
        Some(info) => match info.split_once(':') {
            Some((user, password)) => (user, Some(password)),
            None => (info, None),
        },
        None => ("", None),
    };
    let mut password = None;
    for raw in user_password
        .into_iter()
        .chain(in_query.iter().map(|(_, v)| v.as_str()))
    {
        let decoded = percent_decode_str(raw).decode_utf8().map_err(|_| {
            invalid(
                "password_encoding",
                "the password is not valid percent-encoded UTF-8",
            )
        })?;
        if !decoded.is_empty() {
            password = Some(SecretString::from(decoded.into_owned()));
            break;
        }
    }

    Ok(MongoUriParts {
        srv,
        username: (!username.is_empty()).then(|| username.to_owned()),
        password,
        hosts,
        path: path.to_owned(),
        query,
    })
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
    fn data_source_kind_serde_includes_redis_mongo() {
        for (kind, text) in [
            (DataSourceKind::MySql, "\"MySql\""),
            (DataSourceKind::Postgres, "\"Postgres\""),
            (DataSourceKind::Redis, "\"Redis\""),
            (DataSourceKind::Mongo, "\"Mongo\""),
        ] {
            assert_eq!(serde_json::to_string(&kind).unwrap(), text);
            assert_eq!(serde_json::from_str::<DataSourceKind>(text).unwrap(), kind);
        }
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
    fn split_uri_password_keeps_other_query_segments_byte_for_byte() {
        for (uri, clean) in [
            (
                "postgres://u:p@h/db?application_name=a%20b",
                "postgres://u@h/db?application_name=a%20b",
            ),
            (
                "postgres://u@h/db?application_name=a%20b",
                "postgres://u@h/db?application_name=a%20b",
            ),
            (
                "postgres://u:p@h/db?options=-c%20search_path%3Dx&x=a+b",
                "postgres://u@h/db?options=-c%20search_path%3Dx&x=a+b",
            ),
            (
                "postgres://u@h/db?options=-c%20search_path%3Dx&x=a+b",
                "postgres://u@h/db?options=-c%20search_path%3Dx&x=a+b",
            ),
            (
                "postgres://u@h/db?a=1&password=x&b=a%20b",
                "postgres://u@h/db?a=1&b=a%20b",
            ),
            (
                "postgres://u@h/db?PassWord=x&b=a%20b",
                "postgres://u@h/db?b=a%20b",
            ),
        ] {
            assert_eq!(split_uri_password(uri).unwrap().0, clean, "{uri}");
        }
        // Query values are percent-decoded only: `+` stays `+`, as libpq reads it.
        let (_, p) = split_uri_password("postgres://u@h/db?password=a+b%20c").unwrap();
        assert_eq!(p.unwrap().expose_secret(), "a+b c");
    }

    #[test]
    fn split_uri_password_rejects_sslpassword() {
        let e = split_uri_password("postgres://u@h/db?SSLPassword=k").unwrap_err();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
    }

    #[test]
    fn split_uri_password_rejects_sslpassword_lowercase() {
        let e = split_uri_password("postgres://u@h/db?sslpassword=k").unwrap_err();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
        assert_eq!(e.params["param"], "sslpassword");
    }

    #[test]
    fn split_mongo_multi_host_uri_password() {
        let (u, p) = split_uri_password(
            "mongodb://u:p%40ss@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin",
        )
        .unwrap();
        assert_eq!(
            u,
            "mongodb://u@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin"
        );
        assert_eq!(p.unwrap().expose_secret(), "p@ss");
        let (u, p) = split_uri_password("mongodb+srv://u:p@cluster0.example.net/").unwrap();
        assert_eq!(u, "mongodb+srv://u@cluster0.example.net/");
        assert_eq!(p.unwrap().expose_secret(), "p");
        // '@' inside the password, no password, no user info
        let (u, p) = split_uri_password("mongodb://u:a@b@h/").unwrap();
        assert_eq!(u, "mongodb://u@h/");
        assert_eq!(p.unwrap().expose_secret(), "a@b");
        let (u, p) = split_uri_password("mongodb://u:p?a=b#c@h/?w=1").unwrap();
        assert_eq!(u, "mongodb://u@h/?w=1");
        assert_eq!(p.unwrap().expose_secret(), "p?a=b#c");
        let (u, p) = split_uri_password("mongodb://h1,h2/").unwrap();
        assert_eq!(u, "mongodb://h1,h2/");
        assert!(p.is_none());
    }

    #[test]
    fn split_mongo_uri_parts_and_rebuild() {
        let parts = split_mongo_uri(
            "mongodb://u%3Ax:p%40ss@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin",
        )
        .unwrap();
        assert!(!parts.srv);
        assert_eq!(parts.username.as_deref(), Some("u%3Ax"));
        assert_eq!(parts.password.as_ref().unwrap().expose_secret(), "p@ss");
        assert_eq!(parts.hosts, ["h1:27017", "h2:27017"]);
        assert_eq!(parts.path, "/db");
        assert_eq!(
            parts.query,
            [
                ("replicaSet".to_owned(), "rs0".to_owned()),
                ("authSource".to_owned(), "admin".to_owned())
            ]
        );
        assert_eq!(
            parts.to_uri(),
            "mongodb://u%3Ax@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin"
        );

        let parts = split_mongo_uri("mongodb+srv://cluster0.example.net").unwrap();
        assert!(parts.srv);
        assert!(parts.username.is_none() && parts.password.is_none());
        assert_eq!(parts.hosts, ["cluster0.example.net"]);
        assert_eq!(parts.path, "");
        assert!(parts.query.is_empty());
        assert_eq!(parts.to_uri(), "mongodb+srv://cluster0.example.net");

        // Other query values stay as written.
        for uri in [
            "mongodb://[::1]:27017,%2Ftmp%2Fm.sock/?appName=a%20b&w=majority",
            "mongodb://u@h/?authMechanismProperties=SERVICE_NAME:x,CANONICALIZE_HOST_NAME:true",
            "mongodb://h/?appName=a%40b",
        ] {
            assert_eq!(split_mongo_uri(uri).unwrap().to_uri(), uri, "{uri}");
        }

        // A `password=` parameter is a password too: removed, and used when the
        // user info has none.
        let parts = split_mongo_uri("mongodb://u@h/?PassWord=q%26s&w=1").unwrap();
        assert_eq!(parts.password.as_ref().unwrap().expose_secret(), "q&s");
        assert_eq!(parts.to_uri(), "mongodb://u@h/?w=1");
        let parts = split_mongo_uri("mongodb://u:@h/?password=").unwrap();
        assert!(parts.password.is_none());
        assert_eq!(parts.to_uri(), "mongodb://u@h/");
    }

    #[test]
    fn split_mongo_uri_rejects_bad_syntax() {
        for uri in [
            "mongodb://",
            "mongodb:///db",
            "mongodb://h1,,h2/",
            "mongodb://h:port/",
            "mongodb://h:0/",
            "mongodb://h:1:2/",
            "mongodb://[::1/",
            "mongodb+srv://h1,h2/",
            "mongodb+srv://h:27017/",
            "mongodb://h/?ssl",
            "mongodb://u:p%ff@h/",
            // An unencoded `/` in the password must not leave part of it in the URI.
            "mongodb://u:pa/ss@h/",
            "mongodb://u:12/ss@h/",
            "mongodb://h?w=1",
            "postgres://u:p@h/db",
        ] {
            let e = split_mongo_uri(uri).unwrap_err();
            assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
            let detail = e.detail.unwrap_or_default();
            assert!(!detail.contains("/ss") && !detail.contains("?ss"), "{uri}");
        }
        let e = split_uri_password("mongodb://u:pa/ss@h1,h2/").unwrap_err();
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
    }

    #[test]
    fn split_mongo_uri_refuses_raw_at_after_hosts() {
        // An unencoded `/` then `?` in the password puts the rest of it in the
        // query: a raw `@` anywhere after the hosts is refused, never stored.
        for uri in [
            "mongodb://u:123/abc?def=ghi@h1:27017,h2/db",
            "mongodb://u:a@b/c?x=y@h/",
            "mongodb://u:12/ss?a=b@h/",
            "mongodb://h/?appName=a@b",
        ] {
            for e in [
                split_mongo_uri(uri).unwrap_err(),
                split_uri_password(uri).unwrap_err(),
            ] {
                assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
                assert!(
                    e.detail.unwrap_or_default().find(['/', '?']).is_none(),
                    "{uri}"
                );
            }
        }
    }

    #[test]
    fn split_mongo_uri_refuses_secret_params() {
        for (uri, param) in [
            (
                "mongodb://u@h/?tlsCertificateKeyFilePassword=x",
                "tlsCertificateKeyFilePassword",
            ),
            ("mongodb://u@h/?sslPassword=x", "sslpassword"),
            ("mongodb://h/?proxyHost=p&ProxyPassword=x", "proxyPassword"),
            (
                "mongodb://u:p@h1,h2/?tls=true&TLSCERTIFICATEKEYFILEPASSWORD=x",
                "tlsCertificateKeyFilePassword",
            ),
        ] {
            for e in [
                split_mongo_uri(uri).unwrap_err(),
                split_uri_password(uri).unwrap_err(),
            ] {
                assert_eq!(e.code, "config.uri_secret_param_unsupported", "{uri}");
                assert_eq!(e.params["param"], param, "{uri}");
            }
        }
        // An AWS session token inside authMechanismProperties, encoded or
        // not, in any case, among other properties or in a repeated parameter.
        for uri in [
            "mongodb://h/?authMechanism=MONGODB-AWS&authMechanismProperties=AWS_SESSION_TOKEN:t0k",
            "mongodb://h/?authMechanismProperties=AWS_SESSION_TOKEN%3At0k",
            "mongodb://h/?authMechanismProperties=SERVICE_NAME:mongodb,aws_session_token:t0k",
            "mongodb://h/?authMechanismProperties=SERVICE_NAME:x&AUTHMECHANISMPROPERTIES=AWS%5FSESSION%5FTOKEN:t0k",
            "mongodb+srv://u:p@c.example.net/?authMechanismProperties%3D=x&authMechanismProperties=AWS_SESSION_TOKEN:t0k",
        ] {
            for e in [
                split_mongo_uri(uri).unwrap_err(),
                split_uri_password(uri).unwrap_err(),
            ] {
                assert_eq!(e.code, "config.uri_secret_param_unsupported", "{uri}");
                assert_eq!(e.params["param"], "AWS_SESSION_TOKEN", "{uri}");
                assert!(!format!("{e:?}").contains("t0k"), "{uri}");
            }
        }
        // Other properties are kept.
        let parts =
            split_mongo_uri("mongodb://h/?authMechanismProperties=SERVICE_NAME:mongodb").unwrap();
        assert!(parts.to_uri().contains("SERVICE_NAME:mongodb"));
        // Phase 1 schemes refuse the new name too.
        let e =
            split_uri_password("postgres://u@h/db?tlscertificatekeyfilepassword=x").unwrap_err();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
    }

    #[test]
    fn split_mongo_uri_errors_name_their_cause() {
        for (uri, reason) in [
            ("postgres://h/", "scheme"),
            ("mongodb://u:pa/ss@h/", "unencoded_char"),
            ("mongodb://h/?appName=a@b", "unencoded_char"),
            ("mongodb://h1,,h2/", "host"),
            ("mongodb+srv://h1,h2/", "srv_hosts"),
            ("mongodb://h/?ssl", "option_without_value"),
            ("mongodb://u:p%ff@h/", "password_encoding"),
        ] {
            let e = split_mongo_uri(uri).unwrap_err();
            assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
            assert_eq!(e.params["reason"], reason, "{uri}");
            if reason == "unencoded_char" {
                assert_eq!(e.params["at"], "%40");
                assert_eq!(e.params["slash"], "%2F");
            }
        }
    }

    #[test]
    fn split_uri_password_invalid() {
        let e = split_uri_password("not a uri").unwrap_err();
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
        assert_eq!(e.code, "config.invalid_uri");
    }
}
