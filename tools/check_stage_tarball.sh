#!/usr/bin/env bash
# Runs release.yml's "Stage tarball" step, minus the upload, the way the
# step runs it: scripts/release/stage_tarball.sh from a directory that
# is not the repo, with the binaries `//datalib/backend:bin` built and
# the relative paths the workflow passes — which is how v0.35.1's
# notices landed in the wrong directory. Then unpacks the tarball and
# checks what a release ships: every binary, the launcher, the commit,
# the manifest naming this triple's runtime asset (the gnu one for a
# musl triple) and, for x86_64 gnu alone, the CUDA module, every doc `datalib-step help` prints, its links on the
# release's commit or the command that prints the doc,
# the example configs beside it, and the notices. RELEASE_SHELL picks
# the bash the script runs under; the macOS variant sets /bin/bash, the
# 3.2 the mac runner has.

# --- begin runfiles.bash initialization v3 ---
# Copy-pasted from the Bazel Bash runfiles library v3.
set -uo pipefail; set +e
f=bazel_tools/tools/bash/runfiles/runfiles.bash
# shellcheck disable=SC1090
source "${RUNFILES_DIR:-/dev/null}/$f" 2>/dev/null || \
  source "$(grep -sm1 "^$f " "${RUNFILES_MANIFEST_FILE:-/dev/null}" | cut -f2- -d' ')" 2>/dev/null || \
  source "$0.runfiles/$f" 2>/dev/null || \
  source "$(grep -sm1 "^$f " "$0.runfiles_manifest" | cut -f2- -d' ')" 2>/dev/null || \
  { echo>&2 "ERROR: cannot find $f"; exit 1; }; f=; set -e
# --- end runfiles.bash initialization v3 ---

script="$(rlocation _main/scripts/release/stage_tarball.sh)"
[[ -f "$script" ]] || { echo "ERROR: stage_tarball.sh not in runfiles at $script" >&2; exit 1; }
fake_cargo_about="$(rlocation _main/tools/fake_cargo_about.sh)"
# The runfiles tree lays the Bazel outputs out as bazel-bin does, except
# that the binaries come as `:bin_unstamped` (so a commit does not re-run
# this test); the script wants them at `datalib/backend/bin`, so build
# that tree out of links.
runfiles="${script%/scripts/release/stage_tarball.sh}"
tree="$TEST_TMPDIR/bazel-bin"
mkdir -p "$tree/datalib/backend/bin"
for staged in "$runfiles/datalib/backend/bin_unstamped"/*; do
    ln -s "$staged" "$tree/datalib/backend/bin/${staged##*/}"
done
# `:bin` is `:bin_unstamped` plus `git-hash`, which the release then
# writes its own commit over. Only `:bin` has that file, so a tree of
# `:bin_unstamped` alone never exercises the overwrite — and a bazel
# output is read-only, which is how v0.36.0 lost all five tarballs to
# "Permission denied". Stage it read-only, as bazel hands it over.
echo 1111111111111111111111111111111111111111 > "$tree/datalib/backend/bin/git-hash"
chmod 0444 "$tree/datalib/backend/bin/git-hash"
# `lib/` the same way: bazel-bin holds it read-only, a runfiles tree may not.
rm "$tree/datalib/backend/bin/lib"
cp -RL "$runfiles/datalib/backend/bin_unstamped/lib" "$tree/datalib/backend/bin/lib"
chmod -R a-w "$tree/datalib/backend/bin/lib"
ln -s "$runfiles/datalib/ui" "$tree/datalib/ui"
ln -s "$runfiles/third-party" "$tree/third-party"

shell="${RELEASE_SHELL:-bash}"
echo ">>> running under $("$shell" -c 'echo "$BASH_VERSION"')"

work="$TEST_TMPDIR/work"
mkdir -p "$work"
cd "$work"

# The runtime assets the manifest describes, as the `runtime` job would
# have published them: any bytes, with the sidecar sha256sum writes.
mkdir assets
for name in runtime-x86_64-unknown-linux-gnu.tar.gz \
            runtime-aarch64-unknown-linux-gnu.tar.gz runtime-aarch64-apple-darwin.tar.gz \
            ggml-cuda-x86_64-unknown-linux-gnu.tar.gz; do
    printf 'not a runtime: %s\n' "$name" > "assets/$name"
    ( cd assets && if command -v sha256sum >/dev/null; then sha256sum "$name" > "$name.sha256"; else shasum -a 256 "$name" > "$name.sha256"; fi )
done

sha_of() { cut -d' ' -f1 "assets/$1.sha256"; }

# One triple per manifest shape: gnu, musl naming its gnu sibling, mac.
check() { # triple, expected runtime triple
    local triple="$1" runtime_triple="$2"
    echo ">>> staging $triple"
    local tarball
    tarball="$(RELEASE_BAZEL_BIN="$tree" RELEASE_ASSETS_DIR="$PWD/assets" \
        GITHUB_SHA=0123456789abcdef0123456789abcdef01234567 \
        THIRD_PARTY_NOTICES_BAZEL_BIN="$tree" CARGO_ABOUT="$fake_cargo_about" \
        "$shell" "$script" v0.0.0-test "$triple")"
    [[ "$tarball" == "datalib-$triple.tar.gz" ]] || { echo "ERROR: printed '$tarball'" >&2; exit 1; }
    [[ -f "$tarball" && -f "$tarball.sha256" ]] || { echo "ERROR: $tarball or its sidecar not written" >&2; exit 1; }
    if command -v sha256sum >/dev/null; then sha256sum -c "$tarball.sha256"; else shasum -a 256 -c "$tarball.sha256"; fi

    rm -rf unpacked && mkdir unpacked
    tar -xzf "$tarball" -C unpacked
    local dir="unpacked/datalib-0.0.0-test-$triple"
    [[ -d "$dir" ]] || { echo "ERROR: the tarball does not unpack to datalib-0.0.0-test-$triple" >&2; ls unpacked >&2; exit 1; }

    local f
    for f in datalib-pipeline datalib-step datalib-http datalib-applet datalib-migrate-config datalib-doltlite \
             datalib-file-inventory latchkey-curl-router curl-impersonate latchkey; do
        [[ -f "$dir/$f" && -x "$dir/$f" && ! -L "$dir/$f" ]] || { echo "ERROR: $f is not a regular executable in the tarball" >&2; ls -la "$dir" >&2; exit 1; }
    done
    # A bazel output directory is read-only and `cp -R` keeps that, and the
    # next install's `rm -rf` of the old tree cannot empty a read-only one.
    local stuck
    stuck="$(find "$dir" -type d ! -perm -u+w)"
    [[ -z "$stuck" ]] || { echo "ERROR: directories an upgrade could not remove: $stuck" >&2; exit 1; }
    if [[ "$triple" != *-musl ]]; then
        local library
        library="$(find "$dir/lib" -type f -name 'libdoltlite.*')"
        [[ -n "$library" && -s "$library" ]] || { echo "ERROR: lib/libdoltlite is not a regular file in the tarball" >&2; ls -laR "$dir/lib" >&2; exit 1; }
    fi
    [[ "$(cat "$dir/git-hash")" == 0123456789abcdef0123456789abcdef01234567 ]] || { echo "ERROR: git-hash is $(cat "$dir/git-hash")" >&2; exit 1; }
    for f in README.md rust-crates.md ui-bundle.md doltlite/LICENSE.md node/LICENSE curl-impersonate/LICENSE-curl; do
        [[ -f "$dir/licenses/$f" && ! -L "$dir/licenses/$f" ]] || { echo "ERROR: licenses/$f missing from the tarball" >&2; find "$dir/licenses" >&2; exit 1; }
    done

    local guide="$dir/docs/agent_user.md"
    grep -q '^# Datalib — agent user guide' "$guide" || { echo "ERROR: docs/agent_user.md missing or not the guide" >&2; exit 1; }
    grep -q 'raw.githubusercontent.com/imbue-ai/datalib/0123456789abcdef0123456789abcdef01234567/AGENTS.md' "$guide" \
        || { echo "ERROR: the guide's link to a file not compiled in does not name the release's commit" >&2; exit 1; }
    grep -q '(`datalib-step help step-protocol`)' "$guide" \
        || { echo "ERROR: the guide's link to the step protocol is not the command that prints it" >&2; exit 1; }
    ! grep -rq 'github.com/imbue-ai/datalib/\(blob\|tree\)/' "$dir/docs" \
        || { echo "ERROR: a doc links to a GitHub page" >&2; grep -rn 'github.com/imbue-ai/datalib/\(blob\|tree\)/' "$dir/docs" >&2; exit 1; }
    grep -q '^# Reading the raw stores' "$dir/docs/user/raw_stores.md" \
        || { echo "ERROR: docs/user/raw_stores.md missing or not the guide" >&2; exit 1; }
    grep -q '^`type = "slack"`' "$dir/docs/user/sources/slack.md" \
        || { echo "ERROR: docs/user/sources/slack.md missing or not Slack's page" >&2; exit 1; }
    grep -q '^# Building an app on Datalib' "$dir/docs/user/building_on_datalib.md" \
        || { echo "ERROR: docs/user/building_on_datalib.md missing or not the guide" >&2; exit 1; }
    grep -q '^# Writing a step command' "$dir/docs/dev/step_protocol.md" \
        || { echo "ERROR: docs/dev/step_protocol.md missing or not the guide" >&2; exit 1; }
    [[ ! -e "$dir/.docs" ]] || { echo "ERROR: the staging list was left in the tarball" >&2; exit 1; }

    for f in configs/dag_example.toml docs/user/config_examples/all_sources.toml; do
        [[ -f "$dir/$f" && ! -L "$dir/$f" ]] || { echo "ERROR: $f missing from the tarball" >&2; exit 1; }
        grep -q '^\[\[groups\]\]' "$dir/$f" || { echo "ERROR: $f is not a config" >&2; exit 1; }
    done

    local manifest="$dir/runtime.manifest"
    local cpu="runtime-$runtime_triple.tar.gz"
    local expected_cpu="cpu $cpu $(sha_of "$cpu") $(wc -c < "assets/$cpu" | tr -d ' ') https://github.com/imbue-ai/datalib/releases/download/v0.0.0-test/$cpu"
    grep -qxF "$expected_cpu" "$manifest" || { echo "ERROR: manifest lacks the line: $expected_cpu" >&2; cat "$manifest" >&2; exit 1; }
    local assets want=1
    if [[ "$triple" == x86_64-unknown-linux-gnu ]]; then
        want=2
        local cuda="ggml-cuda-$triple.tar.gz"
        local expected_cuda="cuda $cuda $(sha_of "$cuda") $(wc -c < "assets/$cuda" | tr -d ' ') https://github.com/imbue-ai/datalib/releases/download/v0.0.0-test/$cuda"
        grep -qxF "$expected_cuda" "$manifest" || { echo "ERROR: manifest lacks the line: $expected_cuda" >&2; cat "$manifest" >&2; exit 1; }
    fi
    assets="$(grep -cv '^#' "$manifest")"
    [[ "$assets" == "$want" ]] || { echo "ERROR: manifest names $assets assets, not $want" >&2; cat "$manifest" >&2; exit 1; }

    # The launcher finds the tree from the manifest the release wrote.
    local cache="$PWD/cache-$triple"
    local fetched="$cache/datalib/runtime/$(sha_of "$cpu" | cut -c1-12)"
    mkdir -p "$fetched/node/bin" "$fetched/latchkey/0.0.0/node_modules/latchkey/dist/src"
    printf '#!/bin/sh\necho found-this-release\n' > "$fetched/node/bin/node"
    chmod +x "$fetched/node/bin/node"
    touch "$fetched/latchkey/0.0.0/node_modules/latchkey/dist/src/cli.js"
    local found
    found="$(XDG_CACHE_HOME="$cache" "$dir/latchkey" --version 2>&1)" || true
    [[ "$found" == found-this-release ]] || { echo "ERROR: the launcher did not find the tree the manifest names: $found" >&2; exit 1; }
    echo ">>> $triple: ok"
}

check x86_64-unknown-linux-gnu x86_64-unknown-linux-gnu
check x86_64-unknown-linux-musl x86_64-unknown-linux-gnu
check aarch64-unknown-linux-musl aarch64-unknown-linux-gnu
check aarch64-apple-darwin aarch64-apple-darwin
