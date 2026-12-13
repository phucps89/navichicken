//! TLS material resolved for one connection attempt (loading is added later).

use crate::config::{TlsConfig, TlsMode};
use crate::error::{NcError, NcResult, codes};
use secrecy::SecretString;
use std::fmt;
use std::path::Path;

/// PEM material handed to a driver. Not IPC-facing; `Debug` never prints the key.
#[derive(Clone)]
pub struct TlsMaterial {
    pub mode: TlsMode,
    pub roots_pem: Vec<Vec<u8>>,
    pub client_cert_pem: Option<Vec<u8>>,
    pub client_key_pem: Option<SecretString>,
}

impl TlsMaterial {
    /// Resolves TLS material for a connection attempt. `Disable` yields `None`.
    ///
    /// Roots are the configured CA file (if any) followed by the RDS bundle (when
    /// `use_rds_bundle` is set and a bundle is supplied). An unreadable CA or client
    /// certificate file fails with `tls.ca_unreadable`.
    pub fn load(
        cfg: &TlsConfig,
        rds_bundle: Option<&[u8]>,
        client_key: Option<SecretString>,
    ) -> NcResult<Option<Self>> {
        if cfg.mode == TlsMode::Disable {
            return Ok(None);
        }
        let mut roots_pem = Vec::new();
        if let Some(path) = &cfg.ca_cert_path {
            roots_pem.push(read_pem(path)?);
        }
        if cfg.use_rds_bundle
            && let Some(bundle) = rds_bundle
        {
            roots_pem.push(bundle.to_vec());
        }
        let client_cert_pem = cfg.client_cert_path.as_deref().map(read_pem).transpose()?;
        Ok(Some(Self {
            mode: cfg.mode,
            roots_pem,
            client_cert_pem,
            client_key_pem: client_key,
        }))
    }
}

/// Installs aws-lc-rs as the process-wide rustls crypto provider, unless one
/// is already installed (by the app or an earlier call). Idempotent and safe
/// to call from several threads.
///
/// rustls needs a process default when more than one backend is compiled in
/// (any crate enabling `ring` next to aws-lc-rs makes building a TLS config
/// panic otherwise). Every driver calls this before it builds TLS settings.
pub fn ensure_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Losing a race against another installer is fine: a provider is set.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}

fn read_pem(path: &Path) -> NcResult<Vec<u8>> {
    std::fs::read(path).map_err(|e| {
        NcError::new(codes::TLS_CA_UNREADABLE)
            .with_param("path", path.display())
            .with_detail(e.to_string())
    })
}

impl fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsMaterial")
            .field("mode", &self.mode)
            .field(
                "roots_pem",
                &format_args!("[{} root(s)]", self.roots_pem.len()),
            )
            .field(
                "client_cert_pem",
                &self
                    .client_cert_pem
                    .as_ref()
                    .map(|c| format!("[{} bytes]", c.len())),
            )
            .field(
                "client_key_pem",
                &self.client_key_pem.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TlsConfig;

    fn cfg(mode: TlsMode) -> TlsConfig {
        TlsConfig {
            mode,
            ..TlsConfig::default()
        }
    }

    #[test]
    fn ensure_crypto_provider_is_idempotent() {
        ensure_crypto_provider();
        let first = rustls::crypto::CryptoProvider::get_default()
            .map(std::sync::Arc::as_ptr)
            .expect("installed");
        ensure_crypto_provider();
        let second = rustls::crypto::CryptoProvider::get_default()
            .map(std::sync::Arc::as_ptr)
            .expect("still installed");
        assert_eq!(first, second, "an installed provider is never replaced");
    }

    #[test]
    fn tls_disable_returns_none() {
        let mut c = cfg(TlsMode::Disable);
        c.use_rds_bundle = true;
        assert!(
            TlsMaterial::load(&c, Some(b"bundle"), None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn tls_rds_bundle_added_to_roots() {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, b"CA-PEM").unwrap();
        let mut c = cfg(TlsMode::VerifyFull);
        c.ca_cert_path = Some(ca);
        c.use_rds_bundle = true;
        let m = TlsMaterial::load(&c, Some(b"RDS-PEM"), None)
            .unwrap()
            .unwrap();
        assert_eq!(m.mode, TlsMode::VerifyFull);
        assert_eq!(m.roots_pem, vec![b"CA-PEM".to_vec(), b"RDS-PEM".to_vec()]);
        assert!(m.client_cert_pem.is_none());
    }

    #[test]
    fn tls_missing_ca_file_errors() {
        let mut c = cfg(TlsMode::VerifyCa);
        c.ca_cert_path = Some("/definitely/not/here/ca.pem".into());
        let e = TlsMaterial::load(&c, None, None).unwrap_err();
        assert_eq!(e.code, crate::codes::TLS_CA_UNREADABLE);
    }

    #[test]
    fn tls_client_cert_and_key_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let cert = dir.path().join("c.pem");
        std::fs::write(&cert, b"CERT").unwrap();
        let mut c = cfg(TlsMode::Require);
        c.client_cert_path = Some(cert);
        let m = TlsMaterial::load(&c, None, Some(SecretString::from("KEY")))
            .unwrap()
            .unwrap();
        assert_eq!(m.client_cert_pem.as_deref(), Some(&b"CERT"[..]));
        assert!(m.client_key_pem.is_some());
        assert!(m.roots_pem.is_empty());
    }

    #[test]
    fn tls_material_debug_hides_client_key() {
        let m = TlsMaterial {
            mode: TlsMode::VerifyFull,
            roots_pem: vec![b"-----BEGIN CERTIFICATE-----root".to_vec()],
            client_cert_pem: Some(b"-----BEGIN CERTIFICATE-----client".to_vec()),
            client_key_pem: Some(SecretString::from("-----BEGIN PRIVATE KEY-----s3cr3t")),
        };
        let d = format!("{m:?}");
        assert!(!d.contains("s3cr3t"));
        assert!(!d.contains("PRIVATE KEY"));
        assert!(d.contains("VerifyFull"));
        assert!(d.contains("[redacted]"));
    }
}
