# mysql57-tls test image

MySQL 5.7 (Ubuntu 18.04 package, linked against OpenSSL 1.1.1) with TLS 1.2 ECDHE
enabled, so rustls can connect. The stock `mysql:5.7` image (OpenSSL 1.0.2, DHE only)
cannot be used with rustls; that limitation is covered by a separate test.

**Test-only keys.** `certs/` holds a throwaway CA, a server certificate
(SAN `localhost`, `mysql57-tls`, `127.0.0.1`; 100-year validity) and its key, plus an
unrelated `other-ca.pem` used as a wrong trust anchor. They protect nothing. The CA
private keys are deliberately not kept; regenerate everything with `gen-certs.sh`.

Build: `scripts/build-test-images.sh` (image `nc-test-mysql57-tls:latest`).
Root password comes from `MYSQL_ROOT_PASSWORD` (default `test`).
