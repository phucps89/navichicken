#!/bin/sh
# Builds the test-only images used by nc-testkit integration tests.
set -eu
cd "$(dirname "$0")/.."
docker build -t nc-test-sshd:latest crates/nc-testkit/docker/sshd
