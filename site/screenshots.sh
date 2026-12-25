#!/usr/bin/env bash
# Retakes the landing page's pictures of the app (README.md): unzips the
# Pride and Prejudice sample library into a temporary folder, serves it,
# takes every picture with screenshots.cjs and writes each as a webp over
# site/images/. Invoked via `bazelisk run //site:screenshots`.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }

[[ -n "${BUILD_WORKSPACE_DIRECTORY:-}" ]] || die "run this with \`bazelisk run //site:screenshots\`"
command -v node >/dev/null || die "screenshots.cjs needs \`node\` on PATH"
command -v cwebp >/dev/null || die "the pictures are converted with \`cwebp\`: brew install webp"

runfile() {
  local found
  found="$(rlocation "$1")" || found=""
  [[ -n "$found" && -e "$found" ]] || die "cannot find $1 in the runfiles"
  printf '%s\n' "$found"
}
LIBRARY="$(runfile "$SHOTS_LIBRARY_RLOC")"
BIN_DIR="$(runfile "$SHOTS_BIN_RLOC")"
EMBED_MODEL="$(runfile "$SHOTS_EMBED_MODEL_RLOC")"
PLAYWRIGHT=""
for rloc in $SHOTS_PLAYWRIGHT_RLOCS; do
  [[ "$rloc" == */node_modules/@playwright/test ]] && PLAYWRIGHT="$(runfile "$rloc")"
done
[[ -n "$PLAYWRIGHT" ]] || die "no @playwright/test among $SHOTS_PLAYWRIGHT_RLOCS"
SCRIPT="$(runfile "$SHOTS_SCRIPT_RLOC")"
IMAGES="$BUILD_WORKSPACE_DIRECTORY/site/images"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/datalib-site-shots.XXXXXX")"
SERVER_PID=""
cleanup() {
  if [[ -n "$SERVER_PID" ]]; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  chmod -R u+w "$WORK" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT INT TERM

unzip -q "$LIBRARY" -d "$WORK/library"
ROOT="$(echo "$WORK"/library/*.datalib)"
[[ -d "$ROOT" ]] || die "the library zip holds no *.datalib folder"

# A search by meaning embeds what was typed: the model, laid out as the
# models folder the search applet loads it from, as dev_tng.sh does.
export DATALIB_MODELS_DIR="$WORK/models"
export DATALIB_MODELS_NO_FETCH=1
MODEL_AT="$DATALIB_MODELS_DIR/${SHOTS_EMBED_MODEL_RLOC#*/embedding_models/models/}"
mkdir -p "$(dirname "$MODEL_AT")"
ln -s "$EMBED_MODEL" "$MODEL_AT"

export DATALIB_BINARY_DIR="$BIN_DIR"
DATALIB_BIND="127.0.0.1:$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
DATALIB_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(16))')"
export DATALIB_BIND DATALIB_TOKEN
BASE="http://$DATALIB_BIND"

echo "serving the library on $BASE (log: $WORK/server.log)"
"$BIN_DIR/datalib-http" "$ROOT" --no-open >"$WORK/server.log" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 150); do
  curl -sf "$BASE/api/health?token=$DATALIB_TOKEN" >/dev/null && break
  kill -0 "$SERVER_PID" 2>/dev/null || { cat "$WORK/server.log" >&2; die "the server exited"; }
  sleep 0.2
done
curl -sf "$BASE/api/health?token=$DATALIB_TOKEN" >/dev/null || die "the server did not answer in 30s"

# The map's picture draws OpenStreetMap under its cells, which starts off.
curl -sf -X PUT -H "x-datalib-token: $DATALIB_TOKEN" -H "content-type: application/json" \
  -d '{"on":true}' "$BASE/api/map_tiles" >/dev/null || die "could not turn the OpenStreetMap basemap on"

# The Chromium this Playwright drives, fetched once into Playwright's cache.
node "$PLAYWRIGHT/cli.js" install chromium >/dev/null

mkdir "$WORK/png"
NODE_PATH="$(dirname "$(dirname "$PLAYWRIGHT")")" node "$SCRIPT" "$BASE" "$DATALIB_TOKEN" "$WORK/png"

for png in "$WORK"/png/*.png; do
  name="$(basename "$png" .png)"
  cwebp -quiet -q 80 "$png" -o "$IMAGES/$name.webp"
  echo "wrote site/images/$name.webp"
done
