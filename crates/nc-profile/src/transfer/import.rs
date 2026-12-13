use super::bundle::{FORMAT_VERSION, ProfileBundle};
use super::key_path::{expand_key_path, is_unc_or_verbatim};
use crate::repo::{copy_name, db_err, set_secret_on};
use crate::{
    ConnectionRepo, GroupRepo, HistoryRepo, KnownHostRepo, OpenProfile, ProfileSettingsRepo,
    SavedQueryRepo,
};
use age::secrecy::SecretString as AgeSecret;
use nc_core::{
    ConnectionConfig, ConnectionId, NcError, NcResult, SecretKey, SecretKind, SshAuth, codes,
};
use rusqlite::Connection;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::iter;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ImportPreview {
    pub items: Vec<ImportItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ImportItem {
    pub connection_id: ConnectionId,
    pub name: String,
    /// A connection with this id already exists in the target profile.
    pub conflict: bool,
    /// SSH key file the connection points at that does not exist on this machine.
    pub missing_ssh_key_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    Skip,
    Overwrite,
    Copy,
}

/// Per-connection outcome counts of [`apply_import`]; each connection in the bundle
/// is counted exactly once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ImportReport {
    /// New connections (no id conflict with the target).
    pub imported: u32,
    /// Conflicting connections left untouched (`Skip`, also the default).
    pub skipped: u32,
    /// Conflicting connections replaced by the bundle's version (`Overwrite`).
    pub overwritten: u32,
    /// Conflicting connections added under a new id and ` (n)` name (`Copy`).
    pub copied: u32,
}

/// Decrypts and parses a `.ncprofile` file. Any decryption or parse failure is
/// `profile.import.bad_passphrase_or_corrupt`; a newer format is
/// `profile.import.unsupported_version` (param `found`).
pub fn read_bundle(bytes: &[u8], pass: &SecretString) -> NcResult<ProfileBundle> {
    decrypt_bundle(bytes, pass, None)
}

fn corrupt() -> NcError {
    // No detail: parse errors may quote decrypted (secret) content.
    NcError::new(codes::PROFILE_IMPORT_BAD_PASSPHRASE_OR_CORRUPT)
}

/// `max_work_factor`: `None` = age's default bound (about 16x the work this device
/// does in one second), so a crafted file cannot make the import hang.
pub(crate) fn decrypt_bundle(
    bytes: &[u8],
    pass: &SecretString,
    max_work_factor: Option<u8>,
) -> NcResult<ProfileBundle> {
    let dec = age::Decryptor::new(bytes).map_err(|_| corrupt())?;
    let mut identity = age::scrypt::Identity::new(AgeSecret::from(pass.expose_secret()));
    if let Some(max) = max_work_factor {
        identity.set_max_work_factor(max);
    }
    let mut reader = dec
        .decrypt(iter::once(&identity as &dyn age::Identity))
        .map_err(|_| corrupt())?;
    // The plaintext is never longer than the ciphertext: no reallocation leaves an
    // unzeroized copy behind.
    let mut json = Zeroizing::new(Vec::with_capacity(bytes.len()));
    reader.read_to_end(&mut json).map_err(|_| corrupt())?;

    // Read the version alone first: a newer format may not parse as this one.
    #[derive(Deserialize)]
    struct Version {
        format_version: u32,
    }
    let v: Version = serde_json::from_slice(&json).map_err(|_| corrupt())?;
    if v.format_version > FORMAT_VERSION {
        return Err(NcError::new(codes::PROFILE_IMPORT_UNSUPPORTED_VERSION)
            .with_param("found", v.format_version));
    }
    serde_json::from_slice(&json).map_err(|_| corrupt())
}

/// Lists the bundle's connections, flagging id conflicts with `target` (`None` =
/// import as a new profile) and SSH key files missing on this machine.
pub fn preview_import(b: &ProfileBundle, target: Option<&OpenProfile>) -> ImportPreview {
    let existing: HashSet<ConnectionId> = target
        .map(|t| match ConnectionRepo::list(&t.db) {
            Ok(list) => list.into_iter().map(|c| c.id).collect(),
            Err(e) => {
                // apply_import treats unresolved conflicts as Skip, so this is safe.
                tracing::warn!(code = %e.code, "cannot list target connections for preview");
                HashSet::new()
            }
        })
        .unwrap_or_default();
    let items = b
        .connections
        .iter()
        .map(|c| ImportItem {
            connection_id: c.config.id,
            name: c.config.name.clone(),
            conflict: existing.contains(&c.config.id),
            missing_ssh_key_path: missing_key_path(&c.config),
        })
        .collect();
    ImportPreview { items }
}

fn missing_key_path(c: &ConnectionConfig) -> Option<PathBuf> {
    missing_key_path_with(c, Path::is_file)
}

/// The key file path of `c` when `is_file` says it is not a file on this
/// machine (after `~` expansion). A relative path counts as missing; a UNC or
/// verbatim path counts as missing without being probed (see
/// [`is_unc_or_verbatim`]): the bundle comes from someone else.
pub(super) fn missing_key_path_with(
    c: &ConnectionConfig,
    mut is_file: impl FnMut(&Path) -> bool,
) -> Option<PathBuf> {
    let SshAuth::PrivateKeyFile { path } = &c.ssh.as_ref()?.auth else {
        return None;
    };
    let present = !is_unc_or_verbatim(path)
        && expand_key_path(path)
            .is_some_and(|local| !is_unc_or_verbatim(&local) && is_file(&local));
    (!present).then(|| path.clone())
}

/// Writes the bundle into `target` in one transaction; any error rolls everything
/// back. New connections are always imported; a conflicting one follows its
/// resolution (default `Skip`); `Overwrite` replaces the config and sets every
/// secret kind the bundle carries, keeping the target's other secrets. Groups, known hosts, saved queries and settings are
/// merged by id/key, keeping the target's version on conflict; history entries are
/// appended unless one with the same connection, SQL and time already exists.
pub fn apply_import(
    b: ProfileBundle,
    target: &OpenProfile,
    resolutions: &HashMap<ConnectionId, ConflictResolution>,
) -> NcResult<ImportReport> {
    let mut conn = target.db.conn();
    let tx = conn.transaction().map_err(db_err)?;

    let mut groups: HashSet<_> = GroupRepo::list_on(&tx)?.into_iter().map(|g| g.id).collect();
    for g in b.groups.iter().filter(|g| groups.insert(g.id)) {
        GroupRepo::upsert_on(&tx, g)?;
    }

    let mut report = ImportReport::default();
    for bc in b.connections {
        let mut config = bc.config;
        if ConnectionRepo::get_on(&tx, config.id)?.is_none() {
            write_connection(&tx, &config, &bc.secrets)?;
            report.imported += 1;
            continue;
        }
        match resolutions
            .get(&config.id)
            .copied()
            .unwrap_or(ConflictResolution::Skip)
        {
            ConflictResolution::Skip => report.skipped += 1,
            ConflictResolution::Overwrite => {
                // Kinds absent from the bundle keep the target's values.
                write_connection(&tx, &config, &bc.secrets)?;
                report.overwritten += 1;
            }
            ConflictResolution::Copy => {
                let names: Vec<String> = ConnectionRepo::list_on(&tx)?
                    .into_iter()
                    .map(|c| c.name)
                    .collect();
                config.name = copy_name(&config.name, &names);
                config.id = ConnectionId::new();
                write_connection(&tx, &config, &bc.secrets)?;
                report.copied += 1;
            }
        }
    }

    let mut hosts: HashSet<_> = KnownHostRepo::list_on(&tx)?
        .into_iter()
        .map(|h| (h.host, h.port, h.key_type))
        .collect();
    for h in &b.known_hosts {
        if hosts.insert((h.host.clone(), h.port, h.key_type.clone())) {
            KnownHostRepo::upsert_on(&tx, h)?;
        }
    }

    let mut queries: HashSet<_> = SavedQueryRepo::list_on(&tx, None)?
        .into_iter()
        .map(|q| q.id)
        .collect();
    for q in b.saved_queries.iter().filter(|q| queries.insert(q.id)) {
        SavedQueryRepo::upsert_on(&tx, q)?;
    }

    // Exported newest first; insert oldest first. Re-importing adds no duplicates.
    for h in b.query_history.iter().rev() {
        HistoryRepo::insert_if_absent_on(&tx, h)?;
    }

    for (k, v) in &b.profile.settings {
        ProfileSettingsRepo::insert_if_absent_on(&tx, k, v)?;
    }

    tx.commit().map_err(db_err)?;
    Ok(report)
}

fn write_connection(
    conn: &Connection,
    config: &ConnectionConfig,
    secrets: &BTreeMap<SecretKind, SecretString>,
) -> NcResult<()> {
    ConnectionRepo::upsert_on(conn, config)?;
    for (kind, value) in secrets {
        let key = SecretKey {
            connection_id: config.id,
            kind: *kind,
        };
        set_secret_on(conn, &key, value)?;
    }
    Ok(())
}
