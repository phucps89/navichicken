use nc_core::ProfileId;
use std::ffi::OsString;
use std::path::PathBuf;

/// Environment variable that moves the whole application data directory
/// (profiles, `app.json`, logs): E2E runs and manual acceptance checks point
/// it at a temporary directory so they never touch the user's real data.
pub const DATA_DIR_ENV: &str = "NC_DATA_DIR";

/// Where [`AppPaths::resolve`] took the root from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataDirSource {
    /// The OS data directory (no usable `NC_DATA_DIR`).
    Default,
    /// `NC_DATA_DIR`.
    Env,
    /// `NC_DATA_DIR` was a relative path: ignored, since its meaning would
    /// depend on the working directory the app was started from.
    IgnoredRelative(PathBuf),
}

/// Layout of the application data directory.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
}

impl AppPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The root is `nc_data_dir` (the value of [`DATA_DIR_ENV`]) when it is an
    /// absolute path, else `default_root`. An empty value counts as unset.
    pub fn resolve(
        default_root: impl Into<PathBuf>,
        nc_data_dir: Option<OsString>,
    ) -> (Self, DataDirSource) {
        match nc_data_dir.filter(|v| !v.is_empty()).map(PathBuf::from) {
            Some(dir) if dir.is_absolute() => (Self::new(dir), DataDirSource::Env),
            Some(dir) => (Self::new(default_root), DataDirSource::IgnoredRelative(dir)),
            None => (Self::new(default_root), DataDirSource::Default),
        }
    }

    /// [`AppPaths::resolve`] with the process's `NC_DATA_DIR`.
    pub fn from_env(default_root: impl Into<PathBuf>) -> (Self, DataDirSource) {
        Self::resolve(default_root, std::env::var_os(DATA_DIR_ENV))
    }

    pub fn app_json(&self) -> PathBuf {
        self.root.join("app.json")
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.root.join("profiles")
    }

    pub fn profile_dir(&self, id: ProfileId) -> PathBuf {
        self.profiles_dir().join(id.to_string())
    }

    pub fn profile_db(&self, id: ProfileId) -> PathBuf {
        self.profile_dir(id).join("profile.db")
    }

    pub fn profile_key_file(&self, id: ProfileId) -> PathBuf {
        self.profile_dir(id).join("profile.key")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let p = AppPaths::new("/r");
        let id = ProfileId::new();
        assert_eq!(p.app_json(), PathBuf::from("/r/app.json"));
        assert_eq!(p.logs_dir(), PathBuf::from("/r/logs"));
        assert_eq!(p.profile_db(id), p.profile_dir(id).join("profile.db"));
        assert_eq!(
            p.profile_key_file(id),
            p.profile_dir(id).join("profile.key")
        );
        assert!(p.profile_dir(id).starts_with(p.profiles_dir()));
    }

    #[test]
    fn app_paths_respects_nc_data_dir() {
        let custom = std::env::temp_dir().join("nc-e2e-data");
        let (p, source) = AppPaths::resolve("/default", Some(custom.clone().into_os_string()));
        assert_eq!(p.root, custom);
        assert_eq!(source, DataDirSource::Env);
        // Everything lives under it, the logs included.
        assert!(p.logs_dir().starts_with(&custom));
        assert!(p.app_json().starts_with(&custom));
        assert!(p.profiles_dir().starts_with(&custom));
    }

    #[test]
    fn unset_or_empty_nc_data_dir_uses_the_default() {
        for value in [None, Some(OsString::new())] {
            let (p, source) = AppPaths::resolve("/default", value);
            assert_eq!(p.root, PathBuf::from("/default"));
            assert_eq!(source, DataDirSource::Default);
        }
    }

    #[test]
    fn relative_nc_data_dir_is_ignored() {
        let (p, source) = AppPaths::resolve("/default", Some("tmp/nc".into()));
        assert_eq!(p.root, PathBuf::from("/default"));
        assert_eq!(
            source,
            DataDirSource::IgnoredRelative(PathBuf::from("tmp/nc"))
        );
    }
}
