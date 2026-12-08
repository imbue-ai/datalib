import { defineConfig, type Project } from "@playwright/test";
import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import {
  appendFileSync,
  closeSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { CONFIG_MUTATING } from "./tests/e2e/config-mutating";

// Materialize the bazel-built fixture once, before any worker starts.
// Tests share the resulting data root via DATALIB_TEST_E2E_FIXTURE_ROOT — cached
// in env so worker subprocesses (which re-import this config) don't
// each rebuild the fixture into a fresh temp dir.
const here = path.dirname(fileURLToPath(import.meta.url));
// `datalib/ui/..` — the workspace root, for the `bazel-bin/...`
// fallbacks used when this config is loaded outside bazel.
const workspaceDir = path.resolve(here, "..", "..");
// run_e2e.sh hands us one scratch dir per run and prunes old ones, so
// the roots below land somewhere bounded. Bare `tmpdir()` is the
// `pnpm exec playwright test` path, where nobody reclaims them at all:
// bazel exports TEST_TMPDIR but never TMPDIR.
const scratchParent = process.env.DATALIB_TEST_E2E_RUN_DIR || process.env.TEST_TMPDIR || tmpdir();
function mintRoot(prefix: string): string {
  return mkdtempSync(path.join(scratchParent, prefix));
}
function materializeRoot(prefix: string): string {
  const materializer =
    process.env.DATALIB_TEST_E2E_MATERIALIZE_TNG_ROOT ||
    path.join(workspaceDir, "bazel-bin/tests/fixtures/materialize_tng_root");
  const root = mintRoot(prefix);
  execFileSync(materializer, [root], { stdio: "inherit" });
  return root;
}
function ensureFixtureRoot(): string {
  const existing = process.env.DATALIB_TEST_E2E_FIXTURE_ROOT;
  if (existing) return existing;
  const root = materializeRoot("datalib-e2e-");
  process.env.DATALIB_TEST_E2E_FIXTURE_ROOT = root;
  return root;
}
const fixtureRoot = ensureFixtureRoot();

// Which part of the suite this run is: `chromium` (the shared fixture
// root), `sandboxes` (the config-mutating specs, a root apiece) or
// `webkit`. Bazel runs each as a test of its own (`datalib/ui/BUILD.bazel`),
// so each has its own timeout; unset runs all three, as `bazel run
// //datalib/ui:e2e` does. A part starts only the backends its projects use.
const PARTS = ["chromium", "sandboxes", "webkit"] as const;
type Part = (typeof PARTS)[number];
const partEnv = process.env.DATALIB_TEST_E2E_PART;
if (partEnv && !(PARTS as readonly string[]).includes(partEnv)) {
  throw new Error(`DATALIB_TEST_E2E_PART=${partEnv} is not one of ${PARTS.join(", ")}`);
}
const runs = (part: Part): boolean => !partEnv || partEnv === part;

// A second backend on an empty data root, for the first-run onboarding spec.
// It has to be its own server: the onboarding screen is gated on the root
// having no `config.toml`, and there is no way back to that state from a
// populated one.
//
// Fresh `mkdtemp` per config load, so the spec that initializes it still
// sees an uninitialized root next run. Cached in env because worker
// subprocesses re-import this file and must not mint a second directory.
function emptyRoot(): string {
  const existing = process.env.DATALIB_TEST_E2E_EMPTY_ROOT;
  if (existing) return existing;
  const root = mintRoot("datalib-e2e-empty-");
  process.env.DATALIB_TEST_E2E_EMPTY_ROOT = root;
  return root;
}
const EMPTY_ROOT = emptyRoot();

// A third backend on a third empty root: `first-run.spec.ts` already owns
// EMPTY_ROOT and initializes it, and onboarding is one-shot — a root with a
// config can never go back to having none.
function onboardingRoot(): string {
  const existing = process.env.DATALIB_TEST_E2E_ONBOARDING_ROOT;
  if (existing) return existing;
  const root = mintRoot("datalib-e2e-onboarding-");
  process.env.DATALIB_TEST_E2E_ONBOARDING_ROOT = root;
  return root;
}
const ONBOARDING_ROOT = onboardingRoot();

const binDir =
  process.env.DATALIB_TEST_E2E_BIN_DIR || path.join(workspaceDir, "bazel-bin/datalib/backend/bin");
// Every root's steps name `command = "datalib-step"` bare, as the wizard
// writes them, and the first launch of a build spawns each one to
// migrate. A release finds it because it sits beside `datalib-http`;
// here the server binary is alone in bazel-bin, so a backend is told
// where the dash-named binaries are, the way `dev.sh` tells it.
const FINDS_STEPS = { DATALIB_BINARY_DIR: binDir };

// The tree the onboarding spec points its PDF source at. Built here
// rather than in the spec so the spec never has to touch the
// filesystem: it is a *copy* of part of the checked-in corpus, because
// the spec adds a file to it partway through and the corpus itself is a
// bazel input shared with every other test.
const PDF_CORPUS =
  process.env.DATALIB_TEST_E2E_PDF_FIXTURE_DIR ||
  path.join(workspaceDir, "datalib/backend/etl/providers/pdf/tests/fixtures/pdf_tng");
process.env.DATALIB_TEST_E2E_PDF_LATECOMER = path.join(
  PDF_CORPUS,
  "engineering/warp_core_manual.pdf",
);
function pdfScanDir(): string {
  const existing = process.env.DATALIB_TEST_E2E_PDF_SCAN_DIR;
  if (existing) return existing;
  const dir = mintRoot("datalib-e2e-pdfs-");
  for (const f of ["captains_log.pdf", "captains_log_v2.pdf"]) {
    copyFileSync(path.join(PDF_CORPUS, f), path.join(dir, f));
  }
  process.env.DATALIB_TEST_E2E_PDF_SCAN_DIR = dir;
  return dir;
}
pdfScanDir();

// The Signal backup the onboarding spec's second source points at.
export const FIXTURE_SIGNAL_AEP = "0".repeat(64);
const SIGNAL_MAKE_FIXTURE = process.env.DATALIB_TEST_E2E_SIGNAL_MAKE_FIXTURE;
const SIGNAL_SPEC = process.env.DATALIB_TEST_E2E_SIGNAL_SPEC;
function signalBackupDir(): string | undefined {
  const existing = process.env.DATALIB_TEST_E2E_SIGNAL_BACKUP_DIR;
  if (existing) return existing;
  // Absent outside bazel (`pnpm exec playwright test` straight from the
  // source tree). The spec skips its Signal half rather than failing,
  // the same way the sync spec skips without its step binary.
  if (!SIGNAL_MAKE_FIXTURE || !SIGNAL_SPEC) return undefined;
  const dir = mintRoot("datalib-e2e-signal-");
  execFileSync(SIGNAL_MAKE_FIXTURE, [SIGNAL_SPEC, dir], { stdio: "pipe" });
  process.env.DATALIB_TEST_E2E_SIGNAL_BACKUP_DIR = dir;
  return dir;
}
signalBackupDir();

// ── the config-mutating specs, one data root each ────────────────────
type Sandbox = { spec: string; root: string; url: string };

// A root holding nothing but the index group and the applet that serves
// it: the fixture root minus its sources, the pre-built index and the
// markdown trees. It shares the fixture root's embedding model, which
// the `unified_grid_and_search_index` step cuts search text with, so
// nothing fetches one.
// The streaming spec needs this rather than the
// fixture root because its sources replay the *same* conversations the
// fixture already indexed under other ids, and entity ids are
// provider-global — so against the fixture the index sees every one of
// them as already indexed and skips it.
const APPLET_BIN =
  process.env.DATALIB_TEST_E2E_DATALIB_APPLET ||
  path.join(workspaceDir, "bazel-bin/datalib/backend/applets/datalib_applet");
function bareRoot(prefix: string): string {
  const root = mintRoot(prefix);
  writeFileSync(
    path.join(root, "config.toml"),
    `data_root = "${root}"

[[groups]]
id = "unified_grid_and_search_index"
name = "Grid and Search Index"

[[locks]]
name = "index"
slots = 2

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
inputs = ["*/render_markdown"]
reads = "pinned"
locks = ["index"]

[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "'${APPLET_BIN}' unified_grid_and_search_index"
network = "any"
`,
  );
  const index = path.join(root, "unified_grid_and_search_index");
  mkdirSync(index, { recursive: true });
  symlinkSync(
    path.join(fixtureRoot, "unified_grid_and_search_index", "models"),
    path.join(index, "models"),
  );
  return root;
}
// The fixture root with the contacts and Annotations apps beside the
// search applet, for the spec that links handles to contacts and labels
// them. Its own root, because a link is a write: on the shared root every
// other spec's chips would resolve.
function contactsRoot(prefix: string): string {
  const root = materializeRoot(prefix);
  appendFileSync(
    path.join(root, "config.toml"),
    `
[[applets]]
id = "datalib_contacts"
command = "'${APPLET_BIN}' datalib_contacts"
network = "none"

[[applets]]
id = "datalib_annotations"
command = "'${APPLET_BIN}' datalib_annotations"
network = "none"
`,
  );
  return root;
}
// The fixture root with an Apple Photos source and the photos applet, for
// the spec that opens a photo. The TNG Photos library is a copy: the
// spec puts a picture in it where Photos keeps its own, and the fixture
// is a bazel input every other test shares.
const APPLE_PHOTOS_DB =
  process.env.DATALIB_TEST_E2E_APPLE_PHOTOS_DB ||
  path.join(
    workspaceDir,
    "bazel-bin/datalib/backend/etl/providers/apple_photos/tng_library/Tng.photoslibrary/database/Photos.sqlite",
  );
function photosRoot(prefix: string): string {
  const root = materializeRoot(prefix);
  const library = path.join(mintRoot("datalib-e2e-photos-library-"), "Tng.photoslibrary");
  mkdirSync(path.join(library, "database"), { recursive: true });
  copyFileSync(APPLE_PHOTOS_DB, path.join(library, "database", "Photos.sqlite"));
  appendFileSync(
    path.join(root, "config.toml"),
    `
[[groups]]
id = "apple_photos"
name = "Apple Photos"
type = "apple_photos"

[[steps]]
id = "apple_photos/ingest"
command = "datalib-step run ingest apple_photos"
network = "none"
[steps.params.library]
path = "${library}"

[[steps]]
id = "apple_photos/render_markdown"
command = "datalib-step run render_markdown apple_photos"
network = "none"
inputs = ["apple_photos/ingest"]
reads = "pinned"
[steps.params]
library_path = "${library}"

[[applets]]
id = "photos"
command = "'${APPLET_BIN}' photos"
network = "none"
`,
  );
  return root;
}
const ROOT_OF: Record<string, (prefix: string) => string> = {
  "data-sources-streaming": bareRoot,
  "data-sources-control": bareRoot,
  contacts: contactsRoot,
  "photo-card": photosRoot,
};

// What a sandbox's backend gets in its environment beyond the common
// set. Every step a sync spawns is handed it by the runner, which has it
// from the server, because `spawnBackend` names it in `DATALIB_CHILD_ENV`.
const PLAYBACK_DIR = process.env.DATALIB_TEST_E2E_PLAYBACK_DIR;
const SANDBOX_ENV: Record<string, Record<string, string>> = {
  // The streaming spec's two sources replay tapes rather than fetch.
  // While its hold file exists, a download that has sealed a checkpoint
  // answers nothing more, so it stays in flight with rows already
  // published for exactly as long as the spec is watching them flow
  // downstream. A per-request delay is a race instead: on a busy runner
  // the download can end before its first rows reach the grid.
  "data-sources-streaming": PLAYBACK_DIR
    ? {
        DATALIB_HTTP_PLAYBACK: PLAYBACK_DIR,
        DATALIB_HTTP_PLAYBACK_HOLD_SEALED: playbackHold("DATALIB_TEST_E2E_PLAYBACK_HOLD_SEALED"),
      }
    : {},
  // The control spec starts, stops and restarts those same downloads
  // from the table, so each has to stay in flight until the spec has
  // acted on it. Not a delay: while the hold file exists every replayed
  // request waits, and the spec removes it when it is done acting. A
  // delay was a window — 2.5 s per request was eaten by a config save's
  // remount on a CI runner, 5 s made two tapes 75 s of sleeping.
  "data-sources-control": PLAYBACK_DIR
    ? {
        DATALIB_HTTP_PLAYBACK: PLAYBACK_DIR,
        DATALIB_HTTP_PLAYBACK_HOLD: playbackHold("DATALIB_TEST_E2E_PLAYBACK_HOLD"),
      }
    : {},
  // The sync spec asserts the row shows a run in flight. A local source
  // on a warm root is over before the rows repaint, so it watches a
  // replayed download instead, held until the in-flight frame is seen.
  "data-sources-sync": PLAYBACK_DIR
    ? {
        DATALIB_HTTP_PLAYBACK: PLAYBACK_DIR,
        DATALIB_HTTP_PLAYBACK_HOLD: playbackHold("DATALIB_TEST_E2E_SYNC_PLAYBACK_HOLD"),
      }
    : {},
};

// Where a spec holds and releases its tapes, one file per spec, named
// to it by `envName`. Cached in env like the roots: the workers
// re-import this file and must name the same file the backend was told
// about.
function playbackHold(envName: string): string {
  const existing = process.env[envName];
  if (existing) return existing;
  const hold = path.join(mintRoot("datalib-e2e-hold-"), "hold");
  process.env[envName] = hold;
  return hold;
}

/// Cached in env like the fixture root: worker subprocesses re-import
/// this config and must attach to what the parent materialized rather
/// than building their own. `url` is filled in below, once the backend
/// on this root has said which port it got.
function sandboxRoots(): Sandbox[] {
  const existing = process.env.DATALIB_TEST_E2E_SANDBOXES;
  if (existing) return JSON.parse(existing) as Sandbox[];
  const made = (runs("sandboxes") ? CONFIG_MUTATING : []).map((spec) => ({
    spec,
    root: (ROOT_OF[spec] ?? materializeRoot)(`datalib-e2e-${spec}-`),
    url: "",
  }));
  process.env.DATALIB_TEST_E2E_SANDBOXES = JSON.stringify(made);
  return made;
}
const SANDBOX_ROOTS = sandboxRoots();

// The backend requires its API token on every route, so pin one via
// DATALIB_TOKEN rather than reading back a random one. `use.extraHTTPHeaders`
// then authenticates the `request` fixture and every navigation the browser
// context issues, so the specs stay unaware that auth exists. Cached in env
// because each worker subprocess re-imports this file.
function cachedToken(): string {
  const existing = process.env.DATALIB_TOKEN;
  if (existing) return existing;
  const token = `e2e-${process.pid}`;
  process.env.DATALIB_TOKEN = token;
  return token;
}
const API_TOKEN = cachedToken();

// Locate the bazel-built http binary. Built via:
//   bazelisk build //datalib/backend/http:datalib_http_bin
const backendBin =
  process.env.DATALIB_HTTP_BIN ||
  path.join(workspaceDir, "bazel-bin/datalib/backend/http/datalib_http_bin");

// ── the backends ─────────────────────────────────────────────────────
// Every backend binds `127.0.0.1:0` and announces the port the kernel
// gave it through `--url-file`; nothing here picks one. A port picked in
// advance belongs to whoever binds it first, and the roots above take
// tens of seconds to materialize before any server starts, so there is
// no honest way to hold one. Binding is the only claim there is.
//
// The price is Playwright's `webServer`, which needs the URL before the
// server exists: spawning, readiness and teardown are ours instead.
// Readiness is the health poll in `tests/e2e/global-setup.ts` — the
// url-file lands right after `bind()`, several seconds before the
// backend finishes assembling. `start_backend` in
// `datalib/tauri/src/main.rs` is the same handshake for the desktop app.
type Server = { name: string; url: string; pid: number; log: string };
type Pending = { name: string; child: ChildProcess; urlFile: string; log: string };

const ANNOUNCE_TIMEOUT_MS = 30_000;

// A made-up commit for the backends, so the log panel's source links
// have one to point at (run-log.spec.ts reads it back from the
// environment); a bazel test has no checkout. Pinned in env so worker
// subprocesses see the same one.
process.env.DATALIB_GIT_HASH ??= "e2e0000e2e0000e2e0000e2e0000e2e0000e2e00";

// Playwright's config module can't be async, so the wait for the
// announcements below is a blocking one.
function sleepSync(ms: number): void {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

function logTail(file: string, lines = 30): string {
  try {
    return readFileSync(file, "utf8").split("\n").slice(-lines).join("\n").trim();
  } catch {
    return "(no output)";
  }
}

// The switches the backends' steps and applets read that no real install
// sets. The server and the runner hand a child only what they list, and
// these they list only when `DATALIB_CHILD_ENV` names them.
const TEST_SWITCHES = [
  "DATALIB_CACHE_DIR",
  "DATALIB_EMBED_THREADS",
  "DATALIB_SEARCH_NOW",
  "DATALIB_SEARCH_NO_WARM",
  "DATALIB_HTTP_PLAYBACK",
  "DATALIB_HTTP_PLAYBACK_HOLD",
  "DATALIB_HTTP_PLAYBACK_HOLD_SEALED",
];

function spawnBackend(name: string, root: string, env: Record<string, string> = {}): Pending {
  const dir = path.join(scratchParent, "servers");
  mkdirSync(dir, { recursive: true });
  const urlFile = path.join(dir, `${name}.url`);
  const log = path.join(dir, `${name}.log`);
  rmSync(urlFile, { force: true });
  const fd = openSync(log, "w");
  // stdin is a pipe this process holds open and never writes to. When
  // the runner dies — including a SIGKILL that runs no `globalTeardown`
  // — the kernel closes it, and the backend takes the EOF as its cue to
  // exit (`datalib_parent_watch`). Workers re-importing this config
  // attach through `FW_E2E_SERVERS` and hold no copy of the pipe.
  const child = spawn(backendBin, [root, "--no-open", "--url-file", urlFile], {
    stdio: ["pipe", fd, fd],
    env: {
      ...process.env,
      DATALIB_BIND: "127.0.0.1:0",
      DATALIB_TOKEN: API_TOKEN,
      DATALIB_PARENT_PIPE: "0",
      // The fixture is dated in the 2360s. A grid opens at now, so now is
      // pinned past its newest stamp, and the newest row is the last one.
      DATALIB_SEARCH_NOW: "2400-01-01T00:00:00Z",
      ...env,
      DATALIB_CHILD_ENV: TEST_SWITCHES.join(","),
    },
  });
  closeSync(fd);
  return { name, child, urlFile, log };
}

// The announced URL is `<origin>/?token=<DATALIB_TOKEN>`; the specs want
// the origin. Absent, empty and short of the whole token all read the
// same way here — as "not yet", so a torn read is one more turn of the
// poll rather than a truncated port number that parses.
function announcedOrigin(urlFile: string): string | undefined {
  try {
    const url = new URL(readFileSync(urlFile, "utf8").trim());
    return url.searchParams.get("token") === API_TOKEN ? url.origin : undefined;
  } catch {
    return undefined;
  }
}

function awaitAnnouncements(pending: Pending[]): Server[] {
  const deadline = Date.now() + ANNOUNCE_TIMEOUT_MS;
  const urls = new Map<string, string>();
  for (;;) {
    for (const p of pending) {
      if (urls.has(p.name)) continue;
      const url = announcedOrigin(p.urlFile);
      if (url) urls.set(p.name, url);
    }
    if (urls.size === pending.length) break;
    if (Date.now() >= deadline) {
      const stuck = pending
        .filter((p) => !urls.has(p.name))
        .map((p) => `── ${p.name} (${p.log}):\n${logTail(p.log)}`)
        .join("\n\n");
      throw new Error(
        `datalib-http did not announce a URL within ` +
          `${ANNOUNCE_TIMEOUT_MS / 1000}s:\n\n${stuck}`,
      );
    }
    sleepSync(25);
  }
  return pending.map((p) => ({
    name: p.name,
    url: urls.get(p.name) as string,
    pid: p.child.pid as number,
    log: p.log,
  }));
}

function spawnFirstRunBackends(): Pending[] {
  return [
    spawnBackend("empty", EMPTY_ROOT, FINDS_STEPS),
    // The one server that finds the dash-named binaries on its PATH
    // rather than through `DATALIB_BINARY_DIR`. The scaffold config
    // names `datalib-pipeline`, its steps and the `unified_grid_and_search_index`
    // applet bare, so PATH is how all three are found — the arrangement
    // of an install whose binaries are on PATH but not beside the server,
    // which no other backend here exercises.
    spawnBackend("onboarding", ONBOARDING_ROOT, {
      PATH: `${binDir}${path.delimiter}${process.env.PATH ?? ""}`,
      // Signal's download step reads its passphrase from the
      // environment — the wizard writes the *name* of the variable,
      // never the secret. The step inherits this from the runner, which
      // inherits it from this server, which is the same chain a real
      // install has from the user's shell.
      SIGNAL_BACKUP_PASSPHRASE: FIXTURE_SIGNAL_AEP,
    }),
  ];
}

/// Cached in env like everything else the parent process builds: a
/// worker re-importing this config must attach to the running backends,
/// not start a second set of its own.
function servers(): Server[] {
  const existing = process.env.DATALIB_TEST_E2E_SERVERS;
  if (existing) return JSON.parse(existing) as Server[];
  // The first-run and onboarding specs are in `chromium`, and the
  // sandbox specs bring backends of their own.
  const onlySandboxes = !runs("chromium") && !runs("webkit");
  const pending = [
    ...(onlySandboxes ? [] : [spawnBackend("fixture", fixtureRoot, FINDS_STEPS)]),
    ...(runs("chromium") ? spawnFirstRunBackends() : []),
    // No sandbox spec searches by meaning, and every sandbox's applet
    // loading the model at once kept a 4-vCPU runner at a load of 40 for
    // the part's first two minutes, past the first specs' 5 s expects.
    ...SANDBOX_ROOTS.map((s) =>
      spawnBackend(`sandbox-${s.spec}`, s.root, {
        ...FINDS_STEPS,
        DATALIB_SEARCH_NO_WARM: "1",
        ...(SANDBOX_ENV[s.spec] ?? {}),
      }),
    ),
  ];
  let started: Server[];
  try {
    started = awaitAnnouncements(pending);
  } catch (err) {
    // globalTeardown never runs if this config throws, so the ones that
    // did come up have to be cleaned up here or they outlive the run.
    for (const p of pending) p.child.kill("SIGKILL");
    throw err;
  }
  process.env.DATALIB_TEST_E2E_SERVERS = JSON.stringify(started);
  return started;
}
const SERVERS = servers();

function serverUrl(name: string): string {
  const found = SERVERS.find((s) => s.name === name);
  if (!found) throw new Error(`no backend named ${name}`);
  return found.url;
}

// `undefined` in a part that started no such backend, and so has no
// spec that asks for one.
function maybeServerUrl(name: string): string | undefined {
  return SERVERS.some((s) => s.name === name) ? serverUrl(name) : undefined;
}
const BACKEND_URL = maybeServerUrl("fixture");
const EMPTY_URL = maybeServerUrl("empty");
if (EMPTY_URL) process.env.DATALIB_TEST_E2E_EMPTY_URL = EMPTY_URL;
const ONBOARDING_URL = maybeServerUrl("onboarding");
if (ONBOARDING_URL) process.env.DATALIB_TEST_E2E_ONBOARDING_URL = ONBOARDING_URL;
const SANDBOXES: Sandbox[] = SANDBOX_ROOTS.map((s) => ({
  ...s,
  url: serverUrl(`sandbox-${s.spec}`),
}));
process.env.DATALIB_TEST_E2E_SANDBOXES = JSON.stringify(SANDBOXES);

// ── where the recordings go ──────────────────────────────────────────
const REPORT_DIR = process.env.TEST_UNDECLARED_OUTPUTS_DIR
  ? path.join(process.env.TEST_UNDECLARED_OUTPUTS_DIR, "playwright-report")
  : path.join(here, "playwright-report");
const ARTIFACT_DIR = process.env.TEST_TMPDIR
  ? path.join(process.env.TEST_TMPDIR, "playwright-artifacts")
  : path.join(here, "test-results");

// ── the projects, picked by part ─────────────────────────────────────
const WARMUP: Project = {
  // The search model's cold start, owned and named — see
  // tests/e2e/search-warmup.setup.ts for why it can't be left to
  // whichever spec sorts first. `testMatch` here overrides the
  // top-level `*.spec.ts` pattern, so this file and only this file
  // runs in the project.
  name: "warmup",
  testMatch: /search-warmup\.setup\.ts/,
  use: { browserName: "chromium" },
};
const CHROMIUM: Project = {
  name: "chromium",
  use: { browserName: "chromium" },
  dependencies: ["warmup"],
  // Everything that does not rewrite the config, against the one
  // shared read-only fixture root. The rest get a project apiece
  // below, pointed at a root of their own.
  testIgnore: CONFIG_MUTATING.map((spec) => new RegExp(`${spec}\\.spec\\.ts`)),
};
// One project per config-mutating spec, doing one job: pointing
// `baseURL` at that spec's own backend, so the spec itself can go
// on saying `page.goto("/data_sources")`.
//
// A project gets workers of its own, so each spec's first test also
// launches a browser, and the first four launch together. On CI those
// first tests have taken about 25 s of the default 30 while waiting
// only five for the sources card, which needs longer then
// (`CARD_DRAWN`). `timeout` gives their hooks room; a test that sets its
// own keeps it.
const SANDBOX_PROJECTS: Project[] = SANDBOXES.map((s) => ({
  name: `chromium-${s.spec}`,
  testMatch: new RegExp(`${s.spec}\\.spec\\.ts`),
  timeout: 60_000,
  use: { browserName: "chromium", baseURL: s.url },
}));
const WEBKIT: Project = {
  // The desktop app runs in a WKWebView, and WebKit's layout has twice
  // shipped an invisible AG Grid: it resolves a child's percentage
  // `height` against the parent's *specified* height, so `height: 100%`
  // under a flex-sized parent computes to `auto` and the grid collapses.
  // Rows stay in the DOM, so every count assertion passes while nothing
  // is painted — see `expectGridPainted`. So this project runs what
  // renders or scrolls; a spec that checks only query routing or URL
  // state runs in chromium alone.
  name: "webkit",
  use: { browserName: "webkit" },
  dependencies: ["warmup"],
  testMatch: [
    // Explore / GridCard — the search grid.
    /grid-populated\.spec\.ts/,
    /grid-card-fit\.spec\.ts/,
    /grid-context-menu\.spec\.ts/,
    /contents-cell-clamp\.spec\.ts/,
    /row-click-scroll\.spec\.ts/,
    /row-msg-index-alignment\.spec\.ts/,
    /score-sort-order\.spec\.ts/,
    /selected-message-outline\.spec\.ts/,
    // Clicks, modifier clicks and Tab: where the engines' focus differs.
    /grid-selection\.spec\.ts/,
    /index-columns\.spec\.ts/,
    // The search field, a CodeMirror editor: the desktop app's typing.
    /search-field\.spec\.ts/,
    /column-reveal\.spec\.ts/,
    // A chart mounted into the document frame by the app's own code.
    /document-charts\.spec\.ts/,
    /gallery\.spec\.ts/,
    // The sandboxed DACTAL iframe: an opaque origin loading module
    // scripts, which WebKit and Chromium have disagreed about.
    /dactal-sandbox\.spec\.ts/,
    // The document frame that runs no script; the desktop app is WebKit.
    /document-sandbox\.spec\.ts/,
    // Which requests are a link from another site is the browser's say.
    /links-from-elsewhere\.spec\.ts/,
    // A chip's clicks in that frame: a right-click's auxclick and the
    // menu drawn over the frame.
    /chip-menu\.spec\.ts/,
    // A message header's layout: line-clamp and sticky positioning.
    /chat-header-layout\.spec\.ts/,
    // /data_sources — the sources card's Pipeline table, and the
    // commit-history grid it opens in a modal.
    /data-sources-grid\.spec\.ts/,
    /data-sources-history\.spec\.ts/,
    // The run-log panel's grid, menu and drag-to-group bar.
    /run-log\.spec\.ts/,
    // WebKit alone activates a <label> after a drag-select in it.
    /wizard-help-select\.spec\.ts/,
  ],
};

export default defineConfig({
  testDir: "tests/e2e",
  testMatch: /.*\.spec\.ts$/,
  // Files run in parallel; tests *within* a file keep their declaration
  // order. That is the right split: several specs are written as a
  // sequence (write the config, sync, assert on what the sync did),
  // while no two files share state any more — see `SANDBOXES`.
  fullyParallel: false,
  workers: 4,
  globalSetup: "./tests/e2e/global-setup.ts",
  globalTeardown: "./tests/e2e/global-teardown.ts",
  outputDir: ARTIFACT_DIR,
  // `list` is what a person watching the terminal reads. `html` is the
  // artifact: a self-contained report that embeds each test's video and
  // trace, with the trace viewer built in — open it and you can scrub
  // the run action by action, with a DOM snapshot before and after
  // each. See tests/e2e/README-artifacts.md for how to open one.
  reporter: [["list"], ["html", { outputFolder: REPORT_DIR, open: "never" }]],
  // Drop Playwright's default `-{projectName}-{platform}` snapshot suffix:
  // ours are text dumps of API payloads, identical on every OS. Screenshot
  // snapshots would legitimately differ per platform — opt those back in per
  // `toMatchSnapshot()` call.
  snapshotPathTemplate: "{snapshotDir}/{testFileDir}/{testFileName}-snapshots/{arg}{ext}",
  use: {
    baseURL: BACKEND_URL,
    // Specs running side by side share a library, so the layout is
    // neither read from nor written to it (ContainersView's UNSAVED_KEY):
    // every page starts on the Dashboard plus what its URL names.
    // containers.spec.ts, about keeping the layout, clears this and has a
    // library of its own.
    storageState: {
      cookies: [],
      origins: SERVERS.map((s) => ({
        origin: s.url,
        localStorage: [
          { name: "datalib-layout-unsaved", value: "1" },
          // A search opens on the view picked last (searchViewPref.ts);
          // most specs are about the table, so that is the one picked.
          { name: "datalib-search-view", value: "table" },
        ],
      })),
    },
    headless: true,
    trace: "retain-on-failure",
    extraHTTPHeaders: { authorization: `Bearer ${API_TOKEN}` },
  },
  projects: [
    ...(runs("chromium") || runs("webkit") ? [WARMUP] : []),
    ...(runs("chromium") ? [CHROMIUM] : []),
    ...(runs("sandboxes") ? SANDBOX_PROJECTS : []),
    ...(runs("webkit") ? [WEBKIT] : []),
  ],
});
