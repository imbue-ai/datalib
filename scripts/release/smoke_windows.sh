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
#      `/api/health` answers with the root's API token; the search applet
#      finds a contact, the Annotations app keeps a label, and a sync
#      asked of the server brings in a contact added since;
#   4. the Node runtime staged on Linux runs here: scripts/check_runtime.sh
#      over it, then `datalib-step pull-runtime` finds it through
#      `DATALIB_RUNTIME_DIR` and runs its Node, and latchkey starts;
#   5. the curl shims work: a request the router impersonates carries
#      Chrome's headers and not our marker, and one over TLS is answered.
#      Not that Cloudflare lets it by: it challenges GitHub's machines
#      whatever they send.
#
# Every step and applet that says so runs with no network, held as on a
# person's machine (`datalib_step_sandbox`).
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
# Git Bash sets it and Windows does not, so a program that asked for it
# would work here and nowhere else.
unset HOME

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
# A copy, which part 3 adds a contact to.
cp -r "$fixture" "$work/vcf"
fixture="$(cygpath -m "$work/vcf")"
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
network = "none"
inputs = ["contacts/ingest"]
reads = "pinned"

[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
network = "none"
inputs = ["contacts/render_markdown"]
reads = "pinned"
[steps.params]
not_searched = ["contacts"]

[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
network = "none"

[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_contacts"
command = "datalib-applet datalib_contacts"
network = "none"

[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_annotations"
command = "datalib-applet datalib_annotations"
network = "none"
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

# Asks the server until it answers as wanted, for a minute: <wanted text>
# <curl arguments>.
ask() {
    local want="$1"
    shift
    local code=""
    for _ in $(seq 1 300); do
        code="$(curl -sS -o "$work/answer" -w '%{http_code}' \
            -H "Authorization: Bearer $token" "$@")"
        [[ "$code" == 200 ]] && grep -q "$want" "$work/answer" && break
        sleep 0.2
    done
    echo "${*: -1}: $code $(cut -c1-200 "$work/answer")"
    if [[ "$code" != 200 ]] || ! grep -q "$want" "$work/answer"; then
        echo "wanted a 200 holding $want" >&2
        cat "$work/http.stderr" >&2
        exit 1
    fi
}
ask "Locutus" "$base/applet/unified_grid_and_search_index/search?q=Locutus%20semantic:off"
ask "label_uuid" -H 'Content-Type: application/json' -d '{"name": "Borg"}' \
    "$base/applet/datalib_annotations/labels"
ask "Borg" "$base/applet/datalib_annotations/labels"
ask "ok" "$base/applet/datalib_contacts/health"
printf 'BEGIN:VCARD\r\nVERSION:3.0\r\nUID:guinan\r\nFN:Guinan\r\nN:;Guinan;;;\r\nEND:VCARD\r\n' \
    > "$work/vcf/guinan.vcf"
ask '"id"' -H 'Content-Type: application/json' -d '{}' "$base/api/requests"
ask "Guinan" "$base/applet/unified_grid_and_search_index/search?q=Guinan%20semantic:off"
stop_http

echo "== 4. the Node runtime"
bash "$(dirname -- "${BASH_SOURCE[0]}")/../check_runtime.sh" "$runtime"
DATALIB_RUNTIME_DIR="$(cygpath -m "$runtime")" "$bin/datalib-step.exe" pull-runtime
# latchkey itself, as Datalib starts it: the staged Node, the entry
# script, and `--version`, which opens the Windows Credential Manager.
latchkey_entry="$(echo "$runtime"/latchkey/*/node_modules/latchkey/dist/src/cli.js)"
echo "latchkey --version: $("$runtime/node/bin/node.exe" --disable-sigusr1 "$latchkey_entry" --version)"

echo "== 5. an impersonated request"
"$runtime/node/bin/node.exe" -e '
    require("http")
        .createServer((q, r) => r.end(JSON.stringify(q.headers)))
        .listen(0, "127.0.0.1", function () { console.log(this.address().port); });
' >"$work/echo.port" &
echo_pid=$!
trap 'stop_http; kill "$echo_pid" 2>/dev/null || true' EXIT
for _ in $(seq 1 100); do
    [[ -s "$work/echo.port" ]] && break
    sleep 0.1
done
impersonated() {
    "$bin/latchkey-curl-router.exe" -sS --compressed --max-time 60 \
        -H 'X-Imbue-Impersonate: 1' "$@"
}
impersonated -o "$work/sent" "http://127.0.0.1:$(tr -d '\r\n' <"$work/echo.port")/"
cat "$work/sent"
echo
grep -q 'Chrome/' "$work/sent" || { echo "it does not say it is Chrome" >&2; exit 1; }
if grep -qi 'x-imbue-impersonate' "$work/sent"; then
    echo "our own marker went out with it" >&2
    exit 1
fi
impersonated --retry 3 --retry-all-errors -o "$work/claude" -w 'https://claude.ai: %{http_code}\n' https://claude.ai/
echo "OK"
