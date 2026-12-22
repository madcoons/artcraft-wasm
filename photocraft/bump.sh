#!/usr/bin/env bash
# Points the package at upstream PhotoCraft <version> (e.g. 0.14.0): every photocraft tag becomes v<version>
# and `version` becomes its package version (package-version.sh). Prints that version.
# Cargo.lock is replaced with upstream's at that tag, so the build uses the dependency versions upstream
# built with; the committed lock is for the committed tag and can conflict with a newer release.
# Upstream's [patch.crates-io] is copied in too, since its lock pins the patched forks.
set -euo pipefail
cd "$(dirname "$0")"

version="$(./package-version.sh "$1")"
sed -i.bak -e "s|tag = \"v[^\"]*\"|tag = \"v$1\"|" -e "s|^version = \".*\"|version = \"$version\"|" Cargo.toml
rm Cargo.toml.bak

# Cargo applies [patch] only from the root manifest, so upstream's forks (hayro, egui, ...) reach the build
# only if its [patch.crates-io] is copied here; any earlier copy is dropped first.
upstream_manifest="$(curl -fsSL "https://raw.githubusercontent.com/storytold/photocraft/v$1/Cargo.toml")"
in_patch='/^\[/ { patch = ($0 == "[patch.crates-io]") }'
manifest="$(awk "$in_patch !patch" Cargo.toml)"
patch="$(printf '%s\n' "$upstream_manifest" | awk "$in_patch patch")"
printf '%s\n' "$manifest" > Cargo.toml
if [ -n "$patch" ]; then printf '\n%s\n' "$patch" >> Cargo.toml; fi

curl -fsSL "https://raw.githubusercontent.com/storytold/photocraft/v$1/Cargo.lock" -o Cargo.lock
# Resolves now, keeping upstream's versions and dropping what this crate does not use.
cargo metadata --format-version 1 > /dev/null
echo "$version"
