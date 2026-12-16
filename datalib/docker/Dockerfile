# Datalib — production runtime image.
#
# Ships the release tarball whole — the binaries (`datalib-pipeline`,
# `datalib-step`, `datalib-http`, `datalib-migrate-config`,
# `datalib-applet`, `datalib-doltlite`, `latchkey-curl-router`,
# `curl-impersonate`) and the `latchkey` launcher — plus the
# release's runtime asset unpacked beside them as `runtime/` (Node plus
# the lockfile-pinned `latchkey` package tree the binaries resolve
# beside themselves), so users register services and run syncs
# from a single container with no Node, npm or npx in the image and
# nothing fetched at run time — and a pre-baked demo data library to
# try first.
#
# Not built from source: this image consumes the per-triple Linux assets
# already produced by `.github/workflows/release.yml`. The build context
# must contain, per arch:
#
#     dist/amd64/datalib-x86_64-unknown-linux-gnu.tar.gz
#     dist/amd64/runtime-x86_64-unknown-linux-gnu.tar.gz         (+ .sha256)
#     dist/arm64/datalib-aarch64-unknown-linux-gnu.tar.gz
#     dist/arm64/runtime-aarch64-unknown-linux-gnu.tar.gz        (+ .sha256)
#
# and, for the CUDA variant only (`--build-arg CUDA=12`, amd64):
#
#     cuda/rootfs-cuda-libs.tar   cuBLAS 12, at usr/local/lib/datalib-cuda/
#     cuda/rootfs-ggml-cuda.tar   opt/datalib/lib/libggml-cuda.so
#
# (scripts/release/stage_cuda.sh stages them, and stage_docker_context.sh
# roots them at /).
#
# plus `demo/` (the TNG library's archive, its config and the curated
# stores, which datalib/docker/stage_demo.sh stages), and
# `gemma-NOTICE`, third-party/embedding_models/NOTICE, which goes beside
# the embedding models.
# `scripts/build_docker.sh` stages all of it locally; the docker-image job
# in `release.yml` stages its architecture's assets and the library from
# that run's artifacts.
#
# Everything runs as `datalib`, uid and gid 1000, whose home is /root
# (see the user step below). Bind mounts at runtime (see
# docs/user/docker.md), which uid 1000 must be able to write:
#   /root/.latchkey                latchkey credentials store
#                                  (RW for `auth set` / `services register`;
#                                  may be RO for `datalib-pipeline`).
#   /data                          the user's data root: config.toml, one
#                                  directory per source, the indexes under
#                                  unified_grid_and_search_index/, the server's state
#                                  under system/.
#   /import                        (convention, not required) whatever
#                                  local export a file-backed source
#                                  reads, mounted read-only.
#
# Also baked in: a demo data library at /opt/datalib/demo, the TNG
# library, synced at build time — see the demo step near the bottom.
#
# The devcontainer (`.devcontainer/Dockerfile`) does NOT build on this
# image: it is its own `ubuntu:26.04` image with the Bazel toolchain,
# published by `devcontainer.yml` independently of releases. The two
# share their Node major and latchkey pin through
# `//tools:version_pins_test`, and nothing else.

# `none` is the image everyone pulls; `12` is the CUDA variant,
# `<version>-cuda`, for a machine with an NVIDIA GPU and for Modal
# (docs/dev/docker.md § "The CUDA variant").
ARG CUDA=none

FROM ubuntu:26.04 AS os

ENV DEBIAN_FRONTEND=noninteractive

# Runtime deps only:
#   ca-certificates  TLS roots for HTTPS calls the binaries make
#   curl             debugging + healthchecks, and the system curl the
#                    router curl execs for hosts that need no
#                    impersonation (the others go to our bundled
#                    `curl-impersonate`)
#   tini             PID 1 that reaps zombies and forwards signals; the
#                    Rust binaries don't fork, but the pipeline spawns
#                    the bundled `node` for latchkey and we want
#                    SIGTERM to flow through cleanly
#   openssl          used by datalib-entrypoint.sh to generate the
#                    latchkey encryption key on first run
#
# No libsqlite3-0: doltlite is statically linked into the release binary
# via //third-party/doltlite:sqlite3 + the libsqlite3-sys crate
# annotation in MODULE.bazel. If you see "libsqlite3.so: cannot open
# shared object file" at runtime, the sqlx feature in
# datalib/backend/Cargo.toml regressed from `sqlite` to
# `sqlite-unbundled` — see the comment block on the sqlx dep there.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        openssl \
        tini \
    && rm -rf /var/lib/apt/lists/*

# The app parses whatever a person's mail and files hold, so nothing in
# the container runs as root: everything runs as `datalib`, uid and gid
# 1000, the id the first user on most Linux desktops has, so a folder
# such a user mounts is already writable. Ubuntu's stock `ubuntu` user
# holds that id and goes.
#
# Its home stays /root, a path and nothing more: every `docker run` a
# person has written mounts `/root/.latchkey`.
#
# The bind-mount targets are made here so empty-dir mounts behave
# predictably and an unmounted run still has somewhere to write.
RUN set -eux; \
    if id ubuntu >/dev/null 2>&1; then userdel --remove ubuntu; fi; \
    if getent group ubuntu >/dev/null; then groupdel ubuntu; fi; \
    groupadd --gid 1000 datalib; \
    useradd --uid 1000 --gid 1000 --home-dir /root --no-create-home \
        --shell /bin/bash datalib; \
    mkdir -p /root/.latchkey /root/.cache /data; \
    chown datalib:datalib /root /root/.latchkey /root/.cache /data; \
    chmod 0755 /root
ENV HOME=/root

# The embedding model and its image projector (about 865 MB), fetched by
# this release's `datalib-step pull-models` from their pinned HuggingFace
# revisions and sha256-verified into the models folder under `HOME`'s
# `.cache`, `/root/.cache/datalib/models`: the same table the `embed` and
# `embed_images` steps and the search applet check. The folder under
# `.cache` is the binary's to choose, so the stage reads back the one it
# filled: a pull request's `cuda` workflow builds this image from the last
# release's binaries, which may keep the models in another. So search
# by meaning, of text and of pictures, works with nothing fetched, here and
# in a Modal Sandbox, which has no network.
#
# Laid out under /models-root and copied in with `--link`, as the CUDA
# archives are added below, so that the layer sits under everything a
# release changes and a pull of the next release reuses it while the pins
# stay put. Its digest is the hash of every byte of the layer, owners,
# modes and times included, so every entry gets a fixed owner, mode and
# time: uid and gid 1000 and 0755, as the `os` stage gives `/root` and
# `/root/.cache` (this layer's entries for them replace that stage's), and
# a time in 1970. `pull-models` runs again once the times are set: it
# hashes each model once more and rewrites the stamp it keeps beside it
# with the new time, so a container does not hash the models again.
# `.github/workflows/cuda.yml` holds this layer's digest across two builds,
# as it does the CUDA layers'.
FROM os AS models
ARG TARGETARCH
COPY dist/${TARGETARCH}/ /tmp/release/
COPY gemma-NOTICE /tmp/gemma-NOTICE
RUN set -eux; \
    tar --no-same-owner -xzf /tmp/release/datalib-*-linux-gnu.tar.gz -C /tmp/release \
        --wildcards '*/datalib-step'; \
    step="$(find /tmp/release -mindepth 2 -maxdepth 2 -name datalib-step -print -quit)"; \
    test -x "$step"; \
    XDG_CACHE_HOME=/models-root/root/.cache "$step" pull-models; \
    set -- /models-root/root/.cache/*/models; \
    test "$#" -eq 1 && test -d "$1"; \
    dir="$1"; \
    # The model is Google's EmbeddingGemma 2, under Apache 2.0, whose text
    # travels with it (the tarball's `licenses/gemma/` holds the same).
    install -m 0644 /tmp/gemma-NOTICE "$dir/NOTICE"; \
    find /models-root -exec touch -h -d @1 {} +; \
    XDG_CACHE_HOME=/models-root/root/.cache "$step" pull-models; \
    find /models-root -exec touch -h -d @1 {} +; \
    chown -R 1000:1000 /models-root/root; \
    find /models-root -type d -exec chmod 0755 {} +; \
    find /models-root -type f -exec chmod 0644 {} +; \
    rm -rf /tmp/release /tmp/gemma-NOTICE; \
    ls -laR --time-style=+%s "$dir"

FROM os AS with-models
COPY --link --from=models /models-root/ /

FROM with-models AS cuda-none

# cuBLAS and the CUDA module, below everything a release changes, with
# `--link`, which builds each layer apart from the ones under it, so that a
# pull of the next release can reuse the ~700 MB. Each archive is rooted at
# /, so every directory in its layer comes from the archive with a fixed
# time: one `ADD` makes for its destination would carry the build's clock
# and a new digest every release. `.github/workflows/cuda.yml` holds the
# pushed layers' digests across two builds over different Ubuntus
# (docs/dev/docker.md § "The CUDA variant"). NVIDIA's container
# runtime passes in the driver (libcuda.so.1) and nothing else, so cuBLAS
# ships here; datalib-step finds the module in /opt/datalib/lib/.
FROM with-models AS cuda-12
ADD --link cuda/rootfs-cuda-libs.tar /
ADD --link cuda/rootfs-ggml-cuda.tar /
ENV LD_LIBRARY_PATH=/usr/local/lib/datalib-cuda/cublas

# The app without the demo: what `.github/workflows/cuda.yml` builds
# (`--target app`) over the latest release's binaries, which cannot run a
# newer demo config.
FROM cuda-${CUDA} AS app

# Everything below is the release tarball and the entrypoint. A
# contributor in the devcontainer builds the binaries from source with
# Bazel, and `bazelisk build //third-party/doltlite:doltlite` is the
# shell they should use, so
# that it matches the tree they are editing rather than the published
# tag they inherited.

# Stage the matching per-arch tarball and runtime. `TARGETARCH` is
# supplied automatically by `docker buildx` (amd64 | arm64). The build
# context must contain `dist/<arch>/datalib-*-linux-gnu.tar.gz` and
# `dist/<arch>/runtime-*-linux-gnu.tar.gz` with its `.sha256` — see the
# top-of-file comment for how they get staged.
#
# We use a glob in COPY so the caller doesn't have to thread the version
# string through as another ARG; there is exactly one tarball per arch
# dir, named with the workspace version that release.yml just built.
#
# The tarball's top dir becomes /opt/datalib as-is (binaries, the
# `latchkey` launcher), with symlinks onto PATH, and the runtime asset
# — checked against the sha256 the release published beside it —
# unpacks into /opt/datalib/runtime/: the binaries look for `runtime/`
# beside their canonical path before consulting `runtime.manifest`,
# and the launcher resolves its own link before looking. Nothing here
# is npm-installed, and nothing is fetched when the container runs.
ARG TARGETARCH
COPY dist/${TARGETARCH}/ /tmp/release/
RUN set -eux; \
    tar --no-same-owner -xzf /tmp/release/datalib-*-linux-gnu.tar.gz -C /tmp/release; \
    staged="$(find /tmp/release -maxdepth 1 -type d -name 'datalib-*-linux-gnu' -print -quit)"; \
    test -n "$staged"; \
    # Into /opt/datalib rather than onto it: the CUDA variant has put the
    # module in its lib/ already.
    mkdir -p /opt/datalib; \
    cp -a "$staged/." /opt/datalib/; \
    rm -rf "$staged"; \
    (cd /tmp/release && sha256sum -c runtime-*-linux-gnu.tar.gz.sha256); \
    mkdir /opt/datalib/runtime; \
    tar --no-same-owner -xzf /tmp/release/runtime-*-linux-gnu.tar.gz -C /opt/datalib/runtime; \
    rm -rf /tmp/release; \
    for bin in datalib-pipeline datalib-migrate-config datalib-step datalib-applet \
               datalib-http latchkey-curl-router curl-impersonate \
               datalib-doltlite latchkey; do \
        test -x "/opt/datalib/$bin"; \
        ln -sfn "/opt/datalib/$bin" "/usr/local/bin/$bin"; \
    done; \
    # The doltlite shell, for poking at a store by hand:
    #   docker exec -it … doltlite -readonly \
    #       /data/<group>/ingest/entities.doltlite_db "SELECT * FROM dolt_log();"
    # The tarball's copy links the same amalgamation the pipeline writes
    # with, so the shell and the stores in /data cannot disagree about
    # the format. The bare `doltlite` name stays as a symlink: it is
    # what docs/dev/doltlite.md's recipes type.
    ln -sfn /usr/local/bin/datalib-doltlite /usr/local/bin/doltlite; \
    test -x /opt/datalib/runtime/node/bin/node; \
    # Smoke: --version on the one binary that supports it. datalib-http
    # takes a positional DATA_ROOT and clap rejects --version before parsing
    # anything else, so we can't use it the same way here.
    datalib-pipeline --version; \
    doltlite --version; \
    /opt/datalib/runtime/node/bin/node --version; \
    # The CUDA variant: with cuBLAS beside it, the module may want nothing
    # but the driver, which a builder without a GPU lacks.
    if [ -e /opt/datalib/lib/libggml-cuda.so ]; then \
        missing="$(ldd /opt/datalib/lib/libggml-cuda.so | awk '/not found/ {print $1}' | sort -u)"; \
        echo "libggml-cuda.so lacks: ${missing:-nothing}"; \
        test -z "$missing" || test "$missing" = libcuda.so.1; \
        test -s /opt/datalib/licenses/CUDA-NOTICE.md; \
        test -s /opt/datalib/licenses/nvidia/cudart/LICENSE; \
        test -s /usr/local/lib/datalib-cuda/licenses/nvidia/cublas/LICENSE; \
    fi; \
    # The demo library is the one place under /opt the app writes.
    install -d -o datalib -g datalib /opt/datalib/demo

# The binaries and the runtime above stay root's and read-only to the
# app; from here on, everything runs as the app's user.
USER datalib

# The models the `models` stage put in place are this release's pins, and
# their stamps still match: a check that fetches nothing, fails on a
# missing or wrong model, and fails if it had to hash one again, which
# every container would then do too.
RUN DATALIB_NO_FETCH=1 datalib-step pull-models \
    && test -z "$(find /root/.cache/*/models -newermt @2)"

# Nothing is fetched at run time: what the image ships is all it runs.
# Every first-use fetch datalib makes (the embedding model, the Node
# runtime, a package) is refused under this switch, naming what was
# missing.
# `-e DATALIB_NO_FETCH=0` lets it fetch (docs/dev/docker.md). The server
# and the runner hand it to a step or an applet only where
# DATALIB_CHILD_ENV names it.
ENV DATALIB_NO_FETCH=1 DATALIB_CHILD_ENV=DATALIB_NO_FETCH

# Entrypoint shim that bootstraps `LATCHKEY_ENCRYPTION_KEY` from a
# per-bind-mount key file before exec'ing the user's command. See the
# script header and docs/user/docker.md for the security model.
COPY --chmod=0755 entrypoint.sh /usr/local/bin/datalib-entrypoint.sh

FROM app

# --- The demo data library ------------------------------------------
#
# The TNG library (tests/fixtures/README.md §"Start here"), the one
# `bazelisk run //datalib:dev_tng` opens: every source's raw stores from
# the fixture build, the files the file-reading sources read under
# `inputs/`, and Picard's curated contacts and mutes
# (tests/fixtures/curated/), staged into the build context by
# datalib/docker/stage_demo.sh and unpacked here. The sync renders and
# indexes all of it, so `datalib-http /opt/datalib/demo` has something
# to show the moment the container starts. docs/user/docker.md walks a
# first-time user through it, and datalib/docker/doc_test.sh checks
# that walkthrough against the built image.
#
# Every step runs, the search index's keyword index and embeddings
# included, so search by words and by meaning both work the moment the
# demo starts and every step on the Manage screen has run. The sources
# that read files read them again; the rest keep what their raw stores
# hold (`common.download = false`).
# No `--now`: the run record is stamped at build time, so the
# Dashboard's "Synced …" reads as a real past time.
#
# This layer is also the one smoke test that runs the shipped
# pipeline end to end: a tarball whose datalib-pipeline or datalib-step
# cannot read the fixtures, migrate the stores or render them fails the
# image build here.
COPY --chown=datalib:datalib demo/ /opt/datalib/demo/
RUN set -eux; \
    sh /opt/datalib/demo/unpack.sh /opt/datalib/demo; \
    datalib-pipeline sync /opt/datalib/demo; \
    datalib-pipeline check /opt/datalib/demo; \
    datalib-doltlite -readonly /opt/datalib/demo/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite \
        "SELECT count(*) FROM search_documents;" | grep -qv '^0$'; \
    datalib-doltlite -readonly /opt/datalib/demo/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite \
        "SELECT provider, count(*) FROM datalib_nodes GROUP BY 1;" \
        | tee /dev/stderr | grep -q .

# LATCHKEY_CURL points latchkey at the router curl (which hands
# marked requests to the impersonator sibling; datalib-step also sets
# this internally via sibling resolution, but exporting it means a user
# running `latchkey curl ...` directly inside the container goes
# through the same curl — add `-H 'X-Imbue-Impersonate: 1'` to make
# such a request impersonate).
ENV LATCHKEY_CURL=/usr/local/bin/latchkey-curl-router

WORKDIR /data

EXPOSE 8731

# `datalib-http` binds 127.0.0.1 by default, which inside a container is
# the container's own loopback — `-p` publishes the container's external
# interface and so can never reach it. Every documented `docker run` had
# to carry `-e DATALIB_BIND=0.0.0.0:8731` to undo that.
#
# This widens nothing outside the container: 0.0.0.0 here is the
# container's network namespace, and what the host exposes is still
# decided entirely by `-p` (`-p 127.0.0.1:8731:8731` stays loopback-only).
# Override for a different port with `-e DATALIB_BIND=0.0.0.0:<port>`.
ENV DATALIB_BIND=0.0.0.0:8731

# Even short-lived commands need `datalib-entrypoint.sh` because
# every documented use case touches latchkey, and latchkey aborts with
# "No encryption key available." if `LATCHKEY_ENCRYPTION_KEY` isn't
# set. That includes:
#   * `latchkey services register` / `auth set` / `auth list` directly;
#   * `datalib-pipeline` (whose download steps shell out to `latchkey curl`);
#   * `datalib-http`, ditto for any authenticated upstream fetch.
# The entrypoint reads the per-bind-mount key file (or provisions one
# on first run — see the script header) so users don't have to remember
# `-e LATCHKEY_ENCRYPTION_KEY=...` on every `docker run`.
#
# tini in front of it reaps zombie subprocesses (latchkey runs under the
# bundled `node`) and forwards SIGTERM cleanly to the long-lived
# `datalib-http` case. Cheap enough to keep for short-lived runs too.
#
# No default CMD: this image is multi-entrypoint (`datalib-pipeline`,
# `datalib-http`, `latchkey`), and forcing one would just make
# `docker run <img> latchkey ...` more awkward.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/datalib-entrypoint.sh"]
