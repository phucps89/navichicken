#!/bin/sh
# Builds the test-only images used by nc-testkit integration tests.
set -eu
cd "$(dirname "$0")/.."
docker build -t nc-test-sshd:latest crates/nc-testkit/docker/sshd
docker build -t nc-test-mysql57-tls:latest crates/nc-testkit/docker/mysql57-tls
docker build -t nc-test-redis-cluster:latest crates/nc-testkit/docker/redis-cluster
