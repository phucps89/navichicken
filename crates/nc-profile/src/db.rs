use crate::migrations::migrations;
use nc_core::{NcError, NcResult, codes};
use nc_secrets::ProfileKey;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct ProfileDb {
    conn: Arc<Mutex<Connection>>,
}

impl ProfileDb {
    /// Creates the encrypted database of a new profile (or opens it when the
    /// file exists). Only profile provisioning creates a database file.
    pub fn create(path: &Path, key: &ProfileKey) -> NcResult<Self> {
        Self::connect(path, key, OpenFlags::default())
    }

    /// Opens the existing encrypted database. A missing file is
    /// `profile.not_found`: opening never creates an empty profile in place
    /// of one whose data is gone. `PRAGMA key` is the first statement on the
    /// connection, then the key is verified and migrations run.
    pub fn open(path: &Path, key: &ProfileKey) -> NcResult<Self> {
        let flags = OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE;
        Self::connect(path, key, flags).map_err(|e| {
            if e.code == codes::PROFILE_DB && !path.exists() {
                NcError::new(codes::PROFILE_NOT_FOUND)
            } else {
                e
            }
        })
    }

    fn connect(path: &Path, key: &ProfileKey, flags: OpenFlags) -> NcResult<Self> {
        let mut conn = Connection::open_with_flags(path, flags).map_err(db_err)?;
        let pragma = Zeroizing::new(format!("PRAGMA key = \"{}\";", *key.sqlcipher_pragma()));
        conn.execute_batch(&pragma).map_err(db_err)?;
        // SQLCipher only notices a wrong key on the first real read.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .map_err(|e| match &e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::NotADatabase => {
                NcError::new(codes::PROFILE_BAD_KEY)
            }
            _ => db_err(e),
        })?;
        register_functions(&conn).map_err(db_err)?;
        migrations().to_latest(&mut conn).map_err(db_err)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// SQL functions the repositories use. `nc_lower(text)` lower-cases with
/// Unicode rules (SQLite's `lower()` and `LIKE` fold only ASCII, so `Đức`
/// would not match `đức`); NULL stays NULL.
pub(crate) fn register_functions(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(
        "nc_lower",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|s| s.to_lowercase())),
    )
}

fn db_err(e: impl std::fmt::Display) -> NcError {
    NcError::new(codes::PROFILE_DB).with_detail(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_missing_database_is_not_found_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.db");
        let e = ProfileDb::open(&path, &ProfileKey::generate())
            .err()
            .unwrap();
        assert_eq!(e.code, codes::PROFILE_NOT_FOUND);
        assert!(!path.exists(), "open must not create the file");

        let key = ProfileKey::generate();
        ProfileDb::create(&path, &key).unwrap();
        assert!(path.exists());
        ProfileDb::open(&path, &key).unwrap();
    }

    #[test]
    fn nc_lower_folds_unicode() {
        let conn = Connection::open_in_memory().unwrap();
        register_functions(&conn).unwrap();
        let lowered: (String, Option<String>) = conn
            .query_row(
                "SELECT nc_lower('ĐỨC Ánh ÉCOLE'), nc_lower(NULL)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(lowered, ("đức ánh école".to_owned(), None));
    }
}
