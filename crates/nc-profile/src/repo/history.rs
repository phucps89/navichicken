use super::settings::ProfileSettingsRepo;
use super::{db_err, fmt_ts, parse_conn_id, parse_ts};
use crate::ProfileDb;
use chrono::{DateTime, Utc};
use nc_core::{ConnectionId, NcResult, redact_redis_line, redact_sql};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// The language of a history entry: what the line was run as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum HistoryLanguage {
    /// A SQL statement (MySQL, PostgreSQL, SQLite); every entry before Phase 2.
    #[default]
    Sql,
    /// A Redis console line.
    Redis,
    /// A MongoDB operation (its structured JSON form).
    Mongo,
}

impl HistoryLanguage {
    /// The value stored in `query_history.language` (same as the serde name).
    fn as_db(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::Redis => "redis",
            Self::Mongo => "mongo",
        }
    }

    fn from_db(s: &str) -> NcResult<Self> {
        match s {
            "sql" => Ok(Self::Sql),
            "redis" => Ok(Self::Redis),
            "mongo" => Ok(Self::Mongo),
            other => Err(db_err(format!("unknown history language `{other}`"))),
        }
    }
}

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
    /// What the entry was run as; SQL when absent (`.ncprofile` files
    /// written before Phase 2).
    #[serde(default)]
    pub language: HistoryLanguage,
}

/// The entry's text with its passwords masked: a Redis console line as one
/// command (the console reads `\r` and `\n` in it as spaces), anything else
/// line by line.
fn redacted_text(e: &HistoryEntry) -> Cow<'_, str> {
    match e.language {
        HistoryLanguage::Redis => redact_redis_line(&e.sql),
        HistoryLanguage::Sql | HistoryLanguage::Mongo => redact_sql(&e.sql),
    }
}

pub struct HistoryRepo;

impl HistoryRepo {
    /// Stores the entry with its text redacted (passwords in SQL and in Redis
    /// lines alike); does nothing when history is disabled.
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
               (connection_id, database, sql, executed_at, duration_ms, ok, rows, language)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                e.connection_id.map(|c| c.to_string()),
                e.database,
                redacted_text(e).as_ref(),
                fmt_ts(e.executed_at),
                i64::try_from(e.duration_ms).unwrap_or(i64::MAX),
                e.ok,
                e.rows.map(|r| i64::try_from(r).unwrap_or(i64::MAX)),
                e.language.as_db(),
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Like [`Self::insert_on`], unless an entry with the same connection, (redacted)
    /// SQL and execution time already exists. Returns whether a row was inserted.
    pub(crate) fn insert_if_absent_on(conn: &Connection, e: &HistoryEntry) -> NcResult<bool> {
        let n = conn
            .execute(
                "INSERT INTO query_history
                   (connection_id, database, sql, executed_at, duration_ms, ok, rows, language)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
                 WHERE NOT EXISTS (SELECT 1 FROM query_history
                   WHERE connection_id IS ?1 AND sql = ?3 AND executed_at = ?4)",
                params![
                    e.connection_id.map(|c| c.to_string()),
                    e.database,
                    redacted_text(e).as_ref(),
                    fmt_ts(e.executed_at),
                    i64::try_from(e.duration_ms).unwrap_or(i64::MAX),
                    e.ok,
                    e.rows.map(|r| i64::try_from(r).unwrap_or(i64::MAX)),
                    e.language.as_db(),
                ],
            )
            .map_err(db_err)?;
        Ok(n > 0)
    }

    /// Case-insensitive substring match on the text (Unicode case folding, so
    /// `đức` finds `Đức`), newest first. Empty `text` matches everything;
    /// `language` keeps one language only (`None`: every language).
    pub fn search(
        db: &ProfileDb,
        text: &str,
        limit: u32,
        language: Option<HistoryLanguage>,
    ) -> NcResult<Vec<HistoryEntry>> {
        Self::search_on(&db.conn(), text, limit, language)
    }

    pub(crate) fn search_on(
        conn: &Connection,
        text: &str,
        limit: u32,
        language: Option<HistoryLanguage>,
    ) -> NcResult<Vec<HistoryEntry>> {
        // `instr` takes the text literally (no LIKE wildcards to escape);
        // `nc_lower` (see `db::register_functions`) folds non-ASCII case too.
        let mut stmt = conn
            .prepare(
                "SELECT id, connection_id, database, sql, executed_at, duration_ms, ok, rows,
                        language
                 FROM query_history
                 WHERE instr(nc_lower(sql), ?1) > 0 AND (?3 IS NULL OR language = ?3)
                 ORDER BY executed_at DESC, id DESC LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(
                params![
                    text.to_lowercase(),
                    limit,
                    language.map(HistoryLanguage::as_db)
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, bool>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, String>(8)?,
                    ))
                },
            )
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let (id, cid, database, sql, ts, dur, ok, nrows, language) = r.map_err(db_err)?;
            out.push(HistoryEntry {
                id: Some(id),
                connection_id: cid.as_deref().map(parse_conn_id).transpose()?,
                database,
                sql,
                executed_at: parse_ts(&ts)?,
                duration_ms: dur.and_then(|d| u64::try_from(d).ok()).unwrap_or(0),
                ok,
                rows: nrows.and_then(|n| u64::try_from(n).ok()),
                language: HistoryLanguage::from_db(&language)?,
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
