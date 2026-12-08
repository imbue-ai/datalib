#!/usr/bin/env bash
# Lay down the TNG library: a data root built from the bazel-built TNG
# fixture, synced and ready to sync again, from the files named on the
# command line.
#
# Single source of truth for the on-disk layout shared between:
#   * `materialize_tng_root.sh`, which finds the files in its runfiles, for
#     `bazelisk run //datalib:dev_tng`, the UI e2e suite and the tests that
#     take a TNG root;
#   * `//tests/fixtures:curated_tng`, a genrule, which names them by their
#     exec paths (the curated stores are made over this root).
#
# Produces, under <out-root>:
#   <stanza>/render_markdown/...       each source's render store (from rendered.tar).
#   <stanza>/ingest/...                its raw stores, the blob store its pages
#                                      link attachments in among them
#                                      (from library.tar).
#   inputs/<stanza>/...                the files a file-reading source reads
#                                      (from library.tar).
#   unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite  the plain SQLite grid index the
#                                      backend reads, with the search index's
#                                      tables (`:ingested_tng_search_index`).
#   unified_grid_and_search_index/search_index/inference_cache.sqlite  every chunk's
#                                      slot and every picture's, and the
#                                      vectors files beside it, each under
#                                      its model's name
#                                      (`:ingested_tng_pictures`).
#   unified_grid_and_search_index/models/     the embedding model, linked in from
#                                      bazel outputs.
#   <stanza>/render_time_series/...    each time-series source's store, and
#   unified_time_series_index/time_series_index/...  the index over them
#                                      (from time_series.tar).
#   config.toml                        { data_root }, every source, the
#                                      fan-ins, the embeds, and three
#                                      applets: `unified_grid_and_search_index`,
#                                      which serves the grid,
#                                      `unified_time_series_index`, which
#                                      serves the Time series card, and
#                                      `photos`, which draws the Photos
#                                      library's pictures.
#
# The root has no `system/`, so the loop has no record of having run
# anything: the first sync runs every step, and each finds what it
# reads already done. A source that reads files reads its copy under
# `inputs/`; every other source keeps what its raw store holds
# (`common.download = false`), because what it downloads from is a
# recording only the fixture build can replay.
#
# Usage: lay_tng_root.sh <out-root> <datalib_applet> <search_index.sqlite>
#          <inference_cache.sqlite, its vectors files beside it> <rendered.tar>
#          <time_series.tar> <config_body.toml> <library.tar>
#          <embedding model .gguf> <file_inventory_tng/.file_inventory.toml>
#
# Nothing about the host's home directory: the embedding model arrives
# as a bazel input.

set -euo pipefail

[[ $# -eq 10 ]] || { echo "usage: $0 <out-root> <datalib_applet> <search_index.sqlite> <inference_cache.sqlite> <rendered.tar> <time_series.tar> <config_body.toml> <library.tar> <model.gguf> <.file_inventory.toml>" >&2; exit 2; }
OUT_ROOT="$1"
APPLET_BIN="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
DB_FILE="$3"
VECTORS_FILE="$4"
RENDERED_TAR="$5"
TIME_SERIES_TAR="$6"
CONFIG_BODY="$7"
LIBRARY_TAR="$8"
EMBED_MODEL="$9"
FILE_INVENTORY_BREADCRUMB="${10}"
[[ -x "$APPLET_BIN" ]]    || { echo "ERROR: datalib_applet not found at $APPLET_BIN" >&2; exit 1; }
[[ -f "$DB_FILE" ]]       || { echo "ERROR: search_index.sqlite not found at $DB_FILE" >&2; exit 1; }
[[ -f "$VECTORS_FILE" ]]  || { echo "ERROR: inference_cache.sqlite not found at $VECTORS_FILE" >&2; exit 1; }
[[ -f "$RENDERED_TAR" ]]  || { echo "ERROR: rendered.tar not found at $RENDERED_TAR" >&2; exit 1; }
[[ -f "$TIME_SERIES_TAR" ]] || { echo "ERROR: time_series.tar not found at $TIME_SERIES_TAR" >&2; exit 1; }
[[ -f "$CONFIG_BODY" ]]   || { echo "ERROR: config_body.toml not found at $CONFIG_BODY" >&2; exit 1; }
[[ -f "$LIBRARY_TAR" ]]   || { echo "ERROR: library.tar not found at $LIBRARY_TAR" >&2; exit 1; }
[[ -s "$EMBED_MODEL" ]]   || { echo "ERROR: embedding model not found at $EMBED_MODEL" >&2; exit 1; }
[[ -f "$FILE_INVENTORY_BREADCRUMB" ]] || { echo "ERROR: file_inventory_tng fixture not found at $FILE_INVENTORY_BREADCRUMB" >&2; exit 1; }

mkdir -p "$OUT_ROOT"

# The archive is rooted at `root/` (tar_rendered.py); strip that one
# component so the per-stanza markdown trees land at
# `<root>/<stanza>/render_markdown/...`.
tar -xf "$RENDERED_TAR" -C "$OUT_ROOT" --strip-components=1
# The index names each source's store by its path under the root and the
# commit it read, so the stores land where they were written.
tar -xf "$TIME_SERIES_TAR" -C "$OUT_ROOT" --strip-components=1
tar -xf "$LIBRARY_TAR" -C "$OUT_ROOT" --strip-components=1

# Drop the grid index, with the search index's tables, into the
# `unified_grid_and_search_index` step's tree, and the vectors beside it, where the backend
# opens them.
mkdir -p "$OUT_ROOT/unified_grid_and_search_index/unified_grid_and_search_index" "$OUT_ROOT/unified_grid_and_search_index/search_index"
cp "$DB_FILE" "$OUT_ROOT/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
chmod u+w "$OUT_ROOT/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
cp "$VECTORS_FILE" "$OUT_ROOT/unified_grid_and_search_index/search_index/inference_cache.sqlite"
chmod u+w "$OUT_ROOT/unified_grid_and_search_index/search_index/inference_cache.sqlite"
# The cache finds each vectors file by its name, which names its model:
# the text's and the pictures'.
for f16 in "$(dirname "$VECTORS_FILE")"/vectors.*.f16; do
  cp "$f16" "$OUT_ROOT/unified_grid_and_search_index/search_index/$(basename "$f16")"
  chmod u+w "$OUT_ROOT/unified_grid_and_search_index/search_index/$(basename "$f16")"
done

# The grid is served by the `unified_grid_and_search_index` applet, so the config has to
# declare it or the app comes up with no search. An absolute command
# rather than a bare name: this root is materialized into a temp dir with
# no `binary_dir` and nothing installed on PATH.
#
# Single-quoted, because a `command` is split shell-style and the path
# may contain spaces — a checkout under, say, `~/Imbue Dropbox/` yields
# a runfiles path that unquoted splits into `/Users/you/Imbue` and dies
# with "Permission denied". `bazel test` happens to stage runfiles under
# a space-free cache dir, so this only bites the `bazelisk run
# //datalib:dev_tng` path, which resolves through the source tree.
#
# The rest is the library's config, from the pipeline that built the
# stores (`config_body.toml`), with the place its inputs now are written
# in for the placeholder it leaves.
body="$(cat "$CONFIG_BODY")"
{
  echo "data_root = \"$OUT_ROOT\""
  echo
  printf '%s\n' "${body//@INPUTS@/$OUT_ROOT/inputs}"
  cat <<EOF

[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "'$APPLET_BIN' unified_grid_and_search_index"
network = "any"

[[applets]]
group = "unified_time_series_index"
id = "unified_time_series_index"
command = "'$APPLET_BIN' unified_time_series_index"
network = "none"

[[applets]]
id = "photos"
command = "'$APPLET_BIN' photos"
network = "none"
EOF
} > "$OUT_ROOT/config.toml"

# The embedding model, where a search of this root looks for it
# (`datalib_embedding_models::models_dir_for`): every search by meaning embeds
# the query. A link to the model rather than a copy in every root, the
# same assumption the applet `command` above already makes.
MODELS_DIR="$OUT_ROOT/unified_grid_and_search_index/models"
mkdir -p "$MODELS_DIR"
ln -sfn "$(cd "$(dirname "$EMBED_MODEL")" && pwd)/$(basename "$EMBED_MODEL")" "$MODELS_DIR/$(basename "$EMBED_MODEL")"

# Drop the TNG-themed scan tree into the root as `file_inventory_scan/`. It's a plain
# directory the `file_inventory` (Unison-style) scanner can index; nothing renders it
# (file_inventory is extract-only), so it just sits in the root alongside the
# per-stanza markdown trees. Anchor off the checked-in `.file_inventory.toml`
# breadcrumb and copy its containing dir, dereferencing the runfiles' or the
# sandbox's symlinks (`cp -RL`) so the materialized tree is real files, like a user's directory.
cp -RL "$(dirname "$FILE_INVENTORY_BREADCRUMB")" "$OUT_ROOT/file_inventory_scan"

echo "$OUT_ROOT"
