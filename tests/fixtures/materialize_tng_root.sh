#!/usr/bin/env bash
# Lay down the TNG library (`lay_tng_root.sh`, which says what it holds)
# from the files in this binary's runfiles. What `bazelisk run
# //datalib:dev_tng`, the UI e2e suite and the tests that take a TNG root
# run.
#
# Usage: materialize_tng_root.sh <out-root>

set -euo pipefail

OUT_ROOT="${1:-}"
[[ -n "$OUT_ROOT" ]] || { echo "usage: $0 <out-root>" >&2; exit 2; }

lay="$(rlocation _main/tests/fixtures/lay_tng_root.sh)"
exec "$lay" "$OUT_ROOT" \
  "$(rlocation _main/datalib/backend/applets/datalib_applet)" \
  "$(rlocation _main/tests/fixtures/ingested/search_index.sqlite)" \
  "$(rlocation _main/tests/fixtures/ingested/inference_cache.sqlite)" \
  "$(rlocation _main/tests/fixtures/ingested/rendered.tar)" \
  "$(rlocation _main/tests/fixtures/ingested/time_series.tar)" \
  "$(rlocation _main/tests/fixtures/ingested/config_body.toml)" \
  "$(rlocation _main/tests/fixtures/ingested/library.tar)" \
  "$(rlocation _main/datalib/backend/etl/providers/file_inventory/tests/fixtures/file_inventory_tng/.file_inventory.toml)"
