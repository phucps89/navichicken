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
    /// The saved query's database that no longer existed when the tab
    /// opened (the tab is on the connection's default instead, and a
    /// re-save keeps the query on this one).
    pub missing_database: Option<String>,
    /// The warning about `missing_database` was dismissed.
    pub missing_dismissed: bool,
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
                   (id, position, title, connection_id, database, content, cursor, saved_query_id,
                    missing_database, missing_dismissed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    t.id,
                    t.position,
                    t.title,
                    t.connection_id.map(|c| c.to_string()),
                    t.database,
                    t.content,
                    t.cursor,
                    t.saved_query_id,
                    t.missing_database,
                    t.missing_dismissed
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
                "SELECT id, position, title, connection_id, database, content, cursor, saved_query_id,
                        missing_database, missing_dismissed
                 FROM editor_tabs ORDER BY position, id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    EditorTab {
                        id: r.get(0)?,
                        position: r.get(1)?,
                        title: r.get(2)?,
                        connection_id: None,
                        database: r.get(4)?,
                        content: r.get(5)?,
                        cursor: r.get(6)?,
                        saved_query_id: r.get(7)?,
                        missing_database: r.get(8)?,
                        missing_dismissed: r.get(9)?,
                    },
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let (tab, cid) = r.map_err(db_err)?;
            out.push(EditorTab {
                connection_id: cid.as_deref().map(parse_conn_id).transpose()?,
                ..tab
            });
        }
        Ok(out)
    }
}
