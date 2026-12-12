#!/bin/sh
# Test-only. Host keys may be replaced (copied in) before start; fix perms for sshd StrictModes.
set -e
chown root:root /etc/ssh/ssh_host_ed25519_key /etc/ssh/ssh_host_ed25519_key.pub 2>/dev/null || true
chmod 600 /etc/ssh/ssh_host_ed25519_key
exec /usr/sbin/sshd -D -e
