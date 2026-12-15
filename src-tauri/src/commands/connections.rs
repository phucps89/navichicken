//! Connection and group commands of the open profile.
//!
//! Secret values (passwords, keys) only ever travel UI → Rust, inside
//! [`ConnectionInput`]; what goes back is [`SecretFlags`], which only says
//! whether a secret is stored.

use super::{blocking, profile::current, uri};
use crate::ipc::error::IpcError;
use crate::state::AppState;
use nc_core::{
    AuthMethod, ConnectionConfig, ConnectionId, DataSourceKind, Endpoint, GroupId, NcError,
    NcResult, SecretKey, SecretKind, codes, redact_uri, split_uri_password,
};
use nc_profile::{ConnectionRepo, Group, GroupRepo, ProfileDb, ProfileDbSecretStore};
use nc_secrets::SecretStore;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fmt;
use tauri::{AppHandle, Manager, State};

/// Which secrets are stored for a connection. Never the values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Type)]
pub struct SecretFlags {
    pub db_password: bool,
    pub ssh_password: bool,
    pub ssh_key_passphrase: bool,
    pub ssh_private_key: bool,
    pub tls_client_key: bool,
}

/// A saved connection as the UI sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ConnectionView {
    pub config: ConnectionConfig,
    pub secrets: SecretFlags,
}

/// What to do with one stored secret when saving. `Debug` never shows a value.
#[derive(Debug, Default, Deserialize, Type)]
pub enum SecretUpdate {
    /// Leave the stored value (or its absence) as it is.
    #[default]
    Keep,
    /// Store this value; an empty value deletes the stored one.
    Set(#[specta(type = String)] SecretString),
    /// Delete the stored value.
    Clear,
}

/// One [`SecretUpdate`] per secret kind; a missing field means `Keep`.
#[derive(Debug, Default, Deserialize, Type)]
#[serde(default)]
pub struct SecretsUpdate {
    pub db_password: SecretUpdate,
    pub ssh_password: SecretUpdate,
    pub ssh_key_passphrase: SecretUpdate,
    pub ssh_private_key: SecretUpdate,
    pub tls_client_key: SecretUpdate,
}

impl SecretsUpdate {
    /// `(kind, Some(value))` to store, `(kind, None)` to delete; kept kinds are left out.
    fn into_changes(self) -> Vec<(SecretKind, Option<SecretString>)> {
        [
            (SecretKind::DbPassword, self.db_password),
            (SecretKind::SshPassword, self.ssh_password),
            (SecretKind::SshKeyPassphrase, self.ssh_key_passphrase),
            (SecretKind::SshPrivateKey, self.ssh_private_key),
            (SecretKind::TlsClientKey, self.tls_client_key),
        ]
        .into_iter()
        .filter_map(|(kind, update)| match update {
            SecretUpdate::Keep => None,
            SecretUpdate::Set(v) if !v.expose_secret().is_empty() => Some((kind, Some(v))),
            SecretUpdate::Set(_) | SecretUpdate::Clear => Some((kind, None)),
        })
        .collect()
    }
}

/// Input of `save_connection`: the settings and what to do with each secret.
/// `Debug` masks a password typed into a URI endpoint.
#[derive(Deserialize, Type)]
pub struct ConnectionInput {
    pub config: ConnectionConfig,
    pub secrets: SecretsUpdate,
}

impl fmt::Debug for ConnectionInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut config = self.config.clone();
        if let Endpoint::Uri { uri } = &mut config.endpoint {
            *uri = redact_uri(uri);
        }
        f.debug_struct("ConnectionInput")
            .field("config", &config)
            .field("secrets", &self.secrets)
            .finish()
    }
}

/// Result of `parse_connection_uri`. `password` is returned only so the form
/// can fill its password field right after the paste; nothing is stored until
/// `save_connection`. `Debug` never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Type)]
pub struct ParsedUri {
    pub config: ConnectionConfig,
    pub password: Option<String>,
}

impl fmt::Debug for ParsedUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedUri")
            .field("config", &self.config)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .finish()
    }
}

/// Takes a password typed inside a URI endpoint out of the URI and makes it
/// the DB password update (unless the input already sets that password). A
/// URI with a password means password authentication, so the method becomes
/// [`AuthMethod::Password`] and the password actually reaches the server.
pub(crate) fn move_uri_password(
    config: &mut ConnectionConfig,
    secrets: &mut SecretsUpdate,
) -> NcResult<()> {
    if let Endpoint::Uri { uri } = &mut config.endpoint {
        let (clean, password) = split_uri_password(uri)?;
        *uri = clean;
        if let Some(pw) = password {
            config.auth.method = AuthMethod::Password;
            if matches!(secrets.db_password, SecretUpdate::Keep) {
                secrets.db_password = SecretUpdate::Set(pw);
            }
        }
    }
    Ok(())
}

fn flags(store: &dyn SecretStore, id: ConnectionId) -> NcResult<SecretFlags> {
    let has = |kind| {
        store.has(&SecretKey {
            connection_id: id,
            kind,
        })
    };
    Ok(SecretFlags {
        db_password: has(SecretKind::DbPassword)?,
        ssh_password: has(SecretKind::SshPassword)?,
        ssh_key_passphrase: has(SecretKind::SshKeyPassphrase)?,
        ssh_private_key: has(SecretKind::SshPrivateKey)?,
        tls_client_key: has(SecretKind::TlsClientKey)?,
    })
}

fn view_of(db: &ProfileDb, config: ConnectionConfig) -> NcResult<ConnectionView> {
    let secrets = flags(&ProfileDbSecretStore::new(db.clone()), config.id)?;
    Ok(ConnectionView { config, secrets })
}

fn require_name(name: &str) -> NcResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NcError::new(codes::CONFIG_NAME_REQUIRED));
    }
    Ok(name.to_owned())
}

fn group_not_found(id: GroupId) -> NcError {
    NcError::new(codes::CONFIG_GROUP_NOT_FOUND).with_param("id", id)
}

pub fn list(state: &AppState) -> NcResult<Vec<ConnectionView>> {
    let p = current(state)?;
    ConnectionRepo::list(&p.db)?
        .into_iter()
        .map(|c| view_of(&p.db, c))
        .collect()
}

/// Validates and saves a connection (new or existing, by id) and applies the
/// secret updates, atomically.
pub fn save(state: &AppState, input: ConnectionInput) -> NcResult<ConnectionView> {
    let p = current(state)?;
    let ConnectionInput {
        mut config,
        mut secrets,
    } = input;
    config.name = require_name(&config.name)?;
    // A password typed inside a URI goes to the secret store, never into the config.
    move_uri_password(&mut config, &mut secrets)?;
    if let Some(gid) = config.group_id
        && !GroupRepo::list(&p.db)?.iter().any(|g| g.id == gid)
    {
        return Err(group_not_found(gid));
    }
    state.registry.get(config.kind)?.validate(&config)?;
    ConnectionRepo::save_with_secrets(&p.db, &config, &secrets.into_changes())?;
    view_of(&p.db, config)
}

/// After [`save`]: an open connection whose environment or read-only flag
/// differs from `saved` runs under its old safety settings, so it is closed
/// as a manual close would (its editor sessions, consoles and results go
/// with it; the UI hears `connection-status` closed) and is used again only
/// once opened with the new ones. Any other change (a new name, endpoint, …)
/// applies at the next open and leaves it open. Returns whether it closed
/// the connection.
pub async fn apply_saved(state: &AppState, saved: &ConnectionConfig) -> bool {
    let Some(open) = state.engine.connection(saved.id) else {
        return false;
    };
    let changed =
        open.config.environment != saved.environment || open.config.read_only != saved.read_only;
    drop(open);
    if changed {
        state.engine.close(saved.id).await;
    }
    changed
}

pub fn duplicate(state: &AppState, id: ConnectionId) -> NcResult<ConnectionView> {
    let p = current(state)?;
    let copy = ConnectionRepo::duplicate(&p.db, id)?;
    view_of(&p.db, copy)
}

/// Deletes a connection and its secrets. One that is open is closed as
/// well: its editor sessions, Redis consoles and connection-owned results go
/// with it, and the UI hears `connection-status` closed (nothing is left
/// open under a deleted id).
pub async fn delete(state: &AppState, id: ConnectionId) -> NcResult<()> {
    let profile = current(state)?;
    tokio::task::spawn_blocking(move || ConnectionRepo::delete(&profile.db, id))
        .await
        .map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))??;
    state.engine.close(id).await;
    Ok(())
}

pub fn groups(state: &AppState) -> NcResult<Vec<Group>> {
    GroupRepo::list(&current(state)?.db)
}

/// Saves a group (new or existing, by id). Its parent must exist and must not
/// be the group itself or one of its descendants.
pub fn put_group(state: &AppState, mut group: Group) -> NcResult<Group> {
    let p = current(state)?;
    group.name = require_name(&group.name)?;
    if let Some(parent) = group.parent_id {
        let all = GroupRepo::list(&p.db)?;
        let parent_of = |id: GroupId| all.iter().find(|g| g.id == id).map(|g| g.parent_id);
        // Walk up from the new parent; meeting the group itself means a cycle.
        let mut cursor = Some(parent);
        let mut steps = 0;
        while let Some(id) = cursor {
            if id == group.id || steps > all.len() {
                return Err(NcError::new(codes::CONFIG_GROUP_CYCLE));
            }
            cursor = parent_of(id).ok_or_else(|| group_not_found(id))?;
            steps += 1;
        }
    }
    GroupRepo::upsert(&p.db, &group)?;
    Ok(group)
}

/// Deletes a group; its subgroups and connections move to its parent.
pub fn remove_group(state: &AppState, id: GroupId) -> NcResult<()> {
    GroupRepo::delete(&current(state)?.db, id)
}

/// Reads a pasted URI into connection settings. Needs no open profile and
/// stores nothing.
pub fn parse_uri(state: &AppState, kind: DataSourceKind, uri: &str) -> NcResult<ParsedUri> {
    let default_port = state.registry.get(kind)?.info().default_port;
    let parsed = uri::parse(kind, default_port, uri)?;
    Ok(ParsedUri {
        config: parsed.config,
        password: parsed.password,
    })
}

#[tauri::command]
pub async fn list_connections(app: AppHandle) -> Result<Vec<ConnectionView>, IpcError> {
    blocking(app, list).await
}

/// See [`save`] and [`apply_saved`].
#[tauri::command]
pub async fn save_connection(
    app: AppHandle,
    input: ConnectionInput,
) -> Result<ConnectionView, IpcError> {
    let view = blocking(app.clone(), move |s| save(s, input)).await?;
    apply_saved(&app.state::<AppState>(), &view.config).await;
    Ok(view)
}

#[tauri::command]
pub async fn duplicate_connection(
    app: AppHandle,
    id: ConnectionId,
) -> Result<ConnectionView, IpcError> {
    blocking(app, move |s| duplicate(s, id)).await
}

/// See [`delete`].
#[tauri::command]
pub async fn delete_connection(
    state: State<'_, AppState>,
    id: ConnectionId,
) -> Result<(), IpcError> {
    Ok(delete(&state, id).await?)
}

#[tauri::command]
pub async fn list_groups(app: AppHandle) -> Result<Vec<Group>, IpcError> {
    blocking(app, groups).await
}

#[tauri::command]
pub async fn save_group(app: AppHandle, group: Group) -> Result<Group, IpcError> {
    blocking(app, move |s| put_group(s, group)).await
}

#[tauri::command]
pub async fn delete_group(app: AppHandle, id: GroupId) -> Result<(), IpcError> {
    blocking(app, move |s| remove_group(s, id)).await
}

#[tauri::command]
pub async fn parse_connection_uri(
    app: AppHandle,
    kind: DataSourceKind,
    uri: String,
) -> Result<ParsedUri, IpcError> {
    blocking(app, move |s| parse_uri(s, kind, &uri)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;
    use nc_core::{AuthConfig, AuthMethod, Environment, SshAuth, SshConfig, Timeouts, TlsConfig};
    use std::collections::BTreeMap;

    const DB_PW: &str = "db-hunter2-Ünïcode";
    const SSH_PW: &str = "ssh-hunter3";
    const KEY_PASS: &str = "key-pass-4";
    const PRIVATE_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----abc";
    const TLS_KEY: &str = "-----BEGIN PRIVATE KEY-----xyz";

    fn open_state(dir: &std::path::Path) -> AppState {
        let st = state(dir);
        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();
        st
    }

    fn config(name: &str) -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId::new(),
            name: name.into(),
            kind: DataSourceKind::Postgres,
            group_id: None,
            environment: Environment::Prod,
            read_only: false,
            endpoint: Endpoint::Tcp {
                host: "db.internal".into(),
                port: 5432,
            },
            auth: AuthConfig {
                username: Some("app".into()),
                method: AuthMethod::Password,
            },
            default_database: Some("shop".into()),
            tls: TlsConfig::default(),
            ssh: Some(SshConfig {
                host: "bastion".into(),
                port: 22,
                username: "ops".into(),
                auth: SshAuth::PrivateKeyStored,
                keepalive_secs: 30,
            }),
            timeouts: Timeouts::default(),
            options: BTreeMap::new(),
        }
    }

    fn set(v: &str) -> SecretUpdate {
        SecretUpdate::Set(SecretString::from(v.to_owned()))
    }

    fn all_secrets() -> SecretsUpdate {
        SecretsUpdate {
            db_password: set(DB_PW),
            ssh_password: set(SSH_PW),
            ssh_key_passphrase: set(KEY_PASS),
            ssh_private_key: set(PRIVATE_KEY),
            tls_client_key: set(TLS_KEY),
        }
    }

    fn stored(st: &AppState, id: ConnectionId, kind: SecretKind) -> Option<String> {
        let store = ProfileDbSecretStore::new(current(st).unwrap().db.clone());
        store
            .get(&SecretKey {
                connection_id: id,
                kind,
            })
            .unwrap()
            .map(|s| s.expose_secret().to_owned())
    }

    fn assert_no_secret_in(json: &str) {
        for secret in [DB_PW, SSH_PW, KEY_PASS, PRIVATE_KEY, TLS_KEY] {
            assert!(!json.contains(secret), "{secret:?} leaked into {json}");
        }
    }

    #[test]
    fn save_connection_never_returns_secret_values() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let cfg = config("prod");
        let saved = save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: all_secrets(),
            },
        )
        .unwrap();
        assert_eq!(saved.config, cfg);
        assert_eq!(
            saved.secrets,
            SecretFlags {
                db_password: true,
                ssh_password: true,
                ssh_key_passphrase: true,
                ssh_private_key: true,
                tls_client_key: true,
            }
        );
        assert_no_secret_in(&serde_json::to_string(&saved).unwrap());
        assert_no_secret_in(&serde_json::to_string(&list(&st).unwrap()).unwrap());
        let copy = duplicate(&st, cfg.id).unwrap();
        assert!(copy.secrets.db_password);
        assert_no_secret_in(&serde_json::to_string(&copy).unwrap());
        // The values are stored, just never sent back.
        assert_eq!(
            stored(&st, cfg.id, SecretKind::DbPassword).as_deref(),
            Some(DB_PW)
        );
    }

    #[test]
    fn secrets_update_keep_set_clear() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let mut cfg = config("c");
        save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate {
                    db_password: set("first"),
                    ssh_password: set("ssh"),
                    ..SecretsUpdate::default()
                },
            },
        )
        .unwrap();

        cfg.name = "renamed".into();
        let v = save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate {
                    db_password: SecretUpdate::Keep,
                    ssh_password: SecretUpdate::Clear,
                    tls_client_key: set("pem"),
                    ..SecretsUpdate::default()
                },
            },
        )
        .unwrap();
        assert_eq!(v.config.name, "renamed");
        assert_eq!(
            v.secrets,
            SecretFlags {
                db_password: true,
                tls_client_key: true,
                ..SecretFlags::default()
            }
        );
        assert_eq!(
            stored(&st, cfg.id, SecretKind::DbPassword).as_deref(),
            Some("first")
        );
        assert_eq!(stored(&st, cfg.id, SecretKind::SshPassword), None);

        // Set replaces; Set("") clears like Clear.
        let v = save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate {
                    db_password: set("second"),
                    tls_client_key: set(""),
                    ..SecretsUpdate::default()
                },
            },
        )
        .unwrap();
        assert_eq!(
            stored(&st, cfg.id, SecretKind::DbPassword).as_deref(),
            Some("second")
        );
        assert!(!v.secrets.tls_client_key);

        // The wire format: "Keep" | { "Set": "..." } | "Clear", missing = Keep.
        let parsed: SecretsUpdate =
            serde_json::from_str(r#"{ "db_password": { "Set": "x" }, "ssh_password": "Clear" }"#)
                .unwrap();
        assert!(matches!(parsed.db_password, SecretUpdate::Set(_)));
        assert!(matches!(parsed.ssh_password, SecretUpdate::Clear));
        assert!(matches!(parsed.tls_client_key, SecretUpdate::Keep));
    }

    #[test]
    fn secrets_update_debug_hides_values() {
        let d = format!("{:?}", all_secrets());
        assert_no_secret_in(&d);
        let mut cfg = config("x");
        cfg.endpoint = Endpoint::Uri {
            uri: format!("postgres://app:{SSH_PW}@h/db"),
        };
        let input = ConnectionInput {
            config: cfg,
            secrets: all_secrets(),
        };
        assert_no_secret_in(&format!("{input:?}"));
        let p = ParsedUri {
            config: config("x"),
            password: Some(DB_PW.into()),
        };
        assert_no_secret_in(&format!("{p:?}"));
    }

    #[test]
    fn save_validates_before_storing() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let mut cfg = config("x");
        cfg.endpoint = Endpoint::Tcp {
            host: " ".into(),
            port: 5432,
        };
        let input = |config| ConnectionInput {
            config,
            secrets: all_secrets(),
        };
        assert_eq!(
            save(&st, input(cfg.clone())).unwrap_err().code,
            codes::CONFIG_MISSING_HOST
        );
        let mut unnamed = config("  ");
        assert_eq!(
            save(&st, input(unnamed.clone())).unwrap_err().code,
            codes::CONFIG_NAME_REQUIRED
        );
        unnamed.name = "n".into();
        unnamed.group_id = Some(GroupId::new());
        assert_eq!(
            save(&st, input(unnamed)).unwrap_err().code,
            codes::CONFIG_GROUP_NOT_FOUND
        );
        assert!(list(&st).unwrap().is_empty());
        assert_eq!(stored(&st, cfg.id, SecretKind::DbPassword), None);
    }

    #[test]
    fn password_inside_a_uri_endpoint_goes_to_the_secret_store() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let mut cfg = config("uri");
        cfg.endpoint = Endpoint::Uri {
            uri: "postgres://app:in-uri-pw@h1,h2/shop".into(),
        };
        let v = save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap();
        assert_eq!(
            v.config.endpoint,
            Endpoint::Uri {
                uri: "postgres://app@h1,h2/shop".into()
            }
        );
        assert!(v.secrets.db_password);
        assert_eq!(
            stored(&st, cfg.id, SecretKind::DbPassword).as_deref(),
            Some("in-uri-pw")
        );
    }

    #[test]
    fn password_query_parameter_of_a_uri_endpoint_is_never_kept_in_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let mut cfg = config("uri");
        cfg.endpoint = Endpoint::Uri {
            uri: format!("postgres://app@h1,h2/shop?password={DB_PW}&target_session_attrs=any"),
        };
        let v = save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap();
        assert_eq!(
            v.config.endpoint,
            Endpoint::Uri {
                uri: "postgres://app@h1,h2/shop?target_session_attrs=any".into()
            }
        );
        assert!(v.secrets.db_password);
        assert_no_secret_in(&serde_json::to_string(&v).unwrap());
        assert_no_secret_in(&serde_json::to_string(&list(&st).unwrap()).unwrap());
        let stored_cfg = ConnectionRepo::get(&current(&st).unwrap().db, cfg.id)
            .unwrap()
            .unwrap();
        assert_no_secret_in(&serde_json::to_string(&stored_cfg).unwrap());
        assert_eq!(
            stored(&st, cfg.id, SecretKind::DbPassword).as_deref(),
            Some(DB_PW)
        );

        // An explicit update wins over the URI's password.
        cfg.endpoint = Endpoint::Uri {
            uri: "postgres://app@h1,h2/shop?password=from-uri".into(),
        };
        save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate {
                    db_password: set("from-field"),
                    ..SecretsUpdate::default()
                },
            },
        )
        .unwrap();
        assert_eq!(
            stored(&st, cfg.id, SecretKind::DbPassword).as_deref(),
            Some("from-field")
        );
    }

    #[test]
    fn mongo_uri_password_is_stored_as_a_secret_and_used() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let mut cfg = config("docs");
        cfg.kind = DataSourceKind::Mongo;
        cfg.ssh = None;
        cfg.tls = TlsConfig::default();
        cfg.options = BTreeMap::new();
        cfg.auth = AuthConfig {
            username: None,
            method: AuthMethod::None,
        };
        cfg.endpoint = Endpoint::Uri {
            uri: "mongodb://app:p%40ss@h1:27017,h2:27017/shop?replicaSet=rs0".into(),
        };
        let v = save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap();
        assert_eq!(
            v.config.endpoint,
            Endpoint::Uri {
                uri: "mongodb://app@h1:27017,h2:27017/shop?replicaSet=rs0".into()
            }
        );
        // The engine supplies the stored password only with password auth.
        assert_eq!(v.config.auth.method, AuthMethod::Password);
        assert_eq!(
            stored(&st, cfg.id, SecretKind::DbPassword).as_deref(),
            Some("p@ss")
        );

        // A SOCKS5 proxy password has no place to go: refused, nothing saved.
        cfg.id = ConnectionId::new();
        cfg.endpoint = Endpoint::Uri {
            uri: "mongodb://h/?proxyHost=p&proxyPassword=k3y".into(),
        };
        let e = save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap_err();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
        assert_eq!(list(&st).unwrap().len(), 1);
    }

    #[test]
    fn sslpassword_in_a_uri_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let mut cfg = config("uri");
        cfg.endpoint = Endpoint::Uri {
            uri: "postgres://app@h1,h2/shop?sslpassword=k3y".into(),
        };
        let e = save(
            &st,
            ConnectionInput {
                config: cfg,
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap_err();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
        assert!(list(&st).unwrap().is_empty());
        let e = parse_uri(
            &st,
            DataSourceKind::Postgres,
            "postgres://u@h/db?sslpassword=k3y",
        )
        .unwrap_err();
        assert_eq!(e.code, codes::CONFIG_URI_SECRET_PARAM_UNSUPPORTED);
    }

    #[test]
    fn connection_commands_need_an_open_profile() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path());
        assert_eq!(list(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        assert_eq!(groups(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        let e = save(
            &st,
            ConnectionInput {
                config: config("x"),
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap_err();
        assert_eq!(e.code, codes::PROFILE_NOT_OPEN);
        // Parsing a URI needs no profile.
        let p = parse_uri(&st, DataSourceKind::MySql, "mysql://u:@h/db").unwrap();
        assert_eq!(p.password, None);
        assert_eq!(
            p.config.endpoint,
            Endpoint::Tcp {
                host: "h".into(),
                port: 3306
            }
        );
    }

    #[test]
    fn duplicate_and_delete_connection() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let cfg = config("a");
        save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: all_secrets(),
            },
        )
        .unwrap();
        let copy = duplicate(&st, cfg.id).unwrap();
        assert_eq!(copy.config.name, "a (2)");
        assert_eq!(list(&st).unwrap().len(), 2);
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(delete(&st, cfg.id))
            .unwrap();
        let left = list(&st).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].config.id, copy.config.id);
        assert_eq!(stored(&st, cfg.id, SecretKind::DbPassword), None);
    }

    /// `delete_connection`: an open connection is closed with the delete;
    /// its Redis console and the results it owns go with it.
    #[tokio::test]
    async fn deleting_an_open_connection_closes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = open_state(dir.path());
        let kv = nc_testkit::FakeKv::new();
        let mut registry = nc_core::DriverRegistry::new();
        registry.register(std::sync::Arc::new(kv));
        st.registry = registry;
        let cfg = ConnectionConfig {
            kind: DataSourceKind::Redis,
            endpoint: Endpoint::Tcp {
                host: "cache.internal".into(),
                port: 6379,
            },
            auth: nc_core::AuthConfig {
                username: None,
                method: AuthMethod::Password,
            },
            default_database: None,
            ssh: None,
            ..config("cache")
        };
        save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap();
        crate::commands::session::open(&st, cfg.id).await.unwrap();
        let console = st.engine.redis_open_console(cfg.id, 0).await.unwrap();
        let result = st
            .engine
            .insert_connection_result_for_tests(cfg.id, nc_core::BufferedResult::default());
        assert!(st.engine.redis_console_stop(console).await.is_ok());
        assert!(st.engine.fetch_page(result, 0, 10).is_ok());

        delete(&st, cfg.id).await.unwrap();

        assert!(list(&st).unwrap().is_empty());
        assert!(st.engine.connection(cfg.id).is_none());
        assert_eq!(
            st.engine
                .redis_console_stop(console)
                .await
                .unwrap_err()
                .code,
            codes::SESSION_NOT_FOUND
        );
        assert_eq!(
            st.engine.fetch_page(result, 0, 10).unwrap_err().code,
            codes::RUN_RESULT_NOT_FOUND
        );
    }

    /// `save_connection` of an open connection: a changed environment or
    /// read-only flag closes it (its console goes with it), so it is used
    /// again only after opening it with the new safety settings; any other
    /// change (a new name) leaves it open.
    #[tokio::test]
    async fn saving_safety_settings_of_an_open_connection_closes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = open_state(dir.path());
        let mut registry = nc_core::DriverRegistry::new();
        registry.register(std::sync::Arc::new(nc_testkit::FakeKv::new()));
        st.registry = registry;
        let cfg = ConnectionConfig {
            kind: DataSourceKind::Redis,
            environment: Environment::Dev,
            endpoint: Endpoint::Tcp {
                host: "cache.internal".into(),
                port: 6379,
            },
            auth: nc_core::AuthConfig {
                username: None,
                method: AuthMethod::Password,
            },
            default_database: None,
            ssh: None,
            ..config("cache")
        };
        let save_as = |config: ConnectionConfig| {
            let view = save(
                &st,
                ConnectionInput {
                    config,
                    secrets: SecretsUpdate::default(),
                },
            )
            .unwrap();
            let st = &st;
            async move { apply_saved(st, &view.config).await }
        };
        save_as(cfg.clone()).await;
        crate::commands::session::open(&st, cfg.id).await.unwrap();
        let console = st.engine.redis_open_console(cfg.id, 0).await.unwrap();

        // A new name only: still open, under its old settings.
        let renamed = ConnectionConfig {
            name: "cache-2".into(),
            ..cfg.clone()
        };
        save_as(renamed.clone()).await;
        assert!(st.engine.connection(cfg.id).is_some());

        // Dev → Prod: closed, console included.
        save_as(ConnectionConfig {
            environment: Environment::Prod,
            ..renamed.clone()
        })
        .await;
        assert!(st.engine.connection(cfg.id).is_none());
        assert_eq!(
            st.engine
                .redis_console_stop(console)
                .await
                .unwrap_err()
                .code,
            codes::SESSION_NOT_FOUND
        );

        // Opened again (as Prod): read-only on closes it too.
        crate::commands::session::open(&st, cfg.id).await.unwrap();
        assert_eq!(
            st.engine.connection(cfg.id).unwrap().config.environment,
            Environment::Prod
        );
        save_as(ConnectionConfig {
            environment: Environment::Prod,
            read_only: true,
            ..renamed
        })
        .await;
        assert!(st.engine.connection(cfg.id).is_none());
        // Saving a connection that is not open does nothing more.
        let id = cfg.id;
        save_as(cfg).await;
        assert!(st.engine.connection(id).is_none());
    }

    #[test]
    fn groups_nest_and_reject_cycles() {
        let dir = tempfile::tempdir().unwrap();
        let st = open_state(dir.path());
        let group = |name: &str, parent| Group {
            id: GroupId::new(),
            name: name.into(),
            parent_id: parent,
            sort: 0,
        };
        let prod = put_group(&st, group(" Production ", None)).unwrap();
        assert_eq!(prod.name, "Production");
        let eu = put_group(&st, group("EU", Some(prod.id))).unwrap();
        assert_eq!(groups(&st).unwrap().len(), 2);

        let mut looped = prod.clone();
        looped.parent_id = Some(eu.id);
        assert_eq!(
            put_group(&st, looped).unwrap_err().code,
            codes::CONFIG_GROUP_CYCLE
        );
        let mut own = eu.clone();
        own.parent_id = Some(eu.id);
        assert_eq!(
            put_group(&st, own).unwrap_err().code,
            codes::CONFIG_GROUP_CYCLE
        );
        assert_eq!(
            put_group(&st, group("x", Some(GroupId::new())))
                .unwrap_err()
                .code,
            codes::CONFIG_GROUP_NOT_FOUND
        );
        assert_eq!(
            put_group(&st, group(" ", None)).unwrap_err().code,
            codes::CONFIG_NAME_REQUIRED
        );

        // A connection in EU moves up to Production when EU is deleted.
        let mut cfg = config("c");
        cfg.group_id = Some(eu.id);
        save(
            &st,
            ConnectionInput {
                config: cfg.clone(),
                secrets: SecretsUpdate::default(),
            },
        )
        .unwrap();
        remove_group(&st, eu.id).unwrap();
        assert_eq!(groups(&st).unwrap(), vec![prod.clone()]);
        assert_eq!(list(&st).unwrap()[0].config.group_id, Some(prod.id));
    }

    #[test]
    fn data_survives_restarting_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config("kept");
        let pass = || SecretString::from("master".to_owned());
        let id = {
            let st = state(dir.path());
            let meta = profile::create(
                &st,
                "P",
                NewProtectionInput::Passphrase { passphrase: pass() },
            )
            .unwrap();
            profile::open(&st, meta.id, Some(pass())).unwrap();
            save(
                &st,
                ConnectionInput {
                    config: cfg.clone(),
                    secrets: all_secrets(),
                },
            )
            .unwrap();
            meta.id
        };
        // A fresh state is a new app start: nothing is open until unlocked.
        let st = state(dir.path());
        assert_eq!(list(&st).unwrap_err().code, codes::PROFILE_NOT_OPEN);
        assert_eq!(st.settings.read().unwrap().last_profile, Some(id));
        profile::open(&st, id, Some(pass())).unwrap();
        let back = list(&st).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].config, cfg);
        assert!(back[0].secrets.tls_client_key);
    }
}
