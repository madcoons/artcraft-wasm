#!/usr/bin/env bash
# Points the package at upstream PhotoCraft <version> (e.g. 0.14.0): PHOTOCRAFT_VERSION becomes <version> and
# Cargo.toml's `version` its package version (package-version.sh). Prints that version.
# Cargo.lock is replaced with upstream's at that tag, so the build uses the dependency versions upstream
# built with; the committed lock is for the committed tag and can conflict with a newer release.
# Upstream's [patch.crates-io] is copied in too, since its lock pins the patched forks.
set -euo pipefail
cd "$(dirname "$0")"

version="$(./package-version.sh "$1")"
sed -i.bak "s|^version = \".*\"|version = \"$version\"|" Cargo.toml
rm Cargo.toml.bak
echo "$1" > PHOTOCRAFT_VERSION
./upstream.sh

# Cargo applies [patch] only from the root manifest, so upstream's forks (hayro, egui, ...) reach the build
# only if its [patch.crates-io] is copied here; any earlier copy is dropped first.
in_patch='/^\[/ { patch = ($0 == "[patch.crates-io]") }'
manifest="$(awk "$in_patch !patch" Cargo.toml)"
patch="$(awk "$in_patch patch" upstream/Cargo.toml)"
printf '%s\n' "$manifest" > Cargo.toml
if [ -n "$patch" ]; then printf '\n%s\n' "$patch" >> Cargo.toml; fi

cp upstream/Cargo.lock Cargo.lock
# Resolves now, keeping upstream's versions and dropping what this crate does not use.
cargo metadata --format-version 1 > /dev/null
echo "$version"
