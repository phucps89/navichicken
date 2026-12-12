use crate::migrations::migrations;
use nc_core::{NcError, NcResult, codes};
use nc_secrets::ProfileKey;
use rusqlite::{Connection, ErrorCode};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct ProfileDb {
    conn: Arc<Mutex<Connection>>,
}

impl ProfileDb {
    /// Opens (creating if needed) the encrypted database. `PRAGMA key` is the first
    /// statement on the connection, then the key is verified and migrations run.
    pub fn open(path: &Path, key: &ProfileKey) -> NcResult<Self> {
        let mut conn = Connection::open(path).map_err(db_err)?;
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
        migrations().to_latest(&mut conn).map_err(db_err)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn db_err(e: impl std::fmt::Display) -> NcError {
    NcError::new(codes::PROFILE_DB).with_detail(e.to_string())
}
