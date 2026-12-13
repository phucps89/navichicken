# nc-test-sshd (test-only)

Image used by `nc-testkit` integration tests (`containers::sshd()`).

All keys here are **test-only, deliberately committed, and insecure**:

- `host_key_a` / `host_key_a.pub`: default server host key (ed25519). Its
  fingerprint is a const in `src/containers.rs` and a test checks it matches `ssh-keygen -lf`.
- `host_key_b` / `host_key_b.pub`: alternate host key, to test "host key changed".
- `client_key` / `client_key.pub`: client key, passphrase `key-pass`.
- Login: user `tester`, password `tester-pass`.

Build with `scripts/build-test-images.sh`.
