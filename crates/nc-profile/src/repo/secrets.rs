use super::db_err;
use crate::ProfileDb;
use nc_core::{ConnectionId, NcError, NcResult, SecretKey, SecretKind, codes};
use nc_secrets::SecretStore;
use rusqlite::{Connection, OptionalExtension, params};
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

fn parse_kind(s: String) -> NcResult<SecretKind> {
    serde_json::from_value(serde_json::Value::String(s)).map_err(db_err)
}

fn secret_from_bytes(b: Vec<u8>) -> NcResult<SecretString> {
    // Wrap first so the bytes are zeroized even when they are not UTF-8.
    let b = zeroize::Zeroizing::new(b);
    std::str::from_utf8(&b)
        .map(SecretString::from)
        .map_err(|_| NcError::new(codes::PROFILE_DB).with_detail("secret is not utf-8"))
}

/// All secrets stored for one connection, ordered by kind.
pub(crate) fn secrets_for_on(
    conn: &Connection,
    c: ConnectionId,
) -> NcResult<Vec<(SecretKind, SecretString)>> {
    let mut stmt = conn
        .prepare("SELECT kind, value FROM secrets WHERE connection_id = ?1 ORDER BY kind")
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![c.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })
        .map_err(db_err)?;
    let mut out = Vec::new();
    for r in rows {
        let (kind, value) = r.map_err(db_err)?;
        let value = secret_from_bytes(value)?;
        out.push((parse_kind(kind)?, value));
    }
    Ok(out)
}

pub(crate) fn set_secret_on(conn: &Connection, k: &SecretKey, v: &SecretString) -> NcResult<()> {
    conn.execute(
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

pub(crate) fn delete_secret_on(conn: &Connection, k: &SecretKey) -> NcResult<()> {
    conn.execute(
        "DELETE FROM secrets WHERE connection_id = ?1 AND kind = ?2",
        params![k.connection_id.to_string(), kind_str(k)?],
    )
    .map_err(db_err)?;
    Ok(())
}

fn delete_secrets_for_on(conn: &Connection, c: ConnectionId) -> NcResult<()> {
    conn.execute(
        "DELETE FROM secrets WHERE connection_id = ?1",
        params![c.to_string()],
    )
    .map_err(db_err)?;
    Ok(())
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
        bytes.map(secret_from_bytes).transpose()
    }

    fn set(&self, k: &SecretKey, v: SecretString) -> NcResult<()> {
        set_secret_on(&self.db.conn(), k, &v)
    }

    fn delete(&self, k: &SecretKey) -> NcResult<()> {
        delete_secret_on(&self.db.conn(), k)
    }

    fn delete_all_for(&self, c: ConnectionId) -> NcResult<()> {
        delete_secrets_for_on(&self.db.conn(), c)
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
