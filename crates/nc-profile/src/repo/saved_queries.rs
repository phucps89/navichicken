use super::{db_err, fmt_ts, parse_conn_id, parse_ts};
use crate::ProfileDb;
use chrono::{DateTime, Utc};
use nc_core::{ConnectionId, NcResult};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SavedQuery {
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub id: Uuid,
    pub name: String,
    pub connection_id: Option<ConnectionId>,
    pub database: Option<String>,
    pub sql: String,
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub updated_at: DateTime<Utc>,
}

pub struct SavedQueryRepo;

impl SavedQueryRepo {
    /// With `Some(c)`: queries bound to `c` plus unbound ones. With `None`: all.
    pub fn list(db: &ProfileDb, connection_id: Option<ConnectionId>) -> NcResult<Vec<SavedQuery>> {
        Self::list_on(&db.conn(), connection_id)
    }

    pub(crate) fn list_on(
        conn: &Connection,
        connection_id: Option<ConnectionId>,
    ) -> NcResult<Vec<SavedQuery>> {
        let mut stmt = conn
            .prepare(
                "SELECT id, name, connection_id, database, sql, updated_at FROM saved_queries
                 WHERE ?1 IS NULL OR connection_id IS NULL OR connection_id = ?1
                 ORDER BY name, id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![connection_id.map(|c| c.to_string())], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let (id, name, cid, database, sql, ts) = r.map_err(db_err)?;
            out.push(SavedQuery {
                id: Uuid::parse_str(&id).map_err(db_err)?,
                name,
                connection_id: cid.as_deref().map(parse_conn_id).transpose()?,
                database,
                sql,
                updated_at: ts
                    .as_deref()
                    .map(parse_ts)
                    .transpose()?
                    .unwrap_or(DateTime::UNIX_EPOCH),
            });
        }
        Ok(out)
    }

    pub fn upsert(db: &ProfileDb, q: &SavedQuery) -> NcResult<()> {
        Self::upsert_on(&db.conn(), q)
    }

    pub(crate) fn upsert_on(conn: &Connection, q: &SavedQuery) -> NcResult<()> {
        conn.execute(
            "INSERT INTO saved_queries (id, name, connection_id, database, sql, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name,
               connection_id = excluded.connection_id, database = excluded.database,
               sql = excluded.sql, updated_at = excluded.updated_at",
            params![
                q.id.to_string(),
                q.name,
                q.connection_id.map(|c| c.to_string()),
                q.database,
                q.sql,
                fmt_ts(q.updated_at)
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn delete(db: &ProfileDb, id: Uuid) -> NcResult<()> {
        db.conn()
            .execute(
                "DELETE FROM saved_queries WHERE id = ?1",
                params![id.to_string()],
            )
            .map_err(db_err)?;
        Ok(())
    }
}
