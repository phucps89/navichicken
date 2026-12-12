use super::{db_err, fmt_ts};
use crate::ProfileDb;
use chrono::Utc;
use nc_core::{ConnectionConfig, ConnectionId, NcError, NcResult, codes};
use rusqlite::{OptionalExtension, params};

pub struct ConnectionRepo;

fn parse(data: &str) -> NcResult<ConnectionConfig> {
    serde_json::from_str(data).map_err(db_err)
}

impl ConnectionRepo {
    pub fn list(db: &ProfileDb) -> NcResult<Vec<ConnectionConfig>> {
        let conn = db.conn();
        let mut stmt = conn
            .prepare("SELECT data FROM connections ORDER BY rowid")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        rows.map(|r| parse(&r.map_err(db_err)?)).collect()
    }

    pub fn get(db: &ProfileDb, id: ConnectionId) -> NcResult<Option<ConnectionConfig>> {
        let data: Option<String> = db
            .conn()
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
        let data = serde_json::to_string(c).map_err(db_err)?;
        db.conn()
            .execute(
                "INSERT INTO connections (id, data, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
                params![c.id.to_string(), data, fmt_ts(Utc::now())],
            )
            .map_err(db_err)?;
        Ok(())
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

        let names: Vec<String> = {
            let mut stmt = tx.prepare("SELECT data FROM connections").map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(db_err)?;
            let mut v = Vec::new();
            for r in rows {
                v.push(parse(&r.map_err(db_err)?)?.name);
            }
            v
        };
        let base = copy.name.clone();
        let mut n = 2;
        while names.contains(&format!("{base} ({n})")) {
            n += 1;
        }
        copy.name = format!("{base} ({n})");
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
