#!/usr/bin/env bash
#
# Assemble the third-party license notices a release has to carry, into
# one `licenses/` directory beside the binaries. MIT, BSD and Apache all
# require the copyright notice to travel with a binary distribution,
# the embedding model's Apache 2.0 license included; this is how they
# travel. The release tarball gets it from
# .github/workflows/release.yml, the .app from datalib/tauri/stage-runtime.sh
# (under Contents/Resources/licenses/), and scripts/stage_runtime.sh
# calls it for a checkout-staged runtime.
#
#   scripts/third_party_notices.sh <dest>
#
# What lands in <dest>:
#
#   README.md               what each file covers
#   rust-crates.md          every crate linked into the datalib-* binaries,
#                           from `cargo about` over datalib/backend
#                           (datalib/backend/about.toml + about.hbs)
#   ui-bundle.md            every npm package in the embedded UI, written
#                           by the vite build (datalib/ui/tools/thirdPartyNotices.ts)
#   curl-impersonate/       the notices packed with the impersonating curl
#   doltlite/               DoltLite's Apache-2.0 notice and license text
#   emoji-data/             the MIT license of iamcal/emoji-data, whose
#                           Slack shortcode table datalib-step embeds
#                           (third-party/emoji-data)
#   gemma/NOTICE            the Apache 2.0 notice of EmbeddingGemma 2,
#                           the embedding model the binaries
#                           fetch on first use and the docker image carries
#                           (third-party/embedding_models/NOTICE)
#   latchkey-garmin/        the MIT license of the Garmin latchkey plugin
#                           datalib-http embeds (third-party/latchkey-garmin)
#   llama.cpp/              the MIT licenses of llama.cpp and of llamafile's
#                           matrix kernels, and the notices of the two hashes
#                           its multimodal library vendors (xxHash, BSD-2;
#                           rotate-bits, MIT), which datalib-step links to
#                           embed (third-party/llama_cpp)
#   node/LICENSE            the notice of the Node runtime the binaries
#                           fetch on first use (runtime.manifest)
#
# The last eight come out of Bazel (//third-party:bundled_licenses and
# //datalib/ui:dist), and so does cargo-about itself (a pinned release,
# //third-party/cargo-about). It needs `cargo` on PATH and fetches crate
# sources itself, so it needs the network on a cold machine.
#
# Not here, because they travel with what they cover: the latchkey and
# modal trees in the runtime asset keep each package's own LICENSE file
# inside node_modules (modal's own, which its npm package lacks, is
# `modal/<version>/LICENSE`), and NVIDIA's licenses and our CUDA notice
# are in the CUDA module's and cuBLAS's archives
# (scripts/release/stage_cuda.sh).

set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <dest>" >&2
    exit 2
fi
# Absolute: `cargo about` below runs from datalib/backend, where a
# relative <dest> names the wrong place.
dest="$(mkdir -p "$1" && cd -- "$1" && pwd -P)"

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$script_dir/.."

log() { printf '>>> third_party_notices: %s\n' "$*" >&2; }
fail() { printf 'third_party_notices: error: %s\n' "$*" >&2; exit 1; }

# //tools:stage_tarball_test hands the two Bazel outputs over as
# runfiles and stands in for cargo-about, which cannot run in the
# sandbox (it needs cargo and the crate sources).
cargo_about="${CARGO_ABOUT:-}"

if [[ -n "${THIRD_PARTY_NOTICES_BAZEL_BIN:-}" ]]; then
    bin="$THIRD_PARTY_NOTICES_BAZEL_BIN"
else
    if command -v bazelisk >/dev/null 2>&1; then
        bazel=bazelisk
    elif command -v bazel >/dev/null 2>&1; then
        bazel=bazel
    else
        fail "neither bazelisk nor bazel found on PATH"
    fi
    targets=(//third-party:bundled_licenses //datalib/ui:dist)
    [[ -n "$cargo_about" ]] || targets+=(//third-party/cargo-about:cargo_about)
    log "building ${targets[*]}"
    (cd "$repo_root" && "$bazel" build "${targets[@]}" >&2)
    bin="$(cd "$repo_root" && "$bazel" info bazel-bin)"
fi

[[ -n "$cargo_about" ]] || cargo_about="$bin/third-party/cargo-about/cargo-about"
if [[ -z "${CARGO_ABOUT:-}" ]]; then
    command -v cargo >/dev/null 2>&1 || fail "cargo not found on PATH (cargo-about runs it)"
fi

rm -rf "$dest"
mkdir -p "$dest"

# Bazel outputs are read-only; the copies must not be, since codesign
# and `tar` on the staging tree both expect to own their files.
cp -RL "$bin/third-party/bundled_licenses/." "$dest/"
cp -L "$bin/datalib/ui/dist/THIRD_PARTY_NOTICES.md" "$dest/ui-bundle.md"
chmod -R u+w "$dest"

log "cargo about generate (datalib/backend)"
about_log="$(mktemp)"
trap 'rm -f "$about_log"' EXIT
about_status=0
(cd "$repo_root/datalib/backend" && "$cargo_about" about generate --locked --workspace \
    --fail -c about.toml about.hbs -o "$dest/rust-crates.md" >&2) 2>"$about_log" \
    || about_status=$?
cat "$about_log" >&2
(( about_status == 0 )) || fail "cargo about exited ${about_status}"
# A crate's file that no longer matches its clarification in about.toml
# is only a warning to cargo-about, which then prints the bare license
# templates in place of that crate's notices.
if grep -q 'failed to validate all files specified in clarification' "$about_log"; then
    fail "a clarification in datalib/backend/about.toml no longer matches its crate's files: read the new file, then update its checksum"
fi

cat > "$dest/README.md" <<'EOF'
# Third-party notices

Datalib is MIT-licensed (LICENSE at the root of the repository). It
ships with third-party software under permissive licenses that ask for
their copyright notices to travel with binary distributions. This
directory is those notices, and the notice of its embedding model,
EmbeddingGemma 2 (Apache 2.0), which the binaries fetch on first use and
the docker image carries (`gemma/NOTICE`).

| file | covers |
|---|---|
| `rust-crates.md` | every Rust crate linked into the `datalib-*` binaries |
| `ui-bundle.md` | every npm package bundled into the web UI that `datalib-http` serves |
| `curl-impersonate/` | `curl-impersonate`: curl-impersonate, curl, BoringSSL, nghttp2, nghttp3, ngtcp2, brotli, zstd, zlib |
| `doltlite/` | DoltLite (Apache-2.0), the SQLite fork linked into every binary; SQLite itself is public domain |
| `emoji-data/` | emoji-data (MIT), whose table of Slack's emoji names `datalib-step` embeds |
| `gemma/NOTICE` | EmbeddingGemma 2 (Apache 2.0), the embedding model search by meaning loads |
| `latchkey-garmin/` | latchkey-garmin (MIT), the latchkey plugin `datalib-http` embeds and installs for Garmin |
| `llama.cpp/` | llama.cpp and ggml (MIT), llamafile's matrix kernels (MIT, Mozilla), and xxHash (BSD-2) and rotate-bits (MIT) from its multimodal library, which `datalib-step` links to embed text and images |
| `node/LICENSE` | the Node.js runtime `runtime.manifest` names, fetched on first use |

The runtime asset itself carries the same Node notice beside its
binary. The `latchkey` and `modal` package trees in it carry each
package's own license file inside `node_modules/`, but for `modal`
itself, whose npm package has none: its Apache-2.0 license is
`modal/<version>/LICENSE`. The CUDA module and cuBLAS, which only the
x86_64 Linux build uses, carry NVIDIA's licenses and Datalib's CUDA
notice in their own `licenses/`.
EOF

for f in README.md rust-crates.md ui-bundle.md doltlite/LICENSE.md emoji-data/LICENSE gemma/NOTICE node/LICENSE curl-impersonate/LICENSE-curl latchkey-garmin/LICENSE llama.cpp/LICENSE llama.cpp/LICENSE-llamafile-sgemm llama.cpp/LICENSE-rotate-bits llama.cpp/LICENSE-xxhash; do
    [[ -s "$dest/$f" ]] || fail "missing or empty: $dest/$f"
done
log "notices assembled at $dest"
