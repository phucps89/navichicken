use super::db_err;
use crate::ProfileDb;
use nc_core::NcResult;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

const HISTORY_ENABLED: &str = "history_enabled";
const CONTINUE_ON_ERROR: &str = "run.continue_on_error";

pub struct ProfileSettingsRepo;

impl ProfileSettingsRepo {
    /// Query history recording; enabled unless explicitly turned off.
    pub fn history_enabled(db: &ProfileDb) -> NcResult<bool> {
        Ok(Self::get(db, HISTORY_ENABLED)?.as_deref() != Some("false"))
    }

    pub fn set_history_enabled(db: &ProfileDb, enabled: bool) -> NcResult<()> {
        Self::set(db, HISTORY_ENABLED, &enabled.to_string())
    }

    /// Whether a script keeps running its next statements after one fails;
    /// off unless explicitly turned on.
    pub fn continue_on_error(db: &ProfileDb) -> NcResult<bool> {
        Ok(Self::get(db, CONTINUE_ON_ERROR)?.as_deref() == Some("true"))
    }

    pub fn set_continue_on_error(db: &ProfileDb, on: bool) -> NcResult<()> {
        Self::set(db, CONTINUE_ON_ERROR, &on.to_string())
    }

    fn get(db: &ProfileDb, key: &str) -> NcResult<Option<String>> {
        let v: Option<Option<String>> = db
            .conn()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        Ok(v.flatten())
    }

    fn set(db: &ProfileDb, key: &str, value: &str) -> NcResult<()> {
        db.conn()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Every profile setting with a non-null value.
    pub(crate) fn all_on(conn: &Connection) -> NcResult<BTreeMap<String, String>> {
        let mut stmt = conn
            .prepare("SELECT key, value FROM settings WHERE value IS NOT NULL ORDER BY key")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    /// Stores `key = value` unless the key already exists.
    pub(crate) fn insert_if_absent_on(conn: &Connection, key: &str, value: &str) -> NcResult<()> {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING",
            params![key, value],
        )
        .map_err(db_err)?;
        Ok(())
    }
}
