mod connections;
mod groups;
mod history;
mod known_hosts;
mod saved_queries;
mod secrets;
mod settings;
mod tabs;
#[cfg(test)]
mod tests;

pub use connections::ConnectionRepo;
pub(crate) use connections::copy_name;
pub use groups::{Group, GroupRepo};
pub use history::{HistoryEntry, HistoryLanguage, HistoryRepo};
pub use known_hosts::{KnownHost, KnownHostRepo};
pub use saved_queries::{SavedQuery, SavedQueryRepo};
pub use secrets::ProfileDbSecretStore;
pub(crate) use secrets::{delete_secret_on, secrets_for_on, set_secret_on};
pub use settings::ProfileSettingsRepo;
pub use tabs::{EditorTab, EditorTabKind, TabRepo};

#[cfg(test)]
use crate::ProfileDb;

use chrono::{DateTime, SecondsFormat, Utc};
use nc_core::{ConnectionId, GroupId, NcError, codes};
use uuid::Uuid;

pub(crate) fn db_err(e: impl std::fmt::Display) -> NcError {
    NcError::new(codes::PROFILE_DB).with_detail(e.to_string())
}

pub(crate) fn fmt_ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub(crate) fn parse_ts(s: &str) -> Result<DateTime<Utc>, NcError> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .map_err(db_err)
}

pub(crate) fn parse_conn_id(s: &str) -> Result<ConnectionId, NcError> {
    Uuid::parse_str(s).map(ConnectionId).map_err(db_err)
}

pub(crate) fn parse_group_id(s: &str) -> Result<GroupId, NcError> {
    Uuid::parse_str(s).map(GroupId).map_err(db_err)
}
