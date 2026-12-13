//! Secret kinds, keys and resolved secret bundles. Values never derive `Serialize`.

use crate::ids::ConnectionId;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    DbPassword,
    SshPassword,
    SshKeyPassphrase,
    SshPrivateKey,
    TlsClientKey,
}

/// Key of a secret inside a profile's store (the store itself belongs to one profile).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SecretKey {
    pub connection_id: ConnectionId,
    pub kind: SecretKind,
}

/// Secrets resolved for one connection attempt. Not IPC-facing; `Debug` redacts values.
#[derive(Debug, Clone, Default)]
pub struct ResolvedSecrets {
    pub db_password: Option<SecretString>,
    pub ssh_password: Option<SecretString>,
    pub ssh_key_passphrase: Option<SecretString>,
    pub ssh_private_key: Option<SecretString>,
    pub tls_client_key: Option<SecretString>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn resolved_secrets_debug_hides_values() {
        let s = ResolvedSecrets {
            db_password: Some(SecretString::from("hunter2-secret")),
            ssh_private_key: Some(SecretString::from("-----BEGIN KEY-----")),
            ..Default::default()
        };
        let d = format!("{s:?}");
        assert!(!d.contains("hunter2-secret"));
        assert!(!d.contains("BEGIN KEY"));
    }

    #[test]
    fn secret_kind_works_as_json_map_key() {
        let mut m = BTreeMap::new();
        m.insert(SecretKind::DbPassword, true);
        let j = serde_json::to_string(&m).unwrap();
        assert_eq!(j, r#"{"db_password":true}"#);
        assert_eq!(
            serde_json::from_str::<BTreeMap<SecretKind, bool>>(&j).unwrap(),
            m
        );
    }
}
