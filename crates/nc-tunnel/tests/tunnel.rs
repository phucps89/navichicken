//! Integration tests: tunnel through the `nc-test-sshd` container.
//! Run with `cargo test -p nc-tunnel --features integration` (needs Docker and
//! `scripts/build-test-images.sh`).
#![cfg(feature = "integration")]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mysql_async::prelude::Queryable;
use nc_core::{NcError, SshAuth, SshConfig, codes};
use nc_testkit::containers::{self, HOST_KEY_A_FINGERPRINT, TestSshd};
use nc_tunnel::{
    HostKeyInfo, HostKeyVerifier, KnownHostEntry, KnownHostStatus, Tunnel, TunnelSpec,
    TunnelStatus, check_known,
};
use secrecy::SecretString;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Records every call; accepts or rejects depending on `reject`.
#[derive(Default)]
struct RecordingVerifier {
    reject: bool,
    calls: Mutex<Vec<(String, u16, HostKeyInfo)>>,
}

#[async_trait]
impl HostKeyVerifier for RecordingVerifier {
    async fn verify(&self, host: &str, port: u16, key: &HostKeyInfo) -> Result<(), NcError> {
        self.calls
            .lock()
            .unwrap()
            .push((host.to_owned(), port, key.clone()));
        if self.reject {
            Err(NcError::new(codes::SSH_HOST_KEY_REJECTED))
        } else {
            Ok(())
        }
    }
}

/// Trust-on-first-use against an in-memory known-hosts list, like the app layer.
#[derive(Default)]
struct KnownHostsVerifier {
    entries: Mutex<Vec<KnownHostEntry>>,
}

#[async_trait]
impl HostKeyVerifier for KnownHostsVerifier {
    async fn verify(&self, _host: &str, _port: u16, key: &HostKeyInfo) -> Result<(), NcError> {
        let mut entries = self.entries.lock().unwrap();
        match check_known(&entries, key) {
            KnownHostStatus::Match => Ok(()),
            KnownHostStatus::Unknown => {
                entries.push(KnownHostEntry {
                    key_type: key.key_type.clone(),
                    public_key_b64: key.public_key_b64.clone(),
                    fingerprint_sha256: key.fingerprint_sha256.clone(),
                });
                Ok(())
            }
            KnownHostStatus::Mismatch { stored_fingerprint } => {
                Err(NcError::new(codes::SSH_HOST_KEY_MISMATCH)
                    .with_param("stored_fingerprint", stored_fingerprint)
                    .with_param("presented_fingerprint", &key.fingerprint_sha256))
            }
        }
    }
}

fn spec(sshd: &TestSshd, auth: SshAuth, target_host: &str, target_port: u16) -> TunnelSpec {
    TunnelSpec {
        ssh: SshConfig {
            host: sshd.host.clone(),
            port: sshd.port,
            username: sshd.user.clone(),
            auth,
            keepalive_secs: 30,
        },
        target_host: target_host.to_owned(),
        target_port,
        password: None,
        key_passphrase: None,
        private_key_pem: None,
    }
}

/// Password-auth spec forwarding to the sshd container's own port 22.
fn password_spec(sshd: &TestSshd) -> TunnelSpec {
    TunnelSpec {
        password: Some(SecretString::from(sshd.password.clone())),
        ..spec(sshd, SshAuth::Password, "127.0.0.1", 22)
    }
}

fn trust_all() -> Arc<RecordingVerifier> {
    Arc::new(RecordingVerifier::default())
}

/// Connects to the tunnel and expects the sshd banner (target is the bastion's port 22).
async fn assert_forwards_to_sshd(addr: SocketAddr) {
    let mut s = TcpStream::connect(addr).await.expect("connect to tunnel");
    let mut buf = [0u8; 8];
    tokio::time::timeout(TIMEOUT, s.read_exact(&mut buf))
        .await
        .expect("banner in time")
        .expect("read banner");
    assert_eq!(&buf, b"SSH-2.0-");
}

async fn wait_status(tunnel: &Tunnel, want: impl Fn(&TunnelStatus) -> bool) -> TunnelStatus {
    let mut rx = tunnel.status();
    let st = tokio::time::timeout(Duration::from_secs(30), rx.wait_for(|s| want(s)))
        .await
        .expect("status change in time")
        .expect("status sender alive");
    st.clone()
}

#[tokio::test]
async fn tunnel_password_auth_reaches_mysql() {
    let db = containers::mysql("8.0").await;
    let sshd = containers::sshd().await;
    let verifier = trust_all();
    let spec = TunnelSpec {
        password: Some(SecretString::from(sshd.password.clone())),
        ..spec(&sshd, SshAuth::Password, &db.network_alias, 3306)
    };
    let tunnel = Tunnel::start(spec, verifier.clone(), TIMEOUT)
        .await
        .expect("tunnel up");
    assert_eq!(*tunnel.status().borrow(), TunnelStatus::Up);

    let addr = tunnel.local_addr();
    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname(addr.ip().to_string())
        .tcp_port(addr.port())
        .user(Some(db.user.clone()))
        .pass(Some(db.password.clone()));
    let mut conn = mysql_async::Conn::new(opts)
        .await
        .expect("mysql via tunnel");
    let one: Option<i64> = conn.query_first("SELECT 1").await.unwrap();
    assert_eq!(one, Some(1));
    conn.disconnect().await.unwrap();

    let calls = verifier.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, sshd.host);
    assert_eq!(calls[0].1, sshd.port);
    assert_eq!(calls[0].2.fingerprint_sha256, HOST_KEY_A_FINGERPRINT);
    tunnel.close().await;
}

#[tokio::test]
async fn tunnel_encrypted_key_auth() {
    let sshd = containers::sshd().await;
    let spec = TunnelSpec {
        key_passphrase: Some(SecretString::from(sshd.client_key_passphrase.clone())),
        ..spec(
            &sshd,
            SshAuth::PrivateKeyFile {
                path: sshd.client_key_path.clone(),
            },
            "127.0.0.1",
            22,
        )
    };
    let tunnel = Tunnel::start(spec, trust_all(), TIMEOUT)
        .await
        .expect("key auth");
    assert_forwards_to_sshd(tunnel.local_addr()).await;
    tunnel.close().await;
}

#[tokio::test]
async fn tunnel_stored_key_auth() {
    let sshd = containers::sshd().await;
    let pem = std::fs::read_to_string(&sshd.client_key_path).unwrap();
    let spec = TunnelSpec {
        key_passphrase: Some(SecretString::from(sshd.client_key_passphrase.clone())),
        private_key_pem: Some(SecretString::from(pem)),
        ..spec(&sshd, SshAuth::PrivateKeyStored, "127.0.0.1", 22)
    };
    let tunnel = Tunnel::start(spec, trust_all(), TIMEOUT)
        .await
        .expect("stored key auth");
    assert_forwards_to_sshd(tunnel.local_addr()).await;
    tunnel.close().await;
}

#[tokio::test]
async fn tunnel_encrypted_key_without_passphrase_errors() {
    let sshd = containers::sshd().await;
    let spec = spec(
        &sshd,
        SshAuth::PrivateKeyFile {
            path: sshd.client_key_path.clone(),
        },
        "127.0.0.1",
        22,
    );
    let err = Tunnel::start(spec, trust_all(), TIMEOUT)
        .await
        .err()
        .expect("must fail");
    assert_eq!(err.code, codes::SSH_KEY_PASSPHRASE_REQUIRED);
}

#[tokio::test]
async fn tunnel_wrong_password_auth_failed() {
    let sshd = containers::sshd().await;
    let spec = TunnelSpec {
        password: Some(SecretString::from("definitely-wrong")),
        ..password_spec(&sshd)
    };
    let err = Tunnel::start(spec, trust_all(), TIMEOUT)
        .await
        .err()
        .expect("must fail");
    assert_eq!(err.code, codes::SSH_AUTH_FAILED);
    assert!(!format!("{err:?}").contains("definitely-wrong"));
}

#[tokio::test]
async fn tunnel_unknown_host_key_calls_verifier_and_respects_reject() {
    let sshd = containers::sshd().await;
    let verifier = Arc::new(RecordingVerifier {
        reject: true,
        ..Default::default()
    });
    let err = Tunnel::start(password_spec(&sshd), verifier.clone(), TIMEOUT)
        .await
        .err()
        .expect("rejected");
    assert_eq!(err.code, codes::SSH_HOST_KEY_REJECTED);
    let calls = verifier.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2.key_type, "ssh-ed25519");
    assert_eq!(calls[0].2.fingerprint_sha256, HOST_KEY_A_FINGERPRINT);
}

#[tokio::test]
async fn tunnel_changed_host_key_mismatch_blocks() {
    let verifier = Arc::new(KnownHostsVerifier::default());

    let sshd_a = containers::sshd().await;
    let tunnel = Tunnel::start(password_spec(&sshd_a), verifier.clone(), TIMEOUT)
        .await
        .expect("first connection trusts key A");
    tunnel.close().await;
    assert_eq!(verifier.entries.lock().unwrap().len(), 1);

    // Same "host" (the profile's known hosts), now presenting key B.
    let sshd_b = containers::sshd_with_host_key_b().await;
    let err = Tunnel::start(password_spec(&sshd_b), verifier.clone(), TIMEOUT)
        .await
        .err()
        .expect("mismatch must block");
    assert_eq!(err.code, codes::SSH_HOST_KEY_MISMATCH);
    assert_eq!(err.params["stored_fingerprint"], HOST_KEY_A_FINGERPRINT);
}

/// A non-loopback address of this machine, if it has one (no packet is sent).
fn non_loopback_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[tokio::test]
async fn tunnel_listener_binds_loopback_only() {
    let sshd = containers::sshd().await;
    let tunnel = Tunnel::start(password_spec(&sshd), trust_all(), TIMEOUT)
        .await
        .expect("tunnel up");
    let addr = tunnel.local_addr();
    assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(addr.port(), 0);
    assert_forwards_to_sshd(addr).await;
    if let Some(ip) = non_loopback_ip() {
        let res = tokio::time::timeout(
            Duration::from_secs(3),
            TcpStream::connect(SocketAddr::new(ip, addr.port())),
        )
        .await;
        assert!(
            !matches!(res, Ok(Ok(_))),
            "listener must not accept on {ip}"
        );
    }
    tunnel.close().await;
}

/// Kills the per-connection sshd processes, dropping the SSH session while
/// the server keeps listening.
async fn kill_ssh_sessions(sshd: &TestSshd) {
    let out = tokio::process::Command::new("docker")
        .args(["exec", &sshd.network_alias, "pkill", "-f", "sshd: tester"])
        .output()
        .await
        .expect("docker exec");
    assert!(out.status.success(), "pkill failed: {out:?}");
}

#[tokio::test]
async fn tunnel_reconnects_after_session_drop() {
    let sshd = containers::sshd().await;
    let verifier = trust_all();
    let tunnel = Tunnel::start(password_spec(&sshd), verifier.clone(), TIMEOUT)
        .await
        .expect("tunnel up");
    let addr = tunnel.local_addr();

    // An open client connection through the tunnel.
    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut banner = [0u8; 8];
    client.read_exact(&mut banner).await.unwrap();

    let mut status = tunnel.status();
    kill_ssh_sessions(&sshd).await;
    tokio::time::timeout(
        Duration::from_secs(10),
        status.wait_for(|s| *s == TunnelStatus::Reconnecting),
    )
    .await
    .expect("reconnecting in time")
    .unwrap();

    // The existing client is closed with the session.
    let mut rest = Vec::new();
    // EOF or reset both count as closed; hanging does not.
    let _ = tokio::time::timeout(TIMEOUT, client.read_to_end(&mut rest))
        .await
        .expect("client closed in time");

    let st = wait_status(&tunnel, |s| *s != TunnelStatus::Reconnecting).await;
    assert_eq!(st, TunnelStatus::Up);
    // Host key verification ran again for the new session.
    assert_eq!(verifier.calls.lock().unwrap().len(), 2);
    // Same listener keeps accepting.
    assert_eq!(tunnel.local_addr(), addr);
    assert_forwards_to_sshd(addr).await;
    tunnel.close().await;
}

#[tokio::test]
async fn tunnel_goes_down_when_bastion_disappears() {
    let sshd = containers::sshd().await;
    let tunnel = Tunnel::start(password_spec(&sshd), trust_all(), Duration::from_secs(2))
        .await
        .expect("tunnel up");
    let addr = tunnel.local_addr();
    drop(sshd); // stops and removes the container

    let st = wait_status(&tunnel, |s| matches!(s, TunnelStatus::Down(_))).await;
    let TunnelStatus::Down(err) = st else {
        unreachable!()
    };
    assert!(
        err.code == codes::SSH_CONNECT_FAILED || err.code == codes::SSH_TIMEOUT,
        "{err:?}"
    );
    // The listener is gone once the tunnel is down.
    assert!(TcpStream::connect(addr).await.is_err());
    tunnel.close().await;
}

#[tokio::test]
async fn tunnel_connect_refused_is_connect_failed() {
    // Grab a free port, then free it again so nothing listens there.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let spec = TunnelSpec {
        ssh: SshConfig {
            host: "127.0.0.1".into(),
            port,
            username: "tester".into(),
            auth: SshAuth::Password,
            keepalive_secs: 30,
        },
        target_host: "127.0.0.1".into(),
        target_port: 22,
        password: Some(SecretString::from("x")),
        key_passphrase: None,
        private_key_pem: None,
    };
    let err = Tunnel::start(spec, trust_all(), TIMEOUT)
        .await
        .err()
        .expect("refused");
    assert_eq!(err.code, codes::SSH_CONNECT_FAILED);
}

/// Accepts after a delay longer than the connect timeout (a user reading the prompt).
struct SlowVerifier(Duration);

#[async_trait]
impl HostKeyVerifier for SlowVerifier {
    async fn verify(&self, _: &str, _: u16, _: &HostKeyInfo) -> Result<(), NcError> {
        tokio::time::sleep(self.0).await;
        Ok(())
    }
}

#[tokio::test]
async fn tunnel_timeout_excludes_host_key_prompt() {
    let sshd = containers::sshd().await;
    let verifier = Arc::new(SlowVerifier(Duration::from_secs(4)));
    let tunnel = Tunnel::start(password_spec(&sshd), verifier, Duration::from_secs(2))
        .await
        .expect("prompt time does not count towards the connect timeout");
    tunnel.close().await;
}

#[tokio::test]
async fn tunnel_drop_without_close_stops_listener() {
    let sshd = containers::sshd().await;
    let tunnel = Tunnel::start(password_spec(&sshd), trust_all(), TIMEOUT)
        .await
        .expect("tunnel up");
    let addr = tunnel.local_addr();
    let status = tunnel.status();
    drop(tunnel);
    // The supervisor (sole owner of the status sender and listener) is gone.
    let mut status = status;
    tokio::time::timeout(TIMEOUT, async { while status.changed().await.is_ok() {} })
        .await
        .expect("supervisor stopped");
    assert!(TcpStream::connect(addr).await.is_err());
}

/// Needs `SSH_AUTH_SOCK` pointing at an agent that holds the test client key:
/// `eval $(ssh-agent)`, then add a decrypted copy of
/// `crates/nc-testkit/docker/sshd/client_key` (passphrase `key-pass`).
#[tokio::test]
#[ignore = "needs an ssh-agent holding the nc-test client key"]
async fn tunnel_agent_auth() {
    let sshd = containers::sshd().await;
    let tunnel = Tunnel::start(
        spec(&sshd, SshAuth::Agent, "127.0.0.1", 22),
        trust_all(),
        TIMEOUT,
    )
    .await
    .expect("agent auth");
    assert_forwards_to_sshd(tunnel.local_addr()).await;
    tunnel.close().await;
}

/// Accepts the first host key it sees, then reports a mismatch for every later call.
#[derive(Default)]
struct MismatchAfterFirst {
    calls: Mutex<usize>,
}

#[async_trait]
impl HostKeyVerifier for MismatchAfterFirst {
    async fn verify(&self, _: &str, _: u16, _: &HostKeyInfo) -> Result<(), NcError> {
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            Ok(())
        } else {
            Err(NcError::new(codes::SSH_HOST_KEY_MISMATCH))
        }
    }
}

#[tokio::test]
async fn tunnel_reconnect_host_key_mismatch_goes_down_without_retry() {
    let sshd = containers::sshd().await;
    let verifier = Arc::new(MismatchAfterFirst::default());
    let tunnel = Tunnel::start(password_spec(&sshd), verifier.clone(), TIMEOUT)
        .await
        .expect("tunnel up");
    let started = std::time::Instant::now();
    kill_ssh_sessions(&sshd).await;
    let st = wait_status(&tunnel, |s| matches!(s, TunnelStatus::Down(_))).await;
    assert_eq!(
        st,
        TunnelStatus::Down(NcError::new(codes::SSH_HOST_KEY_MISMATCH))
    );
    // One reconnect attempt (after the 1 s backoff), not three.
    assert_eq!(*verifier.calls.lock().unwrap(), 2);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    // Stays down: no further verifier prompts.
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(*verifier.calls.lock().unwrap(), 2);
    tunnel.close().await;
}

/// TCP proxy to the sshd that passes the server banner, then holds every
/// further server byte for `hold`, so the key exchange outlives the timeout.
async fn delayed_kex_proxy(sshd: &TestSshd, hold: Duration) -> u16 {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let upstream = (sshd.host.clone(), sshd.port);
    tokio::spawn(async move {
        let (client, _) = listener.accept().await.unwrap();
        let server = TcpStream::connect(upstream).await.unwrap();
        let (mut cr, mut cw) = client.into_split();
        let (mut sr, mut sw) = server.into_split();
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut cr, &mut sw).await;
        });
        // Banner line straight through.
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        while sr.read_exact(&mut byte).await.is_ok() {
            line.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        if cw.write_all(&line).await.is_err() {
            return;
        }
        tokio::time::sleep(hold).await;
        let _ = tokio::io::copy(&mut sr, &mut cw).await;
    });
    port
}

#[tokio::test]
async fn tunnel_timeout_mid_handshake_never_calls_verifier() {
    let sshd = containers::sshd().await;
    let port = delayed_kex_proxy(&sshd, Duration::from_secs(2)).await;
    let verifier = trust_all();
    let spec = TunnelSpec {
        ssh: SshConfig {
            host: "127.0.0.1".into(),
            port,
            ..password_spec(&sshd).ssh
        },
        ..password_spec(&sshd)
    };
    let err = Tunnel::start(spec, verifier.clone(), Duration::from_millis(500))
        .await
        .err()
        .expect("times out during kex");
    assert_eq!(err.code, codes::SSH_TIMEOUT);
    // Long after the proxy releases the key exchange: no orphan session may
    // reach the verifier.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(verifier.calls.lock().unwrap().is_empty());
}
