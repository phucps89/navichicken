//! Plaintext model of a `.ncprofile` file (spec §11.4). Only ever written to disk
//! age-encrypted; never crosses IPC.

use crate::{Group, HistoryEntry, KnownHost, SavedQuery};
use chrono::{DateTime, Utc};
use nc_core::{ConnectionConfig, SecretKind};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Highest bundle format this build reads and the format it writes.
pub const FORMAT_VERSION: u32 = 1;

/// Decrypted contents of a `.ncprofile` file. Secret values are `SecretString`s:
/// zeroized on drop and redacted by `Debug`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProfileBundle {
    pub format_version: u32,
    pub app_version: String,
    pub exported_at: DateTime<Utc>,
    pub profile: BundledProfile,
    #[serde(default)]
    pub groups: Vec<Group>,
    #[serde(default)]
    pub connections: Vec<BundledConnection>,
    #[serde(default)]
    pub known_hosts: Vec<KnownHost>,
    #[serde(default)]
    pub saved_queries: Vec<SavedQuery>,
    #[serde(default)]
    pub query_history: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundledProfile {
    pub name: String,
    /// Profile-level settings (`settings` table), e.g. `history_enabled`.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BundledConnection {
    pub config: ConnectionConfig,
    #[serde(default, with = "secret_map")]
    pub secrets: BTreeMap<SecretKind, SecretString>,
}

/// Serde for `BTreeMap<SecretKind, SecretString>` as a JSON object of strings.
/// `secrecy` deliberately does not serialize `SecretString`; this is the one place
/// secrets are written, and only into the buffer that is encrypted right after.
mod secret_map {
    use nc_core::SecretKind;
    use secrecy::{ExposeSecret, SecretString};
    use serde::de::{MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserializer, Serializer};
    use std::collections::BTreeMap;
    use std::fmt;
    use zeroize::Zeroize;

    pub fn serialize<S: Serializer>(
        m: &BTreeMap<SecretKind, SecretString>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(m.len()))?;
        for (k, v) in m {
            map.serialize_entry(k, v.expose_secret())?;
        }
        map.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<SecretKind, SecretString>, D::Error> {
        d.deserialize_map(MapVisitor)
    }

    struct MapVisitor;

    impl<'de> Visitor<'de> for MapVisitor {
        type Value = BTreeMap<SecretKind, SecretString>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a map of secret kind to string")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
            let mut out = BTreeMap::new();
            while let Some((k, v)) = a.next_entry::<SecretKind, SecretValue>()? {
                out.insert(k, v.0);
            }
            Ok(out)
        }
    }

    /// Deserializes a string straight into a `SecretString`, zeroizing any owned
    /// intermediate the deserializer hands over.
    struct SecretValue(SecretString);

    impl<'de> serde::Deserialize<'de> for SecretValue {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_str(StrVisitor)
        }
    }

    struct StrVisitor;

    impl Visitor<'_> for StrVisitor {
        type Value = SecretValue;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a secret string")
        }

        fn visit_str<E>(self, v: &str) -> Result<SecretValue, E> {
            Ok(SecretValue(SecretString::from(v)))
        }

        fn visit_string<E>(self, mut v: String) -> Result<SecretValue, E> {
            let out = SecretValue(SecretString::from(v.as_str()));
            v.zeroize();
            Ok(out)
        }
    }
}
