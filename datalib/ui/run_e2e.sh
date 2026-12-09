#!/usr/bin/env bash
# Run Playwright e2e tests against the bazel-built backend + fixture.
#
# Two modes, distinguished by `BUILD_WORKSPACE_DIRECTORY`:
#
#   * `bazel run //datalib/ui:e2e`  (BUILD_WORKSPACE_DIRECTORY set)
#       Interactive dev workflow. Uses the source-tree `datalib/ui/`
#       directly so spec edits round-trip without a rebuild. The
#       source-tree `node_modules` is installed from the same
#       pnpm-lock.yaml Bazel builds from, so both modes run one
#       Playwright and one set of browser builds.
#
#   * `bazel test //datalib/ui:e2e_test`  (no BUILD_WORKSPACE_DIRECTORY)
#       Hermetic-ish: Playwright runs from the runfiles tree, against
#       the bazel-linked `:node_modules` (rules_js / pnpm-lock.yaml).
#       Independent of host `pnpm install` state. Browser binaries
#       (chromium + webkit) still come from
#       `~/Library/Caches/ms-playwright` via env_inherit=HOME.
set -eo pipefail

# --- bazel runfiles bootstrap ---
f=bazel_tools/tools/bash/runfiles/runfiles.bash
# shellcheck disable=SC1090
source "${RUNFILES_DIR:-/dev/null}/$f" 2>/dev/null \
  || source "$(grep -sm1 "^$f " "${RUNFILES_MANIFEST_FILE:-/dev/null}" | cut -f 2- -d ' ')" 2>/dev/null \
  || source "$0.runfiles/$f" 2>/dev/null \
  || source "$0.runfiles/_main/$f" 2>/dev/null \
  || { echo>&2 "ERROR: cannot find bazel runfiles bootstrap"; exit 1; }
set -u

# Resolve a runfile or die saying which one.
#
# Every path this is called with is a `data` dep of BOTH e2e targets
# (`_E2E_DATA` in datalib/ui/BUILD.bazel), so a lookup that comes back
# empty means the dep is gone — not that the file is optional. Letting
# the variable stay empty is worse than useless: the binary silently
# never reaches PATH, and the real cause resurfaces much later as a
# spawn error inside a spec assertion.
#
# Prefer passing an `$(rlocationpath …)` from `_E2E_ENV` over a
# hand-written `_main/…` string: the label is checked at analysis time,
# so a renamed target is a build error rather than a miss here.
#
# `$2` is the test to apply, default `-e`: `-x` for a binary, `-f` for a
# file, `-d` for a directory.
#
# Always call it as a plain assignment — `VAR="$(need_runfile ...)"` —
# and export on the next line. `exit` here only leaves the command
# substitution's subshell, so the caller aborts on the assignment's
# status, and `export VAR="$(...)"` would report `export`'s status
# instead and sail past a miss with VAR empty.
need_runfile() {
  local rloc="$1"
  local flag="${2:--e}"
  local out=""
  out="$(rlocation "$rloc")" || out=""
  if [[ -z "$out" ]] || ! test "$flag" "$out"; then
    echo "ERROR: cannot locate '$rloc' in runfiles (wanted \`test $flag\`)" >&2
    echo "Did it drop out of _E2E_DATA in datalib/ui/BUILD.bazel?" >&2
    exit 1
  fi
  printf '%s\n' "$out"
}

# One scratch dir per run, holding this script's staging dirs and every
# data root playwright mints. It is kept after the run on purpose: a
# failed run's doltlite stores are the first thing you want to open, and
# a delete at exit could not be relied on anyway, because this script
# ends by `exec`ing playwright and an exec'd process runs no EXIT trap.
#
# What bounds it is the prune below, at startup rather than at exit —
# the same trick bazel plays with TEST_TMPDIR and pytest with tmp_path.
# Under `bazel test` the parent *is* TEST_TMPDIR, which bazel wipes on
# the target's next run, so only the `bazel run` case prunes here.
RUNS_KEPT=3
# A run dir can hold directories without u+w — `rsync -a` below carries
# bazel's output modes into `stage/dist/` — and `rm -rf` cannot empty those.
remove_tree() { chmod -R u+w "$1" 2>/dev/null; rm -rf "$1"; }
SCRATCH_PARENT="${TEST_TMPDIR:-${TMPDIR:-/tmp}}"
# `date -u`: the prune below sorts on this name, and a local clock runs
# backwards for an hour at a DST fall-back.
DATALIB_TEST_E2E_RUN_DIR="$(mktemp -d "$SCRATCH_PARENT/datalib-e2e-run.$(date -u +%Y%m%dT%H%M%SZ).XXXXXX")"
export DATALIB_TEST_E2E_RUN_DIR
if [[ -z "${TEST_TMPDIR:-}" && -z "${DATALIB_TEST_E2E_KEEP_ROOTS:-}" ]]; then
  # The names carry a timestamp, so a plain sort is oldest-first. The
  # prune is housekeeping: a dir it cannot remove (another worktree's
  # run still writing into it, say) is worth a warning, not the run.
  drop=$(( $(ls -d "$SCRATCH_PARENT"/datalib-e2e-run.* 2>/dev/null | wc -l) - RUNS_KEPT ))
  ls -d "$SCRATCH_PARENT"/datalib-e2e-run.* 2>/dev/null | sort | while IFS= read -r stale; do
    (( drop-- > 0 )) || break
    remove_tree "$stale" || echo "WARNING: could not prune $stale; carrying on" >&2
  done
fi

# Fires on the early-exit paths only, for the `exec` reason above. Those
# are setup failures, with nothing in the run dir worth keeping.
cleanup() { remove_tree "$DATALIB_TEST_E2E_RUN_DIR"; return 0; }
trap cleanup EXIT

# Which browser engines to provision. Both by default: the suite has a
# `webkit` project so the AG-Grid specs also run in the engine the Tauri
# desktop app uses (WKWebView).
#
# Overridable, but nothing overrides it today: `.devcontainer/Dockerfile`
# bakes BOTH engines with `--with-deps`, so the Linux image can launch
# either one. (It used to bake Chromium only, which is what this knob was
# added for — WebKit arrived in d5be7eb8.) Kept for an environment that
# can genuinely only run one engine, where `install webkit` would
# otherwise fetch ~100 MB of browser that cannot start.
E2E_BROWSERS="${E2E_BROWSERS:-chromium webkit}"

WORKSPACE="${BUILD_WORKSPACE_DIRECTORY:-}"

if [[ -n "$WORKSPACE" ]]; then
  # ─── `bazel run` mode ────────────────────────────────────────────────
  UI_DIR="$WORKSPACE/datalib/ui"
  [[ -d "$UI_DIR" ]] || { echo "ERROR: UI dir not found: $UI_DIR" >&2; exit 1; }

  # pnpm is pinned in datalib/ui/package.json's `packageManager` field
  # and provisioned on demand via corepack (ships with Node 16.9+). See
  # scripts/ensure_pnpm.sh for the bootstrap logic. UI_DIR is
  # `<workspace>/datalib/ui`, so `../../scripts/` is the workspace
  # scripts dir.
  # shellcheck source=../../scripts/ensure_pnpm.sh
  source "$UI_DIR/../../scripts/ensure_pnpm.sh"

  # Every time, not just when node_modules is missing. Playwright picks
  # its browser build from the installed @playwright/test, so a tree
  # left behind by an older lockfile silently runs a DIFFERENT browser
  # than `bazel test` and CI do — 1.59.1 pins webkit-2272 where 1.62.1
  # pins webkit-2336. That divergence is invisible and it is exactly
  # the kind that makes a spec "flaky in `bazel run` only".
  # `--frozen-lockfile` so a package.json edit that has not been
  # re-locked fails here rather than putting the two modes back out of
  # step.
  (cd "$UI_DIR" && pnpm install --frozen-lockfile)
  # shellcheck disable=SC2086  # E2E_BROWSERS is a deliberate word list
  (cd "$UI_DIR" && pnpm exec playwright install $E2E_BROWSERS >/dev/null)
  PLAYWRIGHT_CMD=(pnpm exec playwright test)
else
  # ─── `bazel test` mode ───────────────────────────────────────────────
  # The runfile entry for our own package.json is the canonical anchor.
  # Resolving its parent directory in the runfiles tree gives us a
  # spot where node_modules (from :node_modules), playwright.config.ts,
  # tsconfig.json, and tests/e2e/ all sit side-by-side — exactly what
  # Playwright expects under `cwd`.
  PKG_RUNFILE="$(need_runfile _main/datalib/ui/package.json)"
  UI_DIR="$(dirname "$PKG_RUNFILE")"
  if [[ ! -d "$UI_DIR/node_modules" ]]; then
    echo "ERROR: bazel-linked node_modules not present at $UI_DIR/node_modules" >&2
    echo "Did :node_modules drop out of e2e_test's data?" >&2
    exit 1
  fi

  # The runfile dir contains symlinks back to source-tree files for
  # package.json / playwright.config.ts / tests/, plus a bazel-managed
  # `node_modules`. rules_js doesn't materialize the pnpm-style
  # `node_modules/.bin/` shims — packages live at their canonical
  # `node_modules/<scope>/<name>/` path. Invoke the playwright cli
  # JavaScript directly via `node`.
  PLAYWRIGHT_CLI="$UI_DIR/node_modules/@playwright/test/cli.js"
  if [[ ! -f "$PLAYWRIGHT_CLI" ]]; then
    echo "ERROR: playwright cli not found at $PLAYWRIGHT_CLI" >&2
    exit 1
  fi

  # Playwright's spec-file walker skips symlinks (Node's `fs.readdir`
  # with `withFileTypes:true` reports a symlink-to-file as
  # `!isFile()`, so the walker excludes it — "Error: No tests found"
  # even though the targets resolve fine for `node` itself). The
  # runfiles tree has the specs and configs as symlinks back to
  # bazel-out / source, so we rehome the test inputs into a tempdir
  # as real files (rsync -L resolves symlinks during the copy).
  STAGE_DIR="$DATALIB_TEST_E2E_RUN_DIR/stage"
  mkdir -p "$STAGE_DIR"
  rsync -aL \
    --exclude node_modules \
    --exclude e2e_test \
    --exclude run_e2e.sh \
    --exclude test-results \
    "$UI_DIR/" "$STAGE_DIR/"
  # node_modules has to stay where rules_js put it (its packages
  # reference each other by relative path across `node_modules`),
  # so we link it in rather than copy.
  ln -s "$UI_DIR/node_modules" "$STAGE_DIR/node_modules"
  UI_DIR="$STAGE_DIR"
  PLAYWRIGHT_CLI="$STAGE_DIR/node_modules/@playwright/test/cli.js"

  # Browser binaries are not a bazel input — they come from the host's
  # ~/Library/Caches/ms-playwright via env_inherit=HOME (see the
  # hermeticity note in BUILD.bazel). Ask playwright to fetch anything
  # missing rather than failing deep inside a spec with
  # "Executable doesn't exist". It is a no-op once the revisions the
  # pinned playwright wants are cached, which is why the target carries
  # `requires-network`. `webkit` is the one the desktop app's WKWebView
  # matches; `chromium` covers the rest of the suite. `E2E_BROWSERS`
  # narrows it — see the note where it is defined.
  # shellcheck disable=SC2086  # E2E_BROWSERS is a deliberate word list
  node "$PLAYWRIGHT_CLI" install $E2E_BROWSERS >/dev/null
  PLAYWRIGHT_CMD=(node "$PLAYWRIGHT_CLI" test)
fi

# Resolve the bazel-built backend binary from runfiles and export it for
# playwright.config.ts. Without this, playwright falls back to the
# source-workspace `bazel-bin/...` convenience symlink, which is not a
# declared input of this test and can race with concurrent bazel actions
# under `bazel test //...`.
BACKEND_BIN_RUNFILE="$(need_runfile "${DATALIB_TEST_E2E_HTTP_BIN_RLOC:-}" -x)"
export DATALIB_HTTP_BIN="$BACKEND_BIN_RUNFILE"

# Resolve the shared TNG materializer so playwright.config.ts can spawn
# it directly (same script as `bazelisk run //datalib:dev_tng`).
MATERIALIZE_RUNFILE="$(need_runfile "${DATALIB_TEST_E2E_MATERIALIZE_RLOC:-}" -x)"
export DATALIB_TEST_E2E_MATERIALIZE_TNG_ROOT="$MATERIALIZE_RUNFILE"

# The models folder every backend's search by meaning loads the embedding
# model from: the model linked in at the `<repo>/<revision>/<file>` its
# runfiles path ends with. Writable, because verifying the model writes a
# stamp beside it.
EMBED_MODEL_RUNFILE="$(need_runfile "${DATALIB_TEST_E2E_EMBED_MODEL_RLOC:-}" -f)"
export DATALIB_MODELS_DIR="$DATALIB_TEST_E2E_RUN_DIR/models"
EMBED_MODEL_AT="$DATALIB_MODELS_DIR/${DATALIB_TEST_E2E_EMBED_MODEL_RLOC#*/embedding_models/models/}"
mkdir -p "$(dirname "$EMBED_MODEL_AT")"
ln -s "$EMBED_MODEL_RUNFILE" "$EMBED_MODEL_AT"

# Resolve the step host so the sync spec can name it as a step's
# `command:`. The fixture data root is a temp dir with nothing on PATH,
# so an absolute path is the only way a step can be spawned there —
# same reason the materializer writes the applet's path absolutely.
STEP_BIN_RUNFILE="$(need_runfile "${DATALIB_TEST_E2E_STEP_BIN_RLOC:-}" -x)"
PIPELINE_BIN_RUNFILE="$(need_runfile "${DATALIB_TEST_E2E_PIPELINE_BIN_RLOC:-}" -x)"
export DATALIB_TEST_E2E_DATALIB_STEP="$STEP_BIN_RUNFILE"

# A directory holding every shipped binary under its **public
# dash-separated name** — the layout `scripts/install.sh` produces on a
# user's machine, and the one `//datalib/backend:bin` builds.
#
# Every root's steps name `command = "datalib-step"` bare, as the wizard
# and the starter config write them, and each backend's first launch
# spawns every step to migrate. So every backend is told this directory:
# the onboarding one on its PATH, the rest as `DATALIB_BINARY_DIR`
# (playwright.config.ts). Symlinks rather than a copy_to_directory dep:
# bazel names each output after its target (`datalib_step`,
# `datalib_applet`), and the rename is the whole point.
BIN_STAGE="$DATALIB_TEST_E2E_RUN_DIR/bin"
mkdir -p "$BIN_STAGE"
APPLET_BIN_RUNFILE="$(need_runfile "${DATALIB_TEST_E2E_APPLET_BIN_RLOC:-}" -x)"
# The streaming spec's root is written by playwright.config.ts rather
# than materialized, and its config names the applet by absolute path
# the way materialize_tng_root.sh does.
export DATALIB_TEST_E2E_DATALIB_APPLET="$APPLET_BIN_RUNFILE"
for pair in \
  "datalib-step:$STEP_BIN_RUNFILE" \
  "datalib-pipeline:$PIPELINE_BIN_RUNFILE" \
  "datalib-applet:$APPLET_BIN_RUNFILE"; do
  ln -sfn "${pair#*:}" "$BIN_STAGE/${pair%%:*}"
done
export DATALIB_TEST_E2E_BIN_DIR="$BIN_STAGE"

# The local PDF corpus the sync spec scans. Anchor off one file and
# hand over its directory, the way materialize_tng_root.sh anchors the
# file_inventory tree off its breadcrumb.
PDF_ANCHOR="$(need_runfile _main/datalib/backend/etl/providers/pdf/tests/fixtures/pdf_tng/captains_log.pdf -f)"
export DATALIB_TEST_E2E_PDF_FIXTURE_DIR="$(dirname "$PDF_ANCHOR")"

# Signal, for the onboarding spec's second source. Unlike the PDF
# corpus there is nothing to point at directly: a Signal backup is an
# encrypted blob, so it is *generated* from a checked-in JSON spec.
# Hand playwright.config.ts both halves and let it expand them once per
# config load, next to where it seeds the PDF scan directory.
SIGNAL_FIXTURE_BIN="$(need_runfile _main/datalib/backend/signal-backup/signal_make_fixture -x)"
export DATALIB_TEST_E2E_SIGNAL_MAKE_FIXTURE="$SIGNAL_FIXTURE_BIN"
SIGNAL_SPEC="$(need_runfile _main/datalib/backend/etl/providers/signal/tests/fixtures/signal_tng/tng.json -f)"
export DATALIB_TEST_E2E_SIGNAL_SPEC="$SIGNAL_SPEC"

# The TNG mailbox, whose Quark email the document-sandbox spec writes into
# the app raw, with each guard in front of the frame turned off in turn.
EMAIL_MBOX="$(need_runfile _main/datalib/backend/etl/providers/email/tests/fixtures/mbox/star_trek.mbox -f)"
export DATALIB_TEST_E2E_EMAIL_MBOX="$EMAIL_MBOX"

# Playback tapes for the streaming spec: one directory of replayable
# responses per source, written by the same `datalib-step synthesize`
# the fixture pipeline runs (`tests/fixtures/run_sync_pipeline.py`).
# Anchored off one file in each checked-in fixture, like the PDF corpus.
# The spec's backend gets `DATALIB_HTTP_PLAYBACK` pointed here, so every
# step it spawns replays instead of fetching.
PLAYBACK_STAGE="$DATALIB_TEST_E2E_RUN_DIR/playback"
mkdir -p "$PLAYBACK_STAGE"
for pair in \
  "chatgpt:_main/datalib/backend/etl/providers/chatgpt/tests/fixtures/chatgpt_api/conversations.json" \
  "claude:_main/datalib/backend/etl/providers/claude/tests/fixtures/claude_export/conversations.json"; do
  type="${pair%%:*}"
  anchor="$(need_runfile "${pair#*:}" -f)"
  printf '{"fixture_path": "%s"}' "$(dirname "$anchor")" > "$PLAYBACK_STAGE/synthesize-$type.params.json"
  "$STEP_BIN_RUNFILE" synthesize "$type" \
    --name "$type" \
    --params-file "$PLAYBACK_STAGE/synthesize-$type.params.json" \
    --out "$PLAYBACK_STAGE" > "$PLAYBACK_STAGE/synthesize-$type.log" 2>&1 \
    || { echo "ERROR: datalib-step synthesize $type failed; see $PLAYBACK_STAGE/synthesize-$type.log" >&2; exit 1; }
done
export DATALIB_TEST_E2E_PLAYBACK_DIR="$PLAYBACK_STAGE"

# The specs' syncs scan roots under this run dir, gone by the next run;
# in the host's fingerprint cache every path would stay as a dead row.
export DATALIB_CACHE_DIR="$DATALIB_TEST_E2E_RUN_DIR/fingerprint_cache"

cd "$UI_DIR"
exec "${PLAYWRIGHT_CMD[@]}" "$@"
