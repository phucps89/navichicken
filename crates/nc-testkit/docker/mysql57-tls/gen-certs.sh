#!/bin/bash
# TEST-ONLY. Generates a CA + server cert (SAN: localhost, mysql57-tls, 127.0.0.1) into ./certs
set -e
cd "$(dirname "$0")"
mkdir -p certs && cd certs
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca-key.pem -out ca.pem -days 36500 \
  -subj "/CN=Test MySQL CA" -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
openssl req -newkey rsa:2048 -nodes -keyout server-key.pem -out server.csr -subj "/CN=mysql57-tls"
cat > ext.cnf <<'E'
subjectAltName=DNS:localhost,DNS:mysql57-tls,IP:127.0.0.1
basicConstraints=CA:FALSE
keyUsage=digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
E
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca-key.pem -CAcreateserial -out server-cert.pem -days 36500 -extfile ext.cnf
# A second, unrelated CA: tests use it as a wrong trust anchor (public part only).
openssl req -x509 -newkey rsa:2048 -nodes -keyout other-ca-key.pem -out other-ca.pem -days 36500 \
  -subj "/CN=Other Test CA" -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
# MySQL 5.7 wants a traditional "BEGIN RSA PRIVATE KEY" key
openssl rsa -in server-key.pem -traditional -out server-key.rsa.pem
mv server-key.rsa.pem server-key.pem
# Private CA keys and scratch files are not kept.
rm -f ca-key.pem other-ca-key.pem ca.srl ext.cnf server.csr
