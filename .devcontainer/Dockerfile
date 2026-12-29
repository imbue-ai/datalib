# The image `bazel test //...` runs in on CI, and the devcontainer a
# contributor opens the repo in. Built from `ubuntu:26.04` directly — it
# used to inherit the prod runtime image, which bought it a Node it only
# needs at build time and cost it a publish that could only run after
# a release's prod-image job, so the CI image went unpublished for four
# releases while that job failed on an unrelated doc check (#469).
#
# What the build needs from the host is short, because Bazel brings its
# own Node, Python, Rust, doltlite and models: a C/C++ toolchain
# and the libraries two build scripts link, `python3` for the fixture
# scripts, `rsync` for the runtime staging, the stock `sqlite3` CLI for the
# beeper extract, and Playwright's browsers with their OS libraries.
# Node and latchkey are here for the person, not the build: a checkout
# build runs latchkey from a staged runtime (docs/dev/first_time_dev.md),
# never from the host.
#
# Published by `.github/workflows/devcontainer.yml` — on every `v*`
# tag, and on demand — as
# `ghcr.io/imbue-ai/datalib_devcontainer:sha-<commit>`, `:X.Y.Z` and
# `:latest`. It does not wait on any other release job.
#
# Node comes out of its official image rather than from
# `curl | bash` installers: a digest-pinned image is verified by Docker
# on pull, the way the uv binary below already arrives. The tag is
# documentation; the digest is what is fetched. A bump moves both, and
# the version check after each COPY fails the build if only one moved.
ARG NODE_VERSION=22.24.0
ARG NODE_IMAGE_DIGEST=sha256:c88745c2d38bc82ba20d2bdfdb18423b1d2b8968dbcfc6dbae140044ed14b31e
FROM node:${NODE_VERSION}-bookworm-slim@${NODE_IMAGE_DIGEST} AS node_dist

# The Playwright version the UI's lockfile resolves, read out in a stage
# of its own. The lockfile names it twice, under `packages:` and
# `snapshots:`, so it is deduplicated before checking there is one. This stage reruns on every lockfile change, but it writes
# only the version, and BuildKit keys a COPY by the content it copies: the
# browser install below reruns only when that version moves.
FROM ubuntu:26.04 AS playwright_version
COPY datalib/ui/pnpm-lock.yaml /pnpm-lock.yaml
RUN sed -n "s/^  '@playwright\/test@\([^']*\)':$/\1/p" /pnpm-lock.yaml | sort -u > /playwright-version \
    && [ "$(wc -l < /playwright-version)" -eq 1 ] \
    && grep -qxE '[0-9]+\.[0-9]+\.[0-9]+' /playwright-version \
    || { echo "expected one '@playwright/test@X.Y.Z' entry in datalib/ui/pnpm-lock.yaml, found: $(cat /playwright-version)" >&2; exit 1; }

FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive

# perl + pkg-config + libssl-dev   native crates' build scripts (ring, onig_sys).
# lld               rustc on Linux defaults to the deprecated gold
#                   linker and warns; lld present means we can opt in.
# git               workspace_status.sh, crate fetches that vendor from git.
# gdb               a `datalib-step` whose exit stalls prints every thread's
#                   stack through it (datalib_step/lib/src/exit_watchdog.rs).
# rsync             `scripts/stage_runtime.sh`, which
#                   `//tools:stage_runtime_test` runs.
# sqlite3           the beeper extract shells out to the *stock* CLI
#                   (doltlite misreads stock type codes); libsqlite3-0
#                   alone does not carry it.
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        curl \
        gdb \
        git \
        gnupg \
        libsqlite3-0 \
        libssl-dev \
        lld \
        openssl \
        perl \
        pkg-config \
        python3 \
        python3-pip \
        rsync \
        sqlite3 \
        unzip \
        zip \
    && rm -rf /var/lib/apt/lists/*

# Node, the same major Bazel resolves in `MODULE.bazel`
# (`//tools:version_pins_test` holds the two in step), and latchkey at
# the same pin as the app. Playwright's installer below needs `npx`;
# everything else that runs Node under `bazel test` uses Bazel's own.
ARG NODE_VERSION
COPY --from=node_dist /usr/local/bin/node /usr/local/bin/node
COPY --from=node_dist /usr/local/lib/node_modules /usr/local/lib/node_modules
# The image's npm/npx are symlinks into node_modules; COPY of a named
# symlink copies its target instead, so they are made here.
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
    && ln -s ../lib/node_modules/corepack/dist/corepack.js /usr/local/bin/corepack \
    && test "$(node --version)" = "v${NODE_VERSION}" \
    || { echo "node is $(node --version), not v${NODE_VERSION}: NODE_IMAGE_DIGEST and NODE_VERSION moved apart" >&2; exit 1; } \
    && npm --version
ARG LATCHKEY_VERSION=3.34.0
RUN npm install -g "latchkey@${LATCHKEY_VERSION}" && npm cache clean --force

# Playwright's browsers + their OS libraries, for `//datalib/ui:e2e_test`.
# Both engines the suite drives: Chromium runs the bulk of it, WebKit the
# grid-bearing specs in the engine the Tauri app uses (WKWebView), where
# a collapsed AG Grid has shipped twice while every Chromium assertion
# passed. `run_e2e.sh` calls `playwright install` at test time, but
# `--with-deps` needs root and a package index, which a test action has
# neither of — so both engines are baked here and that call is a no-op.
#
# The version is the one `datalib/ui/pnpm-lock.yaml` resolves, read by the
# `playwright_version` stage above, so it has no pin of its own to drift:
# a different version would leave Bazel's Playwright looking for a
# browser revision that isn't here.
#
# The cache lands at /root/.cache/ms-playwright. GitHub forces
# HOME=/github/home for container steps, so `test.yml` points the suite
# at it with `--test_env=PLAYWRIGHT_BROWSERS_PATH`.
COPY --from=playwright_version /playwright-version /opt/playwright-version
RUN npx -y "playwright@$(cat /opt/playwright-version)" install --with-deps chromium webkit \
    && rm -rf /var/lib/apt/lists/* /root/.npm

# uv — `//:lint` drives ruff / pyright through it. The static binary from
# astral's image, the same way Node arrives above.
COPY --from=ghcr.io/astral-sh/uv:0.11.20 /uv /uvx /bin/

# bazelisk reads `.bazelversion` and downloads the matching bazel. Its
# download cache is pinned to a path outside $HOME so the bazel binary
# baked below is found whatever HOME a CI runner forces.
#
# The binary that drives every build in this image is verified against
# a sha256 pinned here, one per arch — the `.sha256` files beside the
# release assets come from the same place as the assets, so they only
# catch a bad download, not a substituted one. A bump moves the version
# and both digests together, or the build fails on the mismatch.
ARG BAZELISK_VERSION=1.31.0
ARG BAZELISK_SHA256_AMD64=37c6c243a5a0d2cb6a16a74012c108c47ae9eb5c0455251881e66e7f393a4ce1
ARG BAZELISK_SHA256_ARM64=202bd85dfd6b427187ffa0cf4892dbae7796ddd37a66f69c75519260492c4aaf
ARG TARGETARCH
RUN ARCH="${TARGETARCH:-$(dpkg --print-architecture)}" \
    && case "$ARCH" in \
            amd64) SHA="$BAZELISK_SHA256_AMD64" ;; \
            arm64) SHA="$BAZELISK_SHA256_ARM64" ;; \
            *) echo "unknown arch: $ARCH" >&2; exit 1 ;; \
        esac \
    && curl -fsSL -o /usr/local/bin/bazelisk \
        "https://github.com/bazelbuild/bazelisk/releases/download/v${BAZELISK_VERSION}/bazelisk-linux-${ARCH}" \
    && echo "${SHA}  /usr/local/bin/bazelisk" | sha256sum -c - \
    && chmod +x /usr/local/bin/bazelisk \
    && ln -sf /usr/local/bin/bazelisk /usr/local/bin/bazel
ENV BAZELISK_HOME=/opt/bazel/bazelisk

# Root, deliberately: no uid dance for the workspace bind mount on
# Docker Desktop (VirtioFS maps uids back to the host user), and CI
# container steps run as root regardless.
WORKDIR /workspaces/datalib

# The pre-fetched output base, for CI.
#
# A warm CI run spent most of its bazel time before the first action:
# every external repository — the Rust toolchain, rustfmt, Python, Node,
# ~300 crates — downloaded into an empty container and, mostly,
# extracted on 4 vCPUs (~77 s to "Analyzed"; the same analysis takes
# ~10 s with the repositories on disk). Fetching them here, into an
# output base at a fixed path, puts them in the image instead:
# `prepare-bazel` points CI's bazel at the same paths, the repository
# marker files validate, and nothing is fetched again.
#
# Both paths have to be pinned, not just the output base. Bazel 9 keeps
# fetched repositories in a contents cache under the output *user* root
# and symlinks `external/<repo>` into it, and that root defaults to
# `$HOME/.cache/bazel` — `/root` here, `/github/home` on a CI runner.
# With only the output base pinned, every entry looked absent from the
# runner's cache and was fetched again (measured: 157 downloads, 50 s,
# on the first invocation of a run). The downloaded archives are
# dropped afterwards — 0.7 GB the image would carry for nothing, since
# the extracted contents are what a run uses and a repository added
# after the build downloads its own. A bump to a
# toolchain or lockfile between image builds just refetches that delta,
# which is why lockfile changes do not rebuild the image and the tag
# build at each release is what keeps the delta small.
#
# The workspace is bind-mounted for the fetch, not COPYed, so the image
# does not carry the source and this layer's key is the command text
# (plus the mounted files it reads). `--batch` because BuildKit's RUN
# container is too small for a resident bazel server's JVM.
# `--lockfile_mode=error` so a stale MODULE.bazel.lock fails the image
# build here rather than every CI run that pulls it.
#
# Off by default: a local devcontainer keeps bazel's default output
# base under /root/.cache/bazel, which `devcontainer.json` puts on a
# named volume; only the CI publish passes `PREFETCH_OUTPUT_BASE=true`.
ARG PREFETCH_OUTPUT_BASE=false
# rules_python keeps its interpreter's bytecode in this directory, or, when
# it is unset, in one under $HOME. Bazel fetches a repository again when a
# variable its rule read has changed, and a CI runner's HOME is not this
# one, so unset it costs every run a download of Python.
ENV RULES_PYTHON_PYCACHE_DIR=/opt/bazel/python-pycache
RUN --mount=type=bind,source=.,target=/workspaces/datalib,rw \
    if [ "${PREFETCH_OUTPUT_BASE}" = "true" ]; then \
        bazelisk --batch --host_jvm_args=-Xmx2048m \
            --output_user_root=/opt/bazel/user-root \
            --output_base=/opt/bazel/output-base \
            fetch --lockfile_mode=error //... \
        && rm -rf /opt/bazel/output-base/execroot /opt/bazel/output-base/action_cache \
            /opt/bazel/user-root/cache/repos/v1/content_addressable; \
    else \
        bazelisk version; \
    fi

# Cache warmup for a LOCAL devcontainer: resolve and fetch the backend's
# external repositories into the default output base (the named volume
# in `devcontainer.json` inherits the image's contents on first
# creation), then compile it in opt mode into the disk cache, so the
# first interactive build skips straight to what was edited. Skip with
# `--build-arg WARM_BAZEL_CACHE=false` when iterating on this file.
ARG WARM_BAZEL_CACHE=true
RUN --mount=type=bind,source=.,target=/workspaces/datalib,rw \
    if [ "${WARM_BAZEL_CACHE}" = "true" ]; then \
        bazelisk --batch --host_jvm_args=-Xmx1024m fetch //datalib/backend/...:all \
        && bazelisk --batch --host_jvm_args=-Xmx4096m build //datalib/backend/...:all -c opt; \
    fi

ENTRYPOINT []
CMD ["bash"]
