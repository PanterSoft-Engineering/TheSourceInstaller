#!/usr/bin/env bash
# Writes THIRD-PARTY-NOTICES.txt: the licenses of the Rust libraries in the tsi binary.
# CI runs it for every change and publishes the file next to the release binaries;
# a library with a license that about.toml does not list stops it.
# Needs `cargo install cargo-about`.
set -euo pipefail
cd "$(dirname "$0")/.."
out=THIRD-PARTY-NOTICES.txt
{
  echo "Libraries in TSI and their licenses. Written by scripts/notices.sh."
  echo
  cargo about generate --fail scripts/notices.hbs | sed 's/[[:space:]]*$//'
} > "$out.new"
mv "$out.new" "$out"
