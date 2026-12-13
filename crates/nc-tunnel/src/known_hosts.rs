//! Host key identity (OpenSSH-style SHA256 fingerprints) and the known-hosts check.

use async_trait::async_trait;
use nc_core::{NcError, NcResult, codes};
use russh::keys::{HashAlg, PublicKey};

/// A host key as presented by a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyInfo {
    /// SSH algorithm name, e.g. `ssh-ed25519`.
    pub key_type: String,
    /// `SHA256:` + unpadded standard base64, as printed by `ssh-keygen -lf`.
    pub fingerprint_sha256: String,
    /// Base64 key blob (the middle field of an OpenSSH public key line).
    pub public_key_b64: String,
}

impl HostKeyInfo {
    /// Parses an OpenSSH public key line (`<type> <base64> [comment]`).
    pub fn from_openssh(line: &str) -> NcResult<Self> {
        let key = PublicKey::from_openssh(line.trim())
            .map_err(|e| NcError::new(codes::SSH_KEY_PARSE_FAILED).with_detail(e.to_string()))?;
        Self::from_public_key(&key)
    }

    pub(crate) fn from_public_key(key: &PublicKey) -> NcResult<Self> {
        // Re-encode without the comment: `<type> <base64>`.
        let bare = PublicKey::new(key.key_data().clone(), "");
        let line = bare
            .to_openssh()
            .map_err(|e| NcError::new(codes::SSH_KEY_PARSE_FAILED).with_detail(e.to_string()))?;
        let public_key_b64 = line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        Ok(Self {
            key_type: key.algorithm().as_str().to_owned(),
            // `Fingerprint`'s Display is OpenSSH's `SHA256:<unpadded base64>`.
            fingerprint_sha256: key.fingerprint(HashAlg::Sha256).to_string(),
            public_key_b64,
        })
    }
}

/// A trusted host key stored in the profile (converted by the app layer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHostEntry {
    pub key_type: String,
    pub public_key_b64: String,
    pub fingerprint_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownHostStatus {
    Match,
    Unknown,
    Mismatch { stored_fingerprint: String },
}

/// Compares `presented` against the stored entries of the same key type only.
/// No entry of that type is `Unknown`; a same-type entry with a different key
/// (and none with the same key) is `Mismatch`.
pub fn check_known(stored: &[KnownHostEntry], presented: &HostKeyInfo) -> KnownHostStatus {
    let mut same_type = stored
        .iter()
        .filter(|e| e.key_type == presented.key_type)
        .peekable();
    let Some(first) = same_type.peek().copied() else {
        return KnownHostStatus::Unknown;
    };
    if same_type.any(|e| same_key(e, presented)) {
        KnownHostStatus::Match
    } else {
        KnownHostStatus::Mismatch {
            stored_fingerprint: first.fingerprint_sha256.clone(),
        }
    }
}

/// Same key blob, or (when a side lacks the blob) the same SHA256 fingerprint.
fn same_key(entry: &KnownHostEntry, presented: &HostKeyInfo) -> bool {
    let eq_nonempty = |a: &str, b: &str| !a.is_empty() && a == b;
    eq_nonempty(&entry.public_key_b64, &presented.public_key_b64)
        || eq_nonempty(&entry.fingerprint_sha256, &presented.fingerprint_sha256)
}

/// Decides whether a server's host key is trusted. Called during the SSH
/// handshake, before any credentials are sent. Return `Err` to refuse the
/// connection: `ssh.host_key_mismatch` when the key differs from the stored
/// one, `ssh.host_key_rejected` when the user declines a new key.
///
/// Cancellation: the future returned by [`HostKeyVerifier::verify`] may be
/// dropped at any `.await` when the connection attempt is abandoned
/// (connect timeout, the user closes the connection, the profile is
/// switched). An implementation must therefore persist a trust decision
/// atomically, and before any later await it could be dropped at: never
/// leave a half-written known-hosts entry, and never rely on code after the
/// last await running to record or roll back what was already decided.
#[async_trait]
pub trait HostKeyVerifier: Send + Sync {
    async fn verify(&self, host: &str, port: u16, key: &HostKeyInfo) -> Result<(), NcError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_KEY_A_PUB: &str = include_str!("../../nc-testkit/docker/sshd/host_key_a.pub");
    const HOST_KEY_B_PUB: &str = include_str!("../../nc-testkit/docker/sshd/host_key_b.pub");
    /// `ssh-keygen -lf crates/nc-testkit/docker/sshd/host_key_a.pub`
    const HOST_KEY_A_SSH_KEYGEN: &str = "SHA256:aGDPBX6Fe/7Ve/CfcV3gg9FWlrxiWBt0BRlHMmKvI4g";

    fn entry(info: &HostKeyInfo) -> KnownHostEntry {
        KnownHostEntry {
            key_type: info.key_type.clone(),
            public_key_b64: info.public_key_b64.clone(),
            fingerprint_sha256: info.fingerprint_sha256.clone(),
        }
    }

    #[test]
    fn fingerprint_format_matches_openssh() {
        let info = HostKeyInfo::from_openssh(HOST_KEY_A_PUB).unwrap();
        assert_eq!(info.fingerprint_sha256, HOST_KEY_A_SSH_KEYGEN);
        assert_eq!(info.key_type, "ssh-ed25519");
        assert_eq!(
            info.public_key_b64,
            "AAAAC3NzaC1lZDI1NTE5AAAAIPYm74YuM9pF8cIi8aUWSV2aWvcXkBKvlC+dC+1/6gb8"
        );
    }

    #[test]
    fn from_openssh_rejects_garbage() {
        let e = HostKeyInfo::from_openssh("ssh-ed25519 not-base64!").unwrap_err();
        assert_eq!(e.code, nc_core::codes::SSH_KEY_PARSE_FAILED);
    }

    #[test]
    fn check_known_match_unknown_mismatch() {
        let a = HostKeyInfo::from_openssh(HOST_KEY_A_PUB).unwrap();
        let b = HostKeyInfo::from_openssh(HOST_KEY_B_PUB).unwrap();

        assert_eq!(check_known(&[], &a), KnownHostStatus::Unknown);
        assert_eq!(check_known(&[entry(&a)], &a), KnownHostStatus::Match);
        assert_eq!(
            check_known(&[entry(&a)], &b),
            KnownHostStatus::Mismatch {
                stored_fingerprint: a.fingerprint_sha256.clone()
            }
        );
        // Any stored entry of the same type that matches is enough.
        assert_eq!(
            check_known(&[entry(&b), entry(&a)], &a),
            KnownHostStatus::Match
        );
    }

    #[test]
    fn check_known_other_key_type_is_unknown() {
        let a = HostKeyInfo::from_openssh(HOST_KEY_A_PUB).unwrap();
        let rsa = KnownHostEntry {
            key_type: "ssh-rsa".into(),
            public_key_b64: "AAAAB3NzaC1yc2EAAAADAQABAAABAQC7".into(),
            fingerprint_sha256: "SHA256:something-else".into(),
        };
        assert_eq!(check_known(&[rsa], &a), KnownHostStatus::Unknown);
    }
}
