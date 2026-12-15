#!/usr/bin/env bash
# Cargo runner for macOS (wired in .cargo/config.toml). Cargo calls it as
#   macos-dev-sign.sh <binary> [args...]
# for `cargo run`, `cargo tauri dev` and `cargo test`.
#
# Why: the macOS Keychain ties "Always Allow" to the app's code signature. An
# unsigned dev build gets a new signature on every rebuild, so the Keychain asks
# for the login password again on each start. Signing the dev binary with the
# same self-signed certificate as releases (docs/INSTALL.md, "chứng chỉ ký bản
# macOS") keeps the signature stable: "Always Allow" is then asked only once.
#
# Only the app binary (`navichicken`) is signed; test binaries pass through.
# Without the certificate the binary runs unsigned, as before.
set -euo pipefail

bin="$1"
shift

IDENTITY="${NC_DEV_SIGNING_IDENTITY:-Navichicken Code Signing}"
# Same identifier as the bundled app (src-tauri/tauri.conf.json), so dev and
# release builds share one Keychain designated requirement.
IDENTIFIER="dev.navichicken.desktop"

if [[ "$(basename "$bin")" == "navichicken" ]]; then
  # `-p codesigning` without `-v`: a self-signed certificate is "not trusted"
  # by Apple and `-v` would hide it, but codesign can still sign with it.
  if grep -qF "\"$IDENTITY\"" < <(security find-identity -p codesigning 2>/dev/null); then
    current="$(codesign -dv --verbose=2 "$bin" 2>&1 | sed -n 's/^Authority=//p' | head -n 1 || true)"
    if [[ "$current" != "$IDENTITY" ]]; then
      codesign --force --sign "$IDENTITY" --identifier "$IDENTIFIER" "$bin" \
        || echo "macos-dev-sign: codesign failed; running unsigned" >&2
    fi
  else
    echo "macos-dev-sign: no \"$IDENTITY\" certificate; running unsigned (Keychain will ask on every rebuild). See docs/INSTALL.md." >&2
  fi
fi

exec "$bin" "$@"
