#!/usr/bin/env bash
# What the Windows binaries do on Windows, run by windows.yml on a Windows
# runner, in Git Bash, against the cross-built `//datalib/backend:bin`
# (docs/dev/windows.md). Each check is one a person would make first:
#
#   1. every binary starts, and names its version where it can;
#   2. `datalib-pipeline sync` runs the contacts source's ingest and
#      render and the grid index over the two-vCard TNG fixture, and the
#      stores it wrote are doltlite stores with rows in them;
#   3. `datalib-http` serves that library: it prints its URL, and
#      `/api/health` answers with the root's API token;
#   4. the Node runtime staged on Linux runs here: scripts/check_runtime.sh
#      over it, then `datalib-step pull-runtime` finds it through
#      `DATALIB_RUNTIME_DIR` and runs its Node, and latchkey starts.
#
#   scripts/release/smoke_windows.sh <bin dir> <vcf fixture dir> <runtime dir>

set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "usage: $0 <bin dir> <vcf fixture dir> <runtime dir>" >&2
    exit 2
fi
bin="$(cd "$1" && pwd)"
fixture="$(cygpath -m "$(cd "$2" && pwd)")"
runtime="$(cd "$3" && pwd)"
shell="$bin/datalib-doltlite.exe"

echo "== 1. every binary starts"
for b in datalib-pipeline datalib-step datalib-http datalib-applet; do
    echo "$b: $("$bin/$b.exe" --version)"
done
# These two take no --version.
for b in datalib-migrate-config datalib-file-inventory; do
    "$bin/$b.exe" --help >/dev/null
    echo "$b: starts"
done
echo "datalib-doltlite: $("$shell" -version)"

work="$(mktemp -d)"
root="$work/root"
mkdir -p "$root"
# The paths the binaries read are Windows paths, not Git Bash's.
root_win="$(cygpath -m "$root")"
export DATALIB_CACHE_DIR="$root_win/fingerprint_cache"
export DATALIB_NO_FETCH=1 DATALIB_MODELS_NO_FETCH=1

echo "== 2. a sync of the contacts fixture"
cat > "$root/config.toml" <<CONFIG
[[groups]]
id = "contacts"
type = "contacts"

[[steps]]
id = "contacts/ingest"
command = "datalib-step run ingest contacts"
[steps.params.vcf]
path = "$fixture"

[[steps]]
id = "contacts/render_markdown"
command = "datalib-step run render_markdown contacts"
inputs = ["contacts/ingest"]
reads = "pinned"

[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
inputs = ["contacts/render_markdown"]
reads = "pinned"
[steps.params]
not_searched = ["contacts"]
CONFIG

if ! timeout 300 "$bin/datalib-pipeline.exe" sync "$root_win" --now 2369-04-15T00:00:00+00:00 \
        2>"$work/sync.stderr"; then
    echo "datalib-pipeline sync failed:" >&2
    cat "$work/sync.stderr" >&2
    exit 1
fi
raw="$root_win/contacts/ingest/entities.doltlite_db"
grid="$root_win/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
commits="$("$shell" -readonly "$raw" "SELECT count(*) FROM dolt_log;" | tr -d '\r')"
rows="$("$shell" -readonly "$grid" "SELECT count(*) FROM datalib_nodes;" | tr -d '\r')"
echo "raw store commits: $commits; datalib_nodes: $rows"
[[ "$commits" -ge 1 ]] || { echo "the raw store has no commits" >&2; exit 1; }
[[ "$rows" -ge 1 ]] || { echo "datalib_nodes is empty" >&2; exit 1; }

echo "== 3. datalib-http serves the library"
DATALIB_BIND=127.0.0.1:0 "$bin/datalib-http.exe" "$root_win" --no-open --url-stdout \
    >"$work/http.stdout" 2>"$work/http.stderr" &
http_pid=$!
stop_http() { kill "$http_pid" 2>/dev/null || true; }
trap stop_http EXIT
url=""
for _ in $(seq 1 150); do
    url="$(head -n 1 "$work/http.stdout" | tr -d '\r')"
    [[ -n "$url" ]] && break
    kill -0 "$http_pid" 2>/dev/null || break
    sleep 0.2
done
if [[ -z "$url" ]]; then
    echo "datalib-http printed no URL:" >&2
    cat "$work/http.stderr" >&2
    exit 1
fi
base="${url%%\?*}"
base="${base%/}"
token="$(tr -d '\r\n' <"$root/system/api-token")"
code="$(curl -sS -o "$work/health" -w '%{http_code}' \
    -H "Authorization: Bearer $token" "$base/api/health")"
echo "GET $base/api/health: $code $(cat "$work/health")"
[[ "$code" == 200 ]] || { cat "$work/http.stderr" >&2; exit 1; }
stop_http

echo "== 4. the Node runtime"
bash "$(dirname -- "${BASH_SOURCE[0]}")/../check_runtime.sh" "$runtime"
DATALIB_RUNTIME_DIR="$(cygpath -m "$runtime")" "$bin/datalib-step.exe" pull-runtime
# latchkey itself, as Datalib starts it: the staged Node, the entry
# script, and `--version`, which opens the Windows Credential Manager.
latchkey_entry="$(echo "$runtime"/latchkey/*/node_modules/latchkey/dist/src/cli.js)"
echo "latchkey --version: $("$runtime/node/bin/node.exe" --disable-sigusr1 "$latchkey_entry" --version)"
echo "OK"
