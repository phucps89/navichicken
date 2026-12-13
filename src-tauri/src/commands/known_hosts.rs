//! Known hosts of the open profile (Settings → Known hosts): list, delete
//! one key, import OpenSSH's `known_hosts`.

use super::{blocking, profile::current};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{NcError, NcResult, codes};
use nc_profile::{KnownHost, KnownHostRepo};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

pub fn list(state: &AppState) -> NcResult<Vec<KnownHost>> {
    KnownHostRepo::list(&current(state)?.db)
}

/// Forgets one host key. The next connection to that host asks again.
pub fn remove(state: &AppState, host: &str, port: u16, key_type: &str) -> NcResult<()> {
    KnownHostRepo::delete(&current(state)?.db, host, port, key_type)
}

/// Imports an OpenSSH `known_hosts` file; returns how many host keys were
/// stored (hashed entries cannot be imported and are skipped).
pub fn import(state: &AppState, path: &Path) -> NcResult<usize> {
    let db = &current(state)?.db;
    let content = std::fs::read_to_string(path).map_err(|e| {
        NcError::new(codes::SSH_KNOWN_HOSTS_UNREADABLE)
            .with_param("path", path.display())
            .with_detail(e.to_string())
    })?;
    KnownHostRepo::import_openssh(db, &content)
}

/// `~/.ssh/known_hosts`.
fn openssh_known_hosts(app: &AppHandle) -> NcResult<PathBuf> {
    app.path()
        .home_dir()
        .map(|home| home.join(".ssh").join("known_hosts"))
        .map_err(|e| {
            NcError::new(codes::SSH_KNOWN_HOSTS_UNREADABLE)
                .with_param("path", "~/.ssh/known_hosts")
                .with_detail(e.to_string())
        })
}

#[tauri::command]
pub async fn list_known_hosts(app: AppHandle) -> Result<Vec<KnownHost>, IpcError> {
    blocking(app, list).await
}

#[tauri::command]
pub async fn delete_known_host(
    app: AppHandle,
    host: String,
    port: u16,
    key_type: String,
) -> Result<(), IpcError> {
    blocking(app, move |s| remove(s, &host, port, &key_type)).await
}

/// Imports `~/.ssh/known_hosts`; returns the number of host keys stored.
#[tauri::command]
pub async fn import_known_hosts(app: AppHandle) -> Result<u32, IpcError> {
    let path = openssh_known_hosts(&app)?;
    blocking(app, move |s| {
        import(s, &path).map(|n| u32::try_from(n).unwrap_or(u32::MAX))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;

    const KEY_B64: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

    #[test]
    fn import_list_and_delete_known_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        assert_eq!(list(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();

        let file = dir.path().join("known_hosts");
        std::fs::write(
            &file,
            format!(
                "bastion,[db.example]:2222 ssh-ed25519 {KEY_B64}\n|1|x=|y= ssh-ed25519 {KEY_B64}\n"
            ),
        )
        .unwrap();
        assert_eq!(import(&st, &file).unwrap(), 2);
        let hosts = list(&st).unwrap();
        assert_eq!(
            hosts
                .iter()
                .map(|h| (h.host.as_str(), h.port))
                .collect::<Vec<_>>(),
            [("bastion", 22), ("db.example", 2222)]
        );
        remove(&st, "bastion", 22, "ssh-ed25519").unwrap();
        assert_eq!(list(&st).unwrap().len(), 1);

        let e = import(&st, &dir.path().join("missing")).unwrap_err();
        assert_eq!(e.code, codes::SSH_KNOWN_HOSTS_UNREADABLE);
        assert!(e.params["path"].ends_with("missing"));
    }
}
