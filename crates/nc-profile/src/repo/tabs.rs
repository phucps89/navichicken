use super::{db_err, parse_conn_id};
use crate::ProfileDb;
use nc_core::{ConnectionId, NcResult};
use rusqlite::params;
use serde::{Deserialize, Serialize};

/// What an editor tab edits, which decides how `content` is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum EditorTabKind {
    /// A SQL editor: `content` is the SQL text. Every tab before Phase 2.
    #[default]
    Sql,
    /// A MongoDB query editor: `content` is its editor state as JSON.
    MongoQuery,
    /// A MongoDB collection view: `content` is its query bar state (filter,
    /// projection, sort, skip, limit) as JSON.
    MongoCollection,
    /// A table designer: `content` is its draft state as JSON.
    TableDesign,
    /// A view, routine or trigger editor: `content` is its draft as JSON.
    ObjectEdit,
}

impl EditorTabKind {
    /// The value stored in `editor_tabs.kind` (same as the serde name).
    fn as_db(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::MongoQuery => "mongo_query",
            Self::MongoCollection => "mongo_collection",
            Self::TableDesign => "table_design",
            Self::ObjectEdit => "object_edit",
        }
    }

    fn from_db(s: &str) -> NcResult<Self> {
        match s {
            "sql" => Ok(Self::Sql),
            "mongo_query" => Ok(Self::MongoQuery),
            "mongo_collection" => Ok(Self::MongoCollection),
            "table_design" => Ok(Self::TableDesign),
            "object_edit" => Ok(Self::ObjectEdit),
            other => Err(db_err(format!("unknown editor tab kind `{other}`"))),
        }
    }
}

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
    /// What the tab edits; SQL when absent (tabs sent before Phase 2).
    #[serde(default)]
    pub kind: EditorTabKind,
}

pub struct TabRepo;

impl TabRepo {
    /// Replaces the stored tabs with `tabs` in a single transaction, leaving
    /// the rows named in `keep` (ones the UI could not restore) as they are.
    pub fn save_all(db: &ProfileDb, tabs: &[EditorTab], keep: &[String]) -> NcResult<()> {
        let keep = serde_json::to_string(keep).map_err(db_err)?;
        let mut conn = db.conn();
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute(
            "DELETE FROM editor_tabs WHERE id NOT IN (SELECT value FROM json_each(?1))",
            [keep],
        )
        .map_err(db_err)?;
        for t in tabs {
            tx.execute(
                "INSERT INTO editor_tabs
                   (id, position, title, connection_id, database, content, cursor, saved_query_id,
                    missing_database, missing_dismissed, kind)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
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
                    t.missing_dismissed,
                    t.kind.as_db()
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
                        missing_database, missing_dismissed, kind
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
                        kind: EditorTabKind::Sql,
                    },
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(10)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let (tab, cid, kind) = r.map_err(db_err)?;
            out.push(EditorTab {
                connection_id: cid.as_deref().map(parse_conn_id).transpose()?,
                kind: EditorTabKind::from_db(&kind)?,
                ..tab
            });
        }
        Ok(out)
    }
}
