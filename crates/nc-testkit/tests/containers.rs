#![cfg(feature = "integration")]

use nc_testkit::containers;
use tokio::net::TcpStream;

#[tokio::test]
async fn containers_start_and_accept_tcp() {
    let db = containers::mysql("8.0").await;
    let ssh = containers::sshd().await;
    TcpStream::connect((db.host.as_str(), db.port))
        .await
        .expect("mysql tcp");
    TcpStream::connect((ssh.host.as_str(), ssh.port))
        .await
        .expect("sshd tcp");
}

fn served_fingerprint(host: &str, port: u16) -> Option<String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let host = if host == "localhost" {
        "127.0.0.1"
    } else {
        host
    };
    let scan = Command::new("ssh-keyscan")
        .args(["-t", "ed25519", "-p", &port.to_string(), host])
        .output()
        .ok()?;
    let mut child = Command::new("ssh-keygen")
        .args(["-lf", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(&scan.stdout).ok()?;
    let out = child.wait_with_output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[tokio::test]
async fn sshd_serves_host_key_a_and_b() {
    let a = containers::sshd().await;
    let b = containers::sshd_with_host_key_b().await;
    let (Some(fa), Some(fb)) = (
        served_fingerprint(&a.host, a.port),
        served_fingerprint(&b.host, b.port),
    ) else {
        return; // OpenSSH client tools not installed
    };
    assert!(fa.contains(&a.host_key_fingerprint_a), "{fa}");
    assert!(!fb.contains(&a.host_key_fingerprint_a), "{fb}");
    assert!(a.client_key_path.exists());
}

#[tokio::test]
async fn postgres_starts() {
    let db = containers::postgres("16").await;
    TcpStream::connect((db.host.as_str(), db.port))
        .await
        .expect("pg tcp");
}

/// Only runs against an external server (NC_TEST_MYSQL_URL); creates and drops its own database.
#[tokio::test]
async fn external_mysql_creates_and_drops_only_its_database() {
    use mysql_async::prelude::Queryable;
    let Ok(url) = std::env::var(containers::EXTERNAL_MYSQL_ENV) else {
        return;
    };
    let db = containers::mysql("8.0").await;
    assert!(db.database.starts_with("nc_test_"));
    assert_eq!(db.network_alias, "host.docker.internal");
    let pool = mysql_async::Pool::new(url.as_str());
    let mut conn = pool.get_conn().await.unwrap();
    let exists = |name: String| async move {
        let mut c = mysql_async::Pool::new(
            std::env::var(containers::EXTERNAL_MYSQL_ENV)
                .unwrap()
                .as_str(),
        )
        .get_conn()
        .await
        .unwrap();
        let rows: Vec<String> = c
            .exec(
                "SELECT schema_name FROM information_schema.schemata WHERE schema_name = ?",
                (name,),
            )
            .await
            .unwrap();
        !rows.is_empty()
    };
    let name = db.database.clone();
    assert!(exists(name.clone()).await);
    db.cleanup().await;
    assert!(!exists(name).await);
    conn.query_drop("SELECT 1").await.unwrap();
}
