//! `mongodb::error::Error` → `NcError`.
//!
//! `detail` keeps the driver's or the server's own text. None of it can hold
//! the password: the URI handed to the driver has none (it was split out
//! before saving, and the driver gets the URI rebuilt without it) and the
//! credential's `Debug` is redacted. The connection setup still scrubs the
//! password from every error it returns (`crate::connect`), in case a future
//! driver version quotes it.

use std::error::Error as StdError;
use std::io;

use mongodb::error::{Error, ErrorKind, InsertManyError, WriteFailure};
use nc_core::{NcError, codes};

/// Server error code of a command the user may not run (`Unauthorized`).
const UNAUTHORIZED: i32 = 13;
/// Server error code of a failed authentication (`AuthenticationFailed`).
const AUTHENTICATION_FAILED: i32 = 18;
/// Server error code of an operation stopped by `killOp` (`Interrupted`).
const INTERRUPTED: i32 = 11601;

/// Maps an error from an operation (or from setting a connection up).
pub(crate) fn map_err(e: &Error) -> NcError {
    match e.kind.as_ref() {
        ErrorKind::Authentication { message, .. } => {
            NcError::new(codes::DB_AUTH_FAILED).with_detail(message.clone())
        }
        ErrorKind::Command(c) => server_error(c.code, &c.code_name, &c.message),
        ErrorKind::Write(WriteFailure::WriteError(w)) => {
            server_error(w.code, w.code_name.as_deref().unwrap_or(""), &w.message)
        }
        ErrorKind::Write(WriteFailure::WriteConcernError(w)) => {
            server_error(w.code, &w.code_name, &w.message)
        }
        // `insert_many`: its first failed document, else the write concern.
        ErrorKind::InsertMany(InsertManyError {
            write_errors: Some(errors),
            ..
        }) if !errors.is_empty() => {
            let w = &errors[0];
            server_error(w.code, w.code_name.as_deref().unwrap_or(""), &w.message)
        }
        ErrorKind::InsertMany(InsertManyError {
            write_concern_error: Some(w),
            ..
        }) => server_error(w.code, &w.code_name, &w.message),
        // The topology description: each server and its last error.
        ErrorKind::ServerSelection { message, .. } => {
            NcError::new(codes::DB_CONNECT_FAILED).with_detail(message.clone())
        }
        ErrorKind::DnsResolve { message, .. } => {
            NcError::new(codes::MONGO_SRV_LOOKUP_FAILED).with_detail(message.clone())
        }
        ErrorKind::Io(io) => io_error(io),
        ErrorKind::InvalidTlsConfig { message, .. } => NcError::new(codes::TLS_INVALID_MATERIAL)
            .with_param("what", "ca")
            .with_detail(message.clone()),
        ErrorKind::ConnectionPoolCleared { message, .. } => {
            NcError::new(codes::SESSION_CONNECTION_LOST).with_detail(message.clone())
        }
        ErrorKind::Shutdown => {
            NcError::new(codes::DB_CONNECT_FAILED).with_param("reason", "closed")
        }
        kind => NcError::new(codes::DB_SERVER_ERROR).with_detail(kind.to_string()),
    }
}

/// A server error reply: not authorized (no credential, or a user without
/// the privilege), authentication failed, operation interrupted (`killOp`),
/// or any other with its code and code name.
fn server_error(code: i32, code_name: &str, message: &str) -> NcError {
    let mapped = match code {
        UNAUTHORIZED => NcError::new(codes::MONGO_UNAUTHORIZED),
        AUTHENTICATION_FAILED => NcError::new(codes::DB_AUTH_FAILED),
        INTERRUPTED => NcError::new(codes::QUERY_CANCELED),
        _ => NcError::new(codes::DB_SERVER_ERROR)
            .with_param("code", code)
            .with_param("code_name", code_name),
    };
    mapped.with_detail(message)
}

/// An I/O failure: a failed TLS handshake → `tls.handshake_failed`, timed
/// out → `db.timeout`, refused or unreachable → `db.connect_failed`,
/// anything else (reset, broken pipe) → `session.connection_lost`.
fn io_error(e: &io::Error) -> NcError {
    let code = if is_tls_failure(e) {
        codes::TLS_HANDSHAKE_FAILED
    } else {
        match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => codes::DB_TIMEOUT,
            io::ErrorKind::ConnectionRefused
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::AddrNotAvailable
            | io::ErrorKind::NotFound => codes::DB_CONNECT_FAILED,
            _ => codes::SESSION_CONNECTION_LOST,
        }
    };
    NcError::new(code).with_detail(e.to_string())
}

/// Whether an error is a failed TLS handshake: a rustls error (certificate
/// check, protocol) in the chain, or the connection closed in the middle of
/// the handshake (what a server without TLS does with a TLS hello).
pub(crate) fn is_tls_error(e: &Error) -> bool {
    matches!(e.kind.as_ref(), ErrorKind::Io(io) if is_tls_failure(io))
}

fn is_tls_failure(e: &io::Error) -> bool {
    e.get_ref().is_some_and(has_rustls_error)
        // tokio-rustls's text for an EOF before the handshake finished.
        || (e.kind() == io::ErrorKind::UnexpectedEof && e.to_string() == "tls handshake eof")
}

fn has_rustls_error(e: &(dyn StdError + Send + Sync + 'static)) -> bool {
    let mut cur: Option<&(dyn StdError + 'static)> = Some(e);
    while let Some(err) = cur {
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

#[cfg(test)]
mod tests {
    use super::*;
    use bson::doc;
    use mongodb::error::CommandError;

    fn command(code: i32, code_name: &str, message: &str) -> Error {
        let c: CommandError = bson::from_document(doc! {
            "code": code, "codeName": code_name, "errmsg": message,
        })
        .expect("a command error");
        Error::from(ErrorKind::Command(c))
    }

    fn io(e: io::Error) -> Error {
        Error::from(e)
    }

    #[test]
    fn command_errors() {
        let e = map_err(&command(
            18,
            "AuthenticationFailed",
            "Authentication failed.",
        ));
        assert_eq!(e.code, codes::DB_AUTH_FAILED);
        assert_eq!(e.detail.as_deref(), Some("Authentication failed."));

        let e = map_err(&command(11601, "Interrupted", "operation was interrupted"));
        assert_eq!(e.code, codes::QUERY_CANCELED);

        let e = map_err(&command(13, "Unauthorized", "not authorized on admin"));
        assert_eq!(e.code, codes::MONGO_UNAUTHORIZED);
        assert_eq!(e.detail.as_deref(), Some("not authorized on admin"));

        let e = map_err(&command(26, "NamespaceNotFound", "ns not found"));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["code"], "26");
        assert_eq!(e.params["code_name"], "NamespaceNotFound");
        assert_eq!(e.detail.as_deref(), Some("ns not found"));
    }

    #[test]
    fn io_errors() {
        let cases = [
            (io::ErrorKind::TimedOut, codes::DB_TIMEOUT),
            (io::ErrorKind::ConnectionRefused, codes::DB_CONNECT_FAILED),
            (
                io::ErrorKind::ConnectionReset,
                codes::SESSION_CONNECTION_LOST,
            ),
            (io::ErrorKind::UnexpectedEof, codes::SESSION_CONNECTION_LOST),
        ];
        for (kind, code) in cases {
            let e = map_err(&io(io::Error::new(kind, "x")));
            assert_eq!(e.code, code, "{kind:?}");
        }
    }

    #[test]
    fn tls_errors_are_handshake_failures() {
        let cert = io::Error::new(
            io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
        );
        let e = io(cert);
        assert!(is_tls_error(&e));
        assert_eq!(map_err(&e).code, codes::TLS_HANDSHAKE_FAILED);

        let eof = io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "tls handshake eof",
        ));
        assert!(is_tls_error(&eof));
        assert_eq!(map_err(&eof).code, codes::TLS_HANDSHAKE_FAILED);

        assert!(!is_tls_error(&io(io::Error::from(
            io::ErrorKind::ConnectionRefused
        ))));
        assert!(!is_tls_error(&command(18, "AuthenticationFailed", "x")));
    }

    #[test]
    fn insert_many_errors_report_the_first_failure() {
        let e: InsertManyError = bson::from_document(doc! {
            "writeErrors": [
                { "index": 1, "code": 11000, "codeName": "DuplicateKey", "errmsg": "E11000 dup" },
                { "index": 2, "code": 121, "errmsg": "validation" },
            ],
        })
        .expect("an insert_many error");
        let e = map_err(&Error::from(ErrorKind::InsertMany(e)));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert_eq!(e.params["code"], "11000");
        assert_eq!(e.params["code_name"], "DuplicateKey");
        assert_eq!(e.detail.as_deref(), Some("E11000 dup"));

        let e: InsertManyError = bson::from_document(doc! {
            "writeConcernError": { "code": 64, "codeName": "WriteConcernFailed", "errmsg": "wc" },
        })
        .expect("an insert_many error");
        let e = map_err(&Error::from(ErrorKind::InsertMany(e)));
        assert_eq!(e.params["code"], "64");
        assert_eq!(e.detail.as_deref(), Some("wc"));
    }

    #[test]
    fn other_errors_are_server_errors() {
        let e = map_err(&Error::custom("boom".to_owned()));
        assert_eq!(e.code, codes::DB_SERVER_ERROR);
        assert!(e.detail.is_some());
    }
}
