//! Turns a pasted connection URI into connection settings for the form.

use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment,
    NcError, NcResult, Timeouts, TlsConfig, TlsMode, codes, split_mongo_uri, split_uri_password,
};
use percent_encoding::percent_decode_str;
use secrecy::ExposeSecret;
use std::collections::BTreeMap;
use url::{Host, Url};

/// Settings read from a URI, plus its password (if any) kept apart.
pub(crate) struct Parsed {
    pub config: ConnectionConfig,
    pub password: Option<String>,
}

fn invalid() -> NcError {
    NcError::new(codes::CONFIG_INVALID_URI)
}

fn decode(s: &str) -> NcResult<String> {
    percent_decode_str(s)
        .decode_utf8()
        .map(|c| c.into_owned())
        .map_err(|e| invalid().with_detail(e.to_string()))
}

fn non_empty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

/// Query parameters, percent-decoded the way libpq reads a URI (`+` stays `+`).
fn query_params(url: &Url) -> NcResult<Vec<(String, String)>> {
    url.query()
        .unwrap_or("")
        .split('&')
        .filter(|seg| !seg.is_empty())
        .map(|seg| {
            let (k, v) = seg.split_once('=').unwrap_or((seg, ""));
            Ok((decode(k)?, decode(v)?))
        })
        .collect()
}

/// libpq `sslmode` values.
fn pg_tls_mode(v: &str) -> NcResult<TlsMode> {
    Ok(match v {
        "disable" => TlsMode::Disable,
        "allow" | "prefer" => TlsMode::Prefer,
        "require" => TlsMode::Require,
        "verify-ca" => TlsMode::VerifyCa,
        "verify-full" => TlsMode::VerifyFull,
        _ => return Err(invalid().with_param("sslmode", v)),
    })
}

/// MySQL client `ssl-mode` values (case-insensitive).
fn mysql_tls_mode(v: &str) -> NcResult<TlsMode> {
    Ok(match v.to_ascii_uppercase().replace('-', "_").as_str() {
        "DISABLED" => TlsMode::Disable,
        "PREFERRED" => TlsMode::Prefer,
        "REQUIRED" => TlsMode::Require,
        "VERIFY_CA" => TlsMode::VerifyCa,
        "VERIFY_IDENTITY" => TlsMode::VerifyFull,
        _ => return Err(invalid().with_param("sslmode", v)),
    })
}

fn scheme_matches(kind: DataSourceKind, scheme: &str) -> bool {
    match kind {
        DataSourceKind::MySql => scheme == "mysql",
        DataSourceKind::Postgres => matches!(scheme, "postgres" | "postgresql"),
        DataSourceKind::Redis => matches!(scheme, "redis" | "rediss"),
        DataSourceKind::Mongo => matches!(scheme, "mongodb" | "mongodb+srv"),
    }
}

/// A new connection's settings with everything but these at their defaults.
/// Authentication is by password: one split out of the URI then reaches the
/// server.
fn new_config(
    kind: DataSourceKind,
    name: String,
    endpoint: Endpoint,
    username: Option<String>,
) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId::new(),
        name,
        kind,
        group_id: None,
        environment: Environment::Dev,
        read_only: false,
        endpoint,
        auth: AuthConfig {
            username,
            method: AuthMethod::Password,
        },
        default_database: None,
        tls: TlsConfig::default(),
        ssh: None,
        timeouts: Timeouts::default(),
        options: BTreeMap::new(),
    }
}

/// `redis://` / `rediss://`: always one TCP host. User info goes to the user
/// name and the password; the path (or a `db` parameter) to the `db` option;
/// `rediss://` is `VerifyFull` (`Require` with the `#insecure` fragment),
/// `redis://` is `Disable`. Any other query parameter is refused
/// (`config.invalid_uri`, `params.option`), since the driver reads none.
fn parse_redis(default_port: u16, uri: &str) -> NcResult<Parsed> {
    // Password (user info or `password=`) removed; `sslpassword` is refused.
    let (clean, password) = split_uri_password(uri)?;
    let password = password.map(|p| p.expose_secret().to_owned());
    let url = Url::parse(&clean).map_err(|e| invalid().with_detail(e.to_string()))?;
    let host = host_of(&url)?;
    if host.is_empty() {
        return Err(NcError::new(codes::CONFIG_MISSING_HOST));
    }
    let is_db = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok()
    };
    let mut options = BTreeMap::new();
    match url.path().trim_start_matches('/') {
        "" => {}
        db if is_db(db) => {
            options.insert("db".to_owned(), db.to_owned());
        }
        _ => return Err(invalid().with_detail("the path must be a database number")),
    }
    for (k, v) in query_params(&url)? {
        match k.as_str() {
            "db" if is_db(&v) => {
                options.insert(k, v);
            }
            "db" => return Err(invalid().with_param("option", "db").with_param("value", &v)),
            _ => return Err(invalid().with_param("option", &k)),
        }
    }
    let mut config = new_config(
        DataSourceKind::Redis,
        host.clone(),
        Endpoint::Tcp {
            host,
            port: url.port().unwrap_or(default_port),
        },
        non_empty(decode(url.username())?),
    );
    config.tls.mode = match (url.scheme(), url.fragment()) {
        ("rediss", Some("insecure")) => TlsMode::Require,
        ("rediss", _) => TlsMode::VerifyFull,
        _ => TlsMode::Disable,
    };
    config.options = options;
    Ok(Parsed { config, password })
}

/// The host of a parsed URI, percent-decoded (`""` when it has none).
fn host_of(url: &Url) -> NcResult<String> {
    Ok(match url.host() {
        Some(Host::Domain(d)) => decode(d)?,
        Some(Host::Ipv4(a)) => a.to_string(),
        Some(Host::Ipv6(a)) => a.to_string(),
        None => String::new(),
    })
}

/// One `host[:port]` entry of a MongoDB URI (as [`split_mongo_uri`] checked
/// it): the percent-decoded host, without the brackets of an IPv6 address,
/// and the port if one is given.
pub(crate) fn mongo_host_port(entry: &str) -> NcResult<(String, Option<u16>)> {
    let (host, port) = match entry.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((ip, after)) => (ip, after.strip_prefix(':')),
            None => (rest, None),
        },
        None => match entry.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (entry, None),
        },
    };
    let port = port
        .map(str::parse)
        .transpose()
        .map_err(|_| invalid().with_param("reason", "host"))?;
    Ok((decode(host)?, port))
}

/// Whether a decoded MongoDB host names a Unix domain socket.
pub(crate) fn is_mongo_socket(host: &str) -> bool {
    host.contains('/') || host.ends_with(".sock")
}

/// A boolean URI option (`true` / `false`, any case).
fn uri_bool(key: &str, value: &str) -> NcResult<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(invalid()
            .with_param("option", key)
            .with_param("value", value)),
    }
}

/// `mongodb://` / `mongodb+srv://`, taken apart by [`split_mongo_uri`] (the
/// `url` crate rejects a host list). `authSource`, `replicaSet` and
/// `directConnection` become options. The TLS mode follows what the MongoDB
/// client would do with the URI, which turns TLS on for any `tls*` option:
/// `tlsInsecure`, `tlsAllowInvalidCertificates` or `tlsAllowInvalidHostnames`
/// set to true make it `Require`; `tls`/`ssl=true`, every `+srv` URI or any
/// other `tls*` option make it `VerifyFull`; an explicit `tls`/`ssl=false`
/// makes it `Disable`; no TLS parameter at all leaves the default `Prefer`.
/// `tls=false` with any other `tls*` option, or `tls`/`ssl` both true and
/// false, is `config.invalid_uri` with `params.reason = tls_conflict`.
/// `tlsCAFile` is the CA file. The TLS parameters the form has fields for
/// leave the URI: the form fields are their source of truth afterwards. `tlsCertificateKeyFile` is
/// refused (`config.mongo_client_cert_unsupported`), and so are the SOCKS5
/// proxy parameters (`config.invalid_option`; `proxyPassword` is refused by
/// `split_mongo_uri`). One host without `+srv` and with no other parameter
/// becomes a TCP endpoint; otherwise the URI is kept (without its password and
/// the parameters above), so the driver's option whitelist never sees a
/// parameter it does not know.
fn parse_mongo(default_port: u16, uri: &str) -> NcResult<Parsed> {
    let scheme = uri.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    match scheme.as_deref() {
        Some(s) if scheme_matches(DataSourceKind::Mongo, s) => {}
        Some(s)
            if !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b)) =>
        {
            return Err(invalid().with_param("scheme", s));
        }
        _ => return Err(invalid().with_detail("not a mongodb:// or mongodb+srv:// URI")),
    }
    let mut parts = split_mongo_uri(uri)?;
    let password = parts.password.take().map(|p| p.expose_secret().to_owned());
    // Kept percent-encoded in the URI, stored decoded in the form field.
    let username = parts
        .username
        .as_deref()
        .map(decode)
        .transpose()?
        .and_then(non_empty);
    let database = non_empty(decode(parts.path.trim_start_matches('/'))?);

    let mut options = BTreeMap::new();
    // Values of `tls` / `ssl`, whether any other `tls*` option is present, and
    // whether one of them skips certificate checks.
    let mut tls_flags = Vec::new();
    let mut other_tls = false;
    let mut insecure = false;
    let mut ca_cert_path = None;
    let mut kept = Vec::new();
    for (raw_key, raw_value) in std::mem::take(&mut parts.query) {
        let key = decode(&raw_key)?;
        // Decoded only for the parameters read here; the others stay as written.
        let value = || decode(&raw_value);
        match key.to_ascii_lowercase().as_str() {
            "authsource" => {
                options.insert("authSource".to_owned(), value()?);
            }
            "replicaset" => {
                options.insert("replicaSet".to_owned(), value()?);
            }
            "directconnection" => {
                let direct = uri_bool(&key, &value()?)?;
                options.insert("directConnection".to_owned(), direct.to_string());
            }
            "tls" | "ssl" => tls_flags.push(uri_bool(&key, &value()?)?),
            "tlsinsecure" | "tlsallowinvalidcertificates" | "tlsallowinvalidhostnames" => {
                other_tls = true;
                insecure |= uri_bool(&key, &value()?)?;
            }
            "tlscafile" => {
                other_tls = true;
                ca_cert_path = Some(value()?.into());
            }
            "tlscertificatekeyfile" => {
                return Err(NcError::new(codes::CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED));
            }
            // Another TLS option (`tlsDisableOCSPEndpointCheck`, ...): the
            // client turns TLS on for it; it stays in the URI.
            k if k.starts_with("tls") => {
                other_tls = true;
                kept.push((raw_key, raw_value));
            }
            "proxyhost" | "proxyport" | "proxyusername" => {
                return Err(NcError::new(codes::CONFIG_INVALID_OPTION)
                    .with_param("key", &key)
                    .with_param("value", value()?));
            }
            _ => kept.push((raw_key, raw_value)),
        }
    }
    let tls_on = tls_flags.contains(&true);
    let tls_off = tls_flags.contains(&false);
    if tls_off && (tls_on || other_tls) {
        return Err(invalid().with_param("reason", "tls_conflict"));
    }
    let mode = if insecure {
        TlsMode::Require
    } else if tls_on || other_tls || parts.srv {
        TlsMode::VerifyFull
    } else if tls_off {
        TlsMode::Disable
    } else {
        TlsMode::Prefer
    };
    let tls = TlsConfig {
        mode,
        ca_cert_path,
        ..TlsConfig::default()
    };

    let (first_host, first_port) = mongo_host_port(&parts.hosts[0])?;
    let single_tcp =
        !parts.srv && parts.hosts.len() == 1 && kept.is_empty() && !is_mongo_socket(&first_host);
    let endpoint = if single_tcp {
        Endpoint::Tcp {
            host: first_host.clone(),
            port: first_port.unwrap_or(default_port),
        }
    } else {
        parts.query = kept;
        Endpoint::Uri {
            uri: parts.to_uri(),
        }
    };
    let name = match &database {
        Some(db) => format!("{db}@{first_host}"),
        None => first_host,
    };
    let mut config = new_config(DataSourceKind::Mongo, name, endpoint, username);
    config.default_database = database;
    config.tls = tls;
    config.options = options;
    Ok(Parsed { config, password })
}

/// Parses `uri` for a `kind` connection.
///
/// A plain single-host URI becomes a TCP endpoint with user, database and TLS
/// settings filled in. URIs the form cannot represent field by field (several
/// hosts, a socket, connection parameters given as query keys) are kept as a
/// URI endpoint. Either way the password, in the user info or in a `password=`
/// parameter, is returned apart and removed from everything else. An empty
/// password counts as none. Redis and MongoDB URIs: see [`parse_redis`] and
/// [`parse_mongo`].
pub(crate) fn parse(kind: DataSourceKind, default_port: u16, uri: &str) -> NcResult<Parsed> {
    // Before `Url::parse`, which rejects a host list such as `h1:27017,h2:27017`.
    if kind == DataSourceKind::Mongo {
        return parse_mongo(default_port, uri.trim());
    }
    let url = Url::parse(uri.trim()).map_err(|e| invalid().with_detail(e.to_string()))?;
    if !scheme_matches(kind, url.scheme()) {
        return Err(invalid().with_param("scheme", url.scheme()));
    }
    if kind == DataSourceKind::Redis {
        return parse_redis(default_port, uri.trim());
    }

    // Password (user info or `password=`, any case) removed, the rest kept as
    // written; `sslpassword` is refused.
    let (clean, password) = split_uri_password(uri.trim())?;
    let password = password.map(|p| p.expose_secret().to_owned());
    let url = Url::parse(&clean).map_err(|e| invalid().with_detail(e.to_string()))?;
    let username = non_empty(decode(url.username())?);
    let database = non_empty(decode(url.path().trim_start_matches('/'))?);
    let host = host_of(&url)?;

    let mut tls = TlsConfig::default();
    let mut timeouts = Timeouts::default();
    let mut options = BTreeMap::new();
    // Parameters only the driver's own URI parser understands.
    let mut keep_uri = host.is_empty() || host.contains(',');
    for (k, v) in query_params(&url)? {
        match (kind, k.as_str()) {
            (DataSourceKind::Postgres, "sslmode") => tls.mode = pg_tls_mode(&v)?,
            (DataSourceKind::MySql, "ssl-mode" | "sslmode") => tls.mode = mysql_tls_mode(&v)?,
            (DataSourceKind::Postgres, "sslrootcert") => tls.ca_cert_path = Some(v.clone().into()),
            (DataSourceKind::Postgres, "connect_timeout") => match v.parse() {
                Ok(secs) => timeouts.connect_secs = secs,
                Err(_) => return Err(invalid().with_param("connect_timeout", &v)),
            },
            (
                DataSourceKind::Postgres,
                "host" | "hostaddr" | "port" | "user" | "dbname" | "options",
            )
            | (DataSourceKind::MySql, "socket") => keep_uri = true,
            _ => {
                options.insert(k, v);
            }
        }
    }

    let endpoint = if keep_uri {
        options.clear();
        Endpoint::Uri { uri: clean }
    } else {
        Endpoint::Tcp {
            host: host.clone(),
            port: url.port().unwrap_or(default_port),
        }
    };
    let name = match (&database, host.is_empty()) {
        (_, true) => database.clone().unwrap_or_default(),
        (Some(db), false) => format!("{db}@{host}"),
        (None, false) => host,
    };
    let mut config = new_config(kind, name, endpoint, username);
    config.default_database = database;
    config.tls = tls;
    config.timeouts = timeouts;
    config.options = options;
    Ok(Parsed { config, password })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mysql(uri: &str) -> Parsed {
        parse(DataSourceKind::MySql, 3306, uri).unwrap()
    }

    fn pg(uri: &str) -> Parsed {
        parse(DataSourceKind::Postgres, 5432, uri).unwrap()
    }

    #[test]
    fn mysql_uri_fills_tcp_fields_and_splits_password() {
        let p = mysql(
            "mysql://app:p%40ss@db.example.com:3307/shop?ssl-mode=VERIFY_IDENTITY&charset=utf8mb4",
        );
        assert_eq!(p.password.as_deref(), Some("p@ss"));
        let c = &p.config;
        assert_eq!(
            c.endpoint,
            Endpoint::Tcp {
                host: "db.example.com".into(),
                port: 3307
            }
        );
        assert_eq!(c.auth.username.as_deref(), Some("app"));
        assert_eq!(c.default_database.as_deref(), Some("shop"));
        assert_eq!(c.tls.mode, TlsMode::VerifyFull);
        assert_eq!(c.options["charset"], "utf8mb4");
        assert_eq!(c.name, "shop@db.example.com");
        assert_eq!(c.kind, DataSourceKind::MySql);
    }

    #[test]
    fn empty_password_is_no_password() {
        let p = mysql("mysql://u:@h/db");
        assert_eq!(p.password, None);
        assert_eq!(p.config.auth.username.as_deref(), Some("u"));
        assert_eq!(mysql("mysql://u@h").password, None);
        assert_eq!(pg("postgres://u@h/db?password=").password, None);
    }

    #[test]
    fn default_port_and_ipv6_host() {
        let p = pg("postgresql://[::1]/app?sslmode=require&connect_timeout=5");
        assert_eq!(
            p.config.endpoint,
            Endpoint::Tcp {
                host: "::1".into(),
                port: 5432
            }
        );
        assert_eq!(p.config.tls.mode, TlsMode::Require);
        assert_eq!(p.config.timeouts.connect_secs, 5);
        assert_eq!(p.config.auth.username, None);
    }

    #[test]
    fn password_query_parameter_is_split_out() {
        let p = pg("postgres://u@h/db?password=s3cret&application_name=x");
        assert_eq!(p.password.as_deref(), Some("s3cret"));
        assert!(!p.config.options.contains_key("password"));
        assert_eq!(p.config.options["application_name"], "x");
    }

    #[test]
    fn uris_the_form_cannot_show_stay_uris_without_password() {
        let p = pg("postgres://u:pw@h1,h2/db?password=other&target_session_attrs=read-write");
        assert_eq!(p.password.as_deref(), Some("pw"));
        let Endpoint::Uri { uri } = &p.config.endpoint else {
            panic!("{:?}", p.config.endpoint)
        };
        assert!(!uri.contains("pw") && !uri.contains("other"), "{uri}");
        assert!(uri.contains("target_session_attrs=read-write"), "{uri}");
        assert!(p.config.options.is_empty());

        let p = mysql("mysql://root:pw@localhost/shop?socket=%2Ftmp%2Fmysql.sock");
        let Endpoint::Uri { uri } = &p.config.endpoint else {
            panic!("{:?}", p.config.endpoint)
        };
        assert!(!uri.contains("pw"), "{uri}");
        assert!(uri.contains("socket="), "{uri}");
        assert_eq!(p.password.as_deref(), Some("pw"));
    }

    #[test]
    fn socket_uri_without_host_is_kept_without_its_password() {
        let p = pg("postgres:///shop?host=%2Fvar%2Frun%2Fpostgresql&password=pw");
        assert_eq!(p.password.as_deref(), Some("pw"));
        let Endpoint::Uri { uri } = &p.config.endpoint else {
            panic!("{:?}", p.config.endpoint)
        };
        assert!(!uri.contains("pw"), "{uri}");
        assert!(uri.contains("host="), "{uri}");
        assert_eq!(p.config.name, "shop");
    }

    #[test]
    fn kept_uris_keep_their_query_byte_for_byte() {
        for (uri, kept) in [
            (
                "postgres://u:pw@h1,h2/db?application_name=a%20b&options=-c%20search_path%3Dx",
                "postgres://u@h1,h2/db?application_name=a%20b&options=-c%20search_path%3Dx",
            ),
            (
                "postgres://u@h1,h2/db?a=1&PASSWORD=pw&b=a%20b",
                "postgres://u@h1,h2/db?a=1&b=a%20b",
            ),
        ] {
            let p = pg(uri);
            assert_eq!(p.config.endpoint, Endpoint::Uri { uri: kept.into() });
            assert_eq!(p.password.as_deref(), Some("pw"));
        }
        // Option values are read like libpq reads them: `+` is not a space.
        let p = pg("postgres://u@h/db?application_name=a+b%20c");
        assert_eq!(p.config.options["application_name"], "a+b c");
        let e = parse(
            DataSourceKind::Postgres,
            5432,
            "postgres://u@h/db?SslPassword=k",
        )
        .err()
        .unwrap();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
    }

    #[test]
    fn wrong_scheme_or_bad_values_are_invalid() {
        let e = parse(DataSourceKind::MySql, 3306, "postgres://u@h/db")
            .err()
            .unwrap();
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
        assert_eq!(e.params["scheme"], "postgres");
        for bad in [
            "not a uri",
            "postgres://h/db?sslmode=bogus",
            "postgres://h/db?connect_timeout=x",
        ] {
            let e = parse(DataSourceKind::Postgres, 5432, bad).err().unwrap();
            assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{bad}");
        }
    }

    fn redis(uri: &str) -> Parsed {
        parse(DataSourceKind::Redis, 6379, uri).unwrap()
    }

    fn mongo(uri: &str) -> Parsed {
        parse(DataSourceKind::Mongo, 27017, uri).unwrap()
    }

    fn mongo_err(uri: &str) -> NcError {
        parse(DataSourceKind::Mongo, 27017, uri).err().unwrap()
    }

    fn kept_uri(p: &Parsed) -> &str {
        match &p.config.endpoint {
            Endpoint::Uri { uri } => uri,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_rediss_uri_fills_tls_db_and_password() {
        let p = redis("rediss://alice:p%40ss@cache.example:6380/4");
        assert_eq!(p.password.as_deref(), Some("p@ss"));
        let c = &p.config;
        assert_eq!(c.kind, DataSourceKind::Redis);
        assert_eq!(
            c.endpoint,
            Endpoint::Tcp {
                host: "cache.example".into(),
                port: 6380
            }
        );
        assert_eq!(c.tls.mode, TlsMode::VerifyFull);
        assert_eq!(c.options.len(), 1);
        assert_eq!(c.options["db"], "4");
        assert_eq!(c.auth.username.as_deref(), Some("alice"));
        assert_eq!(c.auth.method, AuthMethod::Password);
        assert_eq!(c.default_database, None);
        assert_eq!(c.name, "cache.example");
        // The stored settings hold no password anywhere.
        let stored = serde_json::to_string(c).unwrap();
        assert!(
            !stored.contains("p@ss") && !stored.contains("p%40ss"),
            "{stored}"
        );
    }

    #[test]
    fn parse_redis_insecure_fragment_is_require() {
        let p = redis("rediss://cache.example#insecure");
        assert_eq!(p.config.tls.mode, TlsMode::Require);
        assert_eq!(
            p.config.endpoint,
            Endpoint::Tcp {
                host: "cache.example".into(),
                port: 6379
            }
        );
        assert_eq!(p.password, None);
        assert_eq!(p.config.auth.username, None);
        assert!(p.config.options.is_empty());
        // Plain `redis://` is plaintext.
        let p = redis("redis://:only-pw@[::1]/0");
        assert_eq!(p.config.tls.mode, TlsMode::Disable);
        assert_eq!(p.password.as_deref(), Some("only-pw"));
        assert_eq!(p.config.auth.username, None);
        assert_eq!(
            p.config.endpoint,
            Endpoint::Tcp {
                host: "::1".into(),
                port: 6379
            }
        );
        assert_eq!(p.config.options["db"], "0");
    }

    #[test]
    fn parse_redis_query_password_and_db_and_bad_parts() {
        let p = redis("redis://u@h/?password=s3cret&db=2");
        assert_eq!(p.password.as_deref(), Some("s3cret"));
        assert_eq!(p.config.options["db"], "2");
        for bad in [
            "redis://h/abc",
            "redis://h/1/2",
            "redis://h/?db=x",
            "redis://h/?protocol=resp3",
            "redis:///0",
        ] {
            let e = parse(DataSourceKind::Redis, 6379, bad).err().unwrap();
            assert!(
                [codes::CONFIG_INVALID_URI, codes::CONFIG_MISSING_HOST].contains(&e.code.as_str()),
                "{bad}: {e:?}"
            );
        }
        let e = parse(DataSourceKind::Redis, 6379, "mongodb://h/")
            .err()
            .unwrap();
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
        assert_eq!(e.params["scheme"], "mongodb");
    }

    #[test]
    fn parse_mongo_srv_uri_keeps_uri_endpoint_and_splits_password() {
        let p =
            mongo("mongodb+srv://u:p@cluster0.example.net/shop?authSource=admin&retryWrites=true");
        assert_eq!(
            p.config.endpoint,
            Endpoint::Uri {
                uri: "mongodb+srv://u@cluster0.example.net/shop?retryWrites=true".into()
            }
        );
        assert_eq!(p.config.options.len(), 1);
        assert_eq!(p.config.options["authSource"], "admin");
        assert_eq!(p.config.tls.mode, TlsMode::VerifyFull);
        assert_eq!(p.password.as_deref(), Some("p"));
        assert_eq!(p.config.auth.username.as_deref(), Some("u"));
        assert_eq!(p.config.auth.method, AuthMethod::Password);
        assert_eq!(p.config.default_database.as_deref(), Some("shop"));
        assert_eq!(p.config.kind, DataSourceKind::Mongo);
        assert_eq!(p.config.name, "shop@cluster0.example.net");
    }

    #[test]
    fn parse_mongo_multi_host_moves_replica_set_and_tls() {
        let p = mongo("mongodb://u:p@h1:27017,h2:27017/db?replicaSet=rs0&tls=true");
        assert_eq!(
            p.config.endpoint,
            Endpoint::Uri {
                uri: "mongodb://u@h1:27017,h2:27017/db".into()
            }
        );
        assert_eq!(p.config.options["replicaSet"], "rs0");
        assert_eq!(p.config.tls.mode, TlsMode::VerifyFull);
        assert_eq!(p.password.as_deref(), Some("p"));

        // The Review Focus URI: password with `%40`, replica set and auth source.
        let p = mongo("mongodb://u:p%40ss@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin");
        assert_eq!(kept_uri(&p), "mongodb://u@h1:27017,h2:27017/db");
        assert_eq!(p.password.as_deref(), Some("p@ss"));
        assert_eq!(p.config.options["authSource"], "admin");
        assert_eq!(p.config.tls.mode, TlsMode::Prefer);
    }

    #[test]
    fn parse_mongo_single_host_with_extra_params_keeps_uri() {
        let p = mongo("mongodb://h:27017/db?retryWrites=true&w=majority");
        assert_eq!(
            p.config.endpoint,
            Endpoint::Uri {
                uri: "mongodb://h:27017/db?retryWrites=true&w=majority".into()
            }
        );
        assert!(p.config.options.is_empty());
        assert_eq!(p.password, None);
    }

    #[test]
    fn parse_mongo_single_host_with_known_params_is_tcp() {
        let p = mongo(
            "mongodb://app%40corp:pw@db.example:27018/shop?authSource=admin&directConnection=TRUE\
             &tlsInsecure=true&tlsCAFile=%2Fetc%2Fca.pem",
        );
        assert_eq!(
            p.config.endpoint,
            Endpoint::Tcp {
                host: "db.example".into(),
                port: 27018
            }
        );
        // The user name is stored decoded, never still percent-encoded.
        assert_eq!(p.config.auth.username.as_deref(), Some("app@corp"));
        assert_eq!(p.config.options["authSource"], "admin");
        assert_eq!(p.config.options["directConnection"], "true");
        assert_eq!(p.config.tls.mode, TlsMode::Require);
        assert_eq!(
            p.config.tls.ca_cert_path.as_deref(),
            Some(std::path::Path::new("/etc/ca.pem"))
        );
        assert_eq!(p.password.as_deref(), Some("pw"));

        let p = mongo("mongodb://[::1]/");
        assert_eq!(
            p.config.endpoint,
            Endpoint::Tcp {
                host: "::1".into(),
                port: 27017
            }
        );
        assert_eq!(p.config.tls.mode, TlsMode::Prefer);
        assert_eq!(p.config.default_database, None);
        assert_eq!(p.config.name, "::1");

        // TLS options are removed from a kept URI too.
        let p = mongo("mongodb://u%40corp@h1,h2/?ssl=true&tlsAllowInvalidCertificates=true&w=1");
        assert_eq!(kept_uri(&p), "mongodb://u%40corp@h1,h2/?w=1");
        assert_eq!(p.config.auth.username.as_deref(), Some("u@corp"));
        assert_eq!(p.config.tls.mode, TlsMode::Require);
        let p = mongo("mongodb://h/?tls=false");
        assert_eq!(p.config.tls.mode, TlsMode::Disable);
        assert!(matches!(p.config.endpoint, Endpoint::Tcp { .. }));
    }

    fn mongo_tls(uri: &str) -> TlsMode {
        mongo(uri).config.tls.mode
    }

    #[test]
    fn parse_mongo_tls_options_without_tls_true_are_not_plaintext() {
        // Review finding I1: the MongoDB client turns TLS on for any `tls*`
        // option, so the stored settings must not say `Disable`.
        let p = mongo("mongodb://h/?tlsCAFile=%2Fetc%2Fca.pem");
        assert_eq!(p.config.tls.mode, TlsMode::VerifyFull);
        assert_eq!(
            p.config.tls.ca_cert_path.as_deref(),
            Some(std::path::Path::new("/etc/ca.pem"))
        );
        assert!(matches!(p.config.endpoint, Endpoint::Tcp { .. }));
        let p = mongo("mongodb://h1,h2/?tlsAllowInvalidCertificates=false");
        assert_eq!(p.config.tls.mode, TlsMode::VerifyFull);
        assert_eq!(kept_uri(&p), "mongodb://h1,h2/");
    }

    #[test]
    fn parse_mongo_tls_rule_a_explicit_false_is_disable() {
        for uri in ["mongodb://h/?tls=false", "mongodb://h1,h2/?SSL=False&w=1"] {
            assert_eq!(mongo_tls(uri), TlsMode::Disable, "{uri}");
        }
        // Every `+srv` URI is TLS (the brief); an explicit `tls=false` does not
        // change that.
        let p = mongo("mongodb+srv://c.example/?tls=false");
        assert_eq!(p.config.tls.mode, TlsMode::VerifyFull);
        assert_eq!(kept_uri(&p), "mongodb+srv://c.example/");
    }

    #[test]
    fn parse_mongo_tls_rule_b_insecure_is_require() {
        for uri in [
            "mongodb://h/?tlsInsecure=true",
            "mongodb://h/?TLSALLOWINVALIDCERTIFICATES=TRUE",
            "mongodb://h/?tlsAllowInvalidHostnames=true",
            "mongodb://h/?tls=true&tlsInsecure=true",
            "mongodb+srv://c.example/?tlsAllowInvalidCertificates=true",
        ] {
            assert_eq!(mongo_tls(uri), TlsMode::Require, "{uri}");
        }
    }

    #[test]
    fn parse_mongo_tls_rule_c_tls_on_is_verify_full() {
        for uri in [
            "mongodb://h/?tls=true",
            "mongodb://h/?Ssl=TRUE",
            "mongodb+srv://c.example/",
            "mongodb://h/?TLSCAFILE=ca.pem",
            "mongodb://h/?tlsAllowInvalidCertificates=false",
            "mongodb://h/?tlsAllowInvalidHostnames=false",
            "mongodb://h/?tlsInsecure=false",
            "mongodb://h/?tlsDisableOCSPEndpointCheck=true",
        ] {
            assert_eq!(mongo_tls(uri), TlsMode::VerifyFull, "{uri}");
        }
        // A `tls*` option the form has no field for stays in the URI.
        let p = mongo("mongodb://h/?tlsDisableOCSPEndpointCheck=true");
        assert_eq!(
            kept_uri(&p),
            "mongodb://h/?tlsDisableOCSPEndpointCheck=true"
        );
    }

    #[test]
    fn parse_mongo_tls_rule_d_no_tls_parameter_is_prefer() {
        for uri in [
            "mongodb://h/",
            "mongodb://u:p@h:27018/db?authSource=admin",
            "mongodb://h1,h2/?replicaSet=rs0&w=majority",
        ] {
            assert_eq!(mongo_tls(uri), TlsMode::Prefer, "{uri}");
        }
    }

    #[test]
    fn parse_mongo_tls_rule_e_conflicts_are_invalid() {
        for uri in [
            "mongodb://h/?tls=false&tlsCAFile=ca.pem",
            "mongodb://h/?tls=false&tlsInsecure=true",
            "mongodb://h/?tls=true&ssl=false",
            "mongodb://h/?SSL=false&tlsAllowInvalidCertificates=false",
            "mongodb+srv://c.example/?tls=false&tlsCAFile=ca.pem",
        ] {
            let e = mongo_err(uri);
            assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
            assert_eq!(e.params["reason"], "tls_conflict", "{uri}");
        }
    }

    #[test]
    fn parse_mongo_rejects_client_cert_file() {
        let e = mongo_err("mongodb://h/?tls=true&tlsCertificateKeyFile=%2Fk.pem");
        assert_eq!(e.code, codes::CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED);
        let e = mongo_err("mongodb://u:p@h1,h2/?TLSCERTIFICATEKEYFILE=k.pem");
        assert_eq!(e.code, codes::CONFIG_MONGO_CLIENT_CERT_UNSUPPORTED);
    }

    #[test]
    fn parse_mongo_refuses_proxy_parameters() {
        for (uri, key) in [
            ("mongodb://h/?proxyHost=p.example", "proxyHost"),
            ("mongodb://h1,h2/?proxyPort=1080", "proxyPort"),
            (
                "mongodb+srv://c.example/?proxyUsername=bob",
                "proxyUsername",
            ),
        ] {
            let e = mongo_err(uri);
            assert_eq!(e.code, codes::CONFIG_INVALID_OPTION, "{uri}");
            assert_eq!(e.params["key"], key, "{uri}");
        }
        // The proxy password is a secret the app has no place for.
        let e = mongo_err("mongodb://h/?proxyHost=p&proxyPassword=hunter2");
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
        assert!(!format!("{e:?}").contains("hunter2"));
    }

    #[test]
    fn parse_mongo_invalid_uri_names_its_cause() {
        // An unencoded '/' in the password, or '@' after the hosts.
        for uri in ["mongodb://u:pa/ss@h/", "mongodb://h/?appName=a@b"] {
            let e = mongo_err(uri);
            assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
            assert_eq!(e.params["reason"], "unencoded_char", "{uri}");
            assert_eq!(e.params["at"], "%40", "{uri}");
            assert_eq!(e.params["slash"], "%2F", "{uri}");
            assert!(!format!("{e:?}").contains("ss"), "{uri}");
        }
        let e = mongo_err("mongodb+srv://h:27017/");
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
        assert_eq!(e.params["reason"], "host");
        let e = mongo_err("mongodb://h/?directConnection=maybe");
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
        assert_eq!(e.params["option"], "directConnection");
        let e = mongo_err("postgres://h/db");
        assert_eq!(e.code, codes::CONFIG_INVALID_URI);
        assert_eq!(e.params["scheme"], "postgres");
    }
}
