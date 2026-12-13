use super::{db_err, parse_conn_id};
use crate::ProfileDb;
use nc_core::{ConnectionId, NcResult};
use rusqlite::params;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct EditorTab {
    pub id: String,
    pub position: i32,
    pub title: String,
    pub connection_id: Option<ConnectionId>,
    pub database: Option<String>,
    pub content: String,
    pub cursor: u32,
    /// The saved query this tab was saved as (its id), if any.
    pub saved_query_id: Option<String>,
}

pub struct TabRepo;

impl TabRepo {
    /// Replaces all stored tabs in a single transaction.
    pub fn save_all(db: &ProfileDb, tabs: &[EditorTab]) -> NcResult<()> {
        let mut conn = db.conn();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute("DELETE FROM editor_tabs", []).map_err(db_err)?;
        for t in tabs {
            tx.execute(
                "INSERT INTO editor_tabs
                   (id, position, title, connection_id, database, content, cursor, saved_query_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    t.id,
                    t.position,
                    t.title,
                    t.connection_id.map(|c| c.to_string()),
                    t.database,
                    t.content,
                    t.cursor,
                    t.saved_query_id
                ],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    pub fn load_all(db: &ProfileDb) -> NcResult<Vec<EditorTab>> {
        let conn = db.conn();
        let mut stmt = conn
            .prepare(
                "SELECT id, position, title, connection_id, database, content, cursor, saved_query_id
                 FROM editor_tabs ORDER BY position, id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, u32>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let (id, position, title, cid, database, content, cursor, saved_query_id) =
                r.map_err(db_err)?;
            out.push(EditorTab {
                id,
                position,
                title,
                connection_id: cid.as_deref().map(parse_conn_id).transpose()?,
                database,
                content,
                cursor,
                saved_query_id,
            });
        }
        Ok(out)
    }
}
