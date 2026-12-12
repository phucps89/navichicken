//! Credential preparation and SSH user authentication.
//!
//! Key material is decoded once per tunnel (so reconnects need no new input)
//! and never logged; errors carry at most the key path.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use nc_core::{NcError, NcResult, SshAuth, codes};
use russh::client::{Handle, Handler};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroizing;

use crate::tunnel::TunnelSpec;

/// Credentials ready to authenticate a session (possibly several times).
pub(crate) enum Credentials {
    Password(SecretString),
    Key(Arc<PrivateKey>),
    Agent,
}

impl Credentials {
    /// Reads and decodes key material up front. Does not touch the network.
    pub(crate) async fn prepare(spec: &TunnelSpec) -> NcResult<Self> {
        match &spec.ssh.auth {
            SshAuth::Password => {
                let password = spec.password.clone().ok_or_else(|| {
                    NcError::new(codes::SSH_AUTH_FAILED).with_detail("no password provided")
                })?;
                Ok(Self::Password(password))
            }
            SshAuth::PrivateKeyFile { path } => {
                let path = expand_key_path(path)?;
                let pem = tokio::fs::read_to_string(&path)
                    .await
                    .map(Zeroizing::new)
                    .map_err(|e| key_error(Some(&path)).with_detail(e.kind().to_string()))?;
                let key = decode_key_blocking(pem, spec.key_passphrase.clone(), Some(path)).await?;
                Ok(Self::Key(Arc::new(key)))
            }
            SshAuth::PrivateKeyStored => {
                let pem = spec
                    .private_key_pem
                    .as_ref()
                    .ok_or_else(|| key_error(None).with_detail("no stored private key"))?;
                let pem = Zeroizing::new(pem.expose_secret().to_owned());
                let key = decode_key_blocking(pem, spec.key_passphrase.clone(), None).await?;
                Ok(Self::Key(Arc::new(key)))
            }
            SshAuth::Agent => Ok(Self::Agent),
        }
    }
}

fn key_error(path: Option<&Path>) -> NcError {
    let e = NcError::new(codes::SSH_KEY_PARSE_FAILED);
    match path {
        Some(p) => e.with_param("path", p.display()),
        None => e,
    }
}

/// Expands a leading `~/` (or `~\` on Windows) to the home directory.
/// Relative paths are refused with `ssh.key_parse_failed`.
pub(crate) fn expand_key_path(path: &Path) -> NcResult<PathBuf> {
    let mut components = path.components();
    if let Some(Component::Normal(first)) = components.next()
        && first == "~"
    {
        let home = std::env::home_dir()
            .ok_or_else(|| key_error(Some(path)).with_detail("home directory not found"))?;
        return Ok(home.join(components.as_path()));
    }
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Err(key_error(Some(path)).with_detail("key path must be absolute or start with ~"))
    }
}

/// Decodes a private key (OpenSSH / PEM / PKCS#8), decrypting it with `passphrase`.
/// An encrypted key without a passphrase is `ssh.key_passphrase_required`; any
/// other failure (including a wrong passphrase) is `ssh.key_parse_failed`.
pub(crate) fn decode_key(
    pem: &str,
    passphrase: Option<&SecretString>,
    path: Option<&Path>,
) -> NcResult<PrivateKey> {
    let passphrase = passphrase.map(|p| p.expose_secret());
    russh::keys::decode_secret_key(pem, passphrase).map_err(|e| match e {
        russh::keys::Error::KeyIsEncrypted => {
            let err = NcError::new(codes::SSH_KEY_PASSPHRASE_REQUIRED);
            match path {
                Some(p) => err.with_param("path", p.display()),
                None => err,
            }
        }
        // The error text describes the format problem, never key bytes.
        other => key_error(path).with_detail(other.to_string()),
    })
}

/// Key derivation (bcrypt/scrypt) is CPU-heavy: keep it off the async workers.
async fn decode_key_blocking(
    pem: Zeroizing<String>,
    passphrase: Option<SecretString>,
    path: Option<PathBuf>,
) -> NcResult<PrivateKey> {
    tokio::task::spawn_blocking(move || decode_key(&pem, passphrase.as_ref(), path.as_deref()))
        .await
        .map_err(|e| key_error(None).with_detail(e.to_string()))?
}

fn auth_failed(user: &str) -> NcError {
    NcError::new(codes::SSH_AUTH_FAILED).with_param("user", user)
}

fn session_error(e: impl std::fmt::Display) -> NcError {
    NcError::new(codes::SSH_CONNECT_FAILED).with_detail(e.to_string())
}

/// Authenticates `user` on a session whose host key was already verified.
pub(crate) async fn authenticate<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    credentials: &Credentials,
) -> NcResult<()> {
    let result = match credentials {
        Credentials::Password(password) => handle
            .authenticate_password(user, password.expose_secret())
            .await
            .map_err(session_error)?,
        Credentials::Key(key) => {
            let hash = if key.algorithm().is_rsa() {
                rsa_hash(handle).await
            } else {
                None
            };
            handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key.clone(), hash))
                .await
                .map_err(session_error)?
        }
        Credentials::Agent => return authenticate_with_agent(handle, user).await,
    };
    if result.success() {
        Ok(())
    } else {
        Err(auth_failed(user))
    }
}

async fn rsa_hash<H: Handler>(handle: &Handle<H>) -> Option<HashAlg> {
    match handle.best_supported_rsa_hash().await {
        Ok(Some(hash)) => hash,
        // No `server-sig-algs`: rsa-sha2-256 is the safest modern guess.
        Ok(None) | Err(_) => Some(HashAlg::Sha256),
    }
}

type DynAgent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

#[cfg(unix)]
async fn connect_agent() -> Result<DynAgent, russh::keys::Error> {
    Ok(AgentClient::connect_env().await?.dynamic())
}

#[cfg(windows)]
async fn connect_agent() -> Result<DynAgent, russh::keys::Error> {
    Ok(
        AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent")
            .await?
            .dynamic(),
    )
}

async fn authenticate_with_agent<H: Handler>(handle: &mut Handle<H>, user: &str) -> NcResult<()> {
    let agent_unavailable = |e: russh::keys::Error| {
        NcError::new(codes::SSH_AGENT_UNAVAILABLE).with_detail(e.to_string())
    };
    let mut agent = connect_agent().await.map_err(agent_unavailable)?;
    let identities = agent
        .request_identities()
        .await
        .map_err(agent_unavailable)?;
    let mut rsa = None;
    for identity in identities {
        let key = identity.public_key().into_owned();
        let hash = if key.algorithm().is_rsa() {
            if rsa.is_none() {
                rsa = Some(rsa_hash(handle).await);
            }
            rsa.flatten()
        } else {
            None
        };
        match handle
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await
        {
            Ok(result) if result.success() => return Ok(()),
            Ok(_) => {}
            // The agent declined to sign with this identity; try the next one.
            Err(e) => tracing::debug!(error = %e, "ssh-agent signing failed"),
        }
    }
    Err(auth_failed(user))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::codes;

    const CLIENT_KEY: &str = include_str!("../../nc-testkit/docker/sshd/client_key");
    const CLIENT_KEY_PUB: &str = include_str!("../../nc-testkit/docker/sshd/client_key.pub");

    fn pass(s: &str) -> SecretString {
        SecretString::from(s)
    }

    #[test]
    fn decode_encrypted_key_with_passphrase() {
        let key = decode_key(CLIENT_KEY, Some(&pass("key-pass")), None).unwrap();
        let pub_b64 = CLIENT_KEY_PUB.split_whitespace().nth(1).unwrap();
        let openssh = key.public_key().to_openssh().unwrap();
        assert_eq!(openssh.split_whitespace().nth(1).unwrap(), pub_b64);
    }

    #[test]
    fn decode_encrypted_key_without_passphrase_requires_one() {
        let e = decode_key(CLIENT_KEY, None, None).unwrap_err();
        assert_eq!(e.code, codes::SSH_KEY_PASSPHRASE_REQUIRED);
    }

    #[test]
    fn decode_encrypted_key_wrong_passphrase_is_parse_failure() {
        let e = decode_key(CLIENT_KEY, Some(&pass("wrong")), Some(Path::new("/k"))).unwrap_err();
        assert_eq!(e.code, codes::SSH_KEY_PARSE_FAILED);
        assert_eq!(e.params["path"], "/k");
        assert!(!format!("{e:?}").contains("wrong"));
    }

    #[test]
    fn decode_garbage_is_parse_failure() {
        let e = decode_key("not a key", None, None).unwrap_err();
        assert_eq!(e.code, codes::SSH_KEY_PARSE_FAILED);
    }

    #[test]
    fn expand_key_path_home_and_absolute() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(
            expand_key_path(Path::new("~/.ssh/id_ed25519")).unwrap(),
            home.join(".ssh/id_ed25519")
        );
        let abs = home.join("k");
        assert_eq!(expand_key_path(&abs).unwrap(), abs);
    }

    #[cfg(windows)]
    #[test]
    fn expand_key_path_windows_tilde_backslash() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(
            expand_key_path(Path::new(r"~\.ssh\id")).unwrap(),
            home.join(r".ssh\id")
        );
    }

    #[test]
    fn expand_key_path_relative_is_error() {
        let e = expand_key_path(Path::new("keys/id_ed25519")).unwrap_err();
        assert_eq!(e.code, codes::SSH_KEY_PARSE_FAILED);
        assert_eq!(e.params["path"], "keys/id_ed25519");
        let e = expand_key_path(Path::new("~other/id")).unwrap_err();
        assert_eq!(e.code, codes::SSH_KEY_PARSE_FAILED);
    }
}
