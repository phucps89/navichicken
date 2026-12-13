//! Docker-backed servers for integration tests (feature `integration`).
//!
//! * [`mysql`] / [`postgres`] start a database container on the shared
//!   `nc-test-net` network.
//! * [`mysql`] honours `NC_TEST_MYSQL_URL` (e.g. `mysql://user:pass@127.0.0.1:3306`):
//!   no container is started; a uniquely named `nc_test_<random>` database is
//!   created on that server and dropped (only it) when the [`TestDb`] is
//!   cleaned up or dropped. The URL is read from the environment only. For
//!   that case `network_alias` is `host.docker.internal` (host as seen from
//!   inside Docker). On Linux CI the container path is used instead.
//! * [`mysql_container`] always starts a container (ignores `NC_TEST_MYSQL_URL`).
//! * [`mysql57_tls`] starts the `nc-test-mysql57-tls:latest` image: MySQL 5.7
//!   whose TLS works with rustls (build it with `scripts/build-test-images.sh`).
//! * [`postgres_tls`] starts a stock Postgres image with TLS switched on,
//!   serving a certificate the test supplies.
//! * [`sshd`] / [`sshd_with_host_key_b`] start the `nc-test-sshd:latest` image
//!   (build it with `scripts/build-test-images.sh`).

use std::any::Any;
use std::fmt;
use std::path::PathBuf;

use mysql_async::prelude::Queryable;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{GenericImage, ImageExt};
use testcontainers_modules::{mysql::Mysql, postgres::Postgres};

/// Shared Docker network, so that sshd can reach databases by alias.
pub const NETWORK: &str = "nc-test-net";
/// Env var holding an external MySQL server URL.
pub const EXTERNAL_MYSQL_ENV: &str = "NC_TEST_MYSQL_URL";

const SSHD_IMAGE: &str = "nc-test-sshd";
const SSHD_TAG: &str = "latest";
const MYSQL57_TLS_IMAGE: &str = "nc-test-mysql57-tls";
/// A host name in the `mysql57_tls` server certificate's SAN (besides
/// `localhost` and `127.0.0.1`). It is not resolvable on the Docker network;
/// tests use it as the *expected* name while dialling the container by its
/// unique `network_alias` (e.g. through an SSH tunnel).
pub const MYSQL57_TLS_SAN_HOST: &str = "mysql57-tls";
const CONTAINER_HOST_KEY: &str = "/etc/ssh/ssh_host_ed25519_key";

/// OpenSSH SHA256 fingerprint of `docker/sshd/host_key_a.pub` (from
/// `ssh-keygen -lf`). A unit test re-checks it against the file when
/// `ssh-keygen` is available.
pub const HOST_KEY_A_FINGERPRINT: &str = "SHA256:aGDPBX6Fe/7Ve/CfcV3gg9FWlrxiWBt0BRlHMmKvI4g";

type Guard = Box<dyn Any + Send>;

/// A database reachable from the test process.
pub struct TestDb {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    /// Host name other containers on `nc-test-net` (or Docker itself) can use.
    pub network_alias: String,
    _container: Option<Guard>,
    external: Option<mysql_async::Opts>,
}

impl fmt::Debug for TestDb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestDb")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("database", &self.database)
            .field("network_alias", &self.network_alias)
            .finish_non_exhaustive()
    }
}

impl TestDb {
    /// Drops the per-test database on an external server (no-op for containers,
    /// which vanish with the value). Called automatically on drop as well.
    pub async fn cleanup(mut self) {
        if let Some(opts) = self.external.take() {
            drop_database(&opts, &self.database).await;
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let Some(opts) = self.external.take() else {
            return;
        };
        let database = self.database.clone();
        // Run on a separate thread: Drop may happen inside a runtime.
        let handle = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(drop_database(&opts, &database));
            }
        });
        let _ = handle.join();
    }
}

/// `nc_test_` followed by 32 lowercase hex chars (a simple uuid).
fn is_test_db_name(name: &str) -> bool {
    name.strip_prefix("nc_test_").is_some_and(|rest| {
        rest.len() == 32 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

async fn drop_database(opts: &mysql_async::Opts, database: &str) {
    // Safety net: only ever drop databases this module created.
    if !is_test_db_name(database) {
        eprintln!("nc-testkit: refusing to drop non-test database `{database}`");
        return;
    }
    // The URL may name a database that does not exist; connect without one.
    let admin = mysql_async::OptsBuilder::from_opts(opts.clone()).db_name(None::<String>);
    let pool = mysql_async::Pool::new(admin);
    match pool.get_conn().await {
        Ok(mut conn) => {
            if let Err(e) = conn
                .query_drop(format!("DROP DATABASE IF EXISTS `{database}`"))
                .await
            {
                eprintln!("nc-testkit: failed to drop test database `{database}`: {e}");
            }
        }
        Err(e) => eprintln!("nc-testkit: cannot connect to drop test database `{database}`: {e}"),
    }
    let _ = pool.disconnect().await;
}

/// A running test sshd.
pub struct TestSshd {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub client_key_path: PathBuf,
    pub client_key_passphrase: String,
    pub host_key_fingerprint_a: String,
    /// Alias on `nc-test-net`, port 22.
    pub network_alias: String,
    _container: Guard,
}

impl fmt::Debug for TestSshd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestSshd")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

async fn ensure_network() {
    // Idempotent: failure usually means "already exists"; a real problem
    // surfaces when the container is started on the network.
    let _ = tokio::process::Command::new("docker")
        .args(["network", "create", NETWORK])
        .output()
        .await;
}

/// Host port mapped to `container_port`, retried briefly.
///
/// Right after `start()` returns, Docker's port bindings are occasionally not
/// inspectable yet (seen as `PortNotExposed` when many containers start in
/// parallel), so a single lookup is flaky. Poll for up to ~5 s before failing.
async fn host_port<I: testcontainers::Image>(
    container: &testcontainers::ContainerAsync<I>,
    container_port: u16,
) -> u16 {
    let mut last_err = None;
    for _ in 0..20 {
        match container.get_host_port_ipv4(container_port.tcp()).await {
            Ok(port) => return port,
            Err(e) => last_err = Some(e),
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("host port for container port {container_port}: {last_err:?}");
}

/// MySQL `version` (e.g. "8.0"), or the external server from `NC_TEST_MYSQL_URL`.
pub async fn mysql(version: &str) -> TestDb {
    if let Ok(url) = std::env::var(EXTERNAL_MYSQL_ENV) {
        return external_mysql(&url).await;
    }
    mysql_container(version).await
}

/// MySQL `version` in a container, even when `NC_TEST_MYSQL_URL` is set (for
/// tests that need the container itself, e.g. its auto-generated TLS files).
/// The container name equals `network_alias`, usable with `docker exec`.
pub async fn mysql_container(version: &str) -> TestDb {
    ensure_network().await;
    let alias = unique("nc-mysql");
    let password = "test-pass";
    let (container, host, port): (Guard, _, _) = if version.starts_with("5.") {
        // testcontainers' Mysql module waits for 8.x log lines; 5.7 prints
        // the final "port: 3306" banner after its temporary init server.
        let container = GenericImage::new("mysql", version)
            .with_exposed_port(3306.tcp())
            .with_wait_for(WaitFor::message_on_stderr(
                "port: 3306  MySQL Community Server",
            ))
            .with_env_var("MYSQL_DATABASE", "test")
            .with_env_var("MYSQL_ROOT_PASSWORD", password)
            .with_container_name(&alias)
            .with_network(NETWORK)
            .with_startup_timeout(std::time::Duration::from_secs(180))
            .start()
            .await
            .expect("start mysql container");
        let host = container.get_host().await.expect("mysql host").to_string();
        let port = host_port(&container, 3306).await;
        (Box::new(container), host, port)
    } else {
        let container = Mysql::default()
            .with_tag(version)
            .with_env_var("MYSQL_ROOT_PASSWORD", password)
            .with_container_name(&alias)
            .with_network(NETWORK)
            .start()
            .await
            .expect("start mysql container");
        let host = container.get_host().await.expect("mysql host").to_string();
        let port = host_port(&container, 3306).await;
        (Box::new(container), host, port)
    };
    TestDb {
        host,
        port,
        user: "root".into(),
        password: password.into(),
        database: "test".into(),
        network_alias: alias,
        _container: Some(container),
        external: None,
    }
}

fn mysql57_tls_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docker/mysql57-tls/certs")
}

/// CA certificate (PEM) that signed the `mysql57_tls` server certificate.
pub fn mysql57_tls_ca_pem() -> PathBuf {
    mysql57_tls_dir().join("ca.pem")
}

/// An unrelated CA (PEM), for "wrong trust anchor" tests against `mysql57_tls`.
pub fn mysql57_tls_other_ca_pem() -> PathBuf {
    mysql57_tls_dir().join("other-ca.pem")
}

/// MySQL 5.7 built against OpenSSL 1.1 (so rustls can negotiate TLS 1.2 ECDHE),
/// from the `nc-test-mysql57-tls:latest` image (`scripts/build-test-images.sh`).
/// Its certificate (CA: [`mysql57_tls_ca_pem`]) covers `localhost`, `127.0.0.1`
/// and [`MYSQL57_TLS_SAN_HOST`]. `network_alias` is the unique container name.
pub async fn mysql57_tls() -> TestDb {
    ensure_network().await;
    let name = unique("nc-mysql57-tls");
    let password = std::env::var("NC_TEST_MYSQL57_TLS_PASSWORD").unwrap_or_else(|_| "test".into());
    let container = GenericImage::new(MYSQL57_TLS_IMAGE, "latest")
        .with_exposed_port(3306.tcp())
        // Final-server banner (the temporary init server reports port 0).
        .with_wait_for(WaitFor::message_on_stderr("port: 3306  (Ubuntu)"))
        .with_env_var("MYSQL_ROOT_PASSWORD", &password)
        .with_env_var("MYSQL_DATABASE", "test")
        .with_container_name(&name)
        .with_network(NETWORK)
        .with_startup_timeout(std::time::Duration::from_secs(180))
        .start()
        .await
        .expect("start mysql57-tls container (did you run scripts/build-test-images.sh?)");
    let host = container.get_host().await.expect("mysql host").to_string();
    let port = host_port(&container, 3306).await;
    TestDb {
        host,
        port,
        user: "root".into(),
        password,
        database: "test".into(),
        network_alias: name,
        _container: Some(Box::new(container)),
        external: None,
    }
}

/// PostgreSQL `version` (e.g. "16").
pub async fn postgres(version: &str) -> TestDb {
    ensure_network().await;
    let alias = unique("nc-postgres");
    let container = Postgres::default()
        .with_tag(version)
        .with_container_name(&alias)
        .with_network(NETWORK)
        .start()
        .await
        .expect("start postgres container");
    let host = container.get_host().await.expect("pg host").to_string();
    let port = host_port(&container, 5432).await;
    TestDb {
        host,
        port,
        user: "postgres".into(),
        password: "postgres".into(),
        database: "postgres".into(),
        network_alias: alias,
        _container: Some(Box::new(container)),
        external: None,
    }
}

/// Init script for [`postgres_tls`]: runs once as the `postgres` user while
/// the image initialises the cluster, so the key can be given the owner and
/// mode the server insists on; the final server then starts with TLS on.
const PG_TLS_INIT: &str = r#"#!/bin/sh
set -e
cp /nc-tls/server.crt "$PGDATA/server.crt"
cp /nc-tls/server.key "$PGDATA/server.key"
chmod 600 "$PGDATA/server.key"
cat >> "$PGDATA/postgresql.conf" <<'CONF'
ssl = on
ssl_cert_file = 'server.crt'
ssl_key_file = 'server.key'
CONF
"#;

/// PostgreSQL `version` with TLS enabled, serving `cert_pem` (leaf first,
/// optionally followed by intermediates) with `key_pem`. Plaintext
/// connections are still accepted, so TLS modes can be compared on one server.
/// Tests generate the certificate themselves (e.g. with `rcgen`) to choose
/// the names it covers.
pub async fn postgres_tls(version: &str, cert_pem: &str, key_pem: &str) -> TestDb {
    ensure_network().await;
    let alias = unique("nc-postgres-tls");
    let container = Postgres::default()
        .with_copy_to("/nc-tls/server.crt", cert_pem.as_bytes().to_vec())
        .with_copy_to("/nc-tls/server.key", key_pem.as_bytes().to_vec())
        .with_copy_to(
            "/docker-entrypoint-initdb.d/10-nc-tls.sh",
            PG_TLS_INIT.as_bytes().to_vec(),
        )
        .with_tag(version)
        .with_container_name(&alias)
        .with_network(NETWORK)
        .start()
        .await
        .expect("start postgres tls container");
    let host = container.get_host().await.expect("pg host").to_string();
    let port = host_port(&container, 5432).await;
    TestDb {
        host,
        port,
        user: "postgres".into(),
        password: "postgres".into(),
        database: "postgres".into(),
        network_alias: alias,
        _container: Some(Box::new(container)),
        external: None,
    }
}

async fn external_mysql(url: &str) -> TestDb {
    let opts =
        mysql_async::Opts::from_url(url).expect("NC_TEST_MYSQL_URL is not a valid mysql url");
    let database = format!("nc_test_{}", uuid::Uuid::new_v4().simple());
    // Connect without selecting a database; the URL may name none.
    let admin = mysql_async::OptsBuilder::from_opts(opts.clone()).db_name(None::<String>);
    let pool = mysql_async::Pool::new(admin);
    let mut conn = pool.get_conn().await.expect("connect to external mysql");
    conn.query_drop(format!("CREATE DATABASE `{database}`"))
        .await
        .expect("create test database");
    drop(conn);
    let _ = pool.disconnect().await;
    TestDb {
        host: opts.ip_or_hostname().to_string(),
        port: opts.tcp_port(),
        user: opts.user().unwrap_or("root").to_string(),
        password: opts.pass().unwrap_or_default().to_string(),
        database,
        network_alias: "host.docker.internal".into(),
        _container: None,
        external: Some(opts),
    }
}

fn sshd_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docker/sshd")
}

/// sshd with host key A (the image default).
pub async fn sshd() -> TestSshd {
    start_sshd(None).await
}

/// Same image, but host key B is copied over host key A (to test "host key changed").
pub async fn sshd_with_host_key_b() -> TestSshd {
    start_sshd(Some(sshd_dir().join("host_key_b"))).await
}

async fn start_sshd(host_key: Option<PathBuf>) -> TestSshd {
    ensure_network().await;
    let alias = unique("nc-sshd");
    let mut image = GenericImage::new(SSHD_IMAGE, SSHD_TAG)
        .with_exposed_port(22.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server listening on"))
        .with_container_name(&alias)
        .with_network(NETWORK);
    if let Some(path) = host_key {
        image = image.with_copy_to(CONTAINER_HOST_KEY, path);
    }
    let container = image
        .start()
        .await
        .expect("start sshd container (did you run scripts/build-test-images.sh?)");
    let host = container.get_host().await.expect("sshd host").to_string();
    let port = host_port(&container, 22).await;
    TestSshd {
        host,
        port,
        user: "tester".into(),
        password: "tester-pass".into(),
        client_key_path: sshd_dir().join("client_key"),
        client_key_passphrase: "key-pass".into(),
        host_key_fingerprint_a: HOST_KEY_A_FINGERPRINT.into(),
        network_alias: alias,
        _container: Box::new(container),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_db_name_guard_is_strict() {
        let ok = format!("nc_test_{}", "0123456789abcdef".repeat(2));
        assert!(is_test_db_name(&ok));
        assert!(!is_test_db_name("nc_test_"));
        assert!(!is_test_db_name("nc_test_prod"));
        assert!(!is_test_db_name("mysql"));
        assert!(!is_test_db_name(&ok.to_uppercase()));
        assert!(!is_test_db_name(&format!("{ok}x")));
    }

    #[test]
    fn host_key_a_fingerprint_matches_pub_file() {
        let out = std::process::Command::new("ssh-keygen")
            .arg("-lf")
            .arg(sshd_dir().join("host_key_a.pub"))
            .output();
        let Ok(out) = out else { return }; // ssh-keygen not installed
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(HOST_KEY_A_FINGERPRINT), "{text}");
    }
}
