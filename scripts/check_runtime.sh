#!/usr/bin/env bash
# Run a staged Node runtime's Node over what it holds, on the platform
# it was staged for: `scripts/stage_runtime.sh` runs it on the build
# host, and `.github/workflows/windows.yml` runs it on Windows, in Git
# Bash, over the tree `stage_runtime.sh --windows` staged on Linux.
#
#   scripts/check_runtime.sh <runtime dir>
#
# Each check is one a person would otherwise find failing first:
#
#   1. the Node starts;
#   2. latchkey resolves playwright, which it imports only for a browser
#      login, so a tree without it passes every other check;
#   3. latchkey resolves its keyring and the keyring's native module for
#      this platform loads;
#   4. the embed step's Modal SDK imports and exports `ModalClient`.

set -euo pipefail

[[ $# -eq 1 ]] || { echo "usage: $0 <runtime dir>" >&2; exit 2; }
runtime_dir="$(cd -- "$1" && pwd -P)"

log() { printf '>>> check_runtime: %s\n' "$*" >&2; }
fail() { printf 'check_runtime: error: %s\n' "$*" >&2; exit 1; }

# The one version a staged tree holds of each.
only_version() { # kind
    local dirs=("$runtime_dir/$1"/*/)
    [[ ${#dirs[@]} -eq 1 && -d "${dirs[0]}" ]] || fail "expected one $1 version under $runtime_dir/$1"
    basename "${dirs[0]}"
}
latchkey_version="$(only_version latchkey)"
modal_version="$(only_version modal)"

node="$runtime_dir/node/bin/node"
[[ -f "$node" ]] || node="$runtime_dir/node/bin/node.exe"
[[ -f "$node" ]] || fail "no node under $runtime_dir/node/bin"

log "node --version: $("$node" --version)"

# Imported from a module inside latchkey's real package directory, so
# each name resolves as latchkey's own import of it does. Paths reach
# Node as arguments, not inside the script's text: Git Bash rewrites an
# argument that is a path into the Windows form Node reads.
latchkey_pkg="$(cd -P "$runtime_dir/latchkey/$latchkey_version/node_modules/latchkey" && pwd -P)"
smoke="$latchkey_pkg/.check_runtime_smoke.mjs"
cat > "$smoke" <<'JS'
const name = process.argv[2];
const m = await import(name);
if (name === "@napi-rs/keyring" && typeof m.Entry !== "function") process.exit(1);
JS
check_import() { # package, what fails without it
    log "latchkey imports $1"
    local ok=1
    "$node" "$smoke" "$1" || ok=""
    [[ -n "$ok" ]] || { rm -f "$smoke"; fail "the staged latchkey cannot import $1; $2"; }
}
check_import playwright "browser logins would fail"
check_import @napi-rs/keyring "latchkey could not store a credential"
rm -f "$smoke"

modal_entry="$runtime_dir/modal/$modal_version/node_modules/modal/dist/index.js"
log "the modal SDK imports"
"$node" --input-type=module -e '
    const { pathToFileURL } = await import("node:url");
    const m = await import(pathToFileURL(process.argv[1]).href);
    if (typeof m.ModalClient !== "function") process.exit(1);
' "$modal_entry" || fail "the staged modal SDK does not import; embedding on Modal would fail"

log "ok: $runtime_dir"
