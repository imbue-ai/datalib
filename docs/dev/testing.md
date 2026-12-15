# Testing

Everything in this repo is tested through Bazel. This doc is a map of the
test surface.

## Source of truth: `bazelisk test //...`

"Build green" means `bazelisk test //...` passes — nothing less. It runs the
Rust unit + integration tests, the cross-language goldens, the `//:lint`
gate (ruff / pyright / vue-tsc / prettier / zizmor, all sandboxed), and the Playwright
e2e suite, the same way CI does. Formatting is checked in every language,
never fixed by the gate: `bazelisk run //:rustfmt -- <file or directory>...`
for Rust (it runs the aspect's rustfmt with the aspect's flags, and works
from a checkout whose path has spaces, which `@rules_rust//:rustfmt` does not),
`uv run ruff format .` for Python, and `pnpm exec prettier --write .` from
`datalib/ui` for TypeScript and Vue — `.prettierrc` sets 100 columns and
`.prettierignore` keeps it to what `//datalib/ui:format_test` checks. Bazel's action cache makes re-runs cheap, so for a
tight inner loop narrow the *bazel* invocation to what you're touching
(e.g. `bazelisk test //datalib/backend/etl/...`). Bazel is the only
supported build/test driver — don't shell out to `cargo` / `pnpm`, which
bypass (and never warm) the cache and can disagree with CI.

The complete local gate is `bazelisk run //:precommit` (the hygiene lint,
`//:lint`, a `build //...` for the fmt and clippy aspects, and every
hermetic test). On x86_64 Linux with a BuildBuddy key it passes CI's
pull-request flags to every one of those, so it can reuse the entries CI
wrote and CI can reuse its; elsewhere it builds in fastbuild, and so
does a plain `bazelisk test //...`. Which flags and why:
[`ci.md`](ci.md) §"The local gate and CI's cache". Never put `--test_tag_filters=-manual,-external` on the
full run: `-external` silently drops `//datalib/ui:e2e_test`. Coverage:
[`/docs/dev/coverage.md`](/docs/dev/coverage.md); why a run was slow:
[`/docs/dev/ci.md`](/docs/dev/ci.md).

## Tests run with no network

Every sandboxed action in a `bazel test` reaches loopback and nothing
else (`.bazelrc`'s `--sandbox_default_allow_network=false`). So code
that calls home, ours or a library's, fails a test instead of passing
it: the connection is refused before anything is sent. A test that
needs a fake service starts one on `127.0.0.1`.

- **A target tagged `requires-network` keeps the network.** Give the
  tag only to a target that has to reach a real host; say which host,
  and why, beside it.
- **A `no-sandbox` target is not blocked**, since nothing wraps it.
- **Name lookups still answer on a mac**: `darwin-sandbox` refuses the
  connection, not the DNS query.
- **On Linux only `linux-sandbox` blocks the network.** Where it cannot
  run (inside a Docker container without `--privileged`, say), bazel
  falls back to `processwrapper-sandbox` without saying so, and that
  blocks nothing. `//tools:network_blocked_test` connects to `1.1.1.1`
  and fails when it gets through, so a run that went unblocked is red.
  CI's test containers run `--privileged` for this.

The setting is not part of a test's cache key, so a pass cached from a
run with the network would still count. `DATALIB_TEST_NETWORK=blocked`
in `.bazelrc` is: every result cached under it was run blocked.

A step whose `network` is `"none"` is held by the runner as well
([config model](config_model.md) § "What a step may reach: `network`"),
in a test too, with one difference on a mac: macOS cannot start a
sandbox inside another, and `darwin-sandbox` is one, so `.bazelrc` sets
`DATALIB_OUTER_SANDBOX=1` on a mac's tests and the runner then starts a
step's command as it is. Bazel's sandbox still blocks the network
there. The runner's own hold is tested by
`//datalib/backend/step_sandbox:step_sandbox_unittests`, which is
`no-sandbox` for that reason. On Linux the seccomp filter stacks on
Bazel's sandbox, and a step with `"none"` cannot reach even a fake
service on `127.0.0.1`: give its entry `network = "any"`.

## Updating insta goldens (`.update` targets)

`bazel test` runs in a sandbox, so `INSTA_UPDATE=always` would write new
`*.snap`s where you can't review them. Every insta-using `rust_test` has a
sibling `.update` target (via the `insta_update` macro in
[`/tools/insta.bzl`](/tools/insta.bzl)) that you invoke with `bazel run`.
It runs the test with the test's own `env` and `data`, so nothing is
listed twice:

```bash
bazel run //datalib/backend/unified_grid_and_search_index:unified_grid_and_search_index_tests.update
bazel run //datalib/backend/etl/providers/slack:slack_tests.update
```

The wrapper sets `INSTA_WORKSPACE_ROOT=$BUILD_WORKSPACE_DIRECTORY`, which
only exists under `bazel run` and resolves to the source tree, so new
`.snap` files land where `git status` shows them. Always review the diff
before committing. The same wrapper regenerates a golden that is not an
insta snapshot: a test that writes its file when `INSTA_UPDATE=always` is
set and compares otherwise (`//datalib/backend/datalib_step:ingest_methods.update`
is one). The live tests need `LATCHKEY_CURL` pointed at the router curl,
never the impersonator (`docs/dev/curl_impersonate.md`).

A package's integration tests share one binary (below), so its
snapshots are named for that binary and the whole package has one
`.update`: `slack_tests.update` refreshes the goldens of every module
in `tests/slack_tests/`. Where a package also has a `live` module, its
goldens come from the network, so the two are separate runs:
`<p>_tests.update` carries `test_args = ["--skip", "live::"]` and
`<p>_live.update` carries `test_args = ["live::"]`.

One golden watches what search sees: `datalib_step`'s
`index_text.update` rewrites `tests/step_tests/snapshots/*index_text*`,
the text the index draws of every fixture document, one file per source
(`datalib-step index-text`). A diff there is a change to what is indexed
and embedded; read it as one, since it re-embeds what it touches.

When adding an insta-using test, declare a sibling `.update`:

```python
load("//tools:insta.bzl", "insta_update")

rust_test(
    name = "my_render_test",
    data = [":tng_fixture"],
    env = {"MY_FIXTURE_DIR": "datalib/.../fixtures/my_api"},
    ...
)

insta_update(
    name = "my_render_test.update",
    test = ":my_render_test",
    test_args = ["--ignored"],  # only if the test is #[ignore]'d
)
```

## A package's integration tests are one binary

`tests/<name>/main.rs` with a `mod` line per file, one `rust_test`
named `<name>` over `tests/<name>/*.rs`. Not one target per file: a
`rust_test` is a whole opt-mode link of everything the crate reaches,
which is most of what a test here costs, and a shared-crate edit pays
it once per target ([`ci.md`](ci.md) § "Reading a run" has the
measurement).

Two things follow from sharing a process:

* **Anything process-global is shared.** An environment variable
  one test sets is every test's ([`AGENTS.md`](/AGENTS.md) §"Tests wait
  on the observable, never on the clock" says what to do instead).
  Playback is not one. A **tape** is a test's recorded HTTP
  responses, one file per request at `<dir>/<service>/<key>.json`,
  which `datalib_etl_web::playback` replays in place of the network.
  A test points the future it
  runs at its own tape with `datalib_etl_web::playback::scope`, which is
  task-local, and `DATALIB_HTTP_PLAYBACK` is for a step run as a
  process. A tracing subscriber is the same story from the other side:
  four of `datalib/backend/http`'s modules each install the process's
  only one, so each runs as a slice (below).
* **insta names a snapshot after the module path.** The goldens live in
  `tests/<name>/snapshots/` and are called
  `<name>__<module>__<snapshot>.snap`. Keep the target name equal to
  the directory name, because cargo discovers `tests/<dir>/main.rs`
  under that name too and the two must agree on the path.

A test that cannot share — a different `tags` (`no-sandbox`,
`requires-network`), or a process-global it must own — still compiles
into the binary, as a module run by a slice.

### Slices: one binary, a process per module

`tools/test_slice.bzl`. The package's `rust_test` skips the module by
name, and `rust_test_slice` is a test target of its own that runs
exactly that module from the same binary, in its own process, with its
own `tags`, `data` and `env`. One dict in the BUILD file feeds both
halves, so the skip and the slice cannot drift apart:

```starlark
_SLICES = {"server_log_test": "server_log::"}

rust_test(name = "http_tests", args = skip_slices(_SLICES), ...)

rust_test_slice(
    name = "server_log_test",
    filter = _SLICES["server_log_test"],
    test = ":http_tests",
)
```

A slice fails when its filter matches no test, so renaming the module
cannot leave it green and empty. `datalib/backend/http` is the example:
six slices over one binary — four that own the tracing subscriber,
`applet_tests`, which is `no-sandbox` and `requires-network`, and
`watch_os_test`, which is `exclusive` because the OS delays its file
events when the disk is busy. Only a test
that needs a different `manual` or `external` tag, or a binary of its
own on purpose, stays a separate `rust_test` (`http`'s `shutdown_test`
runs the real server binary).

### The `live` module

A provider's live test — the one that talks to the real service through
`latchkey` — is a module named `live` in the same binary, not a target
of its own. Its tests are therefore named `live::<fn>`, the `rust_test`
carries `args = ["--skip", "live::"]`, and a sibling `live_run` target
(`tools/live.bzl`) runs exactly what that skips:

```bash
bazel run //datalib/backend/etl/providers/claude:claude_live
```

`bazel run`, because a `bazel test` of the same target would still apply
its `--skip`, and because these tests need the invoking shell's
environment — the host keyring, and `LATCHKEY_CURL` pointed at the
router curl. The gain is that the live code compiles with the rest of
the package's tests instead of in a link of its own, and still breaks
the build when it stops compiling.

**Not `#[ignore]`.** That is one flag for the whole binary and
`insta_update`'s `test_args = ["--ignored"]` already spends it on tests
that are ignored for the ordinary reason
(`//datalib/backend/dag:manual_e2e_live_sync_golden`). Two meanings in
one binary would be indistinguishable.

### A file or folder that will not open

A test of what a source does with a file it cannot open, or a folder it
cannot list, sets the mode to `000`. Root opens it anyway, and CI's
container runs as root, so on Linux such a test is ignored, visibly,
rather than passing having checked nothing:

```rust
#[tokio::test]
#[cfg_attr(target_os = "linux", ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user")]
async fn a_file_that_will_not_open_is_a_row() {
    // …
    set_mode(&locked, 0o000);
    assert!(std::fs::read(&locked).is_err(), "this user reads a mode-000 file");
```

It runs on a Mac. The `assert!` is the precondition: a test run as
root with `--ignored` fails on it rather than skipping the rest. Root
opens any file and lists any folder whatever its mode; staging the
error as root would mean dropping the process's capabilities, which no
test here does.

## The Playwright suite runs in two engines

`//datalib/ui:e2e_test`'s projects (see
[`/datalib/ui/playwright.config.ts`](/datalib/ui/playwright.config.ts)):

* **`chromium`** — every spec that leaves the config alone, against
  the one shared fixture root.
* **`chromium-<spec>`** — one project per spec that rewrites its
  config (`CONFIG_MUTATING` in `tests/e2e/config-mutating.ts`: the
  `data-sources-*` specs and a few more), each against a backend and
  root of its own, so no two specs ever share a queue.
* **`webkit`** — the grid-bearing specs only, listed by `testMatch`.
* **`warmup`** — the search model's cold load, paid once before `chromium`
  and `webkit` start.

Bazel runs them as three tests, each with its own timeout, and
`//datalib/ui:e2e_test` is the `test_suite` of all three:
`e2e_chromium_test` runs `warmup` and `chromium`, `e2e_sandboxes_test`
the `chromium-<spec>` projects, and `e2e_webkit_test` `warmup` and
`webkit`. `DATALIB_TEST_E2E_PART` tells `playwright.config.ts` which
part it is, and it starts only that part's backends; unset, as under
`bazel run //datalib/ui:e2e`, it runs everything. A new spec lands in a
part by the project it lands in, with nothing to choose.

The `webkit` project exists because the Tauri desktop app renders in a
**WKWebView**, not Chromium, and the two engines disagree about layout in a
way that has shipped twice. WebKit resolves a child's percentage `height`
against the parent's *specified* height, so `height: 100%` under a
flex-sized parent that declares no height of its own computes to `auto` and
a grid root collapses — to 2px of border in the sources card's case
(`ui/src/cards/SourcesCard.ce.vue`). Chromium resolves against the flexed
height and looks perfect.

**What this means for how you assert.** Every row and header stays in the
DOM through that collapse, so row locators match, `toHaveCount`
passes, and the user sees nothing. A test only catches it if it measures
geometry — `expectGridPainted` in
[`/datalib/ui/tests/e2e/grid-helpers.ts`](/datalib/ui/tests/e2e/grid-helpers.ts)
is that assertion (bounding-box height > 100px). Reach for it whenever a
spec's real subject is "this is on screen".

Adding a spec that renders a grid? Add its filename to the `webkit`
project's `testMatch`, or it runs in Chromium only. Note that WebKit is
also stricter about `loading="lazy"` iframes: it will not load one far
below the fold, so scroll it into view first. And do not drive a native HTML5 drag with `page.mouse` in a
spec the `webkit` project runs: Playwright's WebKit on macOS turns it into
a native drag session that it sometimes loses under load — the page gets
`dragstart` and one `dragenter`, then nothing, not even `dragend` on the
release — while CI's Linux WebKit drives it fine, so the failure is
mac-only. Dispatch the drag events by hand around a real press and
release; [`run-log.spec.ts`](/datalib/ui/tests/e2e/run-log.spec.ts)
shows the shape.

Browser binaries are **not** Bazel inputs — chromium and webkit both come
from the host's Playwright cache (`~/Library/Caches/ms-playwright` on a
mac) via `env_inherit = HOME`, and `run_e2e.sh` runs `playwright install`
for both first so a cold cache self-heals. That network reach is what the target's
`requires-network` tag is for. Making the browsers real Bazel inputs is a
separate project.

### Running one spec, and running it several times

`bazelisk run //datalib/ui:e2e -- <playwright args>` runs the suite
from the source tree with every backend the config spawns; `--project
<name>` and `--grep <pattern>` narrow it. To hunt a flake, repeat it:

```bash
bazelisk run //datalib/ui:e2e -- --project chromium-data-sources-sync --repeat-each 3 --workers 1
```

**`--repeat-each` needs `--workers 1`.** Without it Playwright spreads
the copies across workers, and a config-mutating spec then runs beside
a copy of itself on the same backend and root: the copies rewrite each
other's config and start each other's syncs, and the failures read as
the spec's own, not as a collision.

### It is a CI merge gate

`.github/workflows/test.yml` runs each part in a job of its own, and
`e2e-gate`, green only when all three are, is the check the merge
ruleset requires ([`ci.md`](ci.md) §"What runs where"). Two things make
it work in the CI image:

* **The embedding model is a bazel input.** A build action
  (`//third-party/embedding_models`) fetches it into the remote cache, and
  it reaches the e2e suite and the fixture's index genrules as runfiles;
  the image has no `/root/.cache/datalib/models`. The e2e suite runs on
  the runner itself, so its runfiles *are* downloaded before it starts,
  which is why it takes the embedding model alone: it is all a search
  loads. `run_e2e.sh` links it into a models folder of its own and
  names that folder in `DATALIB_MODELS_DIR`, and sets
  `DATALIB_MODELS_NO_FETCH` so the runner fails a step whose model is
  missing instead of downloading it.
* **`--test_env=PLAYWRIGHT_BROWSERS_PATH=/root/.cache/ms-playwright`.**
  GitHub forces `HOME=/github/home` for container steps, while the image
  bakes its browsers under `/root`; without the flag `run_e2e.sh`'s
  `playwright install` re-downloads ~400 MB of chromium + webkit every
  run.

Each part is `no-sandbox` + `requires-network` + `cpu:4` and takes two
to five minutes on CI, so unlike the rest of a warm `main` run it is
real work on the critical path rather than a cache replay. It catches what a build
cannot: in #252 a Vite 8 `outDir` change let the `dist` action succeed
with an empty output, and this suite was what said so (60 tests
reporting "UI bundle not embedded in this binary").

### It needs a `long` timeout, and that is not slack

Each part sets `timeout = "long"` (900 s). Bazel's default for a test
with no `size` or `timeout` is `medium`, **300 s**, and a part has
needed more than a third of that on a slow runner. Bazel enforces the
ceiling but does not wait for it, so the larger budget costs nothing.
Whole, the suite took 600 to 850 s on CI and once timed out at 900 s,
which is why it is three tests.

### Writing a spec that does not flake

The page under test keeps changing on its own. The Manage grid is drawn
again after every remount, whenever `system/supervisor.sqlite`
changes, and on a
clock, and a real `datalib-pipeline` runs the syncs. A month of CI
(September 2026) had about a hundred flaky e2e failures, and nearly all
of them were one of two mistakes: the test looked at the page between
two drawings, or it expected to catch a state the backend was free to
leave. The rules below are how to avoid both.

**Assert with a retrying expectation.** `await expect(locator).toHaveText(…)`,
`toBeVisible()` and `toHaveAttribute()` keep retrying until they match or
time out, and so does `expect.poll(fn)`. `expect(await locator.textContent())`
reads the page once. Keep the one-shot form for values that cannot move
under you: an API response, a number the test computed, or a reading a
helper has already waited for.

**Read a Manage row through the row helpers.** `statusOf`, `stampOf`,
`lastSuccessOf` and `readRow` in
[`grid-helpers.ts`](/datalib/ui/tests/e2e/grid-helpers.ts) wait for the
row to be drawn, then return what that one drawing showed. A `null` from
`stampOf` therefore means the step never ran, and never that the row was
not drawn yet; a reader that returned `null` for both would let a test
that expects `null` pass without looking at anything. Inside a
poll that has to keep going through a redraw, use `sampleRow`, which
returns `null` for "not drawn". A step under a closed group is never
drawn, so call `expandGroup` first; `readRow` says so when it gives up.
The rule for any new helper: **a reader must not return the same value
for "absent" and "not there yet".**

**Type into a search field with `typeInto`, never `fill`.** Every
search bar is a CodeMirror editor (`ui/src/search/`). In WebKit,
Playwright's `fill` leaves it as it was and reports no error, so a
spec that fills one waits on a search that never starts.
`typeInto` in [`grid-helpers.ts`](/datalib/ui/tests/e2e/grid-helpers.ts)
selects what is there and types over it, and the field's
`data-query` attribute is what to assert on. The toolbar's box then waits
for Enter: `runSearch` does both, and `typeInto` alone is for a spec about
what is offered while typing.

**Take related values from one drawing.** Two separate reads can
straddle a redraw. For example, the status from before a sync can sit
beside the stamp that sync just wrote, which reads as the sync having
stopped. `sampleRow` reads every cell in one pass. Likewise, once a poll
has matched, use the value the poll saw rather than reading again:
`readRow` and `untilRowFinishesNewRun` both do this.

**Hold a state before asserting it.** `Running`, `Queued` and a toast are
states the page passes through, and a fast step on a fast runner can
finish between two samples. CI failed about two dozen times on "expected
Running, got Succeeded". Either hold the step in that state until the
test lets go — the taped sources replay recorded HTTP, and `hold()` /
`release()` in the `data-sources-*` specs make every replayed request
wait while a file exists — or assert the end state instead. A banner is a passing
state too: "Queued a sync for …" comes down when its request closes, and
a sync nothing holds (the local PDF folder) can close before the check
for the banner first looks. When a banner only stands for something
else, wait for that thing instead: `start()` in
`data-sources-control.spec.ts` waits for the `POST /api/requests`
response rather than the banner.

**Hold what the page is still loading when the next step can lose to
it.** A page keeps working after it first paints: the search grid loads
further pages of rows and scrolls to keep its top row in place when one
lands. On a fast runner that is over before the test's next step; on a
loaded one it lands in the middle of it. A menu that closed on every
grid scroll then closed before the test could click in it.
`page.route` can hold the request until the step is set up and release
it after, which turns "usually first" into "always this order" and is
how `grid-search-bar.spec.ts` checks the menu survives the page.

**Drive the app, not a gesture, when the gesture is not what is under
test.** A hand-driven header drag failed 23 times in one day; the
run-log spec groups through the panel's API instead. When
a click is the subject, retry the click and its visible effect as a pair
(`pickRowMenu`, `run-log.spec.ts`'s `rightClick`), because the row the
click landed on can be replaced by a redraw. Retry only as far as what
the click itself shows. An entry that writes, such as Remove or Reset,
shows its result only once the server answers, which on a loaded runner
took longer than one attempt's two seconds. The retry then went back for
a row the write had removed, and failed five times on `main` in two days.
Such an entry asks a confirm first, so pick it with
`pickRowMenuAndConfirm`: it stops retrying once the confirm is asked,
and the spec then waits for the server's answer.

**Compare like with like.** The run log's line counter counts the lines
*loaded*, not the lines in the log: after a load it holds the newest
page plus whatever has arrived since. Two counts taken either side of a
reload therefore compared how long each had been open, and failed as
538 < 569 once the log outgrew a page (#835). Before comparing a reading
from before an action with one from after it, check that both measure
the same thing. A store's size on disk is not what it holds: a doltlite
store can carry up to 1 MiB of zeros that a later sync gives back, so
"a document more" is a row count, not a bigger file
([`doltlite.md`](doltlite.md) § "Disk space and `dolt_gc`").

**Unroute a response rewrite before the page closes.** A `page.route`
handler that calls `route.fetch()` to edit the real answer is waiting on
the backend, and the page keeps asking — the Manage screen refetches its
rows whenever the server says they moved. When the test ends with one of
those in flight, Playwright throws `route.fetch: Test ended` outside any
test, the worker dies, and the next test on it reports "did not run". A
spec that rewrites responses adds
`test.afterEach(({ page }) => page.unrouteAll({ behavior: "ignoreErrors" }))`,
as `problems-grid.spec.ts` does. A handler that only fulfills or aborts
never waits, so it needs none.

**Fill the config editor with `fillConfigEditor`.** A read of the config
landing just as `fill` has selected the old text drops the selection, and
the fill then goes after that text.

**To find what a spec takes for granted, slow every answer down.** Repeating
a spec on a quiet machine rarely shows a race. A temporary fixture that delays
each backend answer by a random 0–400 ms shows many at once: export a `test`
from a scratch file with `base.extend`, give it an `auto` fixture that does
`context.route(/\/(api|applet|data)\//, …)` with the delay and then
`route.fallback()`, and point the specs' imports at that file. Leave
`search-warmup.setup.ts` as it is, or its timeout stops the run. A routed
request loses its `sec-fetch-*` headers, so `links-from-elsewhere` and
`document-sandbox` fail for that reason alone. This found a real bug as well
as loose specs: Add source writing a config that held nothing but the new
source.

The suite runs with no retries (`playwright.config.ts` sets none), on
purpose: a flake turns the run red and gets fixed rather than hidden. To
hunt one, repeat the spec (§"Running one spec, and running it several
times") or `bazelisk test //datalib/ui:e2e_<part>_test --runs_per_test=N
--local_test_jobs=1` for the part that holds it. `scripts/flaky_tests.py` lists the targets that
went red and then green on the same commit.

## The sign-in suite

`//datalib/ui:e2e_auth_test` drives the wizard's latchkey flows
against the real latchkey, curl router and browser, with the
third-party sites faked. It is `manual`, not part of the merge gate; run it with
`bazelisk run //datalib/ui:e2e_auth`, and CI runs it nightly on macOS
(`.github/workflows/latchkey-auth.yml`). What is real and what is faked:
[`tests/e2e_auth/README.md`](/datalib/ui/tests/e2e_auth/README.md).

## The downloaders against fake services

`//datalib/backend/etl/fake_services:fake_services_tests_*` (one crate,
run as several targets with test-name filters, since its tests run one at a
time within a process) run the real
`slack`, `linear`, `email` (Gmail) and `calendar` (Google) downloads
against the fake Slack, Linear and Google of
[imbue-ai/fake-services](https://github.com/imbue-ai/fake-services),
through the real latchkey. Where a playback test answers each request
from a tape the test wrote, these tests seed a service with a small
Starfleet workspace and let the fake answer as the real one would: Linear
validates every query against Linear's own public schema, each service
keeps the real one's rate limits, and an update between two syncs is
what a later sync has to notice. A test may also mark a phase with a
fault schedule per service (`Fakes::mark_phase_with_faults`): from that mark
the service answers every Nth request with its own rate limit refusal
and `Retry-After`, its own transient server error, or an HTML error page
with a 503. That is how the retries of the shared HTTP loop
(`datalib/backend/etl/web/src/http.rs`) are tested against each
service's real error shapes: `Fakes::assert_each_fault_retried` and
`Fakes::assert_each_refusal_waited_out` read the access log for the
sends that followed each fault. They are where a downloader's reading of a service's contract
is checked, and they are what found the reply-edit gap in the Slack
download (`an_edited_reply_in_a_quiet_thread_is_not_re_read` holds the
download to what INGEST.md documents, and should turn around when the
gap is closed).

The harness is `datalib_fake_services` (`datalib/backend/etl/fake_services/src/lib.rs`):
`Fakes::start` stages the pinned launcher and its packages out of the
runfiles, serves the seeds on loopback ports, stores each seed's token
in a latchkey store of its own and points `LATCHKEY_CURL` at the fake's
`curl_shim.sh`. latchkey reads all of that from the process environment,
so the binary runs its tests one at a time (`--test-threads=1`) and a
`Fakes` holds a process-wide lock while it lives. The fake-services
commit and its npm packages are pinned in `MODULE.bazel` and
`third-party/fake-services/` (its README says how to bump them).

## Watching a sync stream

[`data-sources-streaming.spec.ts`](/datalib/ui/tests/e2e/data-sources-streaming.spec.ts)
is the one spec that watches a sync *while it runs*, and the place to
look when the question is "does streaming actually reach the screen".
Two API-backed sources (`chatgpt`, `claude`) replay playback tapes
behind an after-seal hold: each download runs to its first checkpoint
and waits there until the spec releases it. While they wait the
spec waits for the Explore grid — opened before the sync and never
touched again — to show rows, and for the Pipeline table to show every
download, the render behind it and the index behind both reading Running
in one reading. Nothing upstream can finish while the hold is in place,
so both are states to wait for rather than frames to catch. A delay on
every request cannot promise that: on a busy runner a download can end
before its first rows reach the grid.

```bash
bazelisk run //datalib/ui:e2e -- --project chromium-data-sources-streaming
```

Three pieces make that possible, and each is small:

* `DATALIB_HTTP_PLAYBACK_DELAY_MS` beside `DATALIB_HTTP_PLAYBACK`
  ([`playback.rs`](/datalib/backend/etl/web/src/playback.rs)): a replayed request
  waits that long before it answers. Playback only; a fixture that
  answers instantly hides everything that depends on a download taking
  time. Its sibling `DATALIB_HTTP_PLAYBACK_HOLD` names a file: while it
  exists no replayed request is answered at all, and removing it lets
  the download run on. That is what a spec uses when it has to *act* on
  a download in flight (`data-sources-control.spec.ts` adds and stops
  sources beside one) — a hold is released when the spec is done, where
  a delay is a window that a slow runner can miss.
  `DATALIB_HTTP_PLAYBACK_HOLD_SEALED` is the same, except a request waits
  only once its process has sealed a checkpoint, so a download publishes
  something before it waits; the streaming spec uses it.
  `DATALIB_HTTP_PLAYBACK_OFFLINE` names a file too: while it exists every
  replayed request fails as an offline machine's does (curl exit 6), so
  a test can take the network away mid-run
  (`datalib_step`'s `step_tests/offline.rs`). A Rust test sets the same
  four on its scope (`Playback::delay`, `hold`, `hold_sealed`,
  `offline`). None of them reaches a step through the runner unless
  `DATALIB_CHILD_ENV` names it: the runner hands a step only the
  variables it lists, and it lists no switch only a test sets
  (`datalib/backend/env/src/lib.rs`). `playwright.config.ts` and
  `run_sync_pipeline.py` name theirs.
* The tapes come from `datalib-step synthesize`, run by `run_e2e.sh` at
  startup over the checked-in `chatgpt_api` / `claude_export` fixtures —
  the same call `tests/fixtures/run_sync_pipeline.py` makes.
* The spec's root is **not** the materialized TNG fixture: those tapes
  hold the same conversations the fixture already indexed under
  `chatgpt-api` / `claude-api`, and entity ids are provider-global, so
  against that root the index sees every one as already indexed and
  skips it. `playwright.config.ts` writes it a bare root instead — the
  index group and the applet, no data.

To watch the same thing by hand, against any root, run the runner
directly with the two variables set and named in `DATALIB_CHILD_ENV`,
and a short cadence in the config:

```bash
bazelisk build //datalib/backend:bin //datalib/backend/datalib_step:datalib_step
step=bazel-bin/datalib/backend/datalib_step/datalib_step
echo '{"fixture_path": "'$PWD'/datalib/backend/etl/providers/chatgpt/tests/fixtures/chatgpt_api"}' > /tmp/synth.json
$step synthesize chatgpt --name chatgpt --params-file /tmp/synth.json --out /tmp/tapes
DATALIB_HTTP_PLAYBACK=/tmp/tapes DATALIB_HTTP_PLAYBACK_DELAY_MS=1500 \
DATALIB_CHILD_ENV=DATALIB_HTTP_PLAYBACK,DATALIB_HTTP_PLAYBACK_DELAY_MS \
  bazel-bin/datalib/backend/bin/datalib-pipeline sync <root>
```

with `DATALIB_STEP_CHECKPOINT_CADENCE = "2"` in that config's `[env]`
table and a `chatgpt` group whose ingest step's params are
`[steps.params.api]`. The NDJSON on stderr shows the chain: a
`checkpoint` from the ingest, a `step_start` for its render within
milliseconds, and one for `unified_grid_and_search_index/unified_grid_and_search_index` right after.

## Bazel-fetched test data (`lightroom`)

`//datalib/backend/etl/providers/lightroom:real_catalogs` ingests four real
Lightroom catalogs and asserts the incremental diffs between them. The
catalogs are **fetched, not vendored**: `http_file` entries in
`MODULE.bazel`, pinned by upstream commit sha *and* sha256, sourced from
[`thadd3us/lightroom_db_diff`](https://github.com/thadd3us/lightroom_db_diff).
~7 MB that would otherwise sit in this repo's history forever.

This is the pattern to copy when a test needs real binary input that is
too big to check in: Bazel's repository cache makes the download one-time
per machine per pin, so it stays an ordinary `bazelisk test //...` target
rather than a manual script. Tag it `requires-network` — once fetched the
test is hermetic, but a cold cache has to reach the network, and the tag
is what makes that honest.

Regenerate the checksums after a re-pin with:

```bash
curl -sL <url> | shasum -a 256
```

## Manual e2e live-sync golden

`//datalib/backend/dag:manual_e2e_live_sync_golden` runs the whole pipeline
against **real** provider APIs and snapshots what it produces. It is the only
test that catches render-side drift against real payloads — upstream shape
changes, schema-projection bugs, timestamp fabrication, attachment-handling
gaps — with a human-reviewable diff.

Manual and host-bound: it needs latchkey credentials for Thad's accounts, so
only that host can run it. Never runs on CI (`manual` + `external` tags).

Its config, file-based source data, and golden snapshots live in the private
`data_liberation_manual_e2e_test_data` directory, outside this repo — it holds
slightly sensitive personal data. Point `DATALIB_MANUAL_E2E_DIR` at it (the
runner defaults to `~/data_liberation_manual_e2e_test_data`).

`dag.toml` names the files its sources read relative to the library
(`path = "sources/takeout"`), and the bake copies that directory's
`sources/` into the root it syncs, so a bake reads the inputs of the
checkout `DATALIB_MANUAL_E2E_DIR` names and no other. A `path` that is
absolute or starts with `~` fails the bake before it fetches anything.

Each pass runs at the real time, since some upstreams answer only for a
while back from now (Google Chat's change feed: 28 days). So two bakes
differ where a source reads a window that moves with today: a calendar's
occurrences gain the days that entered it and lose the days that left.

```bash
datalib/backend/dag/manual_e2e_run.sh --config   # validate config only: offline, no creds
datalib/backend/dag/manual_e2e_run.sh            # bake: run the pipeline, write new goldens
```

**There is no compare mode, on purpose.** These snapshots are a diff to
read, not a gate to pass. They record what real upstreams looked like at
the last bake, and upstream moves whether or not our code does — so a
comparison run spends three full pipeline passes and real API quota to
report a diff that was always going to be accepted. The test refuses to
start without `INSTA_UPDATE` set to a writing mode, before it fetches
anything, so the waste can't happen by accident.

The snapshots are for a person to read. The other checks do fail the
run, and are why the exit code still means something: every step must succeed,
the `data_root` layout is asserted, and run 3's content-stability check
is a plain `assert!`. Those hold in update mode exactly as they would in
compare mode.

Read the bake with `git diff` in `$DATALIB_MANUAL_E2E_DIR` — it is a git
repo, and the commit message is where the triage goes (deliberate /
accidental / noise, per cluster).

Both start by upgrading `dag.toml` as `datalib-http` would
(`datalib_migrate_config::upgrade_unattended`): the bake runs
`datalib-pipeline`, which loads a config but never upgrades one, so a rename
the app makes on sight would otherwise fail the bake. The bake writes the
upgraded text back over `dag.toml`, so the rename shows in the data repo's
diff; a rewrite that refuses fails it by name.

Start with `--config`. It parses the config, builds the graph, and round-trips
every step's params against the provider schemas in seconds, without touching
the network. Every provider's config schema is `deny_unknown_fields`, so a
misplaced knob fails here rather than during the live run.

The test makes three pipeline runs, each asserting something different:

1. **Cold** — snapshots the produced data tree, one `.snap` per file
   (each group's `ingest/`, `render_markdown/` and, for a time-series
   source, `render_time_series/`, plus the time-series index), one per
   document a render store holds, as the store spells it, at
   `<group>/render_markdown/<id>.md`, a manifest, and
   the layout invariants. A snapshot of a file the bake no
   longer writes is deleted, and so is the folder of a group that is no
   longer in the root, which is what renaming a group leaves. Then it
   opens the curated stores it laid over the root before the run, the
   `datalib_curated/` checked in beside the config (your contacts, the
   problems you muted), as their applets would, and checks they fit the
   data: every contact and linked handle finds rows, a merged contact
   finds what its survivor does, `from:me` covers the "me" contact's
   handles, every mute names a problem the root has, and every link
   under *Home* finds what it names
   ([`curated_overlay/README.md`](../../datalib/backend/curated_overlay/README.md)).
   It snapshots each store and what each reaches (`overlay.snap`), and
   the Library tree with every level opened as the app opens it, *Home*
   and a person's labels included, each place's items counted by kind
   (`library_tree.snap`, from `datalib-applet tree --counted`; the TNG
   golden of the same tree names them).
2. **Incremental** — re-runs against the now-populated `data_root` and
   snapshots each source's `sync_runs.summary`, whose `deltas` prove the run
   didn't re-fetch the world. A broken-incrementality regression shows up as
   `deltas.<table>.added` back at first-run scale. Every download
   writes its `sync_runs` row, a file-backed one's included.
   It also asserts that no store's `problems` table changed: run 1's
   problems are still standing, and a problem recorded again unchanged
   keeps its row.
3. **`reset`, then sync** — empties the store and re-downloads it, then
   asserts the content tables come back byte-identical. This is what catches a
   per-fetch field leaking into a content payload (it belongs in the
   `volatile_payload` sidecar instead). It also asserts that the curated
   stores came through unchanged and fit the re-downloaded data as they
   fit run 1's. A store this build changed as it opened it (a rung on its
   ladder) is written back over the checked-in file at the end, as the
   config's upgrade is, so the next bake starts from it.

The bake leaves its data root behind under `$TMPDIR/datalib-e2e-runs/run-<millis>/data`
(the newest three runs are kept; the test prints the path as `[test]
data_root = …`). The config is written inside it, so it is a complete
root the app can serve as it stands:

```bash
bazel-bin/datalib/backend/bin/datalib-http "$TMPDIR/datalib-e2e-runs/run-<millis>/data"
```

Run it from there, not from a copy: `:bin` stages a `git-hash` beside
the binaries, which is what gives the log card's source links their
commit (`logging.md` § "Every line has an author").

The three runs' NDJSON event streams sit beside it in `run-<millis>/`.
Free-text search works there: the golden config keyword-indexes every
source and embeds two small ones (whatsapp, google_calendar_window), so
semantic search reaches those two alone. The search index is not
snapshotted.

The normalization machinery — the volatile keys the snapshots redact, each
commented with why — is in the test's source.


## Search quality on a real library

`scripts/search_eval.py` scores the search box against an eval set: target
rows of a library, each with queries a person might type to find it (a
few remembered words, search keys like `from:` and `after:`, or a
description in other words). It asks every query once per setting (`on`,
the search as it opens, `off`, with `semantic:off`, and any cutoff named in
`--modes`, such as `0.3`), records where the target ranked and how long
each answer took, and prints hit rates at 1, 3 and 10, the mean
reciprocal rank and latency percentiles, by query style and by source.
A row counts as the target when it is in the same document, unless the
target is marked `exact`: then only a hit that lands on the target itself
counts, for one message of a chat so long that finding the chat says
little. For a
target that is one message of a page, it also says where the first hit on that
page lands, read from the row's `link`: on the message, how many
messages off, and whether the snippet shown came from it. A target may
also name a `region`, a passage copied from its page, for a page that is
one long section (a Notion page of weekly notes): the report then says
whether the words shown came from within about a screen of that passage,
and how far off they were. A target's `at`, where it sits in its page as a
fraction, splits the scores by the page's first, middle and last third, so
a search that finds the start of a long page but not its end shows up.

`--modes app` asks each query the way the search card does, and is the
number to quote for how long a search takes. The card sends two requests
at once: the rows of the list (`limit=50`) and the groups behind the source
chips. `ms` is how long until the
rows arrive; the report also gives each request's time and how long until
all of them answered. Run it on its own, with `--http`: each answer leaves
work cached for the next, so a time taken after another answer of the
same query says little, and the time in a plain run is too low.

What these times leave out, measured against the real card in a browser:
the card then loads the first row's document into the preview. A run asks one query straight after
another, which came out about 20% faster than the same requests three
seconds apart, the gap a person leaves. On a server just started, the
query `run` warms up with is the first search after a launch, and the
report keeps its time apart.

A run also keeps what the search applet logged about its statements
while each query was asked: a statement that did much work for the rows
it answered, and one that took over a second (`docs/dev/logging.md`).
Each goes under the query being asked when it was written, in the
result's `statements` (statement, file, parameter shapes, steps or
seconds); the report lists the queries whose statements did the most
work. A query that ranks well but is slow points to a plan this way. The
applet `run` starts hands them over through its log; with `--http` they
are read from the root's run store afterwards. Lines written outside any
query, chiefly the warm-up's, are kept apart.

`--rankings N` keeps, for each query, every ranking the search merged
(`/search`'s `rankings=`, docs/user/applets.md), so another way of merging
them can be scored offline without asking again. Run it with `--modes 0`:
meaning's rankings then go below the cutoff, and the search as it opens
is that run with meaning cut at 0.65. Asked for its first 1,000, which is
as deep as the search merges, the rankings reproduce the search's own
order exactly.

`first-pages` asks a different question: how long a person waits for the first
page of a search that sorts many rows with no index to help, by size, author or
title, say. It asks each of the eval set's `orderings` from a freshly started
applet, times its first page, its next page and the first page again, checks
the rows come in that order with blanks last and no row repeated, and exits 1
when one is wrong or takes over a second. Like `run`, it keeps what each
request's SQL statements did, and the report names each search's costliest
statement on its first page and the loop that walked the most rows, which
says whether it read the table or an index. It uses no search by meaning, so it
takes a minute, not half an hour, and needs no models. Build with `-c opt` first:
a plain build's SQLite sorts far slower than a release's.
Times on a busy machine move several times over between runs, so compare
repeated runs, and read a wrong order as a failure and a slow page as a question.

Every query searches the whole library, as the search box does, unless
it names a source itself; `--scope source` asks each one again narrowed
to its target's source. `--leave-out-source <id>`, repeatable, asks every
query whose target is in another source with `-source:<id>`: for a source
that quotes the eval set itself, such as the coding sessions that wrote
it, whose copy of a query would otherwise outrank its target. A run records how many rows the library held,
since a larger library is a bigger haystack: compare scores only
between runs on the same clone. A bare date in a query is read in the
applet's zone, so an eval set names one (`"tz": "America/New_York"`) and the
applet `run` starts reads its dates there wherever the laptop is.

An eval set built from a real library is that library's data, so it
never goes in this repo; Thad's lives in the private
`data_liberation_manual_e2e_test_data` directory, under `search_eval/`.
Run against a clone of the root (`cp -cR` on APFS costs no disk), so a
sync does not move the answers between two runs:

```bash
bazelisk build //datalib/backend:bin
DATALIB_BIND=127.0.0.1:0 bazel-bin/datalib/backend/bin/datalib-http <clone> --no-open --url-file url &
uv run python scripts/search_eval.py run --root <clone> --evals <evals.json> --http <base url> --out before.json
uv run python scripts/search_eval.py run --root <clone> --evals <evals.json> --http <base url> --modes app --out app.json
uv run python scripts/search_eval.py compare before.json after.json   # what moved
uv run python scripts/search_eval.py show after.json --missed words   # what a query found
uv run python scripts/search_eval.py audit-me --root <clone> --name "<owner>"  # where `me` is tagged
```

A run is worth keeping when it measures a change or a new baseline.
`keep` cuts it to its scores and each query's rank and time per answer,
without the rows found, and files it in a history directory as
`<date>-<commit>-<note>.json`. `history` prints every kept run, oldest
first, marking where the eval set changed, since scores compare only
within one set. A run records the commit of the checkout it ran from,
whether that checkout was clean, the machine, its load average as the
run started and ended (times taken on a busy machine compare with
nothing), and the eval set's hash;
build the applet from that same checkout, or the commit says nothing.
Thad's history is beside his eval set, in `search_eval/history/`:

```bash
uv run python scripts/search_eval.py keep after.json --history <dir> --note "what this measured"
uv run python scripts/search_eval.py history <dir>
```

Without `--http` it starts its own `datalib-applet unified_grid_and_search_index`
and asks it directly, which skips the gateway. Either way it times the
answers warm, after one query of each kind. A plain `bazelisk build`
compiles Rust unoptimized; time what ships with binaries built `-c opt`.
A root last synced by an older build may have no index this build can
read; `run` refuses a root with no rows rather than score an empty one.

**Across languages.** Measured 2026-11-04 on a real library of 450,000 rows,
with the embedding model then pinned in `runtime/src/models.rs`
(EmbeddingGemma 300M, which is multilingual; search has run EmbeddingGemma
2 since). German and Italian wordings of English
descriptions the Meaning tab already found: 28 of 28 in its top 10 and 27
in its top 3, against 14 of 14 at top 3 for the English. Two-to-four-word
fragments: 16 of 16 in the top 10, 15 in the top 3. A German or Italian
question about a document in the other language, or an English one about
either: 8 of 8 in the top 10. The Words tab found none of these 52: it matches
what was typed. Because of that the fused answer is the Meaning tab's
here, and it ranked translations first more often than the English
descriptions it was translated from (20 of 28 against 2 of 14), since the
English ones' stray word matches push the target down. The set is small and
was picked where English already worked, so read it as "crossing languages
costs little", not as a hit rate.

## A statement that walks a whole table needs a reason

`//tests/fixtures:sql_scans_test` checks every statement the TNG fixture
sync runs whose plan walks a whole table or index against
`tests/fixtures/sql_scans_allowed.toml`. Every process of the sync
records each statement it runs and the file it ran on
(`DATALIB_SQL_CENSUS`, `datalib_sql_work`). Once the sync is done,
`tests/fixtures/sql_scans.py` reads each statement's plan from that
file through the doltlite shell, and `:ingested_tng` lists every
statement with whether it scans in `ingested/sql_scans.jsonl`. The
plan, not the rows a run walked, decides, because a scan of an empty
table walks nothing and whether a table is empty depends on the order
the steps ran in. The few statements whose plan cannot be read
afterwards (a temporary table, a table since dropped) count as scans
when they walked rows as they ran, and the list says `judged_by: ran`.

The test also fails on an allowlist entry nothing needs: one whose
statement the sync no longer runs, or whose plan no longer scans. Left
in, such an entry would let the scan through if the statement grew
it back. The one exception is a `judged_by: ran` statement that walked
no rows this run, which is a note. Two entries for one statement fail
too: only one reason can be the one that holds.

The same test refuses a statement the sync ran without a name
(`datalib/backend/sql`): the compiler refuses one in our code, so one
here is SQLite or doltlite running a statement of its own inside ours,
and the allowlist's `[[unnamed]]` entries name each such shape, with
a reason. An entry nothing matches any more fails like a `[[scan]]`
entry does.

A fixture's tables hold a few rows, so the scan costs nothing here; on a
library it costs the whole table on every call. When the test fails on
a new statement, give the statement an index, or paste the stanza it
prints into the allowlist with a reason: it reads every row anyway, or
the table stays small. A statement that reads only the catalog
(`sqlite_master`, `pragma_*`) is allowed by rule. The test sees only
what the fixture sync runs: the server's routes and the applets'
searches are not in it.

The plan gives three more things, which the same test checks against
the same file:

1. **Every index a plan searches by is named in the statement**
   (`INDEXED BY`), other than a table's own key
   (`datalib/backend/etl/README.md` §"Name the index"). An
   `[[index_unnamed]]` entry exempts statements by name, with a reason;
   there are none.
2. **Every index is read.** `sql_scans.py` also lists every index each
   store the sync opened declares, but the unique ones, in
   `ingested/store_indexes.jsonl`, and whether a statement on a store
   there searched it, walked it or named it. An index nothing reads
   fails until it is dropped with a rung or has an `[[index_unread]]`
   entry saying what reads it: the app, or a path the fixture does not
   take. An entry whose reason starts "Suspect:" names one nobody has
   found a reader for.
3. **Only shared code writes a store's `problems` table.** A statement
   that writes it from a package the `[[problems_writer]]` entries do
   not list fails, so a source cannot key a problem its own way
   (`datalib/backend/etl/README.md` §"Problems stay in the step that
   found them").

The statement's text gives one more, with no exceptions: **a set of
values to match is one bound JSON array**. A statement whose `IN (…)`
holds more than one `?` fails (`datalib/backend/etl/README.md`
§"Binding a set of values").

The plan is read with no values bound, and that makes it wrong two
ways. A `LIKE` or `GLOB` whose pattern is a parameter reads as a scan,
though once a pattern is bound SQLite seeks its literal prefix: write
the prefix as a range (`key >= ? AND key < ?`,
`datalib_etl::key_range::prefix_end`) and the plan says what runs. And
a walk that starts at one end of an index (`ORDER BY … LIMIT`, `max()`)
carries SQLite's full-scan mark however few rows it reads before it
stops; such a statement gets an entry saying so.

## A statement's work does not grow with the rest of the store

A scan census cannot see a statement that reads everything through an
index that hardly narrows it, and a plan test only checks the statements
someone thought to check. The grid index's
`work_tests::a_small_sources_pass_costs_the_same_beside_a_large_source`
checks the pass itself: it indexes a small source twice, alone and beside
a large one, changes three of its documents, and records the next pass
with `datalib_sql_work::record_under`, which hands back every statement
run on a file under one folder with SQLite's counters. Each statement's
costliest run, and how often it ran, must stay within twice what it was
alone. It counts SQLite's VM steps, not time, so it fails the same way on
every machine. A statement that reads the whole index once a pass by
design is listed in the test's `ONCE_A_PASS`, with the constant the code
runs. Write the same test for another store's per-record pass: a small
input, a large one beside it, and a recording of the pass between.

## What an upgrade costs on a real library

No test measures how long a new build takes to bring a large library
up to date: the prepare pass, the re-renders, the index runs and the
embedding. `scripts/upgrade_timing.py` runs a newer build's upgrade on
an APFS clone of a library and reports each phase, and reports on an
upgrade a library already went through, for a before and an after:
[`upgrade_timing.md`](upgrade_timing.md).

## Auditing a real sync's logs

Some problems pass every test. A sync can be correct and still slow. It
can re-fetch what it already holds, or fetch one file at a time where
it could fetch several. Its ETA can sit still for half an hour, a
rate-limit wait can stretch a step, and old files can be left behind
after a layout change. A fixture is too small and too fresh to show any
of these. The run store of a real root, after a large sync, shows all of
them. So after changing a download, a render, an index or a stored
layout, sync a real root and read its logs as well as running the
suite. Write what you find as a dated audit under `audits/`. Write counts and timings only, never what the records say
(AGENTS.md §"Real data stays out of the repo").

Everything is plain SQLite. Open it with `sqlite3 -readonly`, the
grid index (with the search index's `search_*` tables) included.
Invocations are in `invocations`, and which request each served in
`invocation_requests`; the requests are in `supervisor.sqlite`. What to
look at, and where:

| question | where it shows |
|---|---|
| how long each step really took | the run store's `invocations`, one row per process, `started_at_utc` to `finished_at_utc`. |
| did a step redo everything, and why | `msg = 'rendering every document'`: `why`, and `changed`, which names the params that moved. `"the source's keywords are done"`, one line per source the index step re-keyed: a `put` far above what the sync changed means its documents' content churned. |
| did an incremental pass stay small | render's `reverse lookup from the changed rows to the render units`: `stale_render_units` far above `changed_rows` is a fan-out. Each download's `the download is done` summary, compared run to run. |
| who a step reached | `target = 'http.outbound'` at `info`: per host, at the first request, each minute and in all |
| why an invocation started | its first line, `started for <request ids>`, and those requests' rows in `supervisor.sqlite` (`opened_by`, `roots`) |
| where a render's time went | `msg LIKE 'where the render%'` (`load_ms`, `parse_ms`, `render_ms`, `write_ms`; each page at `debug`), and `msg LIKE 'the render took%'` for any source |
| where a step's time went | `event = 'http_request'` (debug), one line per request with its `url` (without the query), `status` and `duration_ms`, from every source that reaches a web service. Summed per ten minutes, a sum close to the wall time means one request at a time. A Slack download also logs each batch of threads and of files with its `elapsed_ms`. An embed's last line, `the search index's embeddings are done`, gives its chunks and KB per second. |
| what rate limits cost | `msg LIKE 'HTTP 429%'`, with its `retry_after_ms` |
| would the ETA have been right | `event = 'eta_shown'` (debug): what a running step's Manage row showed, once a minute. `metric_samples` for `queued` and `done_total` say why: a flat `queued` while `done_total` climbs never converges, and a jump in `done_total` is free work inflating the pace. |
| is a migration repeating | `msg = 'migrated'` per store, across runs |
| what is slow to read | `msg LIKE '%slow statement%took %'`, one line per attempt (`top_statement`, `total_ms`), and `msg LIKE 'slow statement%'` at `debug` for each (`db.statement`, `elapsed`); `GET /api/manage/rows` request times; the size of each `-wal` beside its file |
| which statements walk many rows for few | `msg LIKE '%heavy statement%did%'`, one line per attempt (`top_statement`, `top_file`, `top_params`), and `target = 'datalib::sql_work'` for each (`statement`, `file`, `params`, `vm_steps`, `rows`, `fullscan_steps`). Steps count work, not time, so a cold disk does not move them. |
| which requests read far more than they answer with | `target = 'http.request'` (debug): `rows_read` beside `bytes`. A high count is right for a cache loaded whole; the ones to look at answer with little ([`logging.md`](logging.md) has the query). |
| what was left behind | files under each `render_markdown/` against its documents; a directory under the root that no `[[groups]]` names |

## macOS permissions in the desktop app (by hand)

Whether the app can read a protected folder — `~/Library/Messages`,
the Photos library, `~/Documents` — is decided by macOS's privacy
database (TCC), and no test here can reach it. Checking a change to a
picker or to what a source reads means running the app. Why picking is
what grants access, and what has been measured:
[`wizard_file_pickers.md`](wizard_file_pickers.md) §"What the picker
buys us in macOS permissions".

1. **Build and launch through `./run-app.sh`** at the repo root, which starts
   the `.app` with `open`. Launched that way macOS checks the app's
   own permissions. Run the binary from a terminal instead and macOS
   applies the terminal's permissions — if the terminal has Full Disk
   Access, every read succeeds and the check proves nothing.
2. **Start from no grant.** Once Datalib has been given access (a
   picker in an earlier run, or Full Disk Access), it keeps it. Clear
   it either by switching Datalib off under System Settings → Privacy &
   Security → Full Disk Access, or with the command below, which
   deletes every grant macOS recorded for the app's id — the installed
   `/Applications/Datalib.app` included, since it shares that id:

   ```bash
   tccutil reset All com.imbue.datalib
   ```

   The `run-app.sh` build is signed differently from a release, which may
   already keep it apart from the installed app's grants; that has not
   been confirmed, so reset rather than rely on it.
3. **Watch it fail first.** Type the protected path into the wizard
   instead of picking it, and sync: the step should fail with
   `Operation not permitted`. If it succeeds, a grant is still in place
   and step 2 did not take.
4. **Then pick it**, and sync again.
