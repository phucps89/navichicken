use super::settings::ProfileSettingsRepo;
use super::{db_err, fmt_ts, parse_conn_id, parse_ts};
use crate::ProfileDb;
use chrono::{DateTime, Utc};
use nc_core::{ConnectionId, NcResult, redact_sql};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct HistoryEntry {
    pub id: Option<i64>,
    pub connection_id: Option<ConnectionId>,
    pub database: Option<String>,
    pub sql: String,
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub executed_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub ok: bool,
    pub rows: Option<u64>,
}

pub struct HistoryRepo;

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl HistoryRepo {
    /// Stores the entry with its SQL redacted; does nothing when history is disabled.
    pub fn record(db: &ProfileDb, e: HistoryEntry) -> NcResult<()> {
        if !ProfileSettingsRepo::history_enabled(db)? {
            return Ok(());
        }
        Self::insert_on(&db.conn(), &e)
    }

    /// Inserts the entry (SQL redacted) with a fresh id, ignoring the history setting.
    pub(crate) fn insert_on(conn: &Connection, e: &HistoryEntry) -> NcResult<()> {
        conn.execute(
            "INSERT INTO query_history
               (connection_id, database, sql, executed_at, duration_ms, ok, rows)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                e.connection_id.map(|c| c.to_string()),
                e.database,
                redact_sql(&e.sql).as_ref(),
                fmt_ts(e.executed_at),
                i64::try_from(e.duration_ms).unwrap_or(i64::MAX),
                e.ok,
                e.rows.map(|r| i64::try_from(r).unwrap_or(i64::MAX)),
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Case-insensitive substring match on the SQL, newest first.
    /// Like [`Self::insert_on`], unless an entry with the same connection, (redacted)
    /// SQL and execution time already exists. Returns whether a row was inserted.
    pub(crate) fn insert_if_absent_on(conn: &Connection, e: &HistoryEntry) -> NcResult<bool> {
        let n = conn
            .execute(
                "INSERT INTO query_history
                   (connection_id, database, sql, executed_at, duration_ms, ok, rows)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
                 WHERE NOT EXISTS (SELECT 1 FROM query_history
                   WHERE connection_id IS ?1 AND sql = ?3 AND executed_at = ?4)",
                params![
                    e.connection_id.map(|c| c.to_string()),
                    e.database,
                    redact_sql(&e.sql).as_ref(),
                    fmt_ts(e.executed_at),
                    i64::try_from(e.duration_ms).unwrap_or(i64::MAX),
                    e.ok,
                    e.rows.map(|r| i64::try_from(r).unwrap_or(i64::MAX)),
                ],
            )
            .map_err(db_err)?;
        Ok(n > 0)
    }

    pub fn search(db: &ProfileDb, text: &str, limit: u32) -> NcResult<Vec<HistoryEntry>> {
        Self::search_on(&db.conn(), text, limit)
    }

    pub(crate) fn search_on(
        conn: &Connection,
        text: &str,
        limit: u32,
    ) -> NcResult<Vec<HistoryEntry>> {
        let pattern = format!("%{}%", escape_like(text));
        let mut stmt = conn
            .prepare(
                "SELECT id, connection_id, database, sql, executed_at, duration_ms, ok, rows
                 FROM query_history WHERE sql LIKE ?1 ESCAPE '\\'
                 ORDER BY executed_at DESC, id DESC LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![pattern, limit], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, bool>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let (id, cid, database, sql, ts, dur, ok, nrows) = r.map_err(db_err)?;
            out.push(HistoryEntry {
                id: Some(id),
                connection_id: cid.as_deref().map(parse_conn_id).transpose()?,
                database,
                sql,
                executed_at: parse_ts(&ts)?,
                duration_ms: dur.and_then(|d| u64::try_from(d).ok()).unwrap_or(0),
                ok,
                rows: nrows.and_then(|n| u64::try_from(n).ok()),
            });
        }
        Ok(out)
    }

    pub fn clear(db: &ProfileDb) -> NcResult<()> {
        db.conn()
            .execute("DELETE FROM query_history", [])
            .map_err(db_err)?;
        Ok(())
    }
}
