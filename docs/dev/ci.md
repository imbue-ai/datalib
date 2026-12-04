# CI: GitHub Actions, Bazel and BuildBuddy

How the CI is wired, what each cache is for, how to read a slow run,
and what has been measured — in one place, so the next "CI feels slow"
starts from the numbers rather than from a hunch. The workflows are
`.github/workflows/*.yml`, the configs they use are in `.bazelrc`, and
a measurement's run ids are in its linked PR or issue.

The operational rules a contributor needs day to day are in
[`AGENTS.md`](../../AGENTS.md) § "Running tests"; this page is the
reference behind them.

## What runs where

**`test.yml`** is the merge gate. Every job runs on `ubuntu-latest`
(4 vCPU); the bazel ones run inside
`ghcr.io/imbue-ai/datalib_devcontainer`, named by digest:

- `cargo deny` — a RustSec and license scan of both Cargo lockfiles
  (`datalib/backend/deny.toml`, `datalib/tauri/deny.toml`), on the bare
  runner, with no bazel in it.
- `pnpm audit` — `pnpm audit --audit-level high`, devDependencies
  included, in every directory that holds a `pnpm-lock.yaml` (found with
  `git ls-files`, so a new tree is audited without editing the job),
  also on the bare runner. The devDependencies matter: they are what
  runs during the build, such as vite for the UI bundle, esbuild for `<vs-tree>` and
  the Tauri CLI in `datalib/tauri` that the signing job runs. An advisory
  is fixed by a bump or a pnpm `overrides` entry in that tree's
  `pnpm-workspace.yaml`, held to the 7-day burn-in
  ([`first_time_dev.md`](first_time_dev.md) § "Version policy").
- `bazel test //... (<shard>)` — five jobs, one runner each, that
  together run
  `bazel test -c opt --config=release --config=ci --nostamp --jobs=16 -- //... -//datalib/ui:e2e_test`.
  `tools/ci_test_shard.sh <shard>` prints the target patterns of each
  (§"The test job's shards" below). The `rest` shard also runs the repo
  hygiene lint first and the "No crate built a second time for a tool"
  check (below) after; the `fixtures` shard stages
  `//datalib/backend:bin` as a downloadable tarball. `bazel-test-gate`
  passes when all five do, and carries the check name the merge ruleset
  requires, `bazel test //...`. Everything but a `main` push adds `--config=pr-tests`, which
  builds our own crates at opt-level 1 and leaves third-party crates and
  doltlite's C at 3 (see "Every `rust_test` is a whole test binary"
  below); so a PR's tarball is not what a release ships.
- `e2e chromium`, `e2e sandboxes`, `e2e webkit` — the Playwright suite,
  one job per part. `//datalib/ui:e2e_test` is a `test_suite` of three
  tests, `e2e_chromium_test`, `e2e_sandboxes_test` and
  `e2e_webkit_test`, one per group of Playwright projects
  ([`testing.md`](testing.md) § "The Playwright suite runs in two
  engines"). Each is tagged `cpu:4`, the whole runner, so on one runner
  they would run one after another and hold every other test behind
  them. Each part has a runner of its own instead, and the slowest part
  sets the time. They
  are three tests rather than one so each also has its own 900 s
  timeout: whole, the suite took 600 to 850 s, and a slow runner timed
  it out two-thirds of the way through. `e2e-gate` passes when all three
  do, and carries the check name the merge ruleset requires, `bazel test
  //datalib/ui:e2e_test`. The test shards' patterns and the suite are
  complements (`//...` less that label, and that label), so a new test
  lands in a test shard without anyone choosing. On a run where the
  binaries the suite drives are not cached yet, every job compiles
  them; none waits for another.
- `bazel build :dist (musl static)` — the fully static release leg,
  plus `doltlite_link_test` against those binaries. Separate job so
  its ~80 s is not on the other one's critical path. The test's sync
  takes seconds; if it is still running after 45 s, the test prints each
  process still running, its step and what every thread is blocked in, then fails.
- `warm the contributor cache` — on a `main` push only; see "Two caches"
  below.

Each bazel job mounts the runner's unused preinstalls (Android SDK,
.NET, GHC) into its container, and `prepare-bazel`'s "Free the runner's
disk" deletes them when the runner starts with under 40 GB free. Some
runners have started with about 14 GB, and the image and the build have
left as little as 2.6 GB of it: under the pipeline's 10 GB
`[disk_space]` floor, so every test that syncs waited on `waiting for
disk space` until it timed out (2026-11-02). Every job measured from
2026-11-03 to 2026-11-17 started with about 80 GB free of 145 GB
instead, and deleting the preinstalls, which frees about 17 GB, took 50
to 130 s there; so a runner with room keeps them. The step prints
`df -h /` first. `prepare-bazel` also samples the free space every 10 s
for the rest of the job, and each bazel job ends with
`.github/actions/disk-low-point`, which prints the lowest it saw: the
number to judge the 40 GB threshold by.

A `pull_request` run builds **the merge of the PR into `main` as it
is at that moment** (`HEAD is now at … Merge <pr> into <main>` in the
checkout step), not the branch head. So when `main` moves, the PR's
next run re-executes whatever is unique to the PR *and* downstream of
what `main` changed, even though the PR did not. A `workflow_dispatch`
run builds the bare branch head; compare like with like before calling
a cache key unstable (#484's comments are the worked example).
`test.yml` also takes two dispatch inputs: `devcontainer_tag`, to run
against an image CI is not pinned to yet, and `remote_execution`, to
run the test job on BuildBuddy's executors (`--config=remote`).

**`devcontainer.yml`** builds and publishes that image
(`.devcontainer/Dockerfile`, `FROM ubuntu:26.04`): on every `v*` tag,
and on demand — not on pushes or PRs, since a build is ~8 min and
~2.5 GB and a release's worth of drift costs seconds. To try a
Dockerfile change early, dispatch it on the branch and then `test.yml`
with the `sha-` tag it prints. Every build is tagged `sha-<commit>`,
a tag build also `:X.Y.Z` and `latest`, once
`.devcontainer/smoke_test.sh` has analysed `//...` from the image
under a different path and HOME than it was built with, with zero
downloads. CI follows none of these tags, because a push to `main`
runs in this image holding the release org's write key: `test.yml` and
`cargo-update.yml` name it by digest, and `pin_release.py` moves them
to each release's image in the PR it prepares
(`release_steps.md` §"Pinning what people get by default"). To move CI
between releases, write the digest of a `sha-` tag into both. After each
push, `scripts/prune_devcontainer.py` deletes the older `sha-` builds,
keeping the newest six. It never deletes an image a release tag or
`latest` names, one a workflow pins by digest, or a manifest a kept
image lists: GHCR files each push as three versions, the tagged index
and, untagged, its image and its provenance. It is a workflow of its own
so that nothing in a release can keep it from publishing (#500).

**`release.yml`** runs on a `v*` tag: the runtime assets first
(the Node runtime `latchkey` runs from, which the binaries
fetch on first use — `runtime_fetch.md`; one per host platform) and the
CUDA module, then the five tarballs (macOS arm64,
Linux gnu and musl on x86_64 and aarch64), the notarized macOS app, and
the prod docker image and its `-cuda` variant, each checked by the doc
test (`datalib/docker/doc_test.sh`). Last, `attest` signs a build
provenance attestation for every asset and `publish-release` publishes
them. It does not build the CI image. The steps that
assemble the assets are scripts under `scripts/release/`, run by
`bazel test //...` before any tag runs them, and no job that builds
holds a write token or the signing key: `release_steps.md`.

The other workflows: **`reader-wheels.yml`** builds the
`imbue-datalib-reader` wheels and, on a tag, publishes them to PyPI
(`release_steps.md` §"The reader wheels"); **`cuda.yml`** builds what
CUDA adds to a release, on a PR that could change it
(`docker.md` §"The CUDA variant"); **`latchkey-auth.yml`** runs the
sign-in suite on a mac, nightly ([`testing.md`](testing.md) §"The
sign-in suite"); **`tzdata.yml`** goes red, weekly, when the tz
database the binaries bundle is older than IANA's latest;
**`codeql.yml`** runs CodeQL code scanning. It scans Rust only on `main`
and weekly, since Rust takes most of a run, so a Rust finding shows once
its PR has merged. It is not a required check. It replaces GitHub's
default setup, which has to stay off for its results to be accepted.

**`cargo-update.yml`** keeps `datalib/backend/Cargo.lock` current,
which Dependabot cannot (`.github/dependabot.yml` says why). Every
Monday it runs `cargo update` with the 7-day burn-in
(`first_time_dev.md` § "Version policy"; cargo's unstable
`-Zmin-publish-age`), leaves `libsqlite3-sys` out of the update,
where the doltlite patch expects it,
repins `MODULE.bazel.lock`, and opens or rewrites one PR from
`bot/cargo-update`. GITHUB_TOKEN opens that PR, and GitHub holds the
`pull_request` run of such a PR for a maintainer's approval
(`action_required`, no jobs), so the workflow dispatches `test.yml` on
the branch itself; the dispatch's checks carry the names the merge
ruleset requires. Dispatch it by hand to pick up a fixed advisory
before Monday.

**Neither image build pulls from Docker Hub.** Anonymous Docker Hub
pulls are rate-limited per IP, and a GitHub-hosted runner shares its IP
with other people's jobs, so the quota can be spent before a run starts
(v0.42.0's `docker-publish` failed on `toomanyrequests`). Both
workflows take Docker Hub images through Google's pull-through mirror,
`mirror.gcr.io`: the BuildKit image by name and digest (`lint_repo.py`
check 21 refuses a tag alone), and the
Dockerfiles' `FROM` lines through a registry mirror in
`setup-buildx-action`'s `buildkitd-config-inline`, so the Dockerfiles
themselves still name Docker Hub and build the same way on a laptop. A
new workflow that pulls a Docker Hub image does the same. A tag runs
its own tree, so a tag cut before the mirror landed (v0.42.0 and
earlier) still pulls from Docker Hub, and re-running its jobs cannot
change that.

**BuildBuddy** (`imbue.buildbuddy.io`) is the action cache, the build
event stream and the remote downloader for both `test.yml` bazel jobs.
`.github/actions/prepare-bazel` writes an API key into the gitignored
`.bazelrc.user` at run time, and `.bazelrc`'s `--config=buildbuddy`
turns it on. The image build sees none of it: `devcontainer.yml` never
runs `prepare-bazel`, `.bazelrc.user` is in `.dockerignore`, and what
the image bakes is public archives verified by sha256.

## The test job's shards

On one 4-vCPU runner, `bazel test //...` was bound by CPU: on a PR that
touched a crate many others link, about half the job went to compiling
our crates and linking each test binary again, and half to running the
tests those rebuilt, so the job took 15 to 30 minutes. Five runners do
that work side by side. `tools/ci_test_shard.sh` names each shard's
target patterns:

| shard | targets |
|---|---|
| `providers-a` | every other provider under `datalib/backend/etl/providers/` by name (the 1st, 3rd, …), each with its `_render` and `_config` crates |
| `providers-b` | the rest of `datalib/backend/etl/providers/` |
| `fixtures` | `//tests/...` and `//tools/...`: the tests that run the shipped binaries on the TNG fixture, and the release scripts' tests |
| `etl` | the rest of `//datalib/backend/etl/...`, and `//datalib/backend/datalib_step/...` |
| `rest` | `//...` less all of the above, less `//datalib/ui:e2e_test` |

Each shard takes its patterns less every earlier shard's, so the
shards never overlap and add up to the whole tree. A provider's crates
stay in one shard because they compile together; the providers
alternate between two shards because a split by halves put most of the
costly ones in the first half (773 s against 421 s). A crate both a
shard's tests link is compiled in each shard that misses it in the
cache, so the shards cost more runner-minutes than one job, not less.

To rebalance, read each shard's `bazel test` step time and its `N
processes: … linux-sandbox` line (§"Reading a run"), and move
a package pattern from the slowest shard to the fastest.

## Two caches: contributor and release

Bazel does not verify an action-cache hit, so whoever can write a
cache decides what a build reading it ships. So **a release reads no
cache** (`lint_repo.py` check 21), and two BuildBuddy *groups* (a group
is BuildBuddy's isolation unit: its own cache, its own keys) keep
`main`'s CI from replaying anything a laptop or a PR run wrote:

| group | key (GitHub secret) | writes | reads |
|---|---|---|---|
| contributor | `BUILD_BUDDY_API_KEY` | every laptop with the key, PR and dispatch runs of `test.yml` | the same |
| release | `BUILD_BUDDY_RELEASE_API_KEY`, in the `main-ci` environment | `test.yml` on a `push` to `main` — code that came through a PR (`--config=buildbuddy-release`; the rule is in [`security_posture.md`](security_posture.md) §"The settings this rests on") | the same |

Two BuildBuddy *organizations*, each on its own subdomain
(`imbue.buildbuddy.io`, `imbue-release.buildbuddy.io`): a key only
works against its own org's host, so `prepare-bazel` takes the key and
the config together. "Release" is only the org's name; nothing in
`release.yml` reaches it.

**A tag runs cold, and it costs little.** While a release read this
cache, `main`'s builds gave it little to hit: `main` builds only on
x86_64 Linux, so the aarch64 and mac legs got no hits at all. The two
x86_64 legs hit about 600 of their 2,100-odd actions (v0.46.0 to v0.49.0;
a leg's `INFO: N processes` line has the count) and took no less time
than the aarch64 Linux legs, 20 to 25 minutes, though those run on
different machines. A mac leg takes 25 to 30 minutes.

**A tag restores no repository cache either.** v0.49.0's mac legs
restored `setup-bazel`'s repository cache from an entry saved on `main`
by `latchkey-auth.yml`'s daily run, whose job compiles crates, and
bazel uses the extracted trees under that cache's `contents/` without
checking them ([`security_posture.md`](security_posture.md)). A release's
downloads come from their origins, each pinned by sha256, so a download
an origin refuses fails the leg rather than being served from a copy.

**`docker-image` keeps no layer cache.** Its two builds share only what
the job's own builder holds. `setup-buildx-action`, which would cache by
default, is told not to.

**What holds the write key.** `test.yml`'s jobs that run on a push to
`main` (the five test shards, the three e2e parts and the musl build) compile
with it in `.bazelrc.user`, where any build script can read it. What
that reaches, `main`'s CI and nothing that ships, is in
[`security_posture.md`](security_posture.md) §"What a build script can
do with that position".

**Only `main` can name the key.** It is a secret of the `main-ci`
environment, whose deployment branch policy allows `main` and nothing else,
so a workflow edited on a branch gets no such secret. Those jobs
ask for the environment on a push and for none otherwise, and `lint_repo.py`
check 21 refuses a job that names the key without it. The environment itself
is a repository setting: [`security_posture.md`](security_posture.md)
§"The settings this rests on".

**The two orgs are write-disjoint, so a third writer was needed.** A
main push writes the release org and a PR run writes the contributor
org, which means nothing wrote *main's tree* into the contributor org:
the first PR run after any merge that touched a shared crate rebuilt
everything downstream of it, however small the PR's own diff. #658's
run is the example —
a PR touching `http` and `ui` alone, 1677 s, 713 sandboxed actions, 141
tests executed. `test.yml`'s `warm-contributor-cache` job is the
missing writer: on a main push it runs the same two commands the PR
jobs run, with the contributor key, `continue-on-error` because its
only product is cache entries. It does not help a PR that edits a
widely-linked crate — that one rebuilds its own `rdeps` either way —
it removes the runs that were cold for no reason.

The release org exists and its read-write key is the environment's
secret; a second org means creating it from BuildBuddy's org switcher,
minting a key under its Settings → API keys, and `gh secret set
BUILD_BUDDY_RELEASE_API_KEY --env main-ci --repo imbue-ai/datalib`.

### The local gate and CI's cache

A laptop or cloud session with the contributor key reads and writes the
same org as a PR run, but it only gets CI's entries when its action
keys are CI's. A key holds the action's command line, its environment
and the digest of every input, so two things have to agree.

**The flags.** `bazelisk run //:precommit` (`scripts/run_checks.sh`)
passes CI's pull-request flags to each of its bazel calls when it runs
on x86_64 Linux and `.bazelrc.user` holds a BuildBuddy key:

| flag | why |
|---|---|
| `-c opt --config=release --nostamp --config=pr-tests` | the build mode of `test.yml`'s PR run and of `warm-contributor-cache`; any other mode is a different key for every action |
| `--test_env=PLAYWRIGHT_BROWSERS_PATH=/root/.cache/ms-playwright` | in every test's key, so a test CI passed is not run again |
| `--remote_download_minimal` | a hit's outputs stay remote unless a local action needs them (the same reason as in `build:ci`, below) |

It takes nothing else from `--config=ci`. `--lockfile_mode=error` is
left out because `//:lint_repo`, the gate's first step, already refuses
a `MODULE.bazel.lock` that bazel had to rewrite. `--disk_cache=` is left
out because a laptop's disk cache outlives the run; a cloud session's
`.bazelrc.user` turns it off itself. On a mac, or with no key, the gate
stays in fastbuild: there is nothing of CI's to reuse, and fastbuild
compiles faster. The cost on Linux: on a miss, opt compiles slower, and
the gate's outputs live in `bazel-out/k8-opt`, apart from the fastbuild
tree a plain `bazelisk test` uses, so a crate you just tested is
compiled again for the gate.

**The toolchains and the environment.** On Linux the C/C++ toolchain is
the hermetic LLVM one `MODULE.bazel` registers, not the machine's gcc,
and Rust's is pinned too, so the proc-macros and build scripts every
Rust compile reads come out byte for byte the same on CI's runner, in a
cloud VM and on a Linux laptop. Nor does an action's environment carry the caller's
`HOME`, on any host, which every C compile, genrule and test would
otherwise hold in its key (`/root` in a cloud session, `/github/home`
on CI, `/Users/<name>` on a mac); a test runs with `HOME` set to its
own `TEST_TMPDIR` (`.bazelrc`). So a cloud session, a Linux laptop and
CI's runner build the same keys from the same flags, and so do two
macs whatever their users are called. A mac uses Apple's toolchain,
never shares CI's entries, and is why the gate leaves it in fastbuild.

## The caches, and what each is for

**The BuildBuddy action cache** is the one that matters: on a warm run
of `main` every compile and test is a cache hit and the run executes
nothing. An action's key covers its toolchain, its environment and
every input it reads, so a Linux machine shares CI's entries when it
builds with CI's flags (§"The local gate and CI's cache" says what else
has to match). A mac builds with Apple's
toolchain, so a darwin-arm64 rustc action and CI's linux-x86_64 one
never share an entry: there the remote cache buys sharing with your own
other worktrees and machines, not a replay of CI's work.

**`--remote_download_minimal`** (`build:ci`, #497). A warm run has
~4400 cache hits; without this each hit's outputs were downloaded to
the runner (~320 thread-seconds, ~40 s of wall clock) and then written
a second time into a `--disk_cache` that dies with the container.
`minimal` fetches only what a local action or a test needs, and
`--disk_cache=` stops the copy. The tarball-staging step passes
`--remote_download_toplevel` on its own command line because it needs
real files. A failed test's log still reaches the runner — checked
with a deliberately failing test, not assumed.

**The pre-fetched output base in the image** (#500, #503). Without it
a warm run spends ~77 s before its first action downloading and, mostly,
*extracting* every external repository on 4 vCPUs; with them on disk
the same analysis takes ~16 s. The image's `bazelisk fetch //...`
puts them at `/opt/bazel/output-base`, and `prepare-bazel` points CI's
bazel there with `startup --output_base`. Two things about this that
are not obvious:

- **The user root has to be pinned too.** Bazel 9 keeps fetched
  repositories in a *repository contents cache* under the output user
  root (`$HOME/.cache/bazel/_bazel_root/cache/repos/v1/contents/…`)
  and makes `external/<repo>` a symlink into it. `HOME` is `/root`
  when the image is built and `/github/home` on a runner, so with only
  the output base pinned every entry looks absent from the runner's
  cache and is fetched again — measured at 157 downloads, 50 s, on the
  first invocation of every run, invisible to a smoke test run with
  `docker run`'s HOME=`/root`. Hence
  `--output_user_root=/opt/bazel/user-root` in the fetch, the smoke
  test and `prepare-bazel`, and the smoke test running under a
  different HOME.
- **Lockfile churn does not rebuild the image.** A stale pre-fetch
  degrades gracefully — bazel fetches only what the lockfiles added
  since — while `MODULE.bazel.lock` changed in 57 merges in one month.
  The tag build at each release is what keeps the delta small.

The downloaded archives are dropped from the image after the fetch
(0.7 GB the runner would pull for nothing); the extracted contents are
what a run uses.

**The remote downloader** (`--experimental_remote_downloader` in the
`buildbuddy` configs, with a local fallback) serves repository
downloads from BuildBuddy instead of the origin, so a repository added
after the image was built never reaches crates.io or GitHub from a
runner. The embedding model GGUFs are build actions rather than repositories
(`//third-party/embedding_models`, #499): fetched once per pin into the
action cache, with retries on HuggingFace's 429, and never moved on a
warm run.

**What is deliberately not cached:** a `--disk_cache` in CI (see
above), an `actions/cache` of the repository cache (tried — see
"Tried and rejected"), and any GitHub Actions cache of bazel's outputs
(the `test.yml` header records why: "Lost inputs no longer available
remotely" against rules_rust's `ExtractCargoTomlEnvVars` actions).

## Reading a run

Every bazel invocation prints its BuildBuddy link. From a job log:

```bash
gh api "repos/imbue-ai/datalib/actions/runs/<run-id>/jobs" \
  --jq '.jobs[] | select(.name=="bazel test //...") | .id'
gh api "repos/imbue-ai/datalib/actions/jobs/<job-id>/logs" > /tmp/ci.log
grep -oE 'https://imbue\.buildbuddy\.io/invocation/[a-f0-9-]+' /tmp/ci.log | sort -u
grep -E 'INFO: Elapsed time|processes:|Executed [0-9]+ out of' /tmp/ci.log
```

The log is served only after the job finishes. The three `grep`ped
lines are usually the whole diagnosis:

- `N processes: A remote cache hit, B internal, C local, D
  linux-sandbox` — **`D` is the real signal**; sandboxed actions are
  the ones that compiled or ran. A test job that says
  `processwrapper-sandbox` instead ran its tests with the network
  ([`testing.md`](testing.md) §"Tests run with no network").
- `Executed N out of M tests` — on a warm `main` this is 0.
- `Critical Path` — read with care. On a saturated 4-vCPU runner it
  is mostly time an action spent *waiting for a slot*: in one 1664 s
  run the "critical path" was a single 65 s test that waited 1270 s.
  It says the machine was full, not that a serial chain is that long.

**Check the queue first.** A run can be slow without doing anything:
compare the run's `created_at` with the job's `started_at`. Median
queue is seconds; the tail has been over an hour.

**A run with no jobs at all was cancelled while pending.** `gh run
view <id> --json jobs --jq '.jobs | length'` says `0`, and its
`updatedAt` is within seconds of the *next* run's `createdAt`. A
concurrency group holds at most one pending run, so a newly queued run
evicts the one already waiting — `cancel-in-progress: false` protects
only the run that is executing. So only PR runs share a group (one per
ref) and supersede one another; a push and a dispatch each get a group
of their own (`github.run_id`), because a `main` run evicted before it
starts is a commit whose actions never reach the cache `main`'s next run
reads (#674).

**Runs are bimodal.** A warm run executes 0 tests; a cold one, after a
change to a shared crate, rebuilds hundreds of opt-mode Rust actions
and re-runs most of the suite. A rising median means cold runs got
more frequent, not that anything got slower. The levers on a cold run
are its blast radius, the test targets that depend on a crate the
change touched, each of which is linked again and run again, counted
before pushing by the queries below; and what each rebuilt binary costs
(the next paragraph):

```bash
bazelisk query 'kind(".*_test", rdeps(//..., //datalib/backend/etl:datalib_etl))'
bazelisk query 'kind(".*_test", rdeps(//..., //datalib/backend/schema:datalib_schema))'
```

**Every `rust_test` is a whole test binary, and the binary is where the
cost is.** A Rust test crate is not a `cc_test` linking prebuilt
objects: rustc compiles the leaf crate, generates code for every
generic it instantiates from tokio, sqlx, serde and axum, and links
the whole stack — doltlite's C included — statically. On a `main` push
that is all at opt-level 3, so the cache it warms is the release's. A
PR run and the contributor-cache warm build our own crates at opt-level
1 instead (`.bazelrc`'s `pr-tests`): on a 4-vCPU runner code generation
is the bill, and a PR needs the code correct, not fast. An opt-only bug
then shows on the `main` push rather than the PR.
The rlibs underneath are cache hits; that last step is not, and a
shared-crate edit repeats it once per test target. So one binary per
`tests/*.rs` file is the expensive layout, and the tree uses one binary
per package instead (#664, #665); a module that needs its own tags or
its own process runs from that binary as a slice.
[`testing.md`](testing.md) § "A package's integration tests are one
binary" has the layout.

**A `[for tool]` suffix on a `Compiling Rust …` line is a second
copy** — the crate built in the exec configuration as well as the
target one, nothing shared. A `genrule` puts its `tools` there, so a
Rust binary a genrule runs goes in `srcs` (`:ingested_tng` and
`:ingested_tng_search_index` are the examples). Proc-macros and build scripts
run at build time by nature, so the crates they reach are the one
legitimate exec-config set. CI's "No crate built a second time for a
tool" step fails on anything else (`tools/check_tool_crates.py`, which
names the tool that pulled each crate in).

**Per-action detail** lives in the profile every invocation uploads
and in BuildBuddy's cache scorecard, both behind internal RPCs that
take the same API key:

```bash
# the invocation's events, including the profile's CAS address
curl -s -X POST https://imbue.buildbuddy.io/rpc/BuildBuddyService/GetInvocation \
  -H "x-buildbuddy-api-key: $KEY" -H 'Content-Type: application/json' \
  -d '{"lookup":{"invocationId":"<id>"}}'
# a blob by its bytestream:// address (the profile is command.profile.gz)
curl -s -X POST https://imbue.buildbuddy.io/api/v1/GetFile \
  -H "x-buildbuddy-api-key: $KEY" -H 'Content-Type: application/json' \
  -d '{"uri":"bytestream://imbue.buildbuddy.io/blobs/<hash>/<size>"}'
# every action-cache read/write, with hit/miss and which run wrote the hit
curl -s -X POST https://imbue.buildbuddy.io/rpc/BuildBuddyService/GetCacheScoreCard \
  -H "x-buildbuddy-api-key: $KEY" -H 'Content-Type: application/json' \
  -d '{"invocationId":"<id>","filter":{"mask":"cacheType,search","cacheType":"AC","search":"<target substring>"},"groupBy":"GROUP_BY_TARGET"}'
```

The profile's `action processing` events carry per-action durations
(including slot wait), `Fetching repository` and the `download` /
`download_and_extract` builtin calls say what a run fetched, and the
`CPU usage (total)` / `System load average` counters say whether the
box was saturated. The scorecard's `status.code` 5 is NOT_FOUND, and
`originInvocationId` on a hit names the run that produced it. Profile
blobs age out of the CAS after a few days. Input directory blobs are
not uploaded for cache-only builds, so an input tree cannot be diffed
that way — `--execution_log_json_file` on a probe run is how to see
every input digest.

**Flaky tests**: hitting "re-run failed jobs" replays the same commit,
so a commit with both a failure and a success flaked.
`scripts/flaky_tests.py --limit 400` groups runs by commit and names
the targets. It only sees flakes somebody re-ran, and GitHub deletes
logs after 90 days.

**A test log over 1 MB is not printed.** Bazel prints a failing
test's log into the job's console only when it is under 1 MB
(`--experimental_ui_max_stdouterr_bytes`); over that, the console says
`exceeds maximum size … skipping` and nothing else. A test that runs a
pipeline keeps the full output in a file under its undeclared outputs
and a short tail in its log. `ingested_tng_test` does this, and when
the run is red CI uploads its `outputs.zip` as `ingested-tng-outputs`.

## What has been measured

Warm runs unless noted; the `bazel test //...` invocation of the test
job, from that job's log. Each row's PR has the run ids.

| date | change | before | after |
|---|---|---|---|
| 2026-09-16 | fixture binaries built once, not in both configurations (#484) | cold run 1588 s | cold run 1289 s (−19%) |
| 2026-09-16 | `--remote_download_minimal`, no disk cache in CI (#497) | 142.7 s | 84.8 s |
| 2026-09-16 | qmd models as build actions (#499) | 84.8 s | 80.8 s, and 1.8 GB less transfer per run |
| 2026-09-17 | the image its own, with the pre-fetched output base (#500, #503) | 75.9 s; `Analyzed` at +72 s | 45 s; `Analyzed` at +16 s |
| 2026-09-18 | e2e runfiles carry the embedding model alone (#550) | runs that execute the e2e suite: 349–463 s, with a 1.8 GB download of two models the suite never loads on the serial tail (~20 s quiet, ~60 s under load) | 376 s; no model download. A transfer cut inside the noise on a quiet day — the runs where the tail was 60 s were the ones where BuildBuddy was busy |
| | test job wall clock, warm | ~250 s | ~144 s |
| 2026-09-22 | `datalib/backend/http`'s 14 integration-test targets become 2 (#664) | for those targets: 447 s of `Compiling Rust bin`, 254 s of `Clippy`, 290 s of `Testing` | 39 s, 5 s, 24 s. The before run's box was saturated (713 sandbox actions) and the after run's was idle, so read it as "~10x, direction certain, factor approximate". The merged 13-file binary compiles in 23 s where each 1-file binary took 20–50 s: the per-file content is nearly free, the per-binary link is the whole cost |

| 2026-10-09 | the Playwright suite in a job of its own (#1139) | from dispatch to the last test job done, median: 1565 s after a one-line change to `datalib_etl` (n=3), 614 s after a change to one e2e spec (n=5), 163 s with nothing changed | 974 s (n=3), 488 s (n=5), 156 s |
| 2026-12-01 | `bazel test //...` over five shards, and the slowest tests made cheaper | the `bazel test //...` job after a one-line change to `datalib_etl`: 1294, 1707, 1662 s; dispatch to the last job done: 1667 s (third run) | slowest shard: 949 s (four shards, before the test changes), 773 s, 616 s; dispatch to the last job done: 865 s, now bounded by `e2e sandboxes` and the musl build (both ~830 s) |

The container pull (`Initialize containers`) is 55–75 s and is the
largest fixed cost left. Dropping the archives from the image brought
it back to within 7 s of the old, smaller image; pushing the layers
zstd-compressed instead of gzip (#506) took a further ~5 s off the
test job's pull (64 s → 56–60 s, two runs) and cut the *push* in
`devcontainer.yml` from 189 s to 47 s.

## Tried and rejected

- **A persisted repository cache via `actions/cache`** (#496, closed).
  The hit worked, but the test job's cache is 6.3 GB and restoring it
  took 91 s against the 58 s of fetching it saved: net +33 s. A
  lockfile change would also have paid a ~5 min upload. The image's
  pre-fetch is the same idea with the bytes in a layer instead, where
  they cost ~7 s.
- **The models as actions, for speed** (#499). They were fetched in
  parallel with the Rust toolchain and were never analysis's critical
  path; −4 s. Kept for the transfer, not the time.
- **Larger GitHub runners.** Billed even on public repos; a 16-core
  box modelled at ~$160/month for a cold run at 47% of today's
  (#324's comments).
- **Rebuilding the image on pushes and PRs.** Lockfile changes alone
  would have meant 67 builds in a month at ~8 min and ~2.5 GB each,
  and even Dockerfile-only triggers fire on every review iteration; a
  stale pre-fetch costs only the delta, so a release's cadence is
  enough.

## Next levers, in the order they are worth trying

1. **The jobs that now set the time.** With the test job in shards
   (§"The test job's shards"), a run after a change to a shared crate
   ends when `e2e sandboxes` and `bazel build :dist (musl static)` do,
   each about 830 s. Both ran 130 to 190 s slower beside the shards
   than beside the single test job, in each of the two runs measured;
   why is not known. Each job added is another runner per run and
   another chance to lose DNS to BuildBuddy.
2. **BuildBuddy remote execution** (`--config=remote`): −34% on a cold
   run, measured in #324, left dispatch-only pending the free tier's
   cache-transfer quota — which #497 and #499 have since cut by most
   of what a warm run moved. Measured again beside #1139's runs, on
   the `datalib_etl` change: 496 s and 604 s against the runner's
   1565 s, once the executors' cache held the tree (the two runs
   before that rebuilt ~2700 actions and took ~25 min each). In all
   six runs `//datalib/backend/applets:applet_unittests` timed out at
   300 s on the executors; on a runner it takes ~30 s. That is the
   thing to explain before this can gate anything.
3. **A warm runner.** GitHub-hosted runners are fresh VMs, so the
   image pull (55–90 s) and the analysis (16 s) are paid every job.
   BuildBuddy's hosted CI runners keep the bazel server and its caches
   between runs, which removes both; self-hosted runners do the same
   at the cost of a machine. Either is a cost decision, not a config
   change.
4. **Blast radius** — what a cold run has to rebuild, and a design
   question per crate (the `rdeps` numbers above are what each costs).

## Locally, you are probably not on the remote cache

Two things hide this: `.bazelrc` gives everyone a machine-wide disk
cache (`~/Library/Caches/bazel-disk-cache`), which makes local builds
feel fast for actions *you* have built before; and the remote cache
needs `.bazelrc.user`, which is gitignored and per-workspace —
`try-import %workspace%/.bazelrc.user` resolves to the worktree root,
so a file in `datalib/` is invisible to every `.claude/worktrees/*`
clone. The `processes:` line shows which: a run on the remote cache
says `remote cache hit`; a local run without the key never does.

Keep one real file outside the repo and symlink it in:

```bash
mkdir -p ~/.config/datalib && chmod 700 ~/.config/datalib
cat > ~/.config/datalib/bazelrc.user <<'EOF'
common --remote_header=x-buildbuddy-api-key=<your-key>
build --config=buildbuddy
EOF
chmod 600 ~/.config/datalib/bazelrc.user
for d in . .claude/worktrees/*/; do
    ln -sfn ~/.config/datalib/bazelrc.user "$d/.bazelrc.user"
done
```

Not in `$HOME/.bazelrc`: the `buildbuddy` config exists only in this
repo's `.bazelrc`, and every other workspace on the machine would fail
with "Config value 'buildbuddy' is not defined". `--config=remote` is
CI-only for the same reason the cache shares nothing with a mac:
toolchains are resolved on the client, so driving Linux executors from
a mac hands them a darwin toolchain.
