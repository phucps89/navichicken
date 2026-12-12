use nc_core::ProfileId;
use std::path::PathBuf;

/// Layout of the application data directory.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
}

impl AppPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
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
}
