use super::{db_err, delete_secret_on, fmt_ts, set_secret_on};
use crate::ProfileDb;
use chrono::Utc;
use nc_core::{ConnectionConfig, ConnectionId, NcError, NcResult, SecretKey, SecretKind, codes};
use rusqlite::{Connection, OptionalExtension, params};
use secrecy::SecretString;

pub struct ConnectionRepo;

fn parse(data: &str) -> NcResult<ConnectionConfig> {
    serde_json::from_str(data).map_err(db_err)
}

/// Name for a copy of `base`: ` (2)`, ` (3)`… — the first suffix not in `existing`.
pub(crate) fn copy_name<S: AsRef<str>>(base: &str, existing: &[S]) -> String {
    let taken = |n: u32| {
        let candidate = format!("{base} ({n})");
        existing.iter().any(|e| e.as_ref() == candidate)
    };
    let mut n = 2;
    while taken(n) {
        n += 1;
    }
    format!("{base} ({n})")
}

impl ConnectionRepo {
    pub fn list(db: &ProfileDb) -> NcResult<Vec<ConnectionConfig>> {
        Self::list_on(&db.conn())
    }

    pub(crate) fn list_on(conn: &Connection) -> NcResult<Vec<ConnectionConfig>> {
        let mut stmt = conn
            .prepare("SELECT data FROM connections ORDER BY rowid")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        rows.map(|r| parse(&r.map_err(db_err)?)).collect()
    }

    pub fn get(db: &ProfileDb, id: ConnectionId) -> NcResult<Option<ConnectionConfig>> {
        Self::get_on(&db.conn(), id)
    }

    pub(crate) fn get_on(
        conn: &Connection,
        id: ConnectionId,
    ) -> NcResult<Option<ConnectionConfig>> {
        let data: Option<String> = conn
            .query_row(
                "SELECT data FROM connections WHERE id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        data.as_deref().map(parse).transpose()
    }

    pub fn upsert(db: &ProfileDb, c: &ConnectionConfig) -> NcResult<()> {
        Self::upsert_on(&db.conn(), c)
    }

    pub(crate) fn upsert_on(conn: &Connection, c: &ConnectionConfig) -> NcResult<()> {
        let data = serde_json::to_string(c).map_err(db_err)?;
        conn.execute(
            "INSERT INTO connections (id, data, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
            params![c.id.to_string(), data, fmt_ts(Utc::now())],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Saves the connection and applies `changes` to its secrets, all in one
    /// transaction: `Some` stores the value, `None` deletes the stored one, and a
    /// kind that is not listed keeps whatever is stored.
    pub fn save_with_secrets(
        db: &ProfileDb,
        c: &ConnectionConfig,
        changes: &[(SecretKind, Option<SecretString>)],
    ) -> NcResult<()> {
        let mut conn = db.conn();
        let tx = conn.transaction().map_err(db_err)?;
        Self::upsert_on(&tx, c)?;
        for (kind, value) in changes {
            let key = SecretKey {
                connection_id: c.id,
                kind: *kind,
            };
            match value {
                Some(v) => set_secret_on(&tx, &key, v)?,
                None => delete_secret_on(&tx, &key)?,
            }
        }
        tx.commit().map_err(db_err)
    }

    /// Deletes the connection and its secrets in one transaction.
    pub fn delete(db: &ProfileDb, id: ConnectionId) -> NcResult<()> {
        let mut conn = db.conn();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute(
            "DELETE FROM secrets WHERE connection_id = ?1",
            params![id.to_string()],
        )
        .map_err(db_err)?;
        tx.execute(
            "DELETE FROM connections WHERE id = ?1",
            params![id.to_string()],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }

    /// Copies a connection (new id, name suffixed ` (2)`, ` (3)`… until unique)
    /// together with all of its secrets, atomically.
    pub fn duplicate(db: &ProfileDb, id: ConnectionId) -> NcResult<ConnectionConfig> {
        let mut conn = db.conn();
        let tx = conn.transaction().map_err(db_err)?;
        let data: String = tx
            .query_row(
                "SELECT data FROM connections WHERE id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| NcError::new(codes::OBJECT_NOT_FOUND))?;
        let mut copy = parse(&data)?;

        let names: Vec<String> = Self::list_on(&tx)?.into_iter().map(|c| c.name).collect();
        copy.name = copy_name(&copy.name, &names);
        copy.id = ConnectionId::new();

        tx.execute(
            "INSERT INTO connections (id, data, updated_at) VALUES (?1, ?2, ?3)",
            params![
                copy.id.to_string(),
                serde_json::to_string(&copy).map_err(db_err)?,
                fmt_ts(Utc::now())
            ],
        )
        .map_err(db_err)?;
        tx.execute(
            "INSERT INTO secrets (connection_id, kind, value)
             SELECT ?1, kind, value FROM secrets WHERE connection_id = ?2",
            params![copy.id.to_string(), id.to_string()],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(copy)
    }
}
