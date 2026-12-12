#!/usr/bin/env bash
# Downloads the Amazon RDS global CA bundle bundled with the app
# (src-tauri/resources/rds-ca-bundle.pem). Used when a connection enables
# "use RDS CA bundle". Re-run when AWS rotates its certificate authorities.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/src-tauri/resources/rds-ca-bundle.pem"
mkdir -p "$(dirname "$out")"
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
curl -fsSL https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem -o "$tmp"
if ! grep -q -- "-----BEGIN CERTIFICATE-----" "$tmp"; then
  echo "downloaded file is not a PEM certificate bundle" >&2
  exit 1
fi
mv "$tmp" "$out"
chmod 644 "$out"
trap - EXIT
echo "wrote $(grep -c -- '-----BEGIN CERTIFICATE-----' "$out") certificates to $out"
