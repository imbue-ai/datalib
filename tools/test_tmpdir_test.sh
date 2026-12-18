#!/usr/bin/env bash
# Fails unless this test runs with TMPDIR set to its TEST_TMPDIR, which
# `.bazelrc`'s `test --run_under=//tools:test_tmpdir` does for every test.
set -euo pipefail
if [[ "${TMPDIR:-}" != "$TEST_TMPDIR" ]]; then
  echo "TMPDIR is '${TMPDIR:-}', not TEST_TMPDIR '$TEST_TMPDIR'" >&2
  exit 1
fi
