//! Fallback vault: the key is age-encrypted (scrypt) under a master passphrase in
//! `<dir>/<profile_id>/profile.key`.

use crate::{ProfileKey, SecretError};
use age::secrecy::SecretString as AgeSecret;
use nc_core::ProfileId;
use secrecy::{ExposeSecret, SecretString};
use std::io::{Read, Write};
use std::iter;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const FILE_NAME: &str = "profile.key";

pub struct PassphraseKeyVault {
    /// Profiles root; the key file is `<dir>/<profile_id>/profile.key`.
    pub dir: PathBuf,
    /// `None` = age's default scrypt work factor (used in production).
    work_factor: Option<u8>,
}

impl PassphraseKeyVault {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            work_factor: None,
        }
    }

    /// Test-only: a low scrypt work factor keeps tests fast. Never use in production;
    /// downstream crates enable the `test-util` feature in `[dev-dependencies]` only.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn with_work_factor(dir: impl Into<PathBuf>, work_factor: u8) -> Self {
        Self {
            dir: dir.into(),
            work_factor: Some(work_factor),
        }
    }

    fn file(&self, p: ProfileId) -> PathBuf {
        self.dir.join(p.to_string()).join(FILE_NAME)
    }

    /// Encrypts `key` under `pass` and writes it atomically (temp file + rename).
    pub fn create(
        &self,
        p: ProfileId,
        key: &ProfileKey,
        pass: &SecretString,
    ) -> Result<(), SecretError> {
        let mut recipient =
            age::scrypt::Recipient::new(AgeSecret::from(pass.expose_secret().to_owned()));
        if let Some(wf) = self.work_factor {
            recipient.set_work_factor(wf);
        }
        let enc = age::Encryptor::with_recipients(iter::once(&recipient as &dyn age::Recipient))
            .map_err(|e| SecretError::Corrupt(e.to_string()))?;
        let mut blob = Vec::new();
        let mut w = enc.wrap_output(&mut blob)?;
        w.write_all(key.as_bytes())?;
        w.finish()?;
        write_atomic(&self.file(p), &blob)
    }

    pub fn unlock(&self, p: ProfileId, pass: &SecretString) -> Result<ProfileKey, SecretError> {
        let blob = std::fs::read(self.file(p))?;
        let dec =
            age::Decryptor::new(&blob[..]).map_err(|e| SecretError::Corrupt(e.to_string()))?;
        let identity = age::scrypt::Identity::new(AgeSecret::from(pass.expose_secret().to_owned()));
        let mut reader = dec
            .decrypt(iter::once(&identity as &dyn age::Identity))
            .map_err(|e| match e {
                age::DecryptError::DecryptionFailed | age::DecryptError::NoMatchingKeys => {
                    SecretError::BadPassphrase
                }
                other => SecretError::Corrupt(other.to_string()),
            })?;
        let mut buf = Zeroizing::new(Vec::new());
        reader.read_to_end(&mut buf)?;
        let bytes: [u8; 32] = buf
            .as_slice()
            .try_into()
            .map_err(|_| SecretError::Corrupt("key is not 32 bytes".into()))?;
        Ok(ProfileKey::from_bytes(bytes))
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), SecretError> {
    let parent = path.parent().expect("key path has a parent");
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!("{FILE_NAME}.tmp"));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(res?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::ProfileId;

    fn vault(dir: &std::path::Path) -> PassphraseKeyVault {
        PassphraseKeyVault::with_work_factor(dir, 2)
    }

    #[test]
    fn passphrase_vault_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let v = vault(d.path());
        let (p, k) = (ProfileId::new(), ProfileKey::generate());
        v.create(p, &k, &SecretString::from("correct horse"))
            .unwrap();
        assert!(d.path().join(p.to_string()).join("profile.key").is_file());
        let got = v.unlock(p, &SecretString::from("correct horse")).unwrap();
        assert_eq!(got.as_bytes(), k.as_bytes());
    }

    #[test]
    fn passphrase_vault_wrong_passphrase() {
        let d = tempfile::tempdir().unwrap();
        let v = vault(d.path());
        let p = ProfileId::new();
        v.create(p, &ProfileKey::generate(), &SecretString::from("right"))
            .unwrap();
        assert!(matches!(
            v.unlock(p, &SecretString::from("wrong")),
            Err(SecretError::BadPassphrase)
        ));
    }

    #[test]
    fn passphrase_vault_file_has_no_key_hex() {
        let d = tempfile::tempdir().unwrap();
        let v = vault(d.path());
        let (p, k) = (ProfileId::new(), ProfileKey::generate());
        v.create(p, &k, &SecretString::from("pw")).unwrap();
        let raw = std::fs::read(d.path().join(p.to_string()).join("profile.key")).unwrap();
        let hex = k.to_hex();
        assert!(!String::from_utf8_lossy(&raw).contains(hex.as_str()));
        assert!(!raw.windows(32).any(|w| w == k.as_bytes()));
    }

    #[test]
    fn passphrase_vault_missing_file_is_io_error() {
        let d = tempfile::tempdir().unwrap();
        let r = vault(d.path()).unlock(ProfileId::new(), &SecretString::from("x"));
        assert!(matches!(r, Err(SecretError::Io(_))));
    }

    #[test]
    fn passphrase_vault_garbage_file_is_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let v = vault(d.path());
        let p = ProfileId::new();
        let dir = d.path().join(p.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("profile.key"), b"not an age file").unwrap();
        assert!(matches!(
            v.unlock(p, &SecretString::from("x")),
            Err(SecretError::Corrupt(_))
        ));
    }

    #[test]
    fn passphrase_vault_create_overwrites_and_leaves_no_temp() {
        let d = tempfile::tempdir().unwrap();
        let v = vault(d.path());
        let p = ProfileId::new();
        let (k1, k2) = (ProfileKey::generate(), ProfileKey::generate());
        v.create(p, &k1, &SecretString::from("a")).unwrap();
        v.create(p, &k2, &SecretString::from("b")).unwrap();
        assert_eq!(
            v.unlock(p, &SecretString::from("b")).unwrap().as_bytes(),
            k2.as_bytes()
        );
        let n = std::fs::read_dir(d.path().join(p.to_string()))
            .unwrap()
            .count();
        assert_eq!(n, 1);
    }
}
