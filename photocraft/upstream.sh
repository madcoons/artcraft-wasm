#!/usr/bin/env bash
# Puts upstream PhotoCraft's source, at the version in PHOTOCRAFT_VERSION and with upstream.patch applied, in upstream/,
# where Cargo.toml's path dependencies expect it. Does nothing when it's there already: the build cache relies
# on the files keeping their times.
set -euo pipefail
cd "$(dirname "$0")"

version="$(tr -d '[:space:]' < PHOTOCRAFT_VERSION)"
stamp="$version $(git hash-object upstream.patch)"
[ "$(cat upstream/.stamp 2>/dev/null || true)" = "$stamp" ] && exit

rm -rf upstream
git -c advice.detachedHead=false clone --quiet --depth 1 --branch "v$version" https://github.com/storytold/photocraft upstream
git -C upstream apply ../upstream.patch
echo "$stamp" > upstream/.stamp
