//! Profile export / import (`.ncprofile`, spec §11.4).
//!
//! Paths come from the native save/open dialogs; Rust reads and writes the
//! files. The decrypted bundle never crosses IPC: [`read_import`] keeps it in
//! [`ImportSessions`] under a random token and sends only the preview, and
//! [`apply_import`] consumes the token. A pending bundle is dropped (its
//! secrets zeroized) when applied, whether that succeeds or not, when the
//! dialog discards it, after [`IMPORT_SESSION_TTL`], and on every profile
//! switch.

use super::connections::apply_saved;
use super::profile::{self, NewProtectionInput, current};
use super::{SecretInput, blocking};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{ConnectionConfig, ConnectionId, NcError, NcResult, codes};
use nc_profile::{
    ConflictResolution, ConnectionRepo, ExportOptions, ImportPreview, ImportReport, OpenProfile,
    ProfileBundle,
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use zeroize::Zeroizing;

/// How long a decrypted bundle waits for [`apply_import`].
pub const IMPORT_SESSION_TTL: Duration = Duration::from_secs(10 * 60);

/// Largest `.ncprofile` file read; far above any real profile export.
const MAX_IMPORT_FILE_BYTES: u64 = 256 << 20;

/// What the import dialog gets back from reading a file: never the bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ImportSession {
    /// Hands the pending bundle to [`apply_import`]; valid for 10 minutes.
    pub token: String,
    /// Name of the exported profile (the default name of a new profile).
    pub profile_name: String,
    /// Conflicts are computed against the open profile, if any.
    pub preview: ImportPreview,
}

/// Where an import goes. `Debug` never shows a passphrase.
#[derive(Debug, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportTargetInput {
    /// A profile created for the import, then opened.
    NewProfile {
        name: String,
        protection: NewProtectionInput,
    },
    /// Merged into the open profile.
    Current,
}

struct PendingImport {
    bundle: ProfileBundle,
    expires_at: Instant,
}

#[derive(Default)]
struct Pending {
    /// Bumped by every [`ImportSessions::clear`], so a bundle read under the
    /// previous profile cannot be stored after the switch.
    generation: u64,
    by_token: HashMap<String, PendingImport>,
}

impl Pending {
    /// Drops every expired bundle (dropping zeroizes its secrets).
    fn purge(&mut self) {
        let now = Instant::now();
        self.by_token.retain(|_, p| p.expires_at > now);
    }
}

/// Decrypted bundles waiting for [`apply_import`], by token.
pub struct ImportSessions {
    ttl: Duration,
    pending: Arc<Mutex<Pending>>,
}

impl ImportSessions {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            pending: Arc::default(),
        }
    }

    fn lock(pending: &Mutex<Pending>) -> std::sync::MutexGuard<'_, Pending> {
        pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The current generation: take it before reading anything of the open
    /// profile, and hand it to [`Self::insert`].
    pub fn generation(&self) -> u64 {
        Self::lock(&self.pending).generation
    }

    /// Keeps `bundle` and returns its token, unless a profile switch happened
    /// since `generation` was taken: then the bundle is dropped and the result
    /// is `profile.import.session_expired`. A timer drops a kept bundle once
    /// expired, even if nobody asks for it again.
    pub fn insert(&self, bundle: ProfileBundle, generation: u64) -> NcResult<String> {
        let token = uuid::Uuid::new_v4().to_string();
        {
            let mut pending = Self::lock(&self.pending);
            if pending.generation != generation {
                return Err(NcError::new(codes::PROFILE_IMPORT_SESSION_EXPIRED));
            }
            pending.purge();
            pending.by_token.insert(
                token.clone(),
                PendingImport {
                    bundle,
                    expires_at: Instant::now() + self.ttl,
                },
            );
        }
        let weak: Weak<_> = Arc::downgrade(&self.pending);
        // A little past the expiry, so the bundle is certainly expired by then.
        let wait = self.ttl + Duration::from_millis(10);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(wait).await;
            if let Some(pending) = weak.upgrade() {
                Self::lock(&pending).purge();
            }
        });
        Ok(token)
    }

    /// Removes and returns the bundle of `token`, or
    /// `profile.import.session_expired`.
    pub fn take(&self, token: &str) -> NcResult<ProfileBundle> {
        let mut pending = Self::lock(&self.pending);
        pending.purge();
        pending
            .by_token
            .remove(token)
            .map(|p| p.bundle)
            .ok_or_else(|| NcError::new(codes::PROFILE_IMPORT_SESSION_EXPIRED))
    }

    /// Drops the bundle of `token`, if it is still there.
    pub fn discard(&self, token: &str) {
        let removed = Self::lock(&self.pending).by_token.remove(token);
        // Dropped (zeroized) outside the lock.
        drop(removed);
    }

    /// Drops every pending bundle (on a profile switch).
    pub fn clear(&self) {
        let mut pending = Self::lock(&self.pending);
        pending.generation += 1;
        pending.by_token.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        Self::lock(&self.pending).by_token.len()
    }
}

fn invalid_path() -> NcError {
    NcError::new(codes::EXPORT_INVALID_PATH)
}

/// Encrypts the open profile (what `opts` selects) under `passphrase` and
/// writes it to `path`. Returns how many connections were exported.
pub fn export(
    state: &AppState,
    opts: &ExportOptions,
    passphrase: &SecretString,
    path: &Path,
) -> NcResult<u32> {
    nc_profile::validate_export_passphrase(passphrase)?;
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(invalid_path());
    }
    let p = current(state)?;
    let count = selected_connections(&p, opts)?;
    let bytes = nc_profile::export_profile(&p, opts, passphrase)?;
    write_file(path, &bytes)?;
    Ok(count)
}

fn selected_connections(p: &OpenProfile, opts: &ExportOptions) -> NcResult<u32> {
    let n = ConnectionRepo::list(&p.db)?
        .iter()
        .filter(|c| {
            opts.connection_ids
                .as_ref()
                .is_none_or(|ids| ids.contains(&c.id))
        })
        .count();
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// Writes to a temporary file beside `path`, renamed over it once complete;
/// the temporary file is removed on failure.
fn write_file(path: &Path, bytes: &[u8]) -> NcResult<()> {
    use std::io::Write;
    let name = path.file_name().ok_or_else(invalid_path)?.to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    written.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        NcError::new(codes::EXPORT_IO).with_detail(e.to_string())
    })
}

/// Reads at most [`MAX_IMPORT_FILE_BYTES`] of the file at `path`.
fn read_file(path: &Path) -> NcResult<Zeroizing<Vec<u8>>> {
    let unreadable =
        || NcError::new(codes::PROFILE_IMPORT_FILE_UNREADABLE).with_param("path", path.display());
    let file = std::fs::File::open(path).map_err(|e| unreadable().with_detail(e.to_string()))?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_IMPORT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| unreadable().with_detail(e.to_string()))?;
    if bytes.len() as u64 > MAX_IMPORT_FILE_BYTES {
        return Err(unreadable().with_detail("file too large"));
    }
    Ok(bytes)
}

/// Decrypts the file at `path` and keeps the bundle for [`apply`]. Wrong
/// passphrase or a damaged file: `profile.import.bad_passphrase_or_corrupt`,
/// nothing kept.
pub fn read(state: &AppState, path: &Path, passphrase: &SecretString) -> NcResult<ImportSession> {
    // Before the preview reads the open profile: a switch from here on makes
    // `insert` refuse the bundle instead of keeping a stale preview's bundle.
    let generation = state.import_sessions.generation();
    let bytes = read_file(path)?;
    let bundle = nc_profile::read_bundle(&bytes, passphrase)?;
    let target = current(state).ok();
    let preview = nc_profile::preview_import(&bundle, target.as_deref());
    let profile_name = bundle.profile.name.clone();
    let token = state.import_sessions.insert(bundle, generation)?;
    Ok(ImportSession {
        token,
        profile_name,
        preview,
    })
}

/// Drops the pending bundle of `token` (the import dialog was closed). An
/// unknown or expired token is fine: there is nothing left to drop.
pub fn discard(state: &AppState, token: &str) {
    state.import_sessions.discard(token);
}

/// What [`apply`] did: the per-connection counts, and the configs it wrote
/// over connections of the open profile ([`ConflictResolution::Overwrite`]),
/// for [`close_changed`].
#[derive(Debug)]
pub struct Applied {
    pub report: ImportReport,
    pub overwritten: Vec<ConnectionConfig>,
}

/// What the import dialog gets back from [`apply_import`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ImportOutcome {
    pub report: ImportReport,
    /// Open connections closed because the import changed their environment
    /// or read-only flag ([`close_changed`]).
    pub closed: Vec<ConnectionId>,
}

/// Imports the bundle of `token` (consumed, whatever the outcome) into the
/// open profile, or into a new profile that is then opened. A new profile
/// whose import fails is deleted again.
pub fn apply(
    state: &AppState,
    token: &str,
    target: ImportTargetInput,
    resolutions: &HashMap<ConnectionId, ConflictResolution>,
) -> NcResult<Applied> {
    apply_with(state, token, target, resolutions, nc_profile::apply_import)
}

/// After [`apply`]: an overwritten connection that is open and whose
/// environment or read-only flag changed is closed, as saving it would
/// ([`apply_saved`]); it is used again only once opened with the imported
/// settings. Returns the ids of the connections closed.
pub async fn close_changed(
    state: &AppState,
    overwritten: &[ConnectionConfig],
) -> Vec<ConnectionId> {
    let mut closed = Vec::new();
    for saved in overwritten {
        if apply_saved(state, saved).await {
            closed.push(saved.id);
        }
    }
    closed
}

fn apply_with(
    state: &AppState,
    token: &str,
    target: ImportTargetInput,
    resolutions: &HashMap<ConnectionId, ConflictResolution>,
    apply_import: impl FnOnce(
        ProfileBundle,
        &OpenProfile,
        &HashMap<ConnectionId, ConflictResolution>,
    ) -> NcResult<ImportReport>,
) -> NcResult<Applied> {
    let bundle = state.import_sessions.take(token)?;
    match target {
        ImportTargetInput::Current => {
            // Written as they are (`ConnectionRepo::upsert_on`). An id new to
            // the profile cannot be open, so taking those too is harmless.
            let overwritten = bundle
                .connections
                .iter()
                .filter(|c| resolutions.get(&c.config.id) == Some(&ConflictResolution::Overwrite))
                .map(|c| c.config.clone())
                .collect();
            Ok(Applied {
                report: apply_import(bundle, &*current(state)?, resolutions)?,
                overwritten,
            })
        }
        ImportTargetInput::NewProfile { name, protection } => {
            let unlock = match &protection {
                NewProtectionInput::Os => None,
                NewProtectionInput::Passphrase { passphrase } => {
                    Some(SecretString::from(passphrase.expose_secret()))
                }
            };
            let meta = profile::create(state, &name, protection)?;
            let imported = state
                .profiles
                .open(meta.id, unlock)
                .and_then(|opened| apply_import(bundle, &opened, resolutions).map(|r| (r, opened)));
            match imported {
                Ok((report, opened)) => {
                    profile::activate(state, opened);
                    // Opening another profile closed every connection.
                    Ok(Applied {
                        report,
                        overwritten: Vec::new(),
                    })
                }
                Err(e) => {
                    // The profile handle is closed by now, so its files can go.
                    if let Err(del) = state.profiles.delete(meta.id) {
                        tracing::warn!(code = %del.code, "cannot delete the profile of a failed import");
                    }
                    profile::refresh_settings_cache(state);
                    Err(e)
                }
            }
        }
    }
}

#[tauri::command]
pub async fn export_profile(
    app: AppHandle,
    opts: ExportOptions,
    passphrase: SecretInput,
    path: String,
) -> Result<u32, IpcError> {
    blocking(app, move |s| {
        export(s, &opts, &passphrase.0, Path::new(&path))
    })
    .await
}

#[tauri::command]
pub async fn read_import(
    app: AppHandle,
    path: String,
    passphrase: SecretInput,
) -> Result<ImportSession, IpcError> {
    blocking(app, move |s| read(s, Path::new(&path), &passphrase.0)).await
}

/// See [`apply`] and [`close_changed`].
#[tauri::command]
pub async fn apply_import(
    app: AppHandle,
    token: String,
    target: ImportTargetInput,
    resolutions: HashMap<ConnectionId, ConflictResolution>,
) -> Result<ImportOutcome, IpcError> {
    let applied = blocking(app.clone(), move |s| apply(s, &token, target, &resolutions)).await?;
    let closed = close_changed(&app.state::<AppState>(), &applied.overwritten).await;
    Ok(ImportOutcome {
        report: applied.report,
        closed,
    })
}

#[tauri::command]
pub async fn discard_import(app: AppHandle, token: String) -> Result<(), IpcError> {
    blocking(app, move |s| {
        discard(s, &token);
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests;
