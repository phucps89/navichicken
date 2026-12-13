use super::{db_err, parse_group_id};
use crate::ProfileDb;
use nc_core::{ConnectionConfig, GroupId, NcResult};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    pub parent_id: Option<GroupId>,
    pub sort: i32,
}

pub struct GroupRepo;

impl GroupRepo {
    pub fn list(db: &ProfileDb) -> NcResult<Vec<Group>> {
        Self::list_on(&db.conn())
    }

    pub(crate) fn list_on(conn: &Connection) -> NcResult<Vec<Group>> {
        let mut stmt = conn
            .prepare("SELECT id, name, parent_id, sort FROM groups ORDER BY sort, name, id")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i32>(3)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let (id, name, parent, sort) = r.map_err(db_err)?;
            out.push(Group {
                id: parse_group_id(&id)?,
                name,
                parent_id: parent.as_deref().map(parse_group_id).transpose()?,
                sort,
            });
        }
        Ok(out)
    }

    pub fn upsert(db: &ProfileDb, g: &Group) -> NcResult<()> {
        Self::upsert_on(&db.conn(), g)
    }

    pub(crate) fn upsert_on(conn: &Connection, g: &Group) -> NcResult<()> {
        conn.execute(
            "INSERT INTO groups (id, name, parent_id, sort) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name,
               parent_id = excluded.parent_id, sort = excluded.sort",
            params![
                g.id.to_string(),
                g.name,
                g.parent_id.map(|p| p.to_string()),
                g.sort
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Deletes the group; its child groups and connections move to its parent
    /// (`None` = root), all in one transaction.
    pub fn delete(db: &ProfileDb, id: GroupId) -> NcResult<()> {
        let mut conn = db.conn();
        let tx = conn.transaction().map_err(db_err)?;
        let parent: Option<String> = tx
            .query_row(
                "SELECT parent_id FROM groups WHERE id = ?1",
                params![id.to_string()],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(db_err)?
            .flatten();
        let parent_id = parent.as_deref().map(parse_group_id).transpose()?;
        tx.execute(
            "UPDATE groups SET parent_id = ?1 WHERE parent_id = ?2",
            params![parent, id.to_string()],
        )
        .map_err(db_err)?;

        let rows: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare("SELECT id, data FROM connections")
                .map_err(db_err)?;
            let it = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(db_err)?;
            it.collect::<Result<_, _>>().map_err(db_err)?
        };
        for (cid, data) in rows {
            let mut cfg: ConnectionConfig = serde_json::from_str(&data).map_err(db_err)?;
            if cfg.group_id == Some(id) {
                cfg.group_id = parent_id;
                tx.execute(
                    "UPDATE connections SET data = ?1 WHERE id = ?2",
                    params![serde_json::to_string(&cfg).map_err(db_err)?, cid],
                )
                .map_err(db_err)?;
            }
        }
        tx.execute("DELETE FROM groups WHERE id = ?1", params![id.to_string()])
            .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }
}
