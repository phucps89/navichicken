//! rustls connector for Postgres. The settings per [`TlsMode`] (five modes,
//! profile roots replacing the web PKI roots) live in [`nc_core::tls`].

use nc_core::{NcResult, TlsMaterial, TlsMode};
use tokio_postgres_rustls::MakeRustlsConnect;

/// TLS connector for `m.mode` with `m`'s roots and client identity (used
/// only when both the certificate and the key are present). `Disable` has no
/// connector (`tls.invalid_material`, `what = mode`).
pub fn rustls_connector(m: &TlsMaterial) -> NcResult<MakeRustlsConnect> {
    connector(m.mode, Some(m))
}

/// Like [`rustls_connector`], for `mode` with optional material (no material:
/// public roots, no client identity).
pub(crate) fn connector(mode: TlsMode, m: Option<&TlsMaterial>) -> NcResult<MakeRustlsConnect> {
    Ok(MakeRustlsConnect::new(nc_core::tls::client_config(
        mode, m,
    )?))
}
