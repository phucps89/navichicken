use super::db_err;
use crate::ProfileDb;
use nc_core::{ConnectionId, NcError, NcResult, SecretKey, codes};
use nc_secrets::SecretStore;
use rusqlite::{OptionalExtension, params};
use secrecy::{ExposeSecret, SecretString};

/// Secret store backed by the `secrets` table of the encrypted profile database.
/// Values are the UTF-8 bytes of the secret and are never logged.
pub struct ProfileDbSecretStore {
    db: ProfileDb,
}

impl ProfileDbSecretStore {
    pub fn new(db: ProfileDb) -> Self {
        Self { db }
    }
}

fn kind_str(k: &SecretKey) -> NcResult<String> {
    serde_json::to_value(k.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(|| NcError::new(codes::PROFILE_DB))
}

impl SecretStore for ProfileDbSecretStore {
    fn get(&self, k: &SecretKey) -> NcResult<Option<SecretString>> {
        let bytes: Option<Vec<u8>> = self
            .db
            .conn()
            .query_row(
                "SELECT value FROM secrets WHERE connection_id = ?1 AND kind = ?2",
                params![k.connection_id.to_string(), kind_str(k)?],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        bytes
            .map(|b| {
                String::from_utf8(b)
                    .map(SecretString::from)
                    .map_err(|_| NcError::new(codes::PROFILE_DB).with_detail("secret is not utf-8"))
            })
            .transpose()
    }

    fn set(&self, k: &SecretKey, v: SecretString) -> NcResult<()> {
        self.db
            .conn()
            .execute(
                "INSERT INTO secrets (connection_id, kind, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT(connection_id, kind) DO UPDATE SET value = excluded.value",
                params![
                    k.connection_id.to_string(),
                    kind_str(k)?,
                    v.expose_secret().as_bytes()
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn delete(&self, k: &SecretKey) -> NcResult<()> {
        self.db
            .conn()
            .execute(
                "DELETE FROM secrets WHERE connection_id = ?1 AND kind = ?2",
                params![k.connection_id.to_string(), kind_str(k)?],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn delete_all_for(&self, c: ConnectionId) -> NcResult<()> {
        self.db
            .conn()
            .execute(
                "DELETE FROM secrets WHERE connection_id = ?1",
                params![c.to_string()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    fn has(&self, k: &SecretKey) -> NcResult<bool> {
        self.db
            .conn()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM secrets WHERE connection_id = ?1 AND kind = ?2)",
                params![k.connection_id.to_string(), kind_str(k)?],
                |r| r.get(0),
            )
            .map_err(db_err)
    }
}
