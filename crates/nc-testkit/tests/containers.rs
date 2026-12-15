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

/// Only runs against an external server (NC_TEST_MYSQL_URL, which may name a
/// non-existent database); creates and drops its own database.
#[tokio::test]
async fn external_mysql_creates_and_drops_only_its_database() {
    use mysql_async::prelude::Queryable;
    let Ok(url) = std::env::var(containers::EXTERNAL_MYSQL_ENV) else {
        return;
    };
    let admin = mysql_async::OptsBuilder::from_opts(mysql_async::Opts::from_url(&url).unwrap())
        .db_name(None::<String>);
    let pool = mysql_async::Pool::new(admin);
    let exists = |name: String| {
        let pool = pool.clone();
        async move {
            let mut c = pool.get_conn().await.unwrap();
            let rows: Vec<String> = c
                .exec(
                    "SELECT schema_name FROM information_schema.schemata WHERE schema_name = ?",
                    (name,),
                )
                .await
                .unwrap();
            !rows.is_empty()
        }
    };
    let db = containers::mysql("8.0").await;
    assert!(db.database.starts_with("nc_test_"));
    assert_eq!(db.network_alias, "host.docker.internal");
    let name = db.database.clone();
    assert!(exists(name.clone()).await);
    db.cleanup().await;
    assert!(!exists(name).await);
}

// ------------------------------------------------------------ redis / mongo

/// Sends `PING` as an inline command and returns the raw reply.
async fn redis_ping(host: &str, port: u16) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = TcpStream::connect((host, port)).await.expect("redis tcp");
    stream.write_all(b"PING\r\n").await.expect("send PING");
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).await.expect("read PING reply");
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// Runs `args` inside the container named `container` (fixtures name their
/// containers after `network_alias`); returns trimmed stdout.
fn docker_exec(container: &str, args: &[&str]) -> String {
    let out = std::process::Command::new("docker")
        .arg("exec")
        .arg(container)
        .args(args)
        .output()
        .expect("run docker exec");
    assert!(
        out.status.success(),
        "docker exec {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test]
async fn redis_and_mongo_containers_accept_tcp() {
    let redis = containers::redis(containers::RedisOpts::default()).await;
    assert_eq!(redis.tls_port, None);
    assert_eq!(redis.password, None);
    assert_eq!(redis_ping(&redis.host, redis.port).await, "+PONG\r\n");

    let mongo = containers::mongo(containers::MongoOpts::default()).await;
    assert_eq!(mongo.user, None);
    TcpStream::connect((mongo.host.as_str(), mongo.port))
        .await
        .expect("mongo tcp");
    let ok = docker_exec(
        &mongo.network_alias,
        &[
            "mongosh",
            "--quiet",
            "--eval",
            "db.adminCommand({ping: 1}).ok",
        ],
    );
    assert_eq!(ok, "1");
}

/// TEST-ONLY PKI generated per run: a CA and a server certificate for
/// `localhost` (the name `docker exec` clients use inside the container).
struct TestPki {
    ca_pem: String,
    cert_pem: String,
    key_pem: String,
}

fn test_pki() -> TestPki {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "nc-testkit test CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    TestPki {
        ca_pem: ca.pem(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

#[tokio::test]
async fn tls_fixtures_start_redis_and_mongo() {
    let pki = test_pki();
    let tls = || containers::TlsFixture {
        cert_pem: &pki.cert_pem,
        key_pem: &pki.key_pem,
        ca_pem: &pki.ca_pem,
    };

    let redis = containers::redis(containers::RedisOpts {
        password: Some("redis-pass"),
        tls: Some(tls()),
        debug_command: true,
        ..Default::default()
    })
    .await;
    assert!(redis.tls_port.is_some());
    assert_eq!(redis.password.as_deref(), Some("redis-pass"));
    // Plaintext still served next to TLS, and the password is enforced.
    assert!(
        redis_ping(&redis.host, redis.port)
            .await
            .starts_with("-NOAUTH")
    );
    // TLS with the supplied CA, AUTH, and the debug command switched on.
    let tls_cli = [
        "redis-cli",
        "--tls",
        "--cacert",
        "/nc-tls/ca.pem",
        "-h",
        "localhost",
        "-p",
        "6380",
        "--no-auth-warning",
        "-a",
        "redis-pass",
    ];
    let populate = [&tls_cli[..], &["DEBUG", "POPULATE", "3"]].concat();
    assert_eq!(docker_exec(&redis.network_alias, &populate), "OK");
    let dbsize = [&tls_cli[..], &["DBSIZE"]].concat();
    assert_eq!(docker_exec(&redis.network_alias, &dbsize), "3");

    let mongo = containers::mongo(containers::MongoOpts {
        root: Some(("root", "mongo-pass")),
        tls: Some(tls()),
        ..Default::default()
    })
    .await;
    assert_eq!(mongo.user.as_deref(), Some("root"));
    assert_eq!(mongo.password.as_deref(), Some("mongo-pass"));
    let ok = docker_exec(
        &mongo.network_alias,
        &[
            "mongosh",
            "--quiet",
            "--tls",
            "--tlsCAFile",
            "/nc-tls/ca.pem",
            "--host",
            "localhost",
            "-u",
            "root",
            "-p",
            "mongo-pass",
            "--authenticationDatabase",
            "admin",
            "--eval",
            "db.adminCommand({ping: 1}).ok",
        ],
    );
    assert_eq!(ok, "1");
}

#[tokio::test]
async fn mongo_repl_set_is_initiated() {
    let mongo = containers::mongo(containers::MongoOpts {
        repl_set: true,
        ..Default::default()
    })
    .await;
    let set = docker_exec(
        &mongo.network_alias,
        &["mongosh", "--quiet", "--eval", "db.hello().setName"],
    );
    assert_eq!(set, "rs");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn redis_cluster_reports_ok() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let cluster = containers::redis_cluster().await;
    assert_eq!(cluster.seeds.len(), 3);
    let (host, port) = &cluster.seeds[0];
    let mut stream = TcpStream::connect((host.as_str(), *port))
        .await
        .expect("cluster seed tcp");
    stream.write_all(b"CLUSTER INFO\r\n").await.expect("send");
    let mut buf = vec![0u8; 4096];
    let n = stream.read(&mut buf).await.expect("read");
    let info = String::from_utf8_lossy(&buf[..n]);
    assert!(info.contains("cluster_state:ok"), "{info}");
}
