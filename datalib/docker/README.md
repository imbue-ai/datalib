# `datalib/docker/` — production runtime image

Source for the multi-arch image published to
`ghcr.io/imbue-ai/datalib:<tag>` on every `v*` tag push.

- **User walkthrough** (the demo, your own data, credentials):
  [`docs/user/docker.md`](/docs/user/docker.md). **What is in the
  image and how it is built:** [`docs/dev/docker.md`](/docs/dev/docker.md).
- **CI publish path:** the `docker-image` job in
  [`.github/workflows/release.yml`](../../.github/workflows/release.yml)
  takes the per-triple Linux tarballs from that run's artifacts and feeds
  them into the build context this directory expects
  (`scripts/release/stage_docker_context.sh`), and `docker-publish` tags
  what it pushes. `docker-image-cuda` and `docker-publish-cuda` do the same
  for the `-cuda` variant with `--build-arg CUDA=12`
  ([`docs/dev/docker.md`](/docs/dev/docker.md) § "The CUDA variant").

This README is for working on the image itself.

## Files

| File             | Purpose                                                                                          |
|------------------|--------------------------------------------------------------------------------------------------|
| `Dockerfile`     | Multi-arch Ubuntu 26.04 image, run as uid 1000 (`datalib`). Reads `ARG TARGETARCH` (set by `buildx`) to pick the right tarball, and `ARG CUDA` (`none` or `12`) for the CUDA variant. |
| `entrypoint.sh`  | Bootstraps `LATCHKEY_ENCRYPTION_KEY` from a per-bind-mount key file. PID 1 wrapper under tini.   |
| `stage_demo.sh`  | Stages the demo data library, the TNG library `:ingested_tng` builds, into a build context: its archive, its config, the curated stores (`build_docker.sh` and release.yml both call it). |
| `demo/applets.toml` | The applets the demo's config ends with. |
| `demo/unpack.sh` | Unpacks the staged archive inside the image build, at `/opt/datalib/demo`. |
| `doc_test.sh`    | Runs `docs/user/docker.md`'s shell blocks against an image; `//datalib/docker:doc_test` in Bazel, and a release.yml step. |

## Building locally

Use [`scripts/build_docker.sh`](../../scripts/build_docker.sh) — it stages
the build context (Dockerfile + entrypoint + the Gemma notice + the
demo's inputs + per-arch tarballs at `dist/{amd64,arm64}/`) and invokes `docker buildx` with the
right platform flags.

```sh
# 1. Build for both arches against the published GitHub Release whose
#    version is datalib/backend/Cargo.toml's. Builds into the buildx
#    cache only (no push, no load) — fast "does it still build?" smoke.
scripts/build_docker.sh

# 2. Same, but load the host-native arch into your local docker daemon so
#    you can `docker run` it. --load is single-arch only (buildx limit).
scripts/build_docker.sh --load

# 3. Build against a specific tagged release.
scripts/build_docker.sh X.Y.Z --load

# 4. Build against assets you produced locally, named like the
#    release's (the binaries via `bazelisk build //datalib/backend:dist
#    -c opt` inside .devcontainer/, the runtime via
#    scripts/release/stage_runtime_asset.sh). The dir must contain, for
#    BOTH x86_64 and aarch64 (<arch>-unknown-linux-gnu):
#       datalib-<arch>-unknown-linux-gnu.tar.gz
#       runtime-<arch>-unknown-linux-gnu.tar.gz (+ .sha256)
#    CI's "bazel test //..." job uploads the x86_64 binaries tarball as
#    an artifact for three days (in the release's mode on a `main` push;
#    at opt-level 1 on a PR).
scripts/build_docker.sh --tarball-dir /path/to/tarballs --load

# 5. Push to your own registry.
REPO=your-fork/datalib \
IMAGE_NAME=ghcr.io/your-fork/datalib \
scripts/build_docker.sh --push
```

Don't run `docker build` directly here — the Dockerfile expects
`dist/<arch>/...tar.gz` and `demo/` in the build context, and
`scripts/build_docker.sh` is what puts them there.

## Running locally

Once the image is loaded (`--load`), everything in
[`docs/user/docker.md`](/docs/user/docker.md) applies unchanged with
`IMG=ghcr.io/imbue-ai/datalib:latest` — the demo, a mounted export, the
credential store.

## Smoke-testing changes

The image build itself runs the shipped pipeline over the demo
fixtures, so a tarball whose `datalib-pipeline` / `datalib-step` cannot
ingest them fails the build. After a `--load`, run the walkthrough
against the result — it serves the demo, builds the semantic index,
ingests a mounted mbox, and reads the stores back:

```sh
scripts/build_docker.sh --load
DATALIB_DOCKER_IMAGE=ghcr.io/imbue-ai/datalib:latest datalib/docker/doc_test.sh
```

The entrypoint's `LATCHKEY_ENCRYPTION_KEY` bootstrap and its ownership
checks are what that test does not cover. Check them by hand when you
touch `entrypoint.sh`: a credential set in one container must be listed
by a fresh one reading the same bind mount, and a folder written as root
(`--user 0`) must get the warning, or for a key file the refusal, that
names the `chown`. On Linux the temp folder below must belong to uid
1000 first (docs/dev/docker.md § "Permissions and signals").

```sh
IMG=ghcr.io/imbue-ai/datalib:latest
tmp=$(mktemp -d)
docker run --rm -v "$tmp:/root/.latchkey" "$IMG" \
    latchkey services register claude-ai --base-api-url=https://claude.ai/
docker run --rm -v "$tmp:/root/.latchkey" "$IMG" \
    latchkey auth set claude-ai -H "Cookie: sessionKey=smoke-test-not-real"
docker run --rm -v "$tmp:/root/.latchkey" "$IMG" latchkey auth list | grep claude-ai
rm -rf "$tmp"
```

## Image size

The embedding model and its image projector are about 865 MB of it,
which `datalib-step pull-models` fetches from their pins
(`datalib_runtime::models::SHIPPED_MODELS`; the other two pinned models
are loaded by nothing and left out). The `models` stage runs it and the
image copies the result in with `COPY --link`, below the binaries, with
every owner, mode and time fixed, so the layer's digest stays the same
until a pin moves (`docs/dev/docker.md` §"The embedding models").

## When binaries fail to start with a missing-shared-library error

The gnu release binaries link glibc dynamically and doltlite statically
(sqlx's `sqlite` feature; see the sqlx comment in
`datalib/backend/Cargo.toml`). If one picks up a new dynamic
dependency, the Dockerfile's `datalib-pipeline --version` smoke and the demo
ingest fail the image build with `error while loading shared
libraries: …`, before the image ever ships.
