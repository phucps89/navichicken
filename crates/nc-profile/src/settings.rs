use crate::{AppPaths, io_err};
use chrono::{DateTime, Utc};
use nc_core::{NcResult, ProfileId};
use serde::{Deserialize, Serialize};
use std::io::Write;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ProtectionKind {
    OsKeychain,
    Passphrase,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ProfileMeta {
    pub id: ProfileId,
    pub name: String,
    pub protection: ProtectionKind,
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub created_at: DateTime<Utc>,
}

/// Contents of `app.json`: nothing secret, just the profile registry and UI prefs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(default)]
pub struct AppSettings {
    pub language: Option<String>,
    pub theme: Theme,
    pub last_profile: Option<ProfileId>,
    pub profiles: Vec<ProfileMeta>,
}

impl AppSettings {
    /// A missing file yields the defaults; an unreadable or malformed one is an error.
    pub fn load(paths: &AppPaths) -> NcResult<Self> {
        match std::fs::read(paths.app_json()) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io_err),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(io_err(e)),
        }
    }

    /// Writes a temp file, fsyncs, then renames over `app.json`, so a crash never
    /// leaves a half-written file behind.
    pub fn save(&self, paths: &AppPaths) -> NcResult<()> {
        let target = paths.app_json();
        std::fs::create_dir_all(&paths.root).map_err(io_err)?;
        let tmp = paths.root.join("app.json.tmp");
        let json = serde_json::to_vec_pretty(self).map_err(io_err)?;
        let res = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&json)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &target)
        })();
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(io_err(e));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_save_is_atomic_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        assert_eq!(AppSettings::load(&paths).unwrap(), AppSettings::default());

        let id = ProfileId::new();
        let s = AppSettings {
            language: Some("vi".into()),
            theme: Theme::Dark,
            last_profile: Some(id),
            profiles: vec![ProfileMeta {
                id,
                name: "Work".into(),
                protection: ProtectionKind::Passphrase,
                created_at: Utc::now(),
            }],
        };
        s.save(&paths).unwrap();
        assert_eq!(AppSettings::load(&paths).unwrap(), s);
        assert!(!paths.root.join("app.json.tmp").exists());

        let mut s2 = s.clone();
        s2.theme = Theme::Light;
        s2.save(&paths).unwrap();
        assert_eq!(AppSettings::load(&paths).unwrap().theme, Theme::Light);
    }

    #[test]
    fn corrupt_app_json_is_an_error_not_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        std::fs::write(paths.app_json(), b"{ not json").unwrap();
        assert_eq!(AppSettings::load(&paths).unwrap_err().code, "profile.io");
    }
}
