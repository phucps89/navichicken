use super::db_err;
use crate::ProfileDb;
use nc_core::NcResult;
use rusqlite::{OptionalExtension, params};

const HISTORY_ENABLED: &str = "history_enabled";

pub struct ProfileSettingsRepo;

impl ProfileSettingsRepo {
    /// Query history recording; enabled unless explicitly turned off.
    pub fn history_enabled(db: &ProfileDb) -> NcResult<bool> {
        let v: Option<Option<String>> = db
            .conn()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![HISTORY_ENABLED],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        Ok(v.flatten().as_deref() != Some("false"))
    }

    pub fn set_history_enabled(db: &ProfileDb, enabled: bool) -> NcResult<()> {
        db.conn()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![HISTORY_ENABLED, enabled.to_string()],
            )
            .map_err(db_err)?;
        Ok(())
    }
}
