#!/usr/bin/env bash
# Points the package at upstream PhotoCraft <version> (e.g. 0.14.0): both photocraft tags become v<version>
# and `version` becomes its package version (package-version.sh). Prints that version.
# Cargo.lock is replaced with upstream's at that tag, so the build uses the dependency versions upstream
# built with; the committed lock is for the committed tag and can conflict with a newer release.
set -euo pipefail
cd "$(dirname "$0")"

version="$(./package-version.sh "$1")"
sed -i.bak -e "s|tag = \"v[^\"]*\"|tag = \"v$1\"|" -e "s|^version = \".*\"|version = \"$version\"|" Cargo.toml
rm Cargo.toml.bak

if ! curl -fsSL "https://raw.githubusercontent.com/storytold/photocraft/v$1/Cargo.lock" -o Cargo.lock; then
  echo "No upstream Cargo.lock at v$1: resolving from scratch." >&2
  rm -f Cargo.lock
fi
# Resolves now, keeping upstream's versions and dropping what this crate does not use.
cargo metadata --format-version 1 > /dev/null
echo "$version"
