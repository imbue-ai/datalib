#!/usr/bin/env bash
# Runs a test with TMPDIR set to its TEST_TMPDIR, so whatever a test makes
# with tempfile, mktemp or Node's tmpdir() goes where Bazel deletes it.
# `.bazelrc`'s `test --run_under` runs every test through this;
# docs/dev/testing.md §"A test's temporary files" says why.
set -euo pipefail
: "${TEST_TMPDIR:?TEST_TMPDIR is unset: this runs only under bazel test}"
export TMPDIR="$TEST_TMPDIR"
exec "$@"
