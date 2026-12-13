//! The per-profile key and the vault abstraction that stores it.

use crate::SecretError;
use nc_core::ProfileId;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use zeroize::Zeroizing;

/// 32-byte key that unlocks one profile database (SQLCipher raw key).
#[derive(Clone)]
pub struct ProfileKey(Zeroizing<[u8; 32]>);

impl ProfileKey {
    pub fn generate() -> Self {
        let mut b = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *b).expect("OS random source unavailable");
        Self(b)
    }

    pub fn from_bytes(b: [u8; 32]) -> Self {
        Self(Zeroizing::new(b))
    }

    /// Reads exactly 32 bytes from `reader` straight into the key's own
    /// zeroize-on-drop buffer (no plain stack copy of the key).
    pub(crate) fn read_exact_from(reader: &mut impl std::io::Read) -> std::io::Result<Self> {
        let mut key = Self(Zeroizing::new([0u8; 32]));
        reader.read_exact(&mut *key.0)?;
        Ok(key)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// SQLCipher raw-key pragma value: `x'<64 hex chars>'`.
    pub fn sqlcipher_pragma(&self) -> Zeroizing<String> {
        let mut s = Zeroizing::new(String::with_capacity(67));
        s.push_str("x'");
        s.push_str(&self.to_hex());
        s.push('\'');
        s
    }

    pub(crate) fn to_hex(&self) -> Zeroizing<String> {
        use std::fmt::Write;
        let mut s = Zeroizing::new(String::with_capacity(64));
        for b in self.0.iter() {
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    pub(crate) fn from_hex(h: &str) -> Option<Self> {
        if h.len() != 64 || !h.is_ascii() {
            return None;
        }
        let mut out = Zeroizing::new([0u8; 32]);
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(Self(out))
    }
}

impl fmt::Debug for ProfileKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProfileKey(***)")
    }
}

/// Where a profile's key lives. `delete` of a missing key succeeds.
pub trait KeyVault: Send + Sync {
    fn load(&self, p: ProfileId) -> Result<Option<ProfileKey>, SecretError>;
    fn store(&self, p: ProfileId, k: &ProfileKey) -> Result<(), SecretError>;
    fn delete(&self, p: ProfileId) -> Result<(), SecretError>;
}

#[derive(Default)]
pub struct InMemoryKeyVault(Mutex<HashMap<ProfileId, ProfileKey>>);

impl InMemoryKeyVault {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<ProfileId, ProfileKey>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl KeyVault for InMemoryKeyVault {
    fn load(&self, p: ProfileId) -> Result<Option<ProfileKey>, SecretError> {
        Ok(self.map().get(&p).cloned())
    }

    fn store(&self, p: ProfileId, k: &ProfileKey) -> Result<(), SecretError> {
        self.map().insert(p, k.clone());
        Ok(())
    }

    fn delete(&self, p: ProfileId) -> Result<(), SecretError> {
        self.map().remove(&p);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_key_debug_redacted() {
        let k = ProfileKey::generate();
        assert_eq!(format!("{k:?}"), "ProfileKey(***)");
    }

    #[test]
    fn profile_key_pragma_format() {
        let k = ProfileKey::from_bytes([0xab; 32]);
        let p = k.sqlcipher_pragma();
        assert!(p.starts_with("x'") && p.ends_with('\''));
        assert_eq!(p.len(), 2 + 64 + 1);
        assert_eq!(&*p, &format!("x'{}'", "ab".repeat(32)));
    }

    #[test]
    fn generated_keys_differ() {
        assert_ne!(
            ProfileKey::generate().as_bytes(),
            ProfileKey::generate().as_bytes()
        );
    }

    #[test]
    fn in_memory_key_vault_crud() {
        let v = InMemoryKeyVault::default();
        let p = nc_core::ProfileId::new();
        assert!(v.load(p).unwrap().is_none());
        let k = ProfileKey::generate();
        v.store(p, &k).unwrap();
        assert_eq!(v.load(p).unwrap().unwrap().as_bytes(), k.as_bytes());
        v.delete(p).unwrap();
        assert!(v.load(p).unwrap().is_none());
        v.delete(p).unwrap();
    }

    #[test]
    fn hex_roundtrip_rejects_bad_input() {
        let k = ProfileKey::from_bytes([7; 32]);
        let h = k.to_hex();
        assert_eq!(ProfileKey::from_hex(&h).unwrap().as_bytes(), k.as_bytes());
        assert!(ProfileKey::from_hex("zz").is_none());
        assert!(ProfileKey::from_hex(&h[..62]).is_none());
        assert!(ProfileKey::from_hex(&"é".repeat(32)).is_none());
    }
}
