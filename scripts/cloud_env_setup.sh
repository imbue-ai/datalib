#!/usr/bin/env bash
# The setup script for a Claude Code cloud environment (claude.ai/code,
# the environment's settings, "Setup script"). Paste this file's text
# there. The environment runs it as root on Ubuntu 24.04 x86_64 before
# Claude starts, snapshots the VM, and reuses the snapshot until the
# pasted text changes, so an edit here reaches no environment until
# someone pastes it again.
#
# The base image already has gcc/clang, Python with uv, Node, git and gh.
# This adds what `.devcontainer/Dockerfile` adds that the base image
# lacks: bazelisk, verified against the same sha256 pins, and the
# packages a build script or test shells out to. Bazel brings its own
# Rust, Node and Python. Playwright's browsers are left out, so
# `//datalib/ui:e2e_test` will not run here.
set -euo pipefail

apt-get update
# perl, pkg-config, libssl-dev: native crates' build scripts (ring, onig_sys).
# lld: rustc on Linux opts into it. gdb: datalib-step's exit watchdog.
# rsync: scripts/stage_runtime.sh. sqlite3: the beeper extract runs the stock CLI.
apt-get install -y --no-install-recommends \
    gdb libssl-dev lld perl pkg-config rsync sqlite3 unzip zip

# Keep in step with `.devcontainer/Dockerfile`'s BAZELISK_* args.
BAZELISK_VERSION=1.31.0
BAZELISK_SHA256_AMD64=37c6c243a5a0d2cb6a16a74012c108c47ae9eb5c0455251881e66e7f393a4ce1
BAZELISK_SHA256_ARM64=202bd85dfd6b427187ffa0cf4892dbae7796ddd37a66f69c75519260492c4aaf
ARCH="$(dpkg --print-architecture)"
case "$ARCH" in
    amd64) SHA="$BAZELISK_SHA256_AMD64" ;;
    arm64) SHA="$BAZELISK_SHA256_ARM64" ;;
    *) echo "unknown arch: $ARCH" >&2; exit 1 ;;
esac
curl -fsSL -o /usr/local/bin/bazelisk \
    "https://github.com/bazelbuild/bazelisk/releases/download/v${BAZELISK_VERSION}/bazelisk-linux-${ARCH}"
echo "${SHA}  /usr/local/bin/bazelisk" | sha256sum -c -
chmod +x /usr/local/bin/bazelisk
ln -sf /usr/local/bin/bazelisk /usr/local/bin/bazel

# Download the bazel that `.bazelversion` names into bazelisk's cache, so
# the snapshot carries it. Best effort: the checkout may not be here yet.
if [[ -f .bazelversion ]]; then
    bazelisk version || true
fi
