//! IPC view types that only exist at the app boundary.

use nc_core::{DataSourceKind, DriverInfo};
use serde::Serialize;
use specta::Type;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct AppInfo {
    /// App version from Cargo (`CARGO_PKG_VERSION`).
    pub version: String,
    /// `macos`, `windows` or `linux` (`std::env::consts::OS`).
    pub os: String,
    pub drivers: Vec<DriverInfoView>,
}

/// A registered driver as the UI sees it. Capabilities are lower-case names
/// (`query`, `browse`, `edit_data`, ...), so the UI can enable features by
/// capability instead of by database kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct DriverInfoView {
    pub kind: DataSourceKind,
    pub display_name: String,
    pub default_port: u16,
    pub capabilities: Vec<String>,
}

impl From<&DriverInfo> for DriverInfoView {
    fn from(info: &DriverInfo) -> Self {
        Self {
            kind: info.kind,
            display_name: info.display_name.to_owned(),
            default_port: info.default_port,
            capabilities: info
                .capabilities
                .iter_names()
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::{Capabilities, Paradigm};

    #[test]
    fn driver_view_lists_capabilities_in_snake_case() {
        let info = DriverInfo {
            kind: DataSourceKind::Postgres,
            display_name: "PostgreSQL",
            default_port: 5432,
            paradigm: Paradigm::Sql,
            capabilities: Capabilities::QUERY
                | Capabilities::EDIT_DATA
                | Capabilities::READ_ONLY_GUARD,
        };
        let view = DriverInfoView::from(&info);
        assert_eq!(view.kind, DataSourceKind::Postgres);
        assert_eq!(view.display_name, "PostgreSQL");
        assert_eq!(view.default_port, 5432);
        assert_eq!(view.capabilities, ["query", "edit_data", "read_only_guard"]);
    }
}
