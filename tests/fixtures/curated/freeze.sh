#!/usr/bin/env bash
# Freeze the curated stores this build's routes make as the set a release
# leaves: unpack `//tests/fixtures/curated:tng` into
# tests/fixtures/curated/shapes/<version>/, where
# //datalib/backend/curated_overlay:tng_overlay_test upgrades every set
# (datalib/backend/curated_overlay/README.md §"At a release").
#
# Usage: bazelisk run //tests/fixtures/curated:freeze -- <X.Y.Z>

set -euo pipefail

f=bazel_tools/tools/bash/runfiles/runfiles.bash
# shellcheck disable=SC1090
source "${RUNFILES_DIR:-/dev/null}/$f" 2>/dev/null \
  || source "$(grep -sm1 "^$f " "${RUNFILES_MANIFEST_FILE:-/dev/null}" | cut -f 2- -d ' ')" 2>/dev/null \
  || source "$0.runfiles/$f" 2>/dev/null \
  || source "$0.runfiles/_main/$f" 2>/dev/null \
  || { echo>&2 "ERROR: cannot find bazel runfiles bootstrap"; exit 1; }

version="${1:?usage: bazelisk run //tests/fixtures/curated:freeze -- <X.Y.Z>}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "ERROR: $version is not X.Y.Z" >&2; exit 2; }
[[ -n "${BUILD_WORKSPACE_DIRECTORY:-}" ]] || { echo "ERROR: run this with bazelisk run" >&2; exit 2; }

tar_file="$(rlocation _main/tests/fixtures/curated/datalib_curated.tar)"
dest="$BUILD_WORKSPACE_DIRECTORY/tests/fixtures/curated/shapes/$version"
[[ ! -e "$dest" ]] || { echo "ERROR: $dest is already there" >&2; exit 1; }
mkdir -p "$dest"
tar -xf "$tar_file" -C "$dest" --no-same-owner
echo "froze the curated stores into $dest:"
find "$dest" -type f | sort
