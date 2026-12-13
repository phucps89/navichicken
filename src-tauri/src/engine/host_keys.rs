//! SSH host key checks against the profile's known hosts, with an interactive
//! prompt for keys seen for the first time (trust on first use).
//!
//! * A stored key that matches: accepted.
//! * A stored key of the same type that differs: refused with
//!   `ssh.host_key_mismatch` (params `expected`, `presented`). Never prompts:
//!   the user must delete the old key in Settings → Known hosts first.
//! * No stored key of that type: a [`HostKeyPrompt`] goes to the UI, which
//!   answers through [`HostKeyPrompts::answer`]. No answer within the prompt
//!   timeout (120 s) counts as a refusal. A trusted key is saved before the
//!   connection goes on.

use async_trait::async_trait;
use nc_core::{NcError, NcResult, codes};
use nc_profile::{KnownHost, KnownHostRepo, ProfileDb};
use nc_tunnel::{HostKeyInfo, HostKeyVerifier, KnownHostEntry, KnownHostStatus, check_known};
use serde::Serialize;
use specta::Type;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;

/// How long a host key prompt waits for the user before counting as "no".
pub const HOST_KEY_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// Tauri event carrying a [`HostKeyPrompt`].
pub const HOST_KEY_PROMPT_EVENT: &str = "host-key-prompt";

/// Asks the user whether to trust a host key seen for the first time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct HostKeyPrompt {
    /// Pass back to `answer_host_key`.
    pub prompt_id: String,
    pub host: String,
    pub port: u16,
    /// SSH algorithm, e.g. `ssh-ed25519`.
    pub key_type: String,
    /// `SHA256:<base64>`, as printed by `ssh-keygen -lf`.
    pub fingerprint: String,
    /// Key types already trusted for this host and port. Not empty means this
    /// is *not* a first connection: the server now offers a key of another
    /// type, which can also be a sign of interception (OpenSSH warns too).
    pub known_key_types: Vec<String>,
}

/// Delivers host key prompts to the UI (the Tauri layer emits an event).
pub trait PromptSink: Send + Sync {
    fn host_key_prompt(&self, prompt: HostKeyPrompt);
}

/// Prompts waiting for an answer, by prompt id.
#[derive(Default)]
pub struct HostKeyPrompts {
    pending: Mutex<HashMap<String, oneshot::Sender<bool>>>,
}

impl HostKeyPrompts {
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<bool>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&self) -> (String, oneshot::Receiver<bool>) {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending().insert(id.clone(), tx);
        (id, rx)
    }

    /// Delivers the user's answer. Fails with `ssh.host_key_prompt_expired`
    /// when the prompt is no longer waiting (answered, timed out or dropped).
    pub fn answer(&self, prompt_id: &str, trust: bool) -> NcResult<()> {
        let tx = self.pending().remove(prompt_id);
        match tx.map(|tx| tx.send(trust)) {
            Some(Ok(())) => Ok(()),
            // Unknown id, or the waiting side already gave up.
            _ => Err(NcError::new(codes::SSH_HOST_KEY_PROMPT_EXPIRED)),
        }
    }

    /// Drops every waiting prompt; each counts as refused. Used when the
    /// profile is switched.
    pub fn clear(&self) {
        self.pending().clear();
    }

    /// Ids of the prompts still waiting.
    pub fn pending_ids(&self) -> Vec<String> {
        self.pending().keys().cloned().collect()
    }
}

/// Removes a prompt from the pending map when its verification ends in any
/// way (answer, timeout, or the verify future being dropped).
struct PendingGuard<'a> {
    prompts: &'a HostKeyPrompts,
    id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.prompts.pending().remove(&self.id);
    }
}

/// [`HostKeyVerifier`] backed by the open profile's known hosts.
pub struct AppHostKeyVerifier {
    db: ProfileDb,
    prompts: Arc<HostKeyPrompts>,
    sink: Arc<dyn PromptSink>,
    prompt_timeout: Duration,
}

impl AppHostKeyVerifier {
    pub fn new(
        db: ProfileDb,
        prompts: Arc<HostKeyPrompts>,
        sink: Arc<dyn PromptSink>,
        prompt_timeout: Duration,
    ) -> Self {
        Self {
            db,
            prompts,
            sink,
            prompt_timeout,
        }
    }

    /// Asks the user; `true` when they trust the key in time.
    async fn ask(
        &self,
        host: &str,
        port: u16,
        key: &HostKeyInfo,
        known_key_types: Vec<String>,
    ) -> bool {
        let (prompt_id, answer) = self.prompts.register();
        let _pending = PendingGuard {
            prompts: &self.prompts,
            id: prompt_id.clone(),
        };
        self.sink.host_key_prompt(HostKeyPrompt {
            prompt_id,
            host: host.to_owned(),
            port,
            key_type: key.key_type.clone(),
            fingerprint: key.fingerprint_sha256.clone(),
            known_key_types,
        });
        // A dropped sender (profile switch) or the timeout both mean "no".
        matches!(
            tokio::time::timeout(self.prompt_timeout, answer).await,
            Ok(Ok(true))
        )
    }
}

/// Runs `f` on the blocking pool. The task keeps running even if the awaiting
/// future is dropped, so a started write always completes.
async fn on_blocking_pool<T: Send + 'static>(
    f: impl FnOnce() -> NcResult<T> + Send + 'static,
) -> NcResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| NcError::new(codes::APP_INTERNAL).with_detail(e.to_string()))?
}

#[async_trait]
impl HostKeyVerifier for AppHostKeyVerifier {
    async fn verify(&self, host: &str, port: u16, key: &HostKeyInfo) -> Result<(), NcError> {
        let stored = {
            let db = self.db.clone();
            let host = host.to_owned();
            on_blocking_pool(move || KnownHostRepo::get(&db, &host, port)).await?
        };
        let entries: Vec<KnownHostEntry> = stored
            .into_iter()
            .map(|h| KnownHostEntry {
                key_type: h.key_type,
                public_key_b64: h.public_key_b64,
                fingerprint_sha256: h.fingerprint_sha256,
            })
            .collect();
        match check_known(&entries, key) {
            KnownHostStatus::Match => Ok(()),
            KnownHostStatus::Mismatch { stored_fingerprint } => {
                Err(NcError::new(codes::SSH_HOST_KEY_MISMATCH)
                    .with_param("host", host)
                    .with_param("port", port)
                    .with_param("expected", stored_fingerprint)
                    .with_param("presented", &key.fingerprint_sha256))
            }
            KnownHostStatus::Unknown => {
                // Keys of other types stored for this host (none on a real first visit).
                let mut known_key_types: Vec<String> =
                    entries.iter().map(|e| e.key_type.clone()).collect();
                known_key_types.sort();
                known_key_types.dedup();
                if !self.ask(host, port, key, known_key_types).await {
                    return Err(NcError::new(codes::SSH_HOST_KEY_REJECTED)
                        .with_param("host", host)
                        .with_param("port", port));
                }
                let entry = KnownHost {
                    host: host.to_owned(),
                    port,
                    key_type: key.key_type.clone(),
                    fingerprint_sha256: key.fingerprint_sha256.clone(),
                    public_key_b64: key.public_key_b64.clone(),
                };
                let db = self.db.clone();
                // Saved before the handshake goes on.
                on_blocking_pool(move || KnownHostRepo::upsert(&db, &entry)).await?;
                tracing::info!(%host, port, key_type = %key.key_type, "host key trusted");
                Ok(())
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::commands::profile::{self, NewProtectionInput};
    use crate::commands::testutil::state;
    use crate::state::AppState;

    pub const HOST_KEY_A_PUB: &str =
        include_str!("../../../crates/nc-testkit/docker/sshd/host_key_a.pub");
    pub const HOST_KEY_B_PUB: &str =
        include_str!("../../../crates/nc-testkit/docker/sshd/host_key_b.pub");

    /// Records prompts; optionally answers each one right away.
    #[derive(Default)]
    pub struct FakeVerifierSink {
        pub prompts: Mutex<Vec<HostKeyPrompt>>,
        /// Set to answer prompts as they arrive.
        pub auto: Mutex<Option<(Arc<HostKeyPrompts>, bool)>>,
    }

    impl FakeVerifierSink {
        pub fn answering(prompts: Arc<HostKeyPrompts>, trust: bool) -> Self {
            Self {
                auto: Mutex::new(Some((prompts, trust))),
                ..Self::default()
            }
        }

        pub fn seen(&self) -> Vec<HostKeyPrompt> {
            self.prompts.lock().unwrap().clone()
        }
    }

    impl PromptSink for FakeVerifierSink {
        fn host_key_prompt(&self, prompt: HostKeyPrompt) {
            self.prompts.lock().unwrap().push(prompt.clone());
            if let Some((prompts, trust)) = self.auto.lock().unwrap().clone() {
                prompts.answer(&prompt.prompt_id, trust).unwrap();
            }
        }
    }

    fn open_db(dir: &std::path::Path) -> (AppState, ProfileDb) {
        let st = state(dir);
        let meta = profile::create(&st, "Work", NewProtectionInput::Os).unwrap();
        profile::open(&st, meta.id, None).unwrap();
        let db = profile::current(&st).unwrap().db.clone();
        (st, db)
    }

    fn key_a() -> HostKeyInfo {
        HostKeyInfo::from_openssh(HOST_KEY_A_PUB).unwrap()
    }

    fn key_b() -> HostKeyInfo {
        HostKeyInfo::from_openssh(HOST_KEY_B_PUB).unwrap()
    }

    fn verifier(
        db: &ProfileDb,
        prompts: &Arc<HostKeyPrompts>,
        sink: &Arc<FakeVerifierSink>,
        timeout: Duration,
    ) -> AppHostKeyVerifier {
        AppHostKeyVerifier::new(db.clone(), prompts.clone(), sink.clone(), timeout)
    }

    /// Waits until the sink has seen `n` prompts.
    async fn prompts_seen(sink: &FakeVerifierSink, n: usize) -> Vec<HostKeyPrompt> {
        for _ in 0..500 {
            let seen = sink.seen();
            if seen.len() >= n {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no prompt");
    }

    #[tokio::test]
    async fn unknown_host_key_prompt_trust_persists_known_host() {
        let dir = tempfile::tempdir().unwrap();
        let (_st, db) = open_db(dir.path());
        let prompts = Arc::new(HostKeyPrompts::default());
        let sink = Arc::new(FakeVerifierSink::default());
        let v = verifier(&db, &prompts, &sink, HOST_KEY_PROMPT_TIMEOUT);
        let key = key_a();

        let (res, ()) = tokio::join!(v.verify("bastion", 2222, &key), async {
            let seen = prompts_seen(&sink, 1).await;
            assert_eq!(seen[0].host, "bastion");
            assert_eq!(seen[0].port, 2222);
            assert_eq!(seen[0].key_type, "ssh-ed25519");
            assert_eq!(seen[0].fingerprint, key.fingerprint_sha256);
            assert!(
                seen[0].known_key_types.is_empty(),
                "a real first connection"
            );
            // Not stored before the user answers.
            assert!(KnownHostRepo::get(&db, "bastion", 2222).unwrap().is_empty());
            prompts.answer(&seen[0].prompt_id, true).unwrap();
        });
        res.unwrap();

        let stored = KnownHostRepo::get(&db, "bastion", 2222).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].fingerprint_sha256, key.fingerprint_sha256);
        assert_eq!(stored[0].public_key_b64, key.public_key_b64);
        assert!(prompts.pending_ids().is_empty());
        // The same id cannot be answered twice.
        let seen = sink.seen();
        let e = prompts.answer(&seen[0].prompt_id, true).unwrap_err();
        assert_eq!(e.code, codes::SSH_HOST_KEY_PROMPT_EXPIRED);
        // Next time the key matches: no new prompt.
        v.verify("bastion", 2222, &key).await.unwrap();
        assert_eq!(sink.seen().len(), 1);
    }

    #[tokio::test]
    async fn declined_host_key_is_rejected_and_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let (_st, db) = open_db(dir.path());
        let prompts = Arc::new(HostKeyPrompts::default());
        let sink = Arc::new(FakeVerifierSink::answering(prompts.clone(), false));
        let v = verifier(&db, &prompts, &sink, HOST_KEY_PROMPT_TIMEOUT);
        let e = v.verify("bastion", 22, &key_a()).await.unwrap_err();
        assert_eq!(e.code, codes::SSH_HOST_KEY_REJECTED);
        assert!(KnownHostRepo::get(&db, "bastion", 22).unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn prompt_timeout_counts_as_reject() {
        let dir = tempfile::tempdir().unwrap();
        let (_st, db) = open_db(dir.path());
        let prompts = Arc::new(HostKeyPrompts::default());
        let sink = Arc::new(FakeVerifierSink::default());
        let v = verifier(&db, &prompts, &sink, HOST_KEY_PROMPT_TIMEOUT);
        let started = tokio::time::Instant::now();
        let e = v.verify("bastion", 22, &key_a()).await.unwrap_err();
        assert_eq!(e.code, codes::SSH_HOST_KEY_REJECTED);
        assert!(started.elapsed() >= HOST_KEY_PROMPT_TIMEOUT);
        assert_eq!(sink.seen().len(), 1);
        // The prompt is gone: a late answer is refused and nothing is stored.
        let late = prompts.answer(&sink.seen()[0].prompt_id, true).unwrap_err();
        assert_eq!(late.code, codes::SSH_HOST_KEY_PROMPT_EXPIRED);
        assert!(KnownHostRepo::get(&db, "bastion", 22).unwrap().is_empty());
    }

    #[tokio::test]
    async fn mismatch_never_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let (_st, db) = open_db(dir.path());
        let a = key_a();
        KnownHostRepo::upsert(
            &db,
            &KnownHost {
                host: "bastion".into(),
                port: 22,
                key_type: a.key_type.clone(),
                fingerprint_sha256: a.fingerprint_sha256.clone(),
                public_key_b64: a.public_key_b64.clone(),
            },
        )
        .unwrap();
        let prompts = Arc::new(HostKeyPrompts::default());
        let sink = Arc::new(FakeVerifierSink::answering(prompts.clone(), true));
        let v = verifier(&db, &prompts, &sink, HOST_KEY_PROMPT_TIMEOUT);
        let b = key_b();
        let e = v.verify("bastion", 22, &b).await.unwrap_err();
        assert_eq!(e.code, codes::SSH_HOST_KEY_MISMATCH);
        assert_eq!(e.params["expected"], a.fingerprint_sha256);
        assert_eq!(e.params["presented"], b.fingerprint_sha256);
        assert!(
            sink.seen().is_empty(),
            "a changed key is never offered for trust"
        );
        // The stored key is unchanged.
        let stored = KnownHostRepo::get(&db, "bastion", 22).unwrap();
        assert_eq!(stored[0].fingerprint_sha256, a.fingerprint_sha256);
        // The original key still matches.
        v.verify("bastion", 22, &a).await.unwrap();
    }

    #[tokio::test]
    async fn key_of_another_type_prompts_with_the_known_types() {
        let dir = tempfile::tempdir().unwrap();
        let (_st, db) = open_db(dir.path());
        let a = key_a();
        KnownHostRepo::upsert(
            &db,
            &KnownHost {
                host: "bastion".into(),
                port: 22,
                key_type: a.key_type.clone(),
                fingerprint_sha256: a.fingerprint_sha256.clone(),
                public_key_b64: a.public_key_b64.clone(),
            },
        )
        .unwrap();
        let prompts = Arc::new(HostKeyPrompts::default());
        let sink = Arc::new(FakeVerifierSink::answering(prompts.clone(), false));
        let v = verifier(&db, &prompts, &sink, HOST_KEY_PROMPT_TIMEOUT);
        // Same host, a key of a type that is not stored (e.g. a MITM offering only RSA).
        let rsa = HostKeyInfo {
            key_type: "ssh-rsa".into(),
            fingerprint_sha256: "SHA256:rsa-key".into(),
            public_key_b64: "AAAAB3NzaC1yc2E".into(),
        };
        let e = v.verify("bastion", 22, &rsa).await.unwrap_err();
        assert_eq!(e.code, codes::SSH_HOST_KEY_REJECTED);
        let seen = sink.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].key_type, "ssh-rsa");
        assert_eq!(seen[0].known_key_types, ["ssh-ed25519"]);
        // Declined: nothing added next to the trusted key.
        assert_eq!(KnownHostRepo::get(&db, "bastion", 22).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn clearing_prompts_rejects_the_waiting_verification() {
        let dir = tempfile::tempdir().unwrap();
        let (_st, db) = open_db(dir.path());
        let prompts = Arc::new(HostKeyPrompts::default());
        let sink = Arc::new(FakeVerifierSink::default());
        let v = verifier(&db, &prompts, &sink, HOST_KEY_PROMPT_TIMEOUT);
        let key = key_a();
        let (res, ()) = tokio::join!(v.verify("bastion", 22, &key), async {
            prompts_seen(&sink, 1).await;
            prompts.clear();
        });
        assert_eq!(res.unwrap_err().code, codes::SSH_HOST_KEY_REJECTED);
        let e = prompts.answer("no-such-prompt", true).unwrap_err();
        assert_eq!(e.code, codes::SSH_HOST_KEY_PROMPT_EXPIRED);
    }

    #[tokio::test]
    async fn dropped_verification_forgets_its_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let (_st, db) = open_db(dir.path());
        let prompts = Arc::new(HostKeyPrompts::default());
        let sink = Arc::new(FakeVerifierSink::default());
        let v = verifier(&db, &prompts, &sink, HOST_KEY_PROMPT_TIMEOUT);
        let key = key_a();
        let _ =
            tokio::time::timeout(Duration::from_millis(300), v.verify("bastion", 22, &key)).await;
        assert_eq!(sink.seen().len(), 1);
        assert!(prompts.pending_ids().is_empty());
    }
}
