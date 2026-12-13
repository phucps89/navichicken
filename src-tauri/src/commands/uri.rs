//! Turns a pasted connection URI into connection settings for the form.

use nc_core::{
    AuthConfig, AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, Environment,
    NcError, NcResult, Timeouts, TlsConfig, TlsMode, codes, split_uri_password,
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
        // Their URIs are not parsed yet: the caller reports `config.invalid_uri`.
        DataSourceKind::Redis | DataSourceKind::Mongo => false,
    }
}

/// Parses `uri` for a `kind` connection.
///
/// A plain single-host URI becomes a TCP endpoint with user, database and TLS
/// settings filled in. URIs the form cannot represent field by field (several
/// hosts, a socket, connection parameters given as query keys) are kept as a
/// URI endpoint. Either way the password, in the user info or in a `password=`
/// parameter, is returned apart and removed from everything else. An empty
/// password counts as none.
pub(crate) fn parse(kind: DataSourceKind, default_port: u16, uri: &str) -> NcResult<Parsed> {
    let url = Url::parse(uri.trim()).map_err(|e| invalid().with_detail(e.to_string()))?;
    if !scheme_matches(kind, url.scheme()) {
        return Err(invalid().with_param("scheme", url.scheme()));
    }

    // Password (user info or `password=`, any case) removed, the rest kept as
    // written; `sslpassword` is refused.
    let (clean, password) = split_uri_password(uri.trim())?;
    let password = password.map(|p| p.expose_secret().to_owned());
    let url = Url::parse(&clean).map_err(|e| invalid().with_detail(e.to_string()))?;
    let username = non_empty(decode(url.username())?);
    let database = non_empty(decode(url.path().trim_start_matches('/'))?);
    let host = match url.host() {
        Some(Host::Domain(d)) => decode(d)?,
        Some(Host::Ipv4(a)) => a.to_string(),
        Some(Host::Ipv6(a)) => a.to_string(),
        None => String::new(),
    };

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
    Ok(Parsed {
        config: ConnectionConfig {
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
            default_database: database,
            tls,
            ssh: None,
            timeouts,
            options,
        },
        password,
    })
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

    #[test]
    fn redis_and_mongo_uris_are_not_parsed_yet() {
        for (kind, port, uri) in [
            (DataSourceKind::Redis, 6379, "redis://h:6379/0"),
            (DataSourceKind::Mongo, 27017, "mongodb://h:27017/db"),
        ] {
            let e = parse(kind, port, uri).err().unwrap();
            assert_eq!(e.code, codes::CONFIG_INVALID_URI, "{uri}");
        }
    }
}
