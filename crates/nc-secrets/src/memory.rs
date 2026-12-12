//! Secret storage abstraction (the real one is the encrypted profile DB, Task 9/10).

use nc_core::{ConnectionId, NcResult, SecretKey};
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashMap;
use std::sync::Mutex;

pub trait SecretStore: Send + Sync {
    fn get(&self, k: &SecretKey) -> NcResult<Option<SecretString>>;
    fn set(&self, k: &SecretKey, v: SecretString) -> NcResult<()>;
    fn delete(&self, k: &SecretKey) -> NcResult<()>;
    fn delete_all_for(&self, c: ConnectionId) -> NcResult<()>;
    fn has(&self, k: &SecretKey) -> NcResult<bool>;
}

#[derive(Default)]
pub struct InMemoryStore(Mutex<HashMap<SecretKey, SecretString>>);

impl InMemoryStore {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<SecretKey, SecretString>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretStore for InMemoryStore {
    fn get(&self, k: &SecretKey) -> NcResult<Option<SecretString>> {
        Ok(self
            .map()
            .get(k)
            .map(|v| SecretString::from(v.expose_secret())))
    }

    fn set(&self, k: &SecretKey, v: SecretString) -> NcResult<()> {
        self.map().insert(*k, v);
        Ok(())
    }

    fn delete(&self, k: &SecretKey) -> NcResult<()> {
        self.map().remove(k);
        Ok(())
    }

    fn delete_all_for(&self, c: ConnectionId) -> NcResult<()> {
        self.map().retain(|k, _| k.connection_id != c);
        Ok(())
    }

    fn has(&self, k: &SecretKey) -> NcResult<bool> {
        Ok(self.map().contains_key(k))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{ConnectionId, SecretKind};
    use secrecy::{ExposeSecret, SecretString};

    fn key(c: ConnectionId, kind: SecretKind) -> SecretKey {
        SecretKey {
            connection_id: c,
            kind,
        }
    }

    #[test]
    fn in_memory_store_crud() {
        let s = InMemoryStore::default();
        let k = key(ConnectionId::new(), SecretKind::DbPassword);
        assert!(s.get(&k).unwrap().is_none());
        assert!(!s.has(&k).unwrap());
        s.set(&k, SecretString::from("pw")).unwrap();
        assert!(s.has(&k).unwrap());
        assert_eq!(s.get(&k).unwrap().unwrap().expose_secret(), "pw");
        s.set(&k, SecretString::from("pw2")).unwrap();
        assert_eq!(s.get(&k).unwrap().unwrap().expose_secret(), "pw2");
        s.delete(&k).unwrap();
        assert!(!s.has(&k).unwrap());
        s.delete(&k).unwrap();
    }

    #[test]
    fn delete_all_for_removes_every_kind() {
        let s = InMemoryStore::default();
        let (a, b) = (ConnectionId::new(), ConnectionId::new());
        for kind in [
            SecretKind::DbPassword,
            SecretKind::SshPassword,
            SecretKind::SshKeyPassphrase,
            SecretKind::SshPrivateKey,
            SecretKind::TlsClientKey,
        ] {
            s.set(&key(a, kind), SecretString::from("x")).unwrap();
        }
        s.set(&key(b, SecretKind::DbPassword), SecretString::from("keep"))
            .unwrap();
        s.delete_all_for(a).unwrap();
        assert!(!s.has(&key(a, SecretKind::SshPrivateKey)).unwrap());
        assert!(!s.has(&key(a, SecretKind::DbPassword)).unwrap());
        assert!(s.has(&key(b, SecretKind::DbPassword)).unwrap());
    }
}
