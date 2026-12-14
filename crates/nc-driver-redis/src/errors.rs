//! `redis::RedisError` → `NcError`.
//!
//! `detail` keeps the server's own text (`ERR DB index is out of range`).
//! The connection setup and the commands this crate sends itself never put a
//! secret there. But Redis quotes arguments in some error replies (`ERR
//! unknown command 'x', with args beginning with: …`, a failing `ACL
//! SETUSER` rule), so the console masks, in every error text it returns, the
//! arguments the nc-core redaction masks in the line it sent
//! (`crate::console::Secrets`). What that redaction does not recognise (a
//! typo such as `AUHT s3cret`) is not masked, here or in history.

use std::error::Error as StdError;
use std::io;
use std::sync::Arc;

use nc_core::{NcError, codes};
use redis::{ErrorKind, RedisError, ServerErrorKind};

/// Maps an error from a call (or from setting a connection up). A pipeline
/// or `MULTI`/`EXEC` transaction whose commands failed is mapped as its first
/// failed command (`WRONGTYPE` → `redis.wrong_type`, `NOPERM` →
/// `redis.noperm`...).
pub(crate) fn map_err(e: &RedisError) -> NcError {
    match first_server_error(e) {
        Some(first) => map_one(&first),
        None => map_one(e),
    }
}

/// The first error reply inside a pipeline's replies, `EXEC`'s replies or
/// an aborted `EXEC`, as an error of its own (redis-rs reports those as one
/// error with neither the code nor the kind of the replies). A plain error
/// reply comes back as itself; anything else (I/O, client side) as `None`.
fn first_server_error(e: &RedisError) -> Option<RedisError> {
    let errors = e.clone().into_server_errors()?;
    errors.first().map(|(_, err)| RedisError::from(err.clone()))
}

fn map_one(e: &RedisError) -> NcError {
    let detail = detail(e);
    if has_rustls_error(e) {
        return NcError::new(codes::TLS_HANDSHAKE_FAILED).with_detail(detail);
    }
    let code = e.code().unwrap_or_default();
    let mapped = match e.kind() {
        ErrorKind::AuthenticationFailed => NcError::new(codes::DB_AUTH_FAILED),
        _ if matches!(code, "WRONGPASS" | "NOAUTH") => NcError::new(codes::DB_AUTH_FAILED),
        ErrorKind::Server(ServerErrorKind::ResponseError)
            if detail.contains("DB index is out of range") =>
        {
            NcError::new(codes::DB_UNKNOWN_DATABASE)
        }
        ErrorKind::Server(ServerErrorKind::CrossSlot) => NcError::new(codes::REDIS_CROSSSLOT),
        _ if code == "WRONGTYPE" => NcError::new(codes::REDIS_WRONG_TYPE),
        _ if code == "NOPERM" => NcError::new(codes::REDIS_NOPERM),
        ErrorKind::Io => io_error(e),
        ErrorKind::ClusterConnectionNotFound => NcError::new(codes::DB_CONNECT_FAILED),
        _ => {
            // A server error reply carries its prefix (`ERR`, `BUSY`,
            // `READONLY`...); a client-side failure its category.
            let prefix = e.code().unwrap_or_else(|| e.category());
            NcError::new(codes::DB_SERVER_ERROR).with_param("prefix", prefix)
        }
    };
    mapped.with_detail(detail)
}

/// Whether the server (or redis-rs, before sending) refused the call without
/// running it, so sending it again is safe whatever it is: a cluster
/// redirection or a cluster that is briefly unavailable, or no connection to
/// the node that owns the slot yet.
pub(crate) fn not_run(e: &RedisError) -> bool {
    matches!(
        e.kind(),
        ErrorKind::Server(
            ServerErrorKind::Moved
                | ServerErrorKind::Ask
                | ServerErrorKind::TryAgain
                | ServerErrorKind::ClusterDown
                | ServerErrorKind::MasterDown
        ) | ErrorKind::ClusterConnectionNotFound
    )
}

/// Like [`map_err`], for an error while connecting: a connection the server
/// drops during the handshake is a failed connect, not a lost session.
pub(crate) fn connect_err(e: &RedisError) -> NcError {
    let mut mapped = map_err(e);
    if mapped.code == codes::SESSION_CONNECTION_LOST {
        mapped.code = codes::DB_CONNECT_FAILED.to_owned();
    }
    mapped
}

/// Maps an I/O error of a TCP dial (refused, unreachable, unknown host...).
pub(crate) fn dial_err(e: &io::Error) -> NcError {
    let code = if e.kind() == io::ErrorKind::TimedOut {
        codes::DB_TIMEOUT
    } else {
        codes::DB_CONNECT_FAILED
    };
    NcError::new(code).with_detail(e.to_string())
}

/// An I/O failure: refused or unreachable → `db.connect_failed`, timed out →
/// `db.timeout`, anything else (reset, broken pipe, the connection task
/// gone) → `session.connection_lost`.
fn io_error(e: &RedisError) -> NcError {
    let Some(io) = e
        .source()
        .and_then(|s| unwrap_arc(s).downcast_ref::<io::Error>())
    else {
        // redis-rs reports a terminated connection task as an I/O kind
        // without an underlying `io::Error`.
        return NcError::new(codes::SESSION_CONNECTION_LOST);
    };
    match io.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => NcError::new(codes::DB_TIMEOUT),
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::HostUnreachable
        | io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::AddrNotAvailable
        | io::ErrorKind::NotFound => NcError::new(codes::DB_CONNECT_FAILED),
        _ => NcError::new(codes::SESSION_CONNECTION_LOST),
    }
}

/// The server's text (`<PREFIX> <message>`) when the error is a reply,
/// otherwise redis-rs's description.
fn detail(e: &RedisError) -> String {
    match (e.kind(), e.code(), e.detail()) {
        (ErrorKind::Io, _, _) => e.to_string(),
        (_, Some(code), Some(text)) => format!("{code} {text}"),
        _ => e.to_string(),
    }
}

/// Whether a rustls error (a failed TLS handshake or certificate check) is
/// somewhere in the source chain, also inside an `io::Error`.
pub(crate) fn has_rustls_error(e: &(dyn StdError + 'static)) -> bool {
    let mut cur: Option<&(dyn StdError + 'static)> = Some(e);
    while let Some(err) = cur.map(unwrap_arc) {
        if err.is::<rustls::Error>() {
            return true;
        }
        if let Some(inner) = err.downcast_ref::<io::Error>().and_then(io::Error::get_ref)
            && has_rustls_error(inner)
        {
            return true;
        }
        cur = err.source();
    }
    false
}

/// redis-rs keeps an underlying error as `Arc<dyn Error>` and hands the
/// `Arc` itself out as the source; look through it.
fn unwrap_arc<'a>(err: &'a (dyn StdError + 'static)) -> &'a (dyn StdError + 'static) {
    match err.downcast_ref::<Arc<dyn StdError + Send + Sync>>() {
        Some(inner) => &**inner,
        None => err,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis::make_extension_error;

    fn ext(code: &str, text: &str) -> RedisError {
        make_extension_error(code.to_owned(), Some(text.to_owned()))
    }

    fn server(kind: ErrorKind, text: &str) -> RedisError {
        RedisError::from((
            kind,
            "An error was signalled by the server",
            text.to_owned(),
        ))
    }

    #[test]
    fn auth_errors() {
        let e = map_err(&RedisError::from((
            ErrorKind::AuthenticationFailed,
            "Password authentication failed",
        )));
        assert_eq!(e.code, codes::DB_AUTH_FAILED);
        let e = map_err(&ext(
            "WRONGPASS",
            "invalid username-password pair or user is disabled.",
        ));
        assert_eq!(e.code, codes::DB_AUTH_FAILED);
        assert_eq!(
            e.detail.as_deref(),
            Some("WRONGPASS invalid username-password pair or user is disabled.")
        );
        assert_eq!(
            map_err(&ext("NOAUTH", "Authentication required.")).code,
            codes::DB_AUTH_FAILED
        );
    }

    #[test]
    fn unknown_database() {
        // As redis-rs reports a refused SELECT while setting a connection up.
        let e = map_err(&server(
            ErrorKind::Server(ServerErrorKind::ResponseError),
            "DB index is out of range",
        ));
        assert_eq!(e.code, codes::DB_UNKNOWN_DATABASE);
        assert_eq!(e.detail.as_deref(), Some("ERR DB index is out of range"));
    }

    #[test]
    fn redis_specific_errors() {
        let e = map_err(&ext(
            "WRONGTYPE",
            "Operation against a key holding the wrong kind of value",
        ));
        assert_eq!(e.code, codes::REDIS_WRONG_TYPE);
        assert_eq!(
            e.detail.as_deref(),
            Some("WRONGTYPE Operation against a key holding the wrong kind of value")
        );
        assert_eq!(
            map_err(&ext(
                "NOPERM",
                "User alice has no permissions to run the 'set' command"
            ))
            .code,
            codes::REDIS_NOPERM
        );
        assert_eq!(
            map_err(&server(
                ErrorKind::Server(ServerErrorKind::CrossSlot),
                "Keys in request don't hash to the same slot"
            ))
            .code,
            codes::REDIS_CROSSSLOT
        );
    }

    #[test]
    fn other_server_errors_keep_prefix_and_text() {
        let e = map_err(&server(
            ErrorKind::Server(ServerErrorKind::ResponseError),
            "value is not an integer",
        ));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["prefix"], "ERR");
        assert_eq!(e.detail.as_deref(), Some("ERR value is not an integer"));
        let e = map_err(&ext("BUSY", "Redis is busy running a script."));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["prefix"], "BUSY");
        let e = map_err(&server(
            ErrorKind::Server(ServerErrorKind::ReadOnly),
            "You can't write against a read only replica.",
        ));
        assert_eq!(e.params["prefix"], "READONLY");
    }

    #[test]
    fn io_errors() {
        let io = |kind| RedisError::from(io::Error::new(kind, "x"));
        assert_eq!(
            map_err(&io(io::ErrorKind::ConnectionRefused)).code,
            codes::DB_CONNECT_FAILED
        );
        assert_eq!(
            map_err(&io(io::ErrorKind::TimedOut)).code,
            codes::DB_TIMEOUT
        );
        for kind in [
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::UnexpectedEof,
        ] {
            assert_eq!(
                map_err(&io(kind)).code,
                codes::SESSION_CONNECTION_LOST,
                "{kind:?}"
            );
            assert_eq!(
                connect_err(&io(kind)).code,
                codes::DB_CONNECT_FAILED,
                "{kind:?}"
            );
        }
        // The connection task is gone: redis-rs has no io::Error to show.
        let gone = RedisError::from((
            ErrorKind::Io,
            "Multiplexed connection driver unexpectedly terminated",
        ));
        assert_eq!(map_err(&gone).code, codes::SESSION_CONNECTION_LOST);
        assert_eq!(
            dial_err(&io::Error::from(io::ErrorKind::ConnectionRefused)).code,
            codes::DB_CONNECT_FAILED
        );
        assert_eq!(
            dial_err(&io::Error::from(io::ErrorKind::TimedOut)).code,
            codes::DB_TIMEOUT
        );
    }

    #[test]
    fn rustls_errors_are_tls_handshake_failures() {
        let tls = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
        );
        let e = map_err(&RedisError::from(tls));
        assert_eq!(e.code, codes::TLS_HANDSHAKE_FAILED);
        assert!(e.detail.unwrap().contains("UnknownIssuer"));
        let plain = io::Error::other("not tls");
        assert!(!has_rustls_error(&plain));
    }

    #[test]
    fn not_run_covers_redirections_and_missing_node_connections() {
        for kind in [
            ServerErrorKind::Moved,
            ServerErrorKind::Ask,
            ServerErrorKind::TryAgain,
            ServerErrorKind::ClusterDown,
            ServerErrorKind::MasterDown,
        ] {
            assert!(not_run(&server(ErrorKind::Server(kind), "x")), "{kind:?}");
        }
        assert!(not_run(&RedisError::from((
            ErrorKind::ClusterConnectionNotFound,
            "no connection"
        ))));
        // A reply that ran the command, or a lost connection, is not "not run".
        assert!(!not_run(&server(
            ErrorKind::Server(ServerErrorKind::ResponseError),
            "x"
        )));
        assert!(!not_run(&RedisError::from(io::Error::from(
            io::ErrorKind::ConnectionReset
        ))));
    }

    /// A connection that answers every pipeline with `replies` (RESP).
    struct Canned(&'static [u8]);

    impl redis::ConnectionLike for Canned {
        fn req_packed_command(&mut self, _cmd: &[u8]) -> redis::RedisResult<redis::Value> {
            redis::parse_redis_value(self.0)
        }

        fn req_packed_commands(
            &mut self,
            _cmd: &[u8],
            _offset: usize,
            _count: usize,
        ) -> redis::RedisResult<Vec<redis::Value>> {
            match redis::parse_redis_value(self.0)? {
                redis::Value::Array(items) => Ok(items),
                other => Ok(vec![other]),
            }
        }

        fn get_db(&self) -> i64 {
            0
        }

        fn check_connection(&mut self) -> bool {
            true
        }

        fn is_open(&self) -> bool {
            true
        }
    }

    fn pipeline_err(transaction: bool, replies: &'static [u8]) -> RedisError {
        let mut pipe = redis::pipe();
        if transaction {
            pipe.atomic();
        }
        pipe.cmd("SREM")
            .arg("k")
            .arg("a")
            .cmd("SADD")
            .arg("k")
            .arg("b");
        pipe.query::<Vec<redis::Value>>(&mut Canned(replies))
            .expect_err("a command failed")
    }

    #[test]
    fn errors_inside_a_transaction_or_pipeline_keep_their_code() {
        // EXEC answering two error replies (the key holds a string).
        let e = pipeline_err(
            true,
            b"*1\r\n*2\r\n-WRONGTYPE Operation against a key holding the wrong kind of value\r\n-WRONGTYPE Operation against a key holding the wrong kind of value\r\n",
        );
        let mapped = map_err(&e);
        assert_eq!(mapped.code, codes::REDIS_WRONG_TYPE, "{mapped:?}");
        assert_eq!(
            mapped.detail.as_deref(),
            Some("WRONGTYPE Operation against a key holding the wrong kind of value")
        );
        // A plain pipeline: the first failed command decides.
        let e = pipeline_err(
            false,
            b"*2\r\n:1\r\n-NOPERM User alice has no permissions to run the 'sadd' command\r\n",
        );
        assert_eq!(map_err(&e).code, codes::REDIS_NOPERM);
        let e = pipeline_err(
            false,
            b"*2\r\n-ERR value is not an integer\r\n-WRONGTYPE Operation against a key\r\n",
        );
        let mapped = map_err(&e);
        assert_eq!(mapped.code, codes::DB_SERVER_ERROR);
        assert_eq!(mapped.params["prefix"], "ERR");
        assert_eq!(
            mapped.detail.as_deref(),
            Some("ERR value is not an integer")
        );
    }

    #[test]
    fn client_side_errors_are_server_errors_with_category() {
        let e = map_err(&RedisError::from((
            ErrorKind::UnexpectedReturnType,
            "Response was of incompatible type",
        )));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["prefix"], "type error");
    }
}
