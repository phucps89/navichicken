use super::db_err;
use crate::ProfileDb;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use nc_core::NcResult;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct KnownHost {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint_sha256: String,
    pub public_key_b64: String,
}

pub struct KnownHostRepo;

impl KnownHostRepo {
    pub fn get(db: &ProfileDb, host: &str, port: u16) -> NcResult<Vec<KnownHost>> {
        let conn = db.conn();
        let mut stmt = conn
            .prepare(
                "SELECT key_type, fingerprint, public_key FROM known_hosts
                 WHERE host = ?1 AND port = ?2 ORDER BY key_type",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![host, port], |r| {
                Ok(KnownHost {
                    host: host.to_owned(),
                    port,
                    key_type: r.get(0)?,
                    fingerprint_sha256: r.get(1)?,
                    public_key_b64: r.get(2)?,
                })
            })
            .map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    pub fn upsert(db: &ProfileDb, h: &KnownHost) -> NcResult<()> {
        upsert_on(&db.conn(), h)
    }

    pub(crate) fn upsert_on(conn: &Connection, h: &KnownHost) -> NcResult<()> {
        upsert_on(conn, h)
    }

    /// Every stored host key, ordered by host, port and key type.
    pub fn list(db: &ProfileDb) -> NcResult<Vec<KnownHost>> {
        Self::list_on(&db.conn())
    }

    /// Forgets one host key (no error when it is not stored).
    pub fn delete(db: &ProfileDb, host: &str, port: u16, key_type: &str) -> NcResult<()> {
        db.conn()
            .execute(
                "DELETE FROM known_hosts WHERE host = ?1 AND port = ?2 AND key_type = ?3",
                params![host, port, key_type],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Every stored host key, ordered by host, port and key type.
    pub(crate) fn list_on(conn: &Connection) -> NcResult<Vec<KnownHost>> {
        let mut stmt = conn
            .prepare(
                "SELECT host, port, key_type, fingerprint, public_key FROM known_hosts
                 ORDER BY host, port, key_type",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(KnownHost {
                    host: r.get(0)?,
                    port: r.get(1)?,
                    key_type: r.get(2)?,
                    fingerprint_sha256: r.get(3)?,
                    public_key_b64: r.get(4)?,
                })
            })
            .map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    /// Imports `known_hosts` content. Hashed (`|1|`) entries and `@cert-authority` /
    /// `@revoked` lines are skipped. Returns the number of host entries stored.
    pub fn import_openssh(db: &ProfileDb, content: &str) -> NcResult<usize> {
        let mut entries = Vec::new();
        for line in content.lines() {
            entries.extend(parse_line(line));
        }
        let mut conn = db.conn();
        let tx = conn.transaction().map_err(db_err)?;
        for e in &entries {
            upsert_on(&tx, e)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(entries.len())
    }
}

fn upsert_on(conn: &Connection, h: &KnownHost) -> NcResult<()> {
    conn.execute(
        "INSERT INTO known_hosts (host, port, key_type, fingerprint, public_key)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(host, port, key_type) DO UPDATE SET
           fingerprint = excluded.fingerprint, public_key = excluded.public_key",
        params![
            h.host,
            h.port,
            h.key_type,
            h.fingerprint_sha256,
            h.public_key_b64
        ],
    )
    .map_err(db_err)?;
    Ok(())
}

fn parse_line(line: &str) -> Vec<KnownHost> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
        return Vec::new();
    }
    let mut parts = line.split_whitespace();
    let (Some(hosts), Some(key_type), Some(key_b64)) = (parts.next(), parts.next(), parts.next())
    else {
        return Vec::new();
    };
    if hosts.starts_with("|1|") {
        return Vec::new();
    }
    let Ok(raw) = STANDARD.decode(key_b64) else {
        return Vec::new();
    };
    let fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(&raw)));
    hosts
        .split(',')
        .filter_map(|h| {
            let (host, port) = split_host_port(h)?;
            Some(KnownHost {
                host,
                port,
                key_type: key_type.to_owned(),
                fingerprint_sha256: fingerprint.clone(),
                public_key_b64: key_b64.to_owned(),
            })
        })
        .collect()
}

fn split_host_port(h: &str) -> Option<(String, u16)> {
    if h.is_empty() || h.starts_with('|') || h.starts_with('!') {
        return None;
    }
    if let Some(rest) = h.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        return Some((host.to_owned(), port.parse().ok()?));
    }
    Some((h.to_owned(), 22))
}
