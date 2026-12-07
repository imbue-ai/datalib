#!/usr/bin/env bash
# Lay down the TNG library (`lay_tng_root.sh`, which says what it holds)
# from the files in this binary's runfiles. What `bazelisk run
# //datalib:dev_tng`, the UI e2e suite and the tests that take a TNG root
# run.
#
# Usage: materialize_tng_root.sh <out-root>

set -eo pipefail

f=bazel_tools/tools/bash/runfiles/runfiles.bash
# shellcheck disable=SC1090
source "${RUNFILES_DIR:-/dev/null}/$f" 2>/dev/null \
  || source "$(grep -sm1 "^$f " "${RUNFILES_MANIFEST_FILE:-/dev/null}" | cut -f 2- -d ' ')" 2>/dev/null \
  || source "$0.runfiles/$f" 2>/dev/null \
  || source "$0.runfiles/_main/$f" 2>/dev/null \
  || { echo>&2 "ERROR: cannot find bazel runfiles bootstrap"; exit 1; }
set -u

OUT_ROOT="${1:-}"
[[ -n "$OUT_ROOT" ]] || { echo "usage: $0 <out-root>" >&2; exit 2; }

lay="$(rlocation _main/tests/fixtures/lay_tng_root.sh)"
exec "$lay" "$OUT_ROOT" \
  "$(rlocation _main/datalib/backend/applets/datalib_applet)" \
  "$(rlocation _main/tests/fixtures/ingested/search_index.sqlite)" \
  "$(rlocation _main/tests/fixtures/ingested/inference_cache.sqlite)" \
  "$(rlocation _main/tests/fixtures/ingested/vectors.embeddinggemma-300M-Q8_0.7a3d42ec.1.f16)" \
  "$(rlocation _main/tests/fixtures/ingested/rendered.tar)" \
  "$(rlocation _main/tests/fixtures/ingested/time_series.tar)" \
  "$(rlocation _main/tests/fixtures/ingested/config_body.toml)" \
  "$(rlocation _main/tests/fixtures/ingested/library.tar)" \
  "$(rlocation _main/third-party/embedding_models/hf_ggml-org_embeddinggemma-300M-Q8_0.gguf)" \
  "$(rlocation _main/datalib/backend/etl/providers/file_inventory/tests/fixtures/file_inventory_tng/.file_inventory.toml)"
