//! rustls client settings for each [`TlsMode`].
//!
//! | Mode | Encrypted | Chain checked | Host name checked |
//! |---|---|---|---|
//! | `Prefer` (`SslMode::Prefer`: plaintext if the server has no TLS) | if offered | no | no |
//! | `Require` | yes | no | no |
//! | `VerifyCa` | yes | yes | no |
//! | `VerifyFull` | yes | yes | yes |
//!
//! When the profile supplies CA roots only those are trusted; otherwise the
//! public web PKI roots (`webpki-roots`) are used.

use std::sync::Arc;

use nc_core::{NcError, NcResult, TlsMaterial, TlsMode, codes};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use secrecy::ExposeSecret;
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
    nc_core::tls::ensure_crypto_provider();
    let roots: &[Vec<u8>] = m.map_or(&[], |m| &m.roots_pem);
    let builder = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| invalid("provider").with_detail(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(server_verifier(mode, roots)?);
    let config = match m.map(|m| (&m.client_cert_pem, &m.client_key_pem)) {
        Some((Some(cert), Some(key))) => {
            let chain = CertificateDer::pem_slice_iter(cert)
                .collect::<Result<Vec<_>, _>>()
                .ok()
                .filter(|c| !c.is_empty())
                .ok_or_else(|| invalid("client_cert"))?;
            // The parser's message is not passed on: it could quote the key.
            let key = PrivateKeyDer::from_pem_slice(key.expose_secret().as_bytes())
                .map_err(|_| invalid("client_key"))?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(|_| invalid("client_key"))?
        }
        _ => builder.with_no_client_auth(),
    };
    Ok(MakeRustlsConnect::new(config))
}

fn invalid(what: &str) -> NcError {
    NcError::new(codes::TLS_INVALID_MATERIAL).with_param("what", what)
}

/// The server certificate check for `mode` (see the module table).
pub(crate) fn server_verifier(
    mode: TlsMode,
    roots_pem: &[Vec<u8>],
) -> NcResult<Arc<dyn ServerCertVerifier>> {
    nc_core::tls::ensure_crypto_provider();
    match mode {
        TlsMode::Disable => Err(invalid("mode")),
        TlsMode::Prefer | TlsMode::Require => Ok(Arc::new(AcceptAnyCert(provider()))),
        TlsMode::VerifyCa => Ok(Arc::new(IgnoreHostName(webpki(roots_pem)?))),
        TlsMode::VerifyFull => Ok(webpki(roots_pem)?),
    }
}

fn provider() -> Arc<CryptoProvider> {
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
}

fn webpki(roots_pem: &[Vec<u8>]) -> NcResult<Arc<WebPkiServerVerifier>> {
    let mut roots = RootCertStore::empty();
    if roots_pem.is_empty() {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    } else {
        for pem in roots_pem {
            let certs = CertificateDer::pem_slice_iter(pem)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| invalid("roots").with_detail(e.to_string()))?;
            if certs.is_empty() {
                return Err(invalid("roots"));
            }
            for cert in certs {
                roots
                    .add(cert)
                    .map_err(|e| invalid("roots").with_detail(e.to_string()))?;
            }
        }
    }
    WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .map_err(|e| invalid("roots").with_detail(e.to_string()))
}

/// `Require`: encryption only. Handshake signatures are still checked (they
/// prove the peer holds the key of the certificate it sent), the certificate
/// itself is not.
#[derive(Debug)]
struct AcceptAnyCert(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// `VerifyCa`: the full web-PKI check, except that a certificate issued for
/// another name is accepted. rustls checks the chain (issuer, validity,
/// signatures, revocation) before the name, so a name error means everything
/// else already passed.
#[derive(Debug)]
struct IgnoreHostName(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for IgnoreHostName {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use secrecy::SecretString;

    struct Pki {
        ca_pem: String,
        leaf_der: CertificateDer<'static>,
        leaf_pem: String,
        leaf_key_pem: String,
    }

    /// A CA and a leaf certificate for `san` signed by it.
    fn pki(ca_name: &str, san: &str) -> Pki {
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, ca_name);
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec![san.to_owned()])
            .unwrap()
            .signed_by(&leaf_key, &ca)
            .unwrap();
        Pki {
            ca_pem: ca.pem(),
            leaf_der: leaf.der().clone(),
            leaf_pem: leaf.pem(),
            leaf_key_pem: leaf_key.serialize_pem(),
        }
    }

    fn check(
        v: &dyn ServerCertVerifier,
        leaf: &CertificateDer<'_>,
        name: &str,
    ) -> Result<(), rustls::Error> {
        let name = ServerName::try_from(name.to_owned()).unwrap();
        v.verify_server_cert(leaf, &[], &name, &[], UnixTime::now())
            .map(|_| ())
    }

    #[test]
    fn verify_ca_accepts_name_mismatch_rejects_unknown_ca() {
        nc_core::tls::ensure_crypto_provider();
        let ours = pki("nc test CA", "db.internal");
        let theirs = pki("someone else's CA", "db.internal");
        let roots = vec![ours.ca_pem.clone().into_bytes()];

        let ca = server_verifier(TlsMode::VerifyCa, &roots).unwrap();
        check(ca.as_ref(), &ours.leaf_der, "db.internal").expect("matching name");
        check(ca.as_ref(), &ours.leaf_der, "127.0.0.1").expect("name is not checked");
        check(ca.as_ref(), &ours.leaf_der, "other.example").expect("name is not checked");
        let err = check(ca.as_ref(), &theirs.leaf_der, "db.internal").unwrap_err();
        assert!(
            matches!(
                err,
                rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
            ),
            "{err:?}"
        );

        let full = server_verifier(TlsMode::VerifyFull, &roots).unwrap();
        check(full.as_ref(), &ours.leaf_der, "db.internal").expect("chain and name ok");
        assert!(check(full.as_ref(), &ours.leaf_der, "other.example").is_err());
        assert!(check(full.as_ref(), &theirs.leaf_der, "db.internal").is_err());

        // Require (and Prefer) encrypt without checking anything.
        for mode in [TlsMode::Require, TlsMode::Prefer] {
            let any = server_verifier(mode, &roots).unwrap();
            check(any.as_ref(), &theirs.leaf_der, "whatever.example").expect("not verified");
        }
    }

    #[test]
    fn verify_full_without_roots_uses_public_web_pki() {
        nc_core::tls::ensure_crypto_provider();
        let ours = pki("nc test CA", "db.internal");
        let full = server_verifier(TlsMode::VerifyFull, &[]).unwrap();
        assert!(check(full.as_ref(), &ours.leaf_der, "db.internal").is_err());
    }

    fn material(mode: TlsMode, roots: Vec<Vec<u8>>) -> TlsMaterial {
        TlsMaterial {
            mode,
            roots_pem: roots,
            client_cert_pem: None,
            client_key_pem: None,
        }
    }

    #[test]
    fn rustls_connector_builds_for_every_mode() {
        let p = pki("nc test CA", "db.internal");
        for mode in [
            TlsMode::Prefer,
            TlsMode::Require,
            TlsMode::VerifyCa,
            TlsMode::VerifyFull,
        ] {
            rustls_connector(&material(mode, vec![p.ca_pem.clone().into_bytes()]))
                .unwrap_or_else(|e| panic!("{mode:?}: {e:?}"));
        }
        let mut m = material(TlsMode::VerifyFull, vec![p.ca_pem.into_bytes()]);
        m.client_cert_pem = Some(p.leaf_pem.into_bytes());
        m.client_key_pem = Some(SecretString::from(p.leaf_key_pem));
        rustls_connector(&m).expect("client identity");
    }

    #[test]
    fn invalid_material_is_reported_without_key_contents() {
        let p = pki("nc test CA", "db.internal");
        let e = rustls_connector(&material(TlsMode::VerifyCa, vec![b"not pem".to_vec()]))
            .err()
            .expect("bad roots");
        assert_eq!(e.code, codes::TLS_INVALID_MATERIAL);
        assert_eq!(e.params["what"], "roots");

        let mut m = material(TlsMode::Require, vec![]);
        m.client_cert_pem = Some(b"garbage".to_vec());
        m.client_key_pem = Some(SecretString::from(p.leaf_key_pem.clone()));
        let e = rustls_connector(&m).err().expect("bad client cert");
        assert_eq!(e.code, codes::TLS_INVALID_MATERIAL);
        assert_eq!(e.params["what"], "client_cert");

        let secret =
            "-----BEGIN PRIVATE KEY-----\ns3cr3t-key-material\n-----END PRIVATE KEY-----\n";
        m.client_cert_pem = Some(p.leaf_pem.into_bytes());
        m.client_key_pem = Some(SecretString::from(secret));
        let e = rustls_connector(&m).err().expect("bad client key");
        assert_eq!(e.code, codes::TLS_INVALID_MATERIAL);
        assert_eq!(e.params["what"], "client_key");
        assert!(!format!("{e:?}").contains("s3cr3t"));
    }

    #[test]
    fn disable_mode_has_no_connector() {
        let e = rustls_connector(&material(TlsMode::Disable, vec![]))
            .err()
            .expect("disable");
        assert_eq!(e.code, codes::TLS_INVALID_MATERIAL);
        assert_eq!(e.params["what"], "mode");
    }
}
