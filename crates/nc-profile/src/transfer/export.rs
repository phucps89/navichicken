use super::bundle::{BundledConnection, BundledProfile, FORMAT_VERSION, ProfileBundle};
use super::key_path::expand_key_path;
use crate::io_err;
use crate::repo::secrets_for_on;
use crate::{
    ConnectionRepo, GroupRepo, HistoryRepo, KnownHostRepo, OpenProfile, ProfileSettingsRepo,
    SavedQueryRepo,
};
use age::secrecy::SecretString as AgeSecret;
use chrono::Utc;
use nc_core::{ConnectionId, NcError, NcResult, SecretKind, SshAuth, codes};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::iter;
use std::path::Path;
use zeroize::Zeroizing;

/// Minimum export passphrase length, in characters (not bytes).
const MIN_PASSPHRASE_CHARS: usize = 12;

/// Largest SSH private key file embedded on export (1 MiB); real keys are a few KiB.
pub(crate) const MAX_SSH_KEY_BYTES: usize = 1 << 20;

/// What goes into an export. Defaults follow spec §11.4.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ExportOptions {
    /// `None` = every connection.
    pub connection_ids: Option<Vec<ConnectionId>>,
    pub include_secrets: bool,
    pub include_saved_queries: bool,
    pub include_history: bool,
    /// Embed key files of `PrivateKeyFile` SSH auth; only with `include_secrets`.
    pub embed_ssh_keys: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            connection_ids: None,
            include_secrets: true,
            include_saved_queries: true,
            include_history: false,
            embed_ssh_keys: false,
        }
    }
}

pub fn validate_export_passphrase(p: &SecretString) -> NcResult<()> {
    if p.expose_secret().chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(NcError::new(codes::PROFILE_EXPORT_WEAK_PASSPHRASE)
            .with_param("min", MIN_PASSPHRASE_CHARS));
    }
    Ok(())
}

/// Builds the bundle for `opts` and returns it age-encrypted under `pass`.
pub fn export_profile(
    p: &OpenProfile,
    opts: &ExportOptions,
    pass: &SecretString,
) -> NcResult<Vec<u8>> {
    export_with_work_factor(p, opts, pass, None)
}

/// `work_factor`: `None` = age's default scrypt cost; tests pass a low value.
pub(crate) fn export_with_work_factor(
    p: &OpenProfile,
    opts: &ExportOptions,
    pass: &SecretString,
    work_factor: Option<u8>,
) -> NcResult<Vec<u8>> {
    validate_export_passphrase(pass)?;
    let mut bundle = collect(p, opts)?;
    // A private key is a secret: embedding only happens when secrets are included.
    if opts.embed_ssh_keys && opts.include_secrets {
        for c in &mut bundle.connections {
            embed_ssh_key(c)?;
        }
    }
    let json = to_json(&bundle)?;
    drop(bundle);
    encrypt(&json, pass, work_factor)
}

/// Reads everything the options select under one lock of the profile database.
fn collect(p: &OpenProfile, opts: &ExportOptions) -> NcResult<ProfileBundle> {
    let conn = p.db.conn();
    let selected = |id: Option<ConnectionId>| match (&opts.connection_ids, id) {
        (None, _) | (Some(_), None) => true,
        (Some(ids), Some(id)) => ids.contains(&id),
    };

    let mut connections = Vec::new();
    for config in ConnectionRepo::list_on(&conn)? {
        if !selected(Some(config.id)) {
            continue;
        }
        let secrets = if opts.include_secrets {
            secrets_for_on(&conn, config.id)?.into_iter().collect()
        } else {
            Default::default()
        };
        connections.push(BundledConnection { config, secrets });
    }
    let saved_queries = if opts.include_saved_queries {
        SavedQueryRepo::list_on(&conn, None)?
            .into_iter()
            .filter(|q| selected(q.connection_id))
            .collect()
    } else {
        Vec::new()
    };
    let query_history = if opts.include_history {
        // Every language: the bundle carries SQL, Redis and Mongo history.
        HistoryRepo::search_on(&conn, "", u32::MAX, None)?
            .into_iter()
            .filter(|h| selected(h.connection_id))
            .collect()
    } else {
        Vec::new()
    };

    Ok(ProfileBundle {
        format_version: FORMAT_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        exported_at: Utc::now(),
        profile: BundledProfile {
            name: p.meta.name.clone(),
            settings: ProfileSettingsRepo::all_on(&conn)?,
        },
        groups: GroupRepo::list_on(&conn)?,
        connections,
        known_hosts: KnownHostRepo::list_on(&conn)?,
        saved_queries,
        query_history,
    })
}

/// For a connection using an SSH key file: stores the file's content as the
/// `SshPrivateKey` secret and switches the auth to `PrivateKeyStored`.
fn embed_ssh_key(c: &mut BundledConnection) -> NcResult<()> {
    let Some(ssh) = c.config.ssh.as_mut() else {
        return Ok(());
    };
    let SshAuth::PrivateKeyFile { path } = &ssh.auth else {
        return Ok(());
    };
    let key = read_key_file(path)?;
    c.secrets.insert(SecretKind::SshPrivateKey, key);
    ssh.auth = SshAuth::PrivateKeyStored;
    Ok(())
}

/// Reads a private key file for embedding: `~` expanded like the tunnel does,
/// a regular file (symlinks followed) of at most [`MAX_SSH_KEY_BYTES`], UTF-8.
fn read_key_file(path: &Path) -> NcResult<SecretString> {
    let unreadable = || {
        NcError::new(codes::PROFILE_EXPORT_SSH_KEY_UNREADABLE).with_param("path", path.display())
    };
    let local = expand_key_path(path)
        .ok_or_else(|| unreadable().with_detail("key path must be absolute or start with ~"))?;
    let meta = std::fs::metadata(&local).map_err(|e| unreadable().with_detail(e.to_string()))?;
    if !meta.is_file() {
        return Err(unreadable().with_detail("not a regular file"));
    }
    let file = std::fs::File::open(&local).map_err(|e| unreadable().with_detail(e.to_string()))?;
    // Bounded read: the size checked above may change before the read.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_SSH_KEY_BYTES + 1));
    file.take(MAX_SSH_KEY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| unreadable().with_detail(e.to_string()))?;
    if bytes.len() > MAX_SSH_KEY_BYTES {
        return Err(unreadable().with_detail("larger than 1 MiB"));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| unreadable().with_detail("not utf-8"))?;
    Ok(SecretString::from(text))
}

/// Serializes into a buffer sized exactly up front, so no partially-filled copy of
/// the plaintext is left behind by a reallocation; the buffer is zeroized on drop.
fn to_json(bundle: &ProfileBundle) -> NcResult<Zeroizing<Vec<u8>>> {
    let mut counter = ByteCounter(0);
    let plain = bundle.plaintext();
    serde_json::to_writer(&mut counter, &plain).map_err(io_err)?;
    let mut json = Zeroizing::new(Vec::with_capacity(counter.0));
    serde_json::to_writer(&mut *json, &plain).map_err(io_err)?;
    Ok(json)
}

struct ByteCounter(usize);

impl Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// age passphrase (scrypt) encryption. `work_factor`: `None` = age's default.
pub(crate) fn encrypt(
    plain: &[u8],
    pass: &SecretString,
    work_factor: Option<u8>,
) -> NcResult<Vec<u8>> {
    let mut recipient = age::scrypt::Recipient::new(AgeSecret::from(pass.expose_secret()));
    if let Some(wf) = work_factor {
        recipient.set_work_factor(wf);
    }
    let enc = age::Encryptor::with_recipients(iter::once(&recipient as &dyn age::Recipient))
        .map_err(io_err)?;
    let mut out = Vec::new();
    let mut w = enc.wrap_output(&mut out).map_err(io_err)?;
    w.write_all(plain).map_err(io_err)?;
    w.finish().map_err(io_err)?;
    Ok(out)
}
