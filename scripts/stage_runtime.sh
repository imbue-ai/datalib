#!/usr/bin/env bash
#
# Stage the bundled Node runtime + the `latchkey` package tree into one
# `runtime/` directory — the tree the backend binaries resolve through
# `datalib_runtime::node_runtime` so that `latchkey` runs with NO
# Node/npm/npx on the host. The release publishes it as its
# own asset per platform (`runtime-<triple>.tar.gz`, fetched on first
# use — docs/dev/runtime_fetch.md), the docker image unpacks that asset
# beside the binaries, the .app carries it under
# `Contents/Resources/runtime/` (datalib/tauri/stage-runtime.sh calls
# this and then codesigns), and a checkout can stage one anywhere and
# point `DATALIB_RUNTIME_DIR` at it.
#
#   scripts/stage_runtime.sh <dest> [--no-symlinks] [--windows]
#
# Layout staged (and expected by the Rust resolver — keep in sync):
#
#   <dest>/
#     node/bin/node                                    pinned Node
#     node/LICENSE                                     its notice
#     latchkey/<v>/node_modules/latchkey/dist/src/cli.js
#     modal/<v>/node_modules/modal/dist/index.js       Modal's SDK, which the
#                                                      embed step's Modal
#                                                      driver imports
#     modal/<v>/LICENSE                                its license
#
# `--no-symlinks` rewrites each JS tree into npm's flat layout
# (scripts/hoist_node_modules.py), which has no links at all. The .app
# needs it: Tauri's resource bundler copies regular files only, and the
# pnpm layout reaches every package through a link
# (`node_modules/latchkey -> .aspect_rules_js/latchkey@<v>/…`), so a
# tree bundled with its links dropped has every byte and no entry
# script. Dereferencing the links is not a fix — Node finds a package's
# dependencies beside where it really lives, and a copy lives nowhere
# — hence the rewrite.
#
# `--windows` stages the runtime for x86_64 Windows from any build host
# (docs/dev/windows.md): the Node is `node/bin/node.exe`, the package
# trees are built with `--config=windows-x86_64` so each native package
# is its Windows build, and the trees are rewritten as `--no-symlinks`
# does. The smoke tests below need the staged Node to run, so a Windows
# tree is not smoke-tested here: `scripts/check_runtime.sh` runs them on
# Windows (`.github/workflows/windows.yml`).
#
# Everything staged here comes out of Bazel. That is the whole design:
# this script downloads nothing and resolves nothing. Three targets:
#
#   //datalib/tauri:bundled_node             the rules_nodejs toolchain's
#                                            Node, NODE_VERSION in MODULE.bazel
#   //third-party:bundled_licenses           Node's LICENSE (with the rest
#                                            of the shipped notices)
#   //third-party/latchkey/runtime:latchkey_tree  lockfile-pinned, sha512
#                                                 per tarball
#   //third-party/modal/runtime:modal_tree        likewise, Modal's SDK
#   //third-party/modal:LICENSE                   its license, which the
#                                                 npm package lacks
#
# The version pin is grepped out of the Rust source that spawns the
# tool, because it names the staged DIRECTORY and the resolver looks
# that up by the Rust constant: LATCHKEY_VERSION in
# backend/runtime/src/node_runtime.rs. `//tools:version_pins_test` holds
# it equal to the package.json the Bazel tree is built from, so a pin
# that moves in one place fails the build rather than staging a
# directory nothing will look in.
#
# Build-host requirements: bazelisk (or bazel) and rsync, plus python3
# for `--no-symlinks`. No Node, no npm, no C toolchain. The tree is
# staged for the HOST platform, or for Windows with `--windows`; no
# other cross build is supported.

set -euo pipefail

usage() { echo "usage: $0 <dest> [--no-symlinks] [--windows]" >&2; exit 2; }

runtime_dir=""
no_symlinks=""
windows=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-symlinks) no_symlinks=1; shift ;;
        --windows) windows=1; no_symlinks=1; shift ;;
        -*) usage ;;
        *)
            [[ -z "$runtime_dir" ]] || usage
            runtime_dir="$1"; shift ;;
    esac
done
[[ -n "$runtime_dir" ]] || usage

# Absolute: the smoke test below runs from inside the latchkey package,
# where a relative <dest> names nothing.
absolute_dir() { mkdir -p "$1" && (cd -- "$1" && pwd -P); }
runtime_dir="$(absolute_dir "$runtime_dir")"

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$script_dir/.."
backend_dir="$repo_root/datalib/backend"

log() { printf '>>> stage_runtime: %s\n' "$*" >&2; }
fail() { printf 'stage_runtime: error: %s\n' "$*" >&2; exit 1; }

command -v rsync >/dev/null 2>&1 || fail "rsync not found on PATH"
[[ -z "$no_symlinks" ]] || command -v python3 >/dev/null 2>&1 || fail "python3 not found on PATH (--no-symlinks needs it)"

# ---------------------------------------------------------------------------
# The version pin, grepped from the Rust source (see header).
# ---------------------------------------------------------------------------

extract_pin() { # file, pattern of the const line
    local v
    v="$(grep -E -m1 "$2" "$1" | sed -E 's/.*"([^"]+)".*/\1/')"
    [[ -n "$v" ]] || fail "could not extract version pin from $1 (pattern: $2)"
    printf '%s' "$v"
}

latchkey_version="$(extract_pin "$backend_dir/runtime/src/node_runtime.rs" \
    '^pub const LATCHKEY_VERSION:')"
modal_version="$(extract_pin "$backend_dir/runtime/src/node_runtime.rs" \
    '^pub const MODAL_SDK_VERSION:')"

log "pin: latchkey=$latchkey_version modal=$modal_version"

# ---------------------------------------------------------------------------
# Build the Bazel targets and locate their outputs.
# ---------------------------------------------------------------------------

node_name=node
target_config=""
if [[ -n "$windows" ]]; then
    node_name=node.exe
    target_config=--config=windows-x86_64
fi

if [[ -n "${STAGE_RUNTIME_BAZEL_BIN:-}" ]]; then
    # //tools:stage_runtime_test hands the targets over as
    # runfiles, laid out the way bazel-bin lays them out.
    [[ -z "$windows" ]] || fail "--windows builds its own targets; unset STAGE_RUNTIME_BAZEL_BIN"
    bin="$STAGE_RUNTIME_BAZEL_BIN"
    host_bin="$bin"
else
    if command -v bazelisk >/dev/null 2>&1; then
        bazel=bazelisk
    elif command -v bazel >/dev/null 2>&1; then
        bazel=bazel
    else
        fail "neither bazelisk nor bazel found on PATH"
    fi
    # The notices for the host: `bundled_licenses` takes the curl
    # shims' too, which have no Windows build, and Node's notice in it
    # is the same text for every platform of the one pinned version.
    log "building runtime targets${windows:+ for Windows}"
    (cd "$repo_root" && "$bazel" build //third-party:bundled_licenses >&2)
    (cd "$repo_root" && "$bazel" build ${target_config:+"$target_config"} \
        //datalib/tauri:bundled_node \
        //third-party/latchkey/runtime:latchkey_tree \
        //third-party/modal/runtime:modal_tree >&2)
    bin="$(cd "$repo_root" && "$bazel" info ${target_config:+"$target_config"} bazel-bin)"
    host_bin="$(cd "$repo_root" && "$bazel" info bazel-bin)"
fi

# ---------------------------------------------------------------------------
# Stage.
# ---------------------------------------------------------------------------

# rsync rather than cp: `-a` keeps the pnpm store's relative symlinks as
# symlinks (`--no-symlinks` rewrites the tree afterwards, once every
# prune is done), `--delete` clears whatever a previous stage left
# behind. `--copy-unsafe-links` is for a runfiles tree, where every
# package directory is an absolute link into bazel-out: those are
# copied for real, so the staged tree is one, while bazel-bin's own
# links are all relative and untouched. The chmod is not rsync's
# `--chmod` because macOS's own rsync (openrsync, since macOS 15) accepts
# that and ignores it on a tree; Bazel's outputs are read-only, and
# the smoke below and codesign both write here.
stage_tree() { # kind, version, source node_modules dir
    local dest="$runtime_dir/$1/$2/node_modules"
    log "staging $1@$2"
    mkdir -p "$dest"
    rsync -a --copy-unsafe-links --delete "$3/" "$dest/"
    chmod -R u+w "$dest"
}

log "staging node"
mkdir -p "$runtime_dir/node/bin"
# A tree staged for the other platform before, whose Node has the other name.
rm -f "$runtime_dir/node/bin/node" "$runtime_dir/node/bin/node.exe"
rsync -aL "$bin/datalib/tauri/bundled_node_bin" "$runtime_dir/node/bin/$node_name"
chmod u+wx "$runtime_dir/node/bin/$node_name"
# Node's own notice travels with the binary; the release's full set of
# third-party notices is scripts/third_party_notices.sh's job.
rsync -aL "$host_bin/third-party/bundled_licenses/node/LICENSE" "$runtime_dir/node/LICENSE"
chmod u+w "$runtime_dir/node/LICENSE"

stage_tree latchkey "$latchkey_version" "$bin/third-party/latchkey/runtime/node_modules"
stage_tree modal "$modal_version" "$bin/third-party/modal/runtime/node_modules"
# The npm package carries no license file; the repository's goes beside it.
rsync -aL "$repo_root/third-party/modal/LICENSE" "$runtime_dir/modal/$modal_version/LICENSE"
chmod u+w "$runtime_dir/modal/$modal_version/LICENSE"

# Drop trees whose version is no longer pinned (left behind by a bump),
# so incremental build machines don't ship dead weight. Before the
# symlink count below, which a stale pnpm tree would fail.
prune_stale() { # kind, live version
    local dir
    for dir in "$runtime_dir/$1"/*/; do
        [[ -d "$dir" ]] || continue
        if [[ "$(basename "$dir")" != "$2" ]]; then
            log "pruning stale $1 tree $(basename "$dir")"
            rm -rf "$dir"
        fi
    done
}
prune_stale latchkey "$latchkey_version"
prune_stale modal "$modal_version"
# A tree staged by a build that still bundled qmd.
if [[ -d "$runtime_dir/qmd" ]]; then
    log "pruning qmd, which the runtime no longer carries"
    rm -rf "$runtime_dir/qmd"
fi

# After every prune, so a dropped package is not carried into the flat
# tree. The smoke test below then runs against the tree that ships.
if [[ -n "$no_symlinks" ]]; then
    python3 "$script_dir/hoist_node_modules.py" "$runtime_dir/latchkey/$latchkey_version/node_modules"
    python3 "$script_dir/hoist_node_modules.py" "$runtime_dir/modal/$modal_version/node_modules"
    links="$(find "$runtime_dir" -type l | wc -l | tr -d ' ')"
    [[ "$links" == 0 ]] || fail "$links symlinks survived --no-symlinks"
fi

# The entries the Rust resolver and the embed step look for. Without
# these the staging can be subtly wrong — a moved entry, a rewrite that
# took too much — and the only symptom is the binaries refusing to run
# latchkey.
for entry in \
    "$runtime_dir/latchkey/$latchkey_version/node_modules/latchkey/dist/src/cli.js" \
    "$runtime_dir/modal/$modal_version/node_modules/modal/dist/index.js"; do
    [[ -f "$entry" ]] || fail "staged entry missing: $entry"
done

if [[ -n "$windows" ]]; then
    log "not smoke-testing a Windows tree here: scripts/check_runtime.sh runs on Windows"
else
    "$BASH" "$script_dir/check_runtime.sh" "$runtime_dir"
fi

log "runtime staged at $runtime_dir"
