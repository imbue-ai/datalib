#!/usr/bin/env bash
# Launch the Datalib dev UI pointed at the checked-in TNG fixtures.
#
# Materializes a one-shot data root in a tmpdir via the shared
# `//tests/fixtures:materialize_tng_root` script — the same script the
# UI e2e test runs, so this command and the test stay byte-identical in
# what they materialize. Both lay the embedding model out as a models
# folder of their own, beside the root, and this root adds the contacts
# and Annotations apps with Picard's curated stores
# (`//tests/fixtures/curated:tng`), so the app opens with some people
# linked and many still to link, and with his bookmarks, labels, stars
# and comments. The tmpdir, and every edit made in it, is removed on
# exit.
#
# Invoke via `bazelisk run //datalib:dev_tng`.

set -eo pipefail

f=bazel_tools/tools/bash/runfiles/runfiles.bash
# shellcheck disable=SC1090
source "${RUNFILES_DIR:-/dev/null}/$f" 2>/dev/null \
  || source "$(grep -sm1 "^$f " "${RUNFILES_MANIFEST_FILE:-/dev/null}" | cut -f 2- -d ' ')" 2>/dev/null \
  || source "$0.runfiles/$f" 2>/dev/null \
  || source "$0.runfiles/_main/$f" 2>/dev/null \
  || { echo>&2 "ERROR: cannot find bazel runfiles bootstrap"; exit 1; }
set -u

MATERIALIZE="$(rlocation _main/tests/fixtures/materialize_tng_root)"
SERVE_SH="$(rlocation _main/datalib/serve_dev.sh)"
APPLET_BIN="$(rlocation _main/datalib/backend/applets/datalib_applet)"
CURATED_TAR="$(rlocation _main/tests/fixtures/curated/datalib_curated.tar)"
EMBED_MODEL="$(rlocation "$DEV_TNG_EMBED_MODEL_RLOC")"
[[ -x "$MATERIALIZE" ]] || { echo "ERROR: materialize_tng_root not found at $MATERIALIZE" >&2; exit 1; }
[[ -x "$SERVE_SH" ]]    || { echo "ERROR: serve_dev.sh not found at $SERVE_SH" >&2; exit 1; }
[[ -x "$APPLET_BIN" ]]  || { echo "ERROR: datalib_applet not found at $APPLET_BIN" >&2; exit 1; }
[[ -f "$CURATED_TAR" ]] || { echo "ERROR: curated stores not found at $CURATED_TAR" >&2; exit 1; }
[[ -f "$EMBED_MODEL" ]] || { echo "ERROR: embedding model not found at $EMBED_MODEL" >&2; exit 1; }

WORK="$(mktemp -d -t datalib-tng.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT INT TERM
ROOT="$WORK/root"
echo "TNG data root: $ROOT" >&2

# The models folder the search applet loads the embedding model from,
# the model linked in at the `<repo>/<revision>/<file>` its runfiles path
# ends with, so nothing is downloaded.
export DATALIB_MODELS_DIR="$WORK/models"
EMBED_MODEL_AT="$DATALIB_MODELS_DIR/${DEV_TNG_EMBED_MODEL_RLOC#*/embedding_models/models/}"
mkdir -p "$(dirname "$EMBED_MODEL_AT")"
ln -s "$EMBED_MODEL" "$EMBED_MODEL_AT"

"$MATERIALIZE" "$ROOT" >/dev/null

# The curated stores, laid over the root as
# //datalib/backend/curated_overlay:tng_overlay_test lays them, which
# checks they fit it.
tar -xf "$CURATED_TAR" -C "$ROOT" --no-same-owner

# The contacts and Annotations apps, as the e2e suite's `contacts` project
# adds them.
cat >> "$ROOT/config.toml" <<EOF

[[applets]]
id = "datalib_contacts"
command = "'$APPLET_BIN' datalib_contacts"
network = "none"

[[applets]]
id = "datalib_annotations"
command = "'$APPLET_BIN' datalib_annotations"
network = "none"
EOF

# Use serve_dev.sh (backend-only) rather than dev.sh (backend + vite).
# The packaged `datalib_http_bin` embeds the Vite-built SPA via
# rust-embed, so a single binary serves both UI and `/api/*` — no
# separate Vite dev server needed. serve_dev.sh opens the browser after
# the health probe when run from a terminal.
exec "$SERVE_SH" "$ROOT"
