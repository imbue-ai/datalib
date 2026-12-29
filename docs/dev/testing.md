# Testing

Everything in this repo is tested through Bazel. This doc is a map of the
test surface.

## Source of truth: `bazelisk test //...`

What "build green" means, the command to run before pushing, and why
Bazel is the only driver: [`AGENTS.md`](/AGENTS.md) §"Running tests".
`bazelisk test //...` runs the Rust unit and integration tests, the
cross-language goldens, the `//:lint` gate (ruff, pyright, vue-tsc,
prettier and zizmor, all sandboxed) and the Playwright suite, the same
way CI does. `bazelisk run //:precommit` runs the hygiene lint,
`//:lint`, a `build //...` for the fmt and clippy aspects, and every
hermetic test; which flags it passes, and why: [`ci.md`](ci.md) §"The
local gate and CI's cache". Coverage: [`coverage.md`](coverage.md);
why a run was slow: [`ci.md`](ci.md) §"Reading a run".

Formatting is checked in every language, never fixed by the gate:
`bazelisk run //:rustfmt -- <file or directory>...` for Rust (it runs
the aspect's rustfmt with the aspect's flags, and works from a checkout
whose path has spaces, which `@rules_rust//:rustfmt` does not),
`uv run ruff format .` for Python, and `pnpm exec prettier --write .`
from `datalib/ui` for TypeScript and Vue — `.prettierrc` sets 100
columns and `.prettierignore` keeps it to what
`//datalib/ui:format_test` checks.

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

## A test's temporary files

Every test runs with `TMPDIR` set to its `TEST_TMPDIR` (`.bazelrc`'s
`test --run_under=//tools:test_tmpdir`), so `tempfile::tempdir()`,
Python's `tempfile` and Node's `tmpdir()` all write there. Bazel sets
`TEST_TMPDIR` for every test but no `TMPDIR`, and before this a test that
kept its folder left it in the machine's temp folder for good.

- **A sandboxed test's `TEST_TMPDIR` is deleted with its sandbox**; a
  `no-sandbox` test's is emptied before that test runs again. Still hold
  the `TempDir` for as long as you need it: a test that writes gigabytes
  should not keep them until the end of the run.
- **A Unix socket does not fit there.** A socket's path may be at most
  104 bytes on macOS and 108 on Linux, and a sandbox's `TEST_TMPDIR` is
  longer than that by itself. Make a socket's folder with
  `tempfile::Builder::new().tempdir_in("/tmp")`, as the applet gateway
  does.
- **`//tools:test_tmpdir_test` fails** if a test runs without it.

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
it once per target (#664, #665; the measurement is in
[`audits/2026-12-15_ci_speed.md`](audits/2026-12-15_ci_speed.md)).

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
the `chromium-<spec>` projects and `webkit-bulk-select` (it drags, where
the engines differ most), and `e2e_webkit_test` `warmup` and `webkit`. `DATALIB_TEST_E2E_PART` tells `playwright.config.ts` which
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
ruleset requires, `bazel test //datalib/ui:e2e_test` (the jobs:
[`ci.md`](ci.md) §"What runs where"). Two things make it work in the CI
image:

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

Each part is `no-sandbox` + `requires-network` + `cpu:4`. `cpu:4`
claims a whole CI runner, so each part gets one of its own and the
slowest sets the time; on one machine the parts run one after another.
A part takes two to five minutes on CI, so unlike the rest of a warm
`main` run it is real work on the critical path rather than a cache
replay. It catches what a build cannot: an action that succeeds with an
empty UI bundle, say.

### It needs a `long` timeout, and that is not slack

Each part sets `timeout = "long"` (900 s). Bazel's default for a test
with no `size` or `timeout` is `medium`, **300 s**, and a part has
needed more than a third of that on a slow runner. Bazel enforces the
ceiling but does not wait for it, so the larger budget costs nothing.

### Writing a spec that does not flake

The page under test keeps changing on its own. The Manage grid is drawn
again after every remount, whenever `system/supervisor.sqlite` changes,
and on a clock, and a real `datalib-pipeline` runs the syncs. Nearly
every flake has been one of two mistakes: the test looked at the page
between two drawings, or it expected to catch a state the backend was
free to leave.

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

**Hold a state before asserting it.** `Running`, `Queued` and a toast
are states the page passes through, and a fast step on a fast runner can
finish between two samples. Either hold the step in that state until the
test lets go — the taped sources replay recorded HTTP, and `hold()` /
`release()` in the `data-sources-*` specs make every replayed request
wait while a file exists — or assert the end state instead. A banner is
a passing state too: "Queued a sync for …" comes down when its request
closes, and a sync nothing holds (the local PDF folder) can close before
the check for the banner first looks. When a banner only stands for
something else, wait for that thing instead: `start()` in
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
test.** The run-log spec groups through the panel's API instead. When
a click is the subject, retry the click and its visible effect as a pair
(`pickRowMenu`, `run-log.spec.ts`'s `rightClick`), because the row the
click landed on can be replaced by a redraw. Retry only as far as what
the click itself shows. An entry that writes, such as Remove or Reset,
shows its result only once the server answers, which can outlast an
attempt, and the retry then goes back for a row the write has removed.
Such an entry asks a confirm first, so pick it with
`pickRowMenuAndConfirm`: it stops retrying once the confirm is asked,
and the spec then waits for the server's answer.

**Compare like with like.** The run log's line counter counts the lines
*loaded*, not the lines in the log, so two counts taken either side of a
reload compare how long each had been open. Before comparing a reading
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
`document-sandbox` fail for that reason alone.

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
run as several targets with test-name filters, since its tests run one
at a time within a process) run the real `slack`, `linear`, `email`
(Gmail) and `calendar` (Google) downloads against the fake Slack, Linear
and Google of
[imbue-ai/fake-services](https://github.com/imbue-ai/fake-services),
through the real latchkey. Where a playback test answers each request
from a tape the test wrote, these tests seed a service with a small
Starfleet workspace and let the fake answer as the real one would:
Linear validates every query against Linear's own public schema, each
service keeps the real one's rate limits, and an update between two
syncs is what a later sync has to notice. A test may also mark a phase
with a fault schedule per service (`Fakes::mark_phase_with_faults`):
from that mark the service answers every Nth request with its own rate
limit refusal and `Retry-After`, its own transient server error, or an
HTML error page with a 503. That is how the retries of the shared HTTP
loop (`datalib/backend/etl/web/src/http.rs`) are tested against each
service's real error shapes: `Fakes::assert_each_fault_retried` and
`Fakes::assert_each_refusal_waited_out` read the access log for the
sends that followed each fault.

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

`//datalib/backend/dag:manual_e2e_live_sync_golden` runs the whole
pipeline against **real** provider APIs and snapshots what it produces.
It is the only test that catches render-side drift against real
payloads — upstream shape changes, schema-projection bugs, timestamp
fabrication, attachment-handling gaps — with a diff a person reads. It
syncs three times: cold, incremental (which must not re-fetch the
world) and after a `reset` (whose content must come back
byte-identical); the test's `//!` header says what each run asserts.

It is `manual` and `external`, so CI never runs it, and host-bound: it
needs latchkey credentials for Thad's accounts. Its config (`dag.toml`),
the files its sources read and its goldens live in the private
`data_liberation_manual_e2e_test_data` repo, outside this one, because
they hold slightly sensitive personal data. `DATALIB_MANUAL_E2E_DIR`
names it (default `~/data_liberation_manual_e2e_test_data`). That
`dag.toml` is the "tiny" config, a handful of sources; the script below
points the runner at it, so you rarely do by hand.

```bash
datalib/backend/dag/manual_e2e_run.sh --config   # validate config only: offline, no creds
datalib/backend/dag/manual_e2e_run.sh            # bake: run the pipeline, write new goldens
```

Start with `--config`: in seconds and with no network it parses the
config, builds the graph and checks every step's params against the
provider schemas, which are all `deny_unknown_fields`. There is no
compare mode: read a bake with `git diff` in `$DATALIB_MANUAL_E2E_DIR`
and put the triage (deliberate, accidental or noise, per cluster) in
that repo's commit message. A failed step, a wrong layout or run 3's
stability check still fails the run. The script's header lists the
credentials and how to tell a lost latchkey service from an expired
token.

The bake leaves its root under
`/tmp/datalib-e2e-runs/run-<millis>/data` (the newest three are
kept, and the test prints the path as `[test] data_root = …`), with the
three runs' NDJSON event streams beside it. The config is inside it, so
the app serves it as it stands:

```bash
bazel-bin/datalib/backend/bin/datalib-http /tmp/datalib-e2e-runs/run-<millis>/data
```

Run it from `bazel-bin`, not a copy: `:bin` stages a `git-hash` beside
the binaries, which gives the log card's source links their commit
([`logging.md`](logging.md) §"Every line has an author"). Every source
is keyword-indexed there, and only whatsapp and google_calendar_window
are embedded, so search by meaning reaches those two alone.

## Search quality on a real library

`//examples/pride_and_prejudice/search_quality:search_quality_test` scores
the search on Elizabeth Bennet's small, made-up library, and fails when it
finds much less than it did, or does more work in the database to find it
([its README](../../examples/pride_and_prejudice/search_quality/README.md)).
No test scores it on a real library; `scripts/search_eval.py`
does, by hand, on a clone of one. It asks queries whose answers are
known and reports where each target ranked, how long each answer took,
the SQL work and the memory it took (the work is what to compare when the
machine is busy), times the first page of a search no index helps (`first-pages`),
and keeps runs to compare a change against. Run it after a change to
how search ranks, matches or reads. Its eval set is the library's data
and never goes in this repo. How to run it and read it: its docstring
(`uv run python scripts/search_eval.py --help`); how search is
measured: [`search.md`](search.md) §"Measuring".

`scripts/filter_eval.py` asks the other question, also by hand on a
clone: whether a search narrowed by keys and words answers with every row
or document it should and no other, in every order, group and page of the
grid, and how long it takes. Only search by meaning is out of it. It works each
answer out a second time from `searching.md` and the nodes alone,
checks every step of a search narrowed a filter at a time, and asks the
same filters in every order. Run it after a change to what a key keeps,
to the words index, to filings or the tables `under:` reads, or to the
indexes a search plans with. It can draw its own searches from any library
(`--random`, `--trees`, `--views`), and its docstring is its manual too.

A large library shows what is slow; the TNG library shows, the same way
every time, what is wrong. `//:filter_eval_tng_test` runs the eval over
it with the shipped applet and the searches in
`tests/fixtures/filter_eval_tng.json`: a key given twice, holes cut out
of a time, a subtree and a box, filings, one document, words, and what a
document hands down to its messages. Add a search there
when a filter turns out wrong. The eval's own reading of the query
language and its checks are `//:filter_eval_test`.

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
   (`datalib/backend/etl/README.md` §"Indexes: the planner has no
   statistics, so test the plan"). An `[[index_unnamed]]` entry exempts
   statements by name, with a reason; there are none.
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
someone thought to check. So a test does the same small piece of work
twice, where little else is held and where much is, and compares every
statement it ran (`datalib_sql_work::grew`): none may run more than twice
as often, or take more than twice the steps at its costliest. Steps are
SQLite's own instructions, not time, so it fails the same way on every
machine.

| the work | the test |
|---|---|
| a source's render, after one change | `costs_the_same_in_a_larger_store` of `organize_replay`, called from the source's `render_store.rs` |
| the index's pass over a small source | `work_tests::a_small_sources_pass_costs_the_same_beside_a_large_source` in `grid_index.rs` |
| one request | a `datalib_sql_work::Budget` |

**The larger store must hold more of whatever a statement could read.**
The index's test once passed beside a statement that read every
row with an author, because none of its rows had one.

A new source gives its `render_store.rs` such a test: the rows of the
`i`th thing the store held before, and one change. Where the history is
in the changed document itself, it passes `ADDS_UP`, the statements that
read a whole document by design to say when it began and who took part.

## What an upgrade costs on a real library

No test measures how long a new build takes to bring a large library
up to date: the prepare pass, the re-renders, the index runs and the
embedding. `scripts/upgrade_timing.py` runs a newer build's upgrade on
an APFS clone of a library and reports each phase, and reports on an
upgrade a library already went through, for a before and an after:
[`upgrade_timing.md`](upgrade_timing.md).

## Incremental against full, on a real library

The contract tests compare an incremental render with a full one on a
small library. `scripts/delta_replay.py` does it on a copy of a real one,
for the renders and the index, at every raw commit the library holds and
at states it never had: [`delta_replay.md`](delta_replay.md). Run it
after changing what a renderer reads, or the drivers of either step.

## Auditing a real sync's logs

Some problems pass every test. A sync can be correct and still slow: it
can re-fetch what it already holds, fetch one file at a time where it
could fetch several, show an ETA that sits still for half an hour,
stretch a step with rate-limit waits, or leave old files behind after a
layout change. A fixture is too small and too fresh to show any of
these; the run store of a real root after a large sync shows all of
them. So after changing a download, a render, an index or a stored
layout, sync a real root and read its logs as well as running the
suite. Which line answers which question:
[`logging.md`](logging.md) §"After a large sync". Beside the logs, look
for what was left behind: a directory under the root that no
`[[groups]]` entry names.

Write what you find as a dated audit under `audits/`, with counts and
timings only, never what the records say (AGENTS.md §"Real data stays
out of the repo").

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
