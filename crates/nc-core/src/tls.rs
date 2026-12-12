//! TLS material resolved for one connection attempt (loading is added later).

use crate::config::TlsMode;
use secrecy::SecretString;
use std::fmt;

/// PEM material handed to a driver. Not IPC-facing; `Debug` never prints the key.
#[derive(Clone)]
pub struct TlsMaterial {
    pub mode: TlsMode,
    pub roots_pem: Vec<Vec<u8>>,
    pub client_cert_pem: Option<Vec<u8>>,
    pub client_key_pem: Option<SecretString>,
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
