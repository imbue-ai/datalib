<script setup lang="ts">
// One run's log, as a grid: every line the run store holds for it,
// sortable and groupable, appended to as the run goes — and
// a picker for the other runs the step took part in, since "what did
// it do last time" is the question right after "what is it doing". The
// picker's last entry is every run at once, with a column saying which.
// The same grid, opened on every run with `process:http` typed in,
// is the server's own log: the store holds that too.
//
// The search box is the same query bar the unified grid has —
// `level:warn -target:sqlx "history"` — read by the server, so a query
// is a string a person can keep, and right-click on a cell adds a
// token to it the same way there.
//
// The tail is a cursor, not a stream: the store assigns each line a
// monotone `seq`, and each `log` frame (someone wrote a line — the
// runner, or the server itself) asks for the lines after the last one
// seen. A run that has finished is read once.
//
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { timeView } from "@/config/timeView";
import { SlickVanillaGridBundle } from "@slickgrid-universal/vanilla-bundle";
import type {
  SlickEventData,
  Column,
  Formatter,
  GridOption,
  GroupingFormatterItem,
  MenuFromCellCallbackArgs,
  SlickDraggableGrouping,
  SlickGrid,
} from "@slickgrid-universal/common";
import { filterToken, replaceToken, tokenValue, withToken } from "@/grid/query";
import SearchField from "@/search/SearchField.vue";
import { KEEP_COLUMN_WIDTHS } from "@/grid/columnLayout";
import { menuSlots, type MenuEntry } from "@/grid/menu";
import { keepActiveOnRecord } from "@/grid/activeCell";
import { redrawChanged } from "@/grid/redrawChanged";
import { openRowsOn, selectAllRowsOnKey } from "@/grid/rowIdioms";
import { copySelectedRowsOnKey } from "@/grid/copyRows";
import { copyToClipboard } from "@/clipboard";
import {
  asking,
  firstWindow,
  MARGIN,
  newestFirst,
  nextFetch,
  withNewer,
  withoutPage,
  withPage,
  type PagedWindow,
} from "@/grid/pagedWindow";
import { EVERYTHING, scopeOf, withScope, type LogScope as Scope } from "@/grid/logScope";
// The column rules and cell helpers every slickgrid here shares.
import "@/cards/tableGrid.css";
import "@/cards/chip.css";
import { millisDateCell, parseStamp } from "@/cards/dates";
import { entities, entityCell } from "@/cards/entities";
import {
  CHIP_SELECTOR,
  asMenuEntries,
  chipMenuOf,
  chipOf,
  openChip,
  runChipAction,
  type Chip,
} from "@/cards/chipActions";
import { type InvocationInfo, type ProcessInfo, type RunInfo, type RunLogLine } from "@/api";
import { useApi } from "@/cards/cardApi";
import {
  fieldsWithoutSource,
  SOURCE_DEFAULT_REF,
  sourceLabel,
  sourceOf,
  sourceUrl,
} from "./runLogSource";
import { page as thisPage } from "@/telemetry";
import { changed, subscribeLive } from "@/live";
import { compareStamps, formatRelative, formatShortStamp } from "@/config/timeFormat";
import { TEXT_ONLY_GRID } from "@/grid/textOnly";

const { fetchInvocations, fetchLog, fetchProcesses, fetchRuns, healthSnapshot } = useApi();

const props = defineProps<{
  /// The run the panel opens on — a request or a job, or a run an older
  /// build recorded — or `*` for every run.
  runId: string;
  /// The step the panel opens on: its newest invocation in the run, once
  /// the run has one, else its lines by name.
  step: string | null;
  /// A launch of the server to open on instead of a run — the one
  /// serving the page, for its own log.
  launchId?: string | null;
  /// What the query bar starts with — `process:http` for the server's
  /// log. Editable like anything typed there.
  initialQuery?: string;
  /// Open scrolled to the line that says how the step ended — the
  /// runner writes its error as the step's last error-level line, a
  /// stop as its last warning — and keep that line marked.
  jumpToEnd?: boolean;
}>();

/// What the panel is showing, for the caller's header.
export type LogScope =
  | { kind: "all" }
  | {
      kind: "run";
      run: RunInfo;
      invocation: InvocationInfo | null;
      process: ProcessInfo | null;
    }
  | { kind: "launch"; launch: ProcessInfo };

const emit = defineEmits<{
  /// The pickers moved, so the caller can say what is on screen.
  (e: "scope-changed", scope: LogScope): void;
  /// A line was asked for in full — a double-click, Enter, or its
  /// right-click menu — for the caller to open. Selecting one is not.
  (e: "line-opened", seq: number): void;
  /// A chip asked for a card: its double-click, or an entry of its menu.
  (e: "open-card", source: string): void;
}>();

/// The picker's "every run" entry. Not a run id: the store's ids are
/// UUIDs, and the job ids that double as run ids are too.
const ALL_RUNS = "*";
const LAUNCH_PREFIX = "launch:";

/// What the query narrows the log to (grid/logScope.ts): the pickers
/// show it, and write it back into the query.
const scope = computed(() => scopeOf(query.value));
/// The first picker: a run, a launch of the server or a page of the app,
/// or everything. A run's value is its id; a launch's or a page's is
/// prefixed, since all are UUIDs.
const picked = computed(
  () =>
    scope.value.run ??
    (scope.value.processId ? `${LAUNCH_PREFIX}${scope.value.processId}` : ALL_RUNS),
);
const allRuns = computed(() => picked.value === ALL_RUNS);
const launchId = computed(() => (scope.value.run ? null : scope.value.processId));
const runId = computed(() => scope.value.run);
/// The runs the picker offers: the ones this step took part in, newest
/// first, or every recent run when the panel is not about one step.
const runs = ref<RunInfo[]>([]);
/// The server's launches, newest first.
const launches = ref<ProcessInfo[]>([]);
/// The runner's processes, newest first: the server's `datalib-pipeline
/// serve` child, whose own lines between runs are its, and a terminal's.
const runners = ref<ProcessInfo[]>([]);
/// The app's pages — one per load in a tab — newest first.
const pages = ref<ProcessInfo[]>([]);
/// The launch or page picked, when one is.
const launch = computed(() =>
  launchId.value
    ? ([...launches.value, ...runners.value, ...pages.value].find(
        (x) => x.process_id === launchId.value,
      ) ?? null)
    : null,
);
/// The invocations of the run on screen, oldest first: what a request or
/// a job started. None for a run an older build recorded.
const runInvocations = ref<InvocationInfo[]>([]);
/// The processes of an older build's run on screen: its runner and its
/// steps' attempts, newest first. Its second picker offers these.
const runProcesses = ref<ProcessInfo[]>([]);
/// The second picker, for a request or a job: one of its invocations,
/// or all of them (`null`).
const currentInvocation = computed(() => {
  const id = scope.value.invocation;
  if (!scope.value.run || !id) return null;
  return runInvocations.value.find((i) => i.invocation_id === id) ?? null;
});
/// The second picker, for an older build's run: one of its processes,
/// the runner by its id or a step's attempt by its step and number, or
/// the whole run (`null`).
const currentProcess = computed(() => {
  const s = scope.value;
  if (!s.run || runInvocations.value.length) return null;
  return (
    runProcesses.value.find((p) =>
      s.step ? p.step === s.step && p.attempt === s.attempt : p.process_id === s.processId,
    ) ?? null
  );
});
/// Whether what is on screen may still be writing — tail while it
/// may: by whether the store has closed it, and until the lists say,
/// a run or launch is taken as still going (tailing a finished one
/// costs nothing).
const live = computed(() => {
  if (launchId.value) return !launch.value || launch.value.finished_at_utc == null;
  if (allRuns.value) return runs.value.some((x) => x.finished_at_utc == null);
  if (currentInvocation.value) return currentInvocation.value.finished_at_utc == null;
  if (currentProcess.value) return currentProcess.value.finished_at_utc == null;
  const r = runs.value.find((x) => x.run_id === runId.value);
  return !r || r.finished_at_utc == null;
});
/// The levels, quietest first — the order the picker offers and the
/// order `min_level:` ranks.
const LEVELS = ["trace", "debug", "info", "warn", "error"] as const;
const MIN_LEVEL_KEY = "min_level";
const DEFAULT_QUERY = `${MIN_LEVEL_KEY}:info`;
/// The query bar. Sent to the server as typed; a change reloads from
/// the start, since the lines it drops are exactly the ones wanted back.
/// Starts at `info` and above: a step logs its commits and batches at
/// `debug`, which is there when asked for and noise otherwise.
const query = ref(props.initialQuery ?? DEFAULT_QUERY);
/// What the picker shows: the query's own `min_level:` word, so typing
/// one and picking one are the same thing; `trace` when there is none.
const minLevel = computed(() => tokenValue(query.value, MIN_LEVEL_KEY) ?? "trace");

function pickLevel(ev: Event) {
  const level = (ev.target as HTMLSelectElement).value;
  const token = level === "trace" ? null : `${MIN_LEVEL_KEY}:${level}`;
  setQuery(replaceToken(query.value, MIN_LEVEL_KEY, token));
}
let queryTimer: ReturnType<typeof setTimeout> | null = null;
/// How many lines the grid holds: the dataset lives in the grid, and a
/// tail appends there rather than replacing it (see `load`).
const lineCount = ref(0);
const busy = ref(false);
const error = ref<string | null>(null);
const panelEl = ref<HTMLElement | null>(null);
/// The lines the grid holds: the newest of the log, newest first, grown
/// at the near end by the tail and at the far end a page at a time as the
/// reader scrolls up (grid/pagedWindow.ts).
let win: PagedWindow<RunLogLine, number> | null = null;
/// Lines per page when opening or scrolling back.
const LOG_PAGE = 500;
/// Lines per request while catching up with the tail.
const TAIL_PAGE = 5000;
/// Bumped by every fresh load, so an older page asked for before it is
/// dropped rather than put above lines it does not belong with.
let generation = 0;
const bySeq = (l: RunLogLine) => l.seq;
const boxEl = ref<HTMLDivElement | null>(null);
// The bundle types its grid and view as optional because they can be
// asked for before `init`; here neither is handed out before both exist.
type Grid = SlickVanillaGridBundle<RunLogLine> & {
  dataView: NonNullable<SlickVanillaGridBundle<RunLogLine>["dataView"]>;
  slickGrid: NonNullable<SlickVanillaGridBundle<RunLogLine>["slickGrid"]>;
};
/// Created on the first line and kept from then on, hidden while a
/// reload leaves nothing to show: a grid created inside a hidden box
/// measures no width and fits its columns to that.
let bundle: Grid | null = null;

// The clock's zone or format changed: every date on screen, drawn again.
watch(timeView, () => bundle?.slickGrid.invalidate());

// An answer about a group or step landed or changed: draw its chips again.
const stopEntities = entities.subscribe(() => {
  const grid = bundle?.slickGrid;
  if (!grid) return;
  const columns = ["group_id", "step"].map((id) => grid.getColumnIndex(id)).filter((i) => i >= 0);
  const { top, bottom } = grid.getRenderedRange();
  for (let row = top; row <= bottom; row++) for (const c of columns) grid.updateCell(row, c);
});
let unsubscribe: (() => void) | null = null;
let inflight = false;
/// A load asked for while another was in flight — a query typed while
/// the tail was appending, or a line logged while a press held the tail
/// back — runs once that one is done, instead of being lost.
let freshPending = false;
let tailPending = false;
/// Set from a press on the grid until just after its release. New
/// lines redraw the rows they move, and a release that lands on a
/// redrawn row fires no click on the old one: on a busy log, a click
/// selected nothing and a right-click opened no menu. So the grid is
/// not touched while a button is down.
let pressed: Promise<void> | null = null;
let release: (() => void) | null = null;

function onGridPointerDown() {
  if (pressed) return;
  pressed = new Promise<void>((resolve) => {
    release = resolve;
  });
}

function onPointerUp() {
  const done = release;
  if (!done) return;
  pressed = null;
  release = null;
  // A task later, so the click or context menu the release fires has
  // been handled before the rows are rebuilt.
  setTimeout(done);
}
/// This grid's right-click menu while it is open. The menu library puts
/// it on `document.body`, named by the grid's uid.
function openMenu(): Element | null {
  const uid = bundle?.slickGrid.getUID();
  return uid ? document.body.querySelector(`.slick-context-menu.${uid}`) : null;
}

/// Resolves once `el` has left the page. Watched rather than heard
/// from: the menu library removes a menu by more than one path, and not
/// every one of them calls the close hook.
function gone(el: Element): Promise<void> {
  return new Promise((done) => {
    const watch = new MutationObserver(() => {
      if (el.isConnected) return;
      watch.disconnect();
      done();
    });
    watch.observe(document.body, { childList: true });
    if (!el.isConnected) {
      watch.disconnect();
      done();
    }
  });
}

/// Wait while someone is using the grid: a button down on it, or a menu
/// open on one of its lines, which acts on the line it was opened on.
async function untilLetAlone() {
  for (;;) {
    if (pressed) {
      await pressed;
      continue;
    }
    const menu = openMenu();
    if (!menu) return;
    await gone(menu);
  }
}

/// The `seq` of the line the panel opened on, which its cells mark.
let jumpedTo: number | null = null;

/// Lines written after the newest one held, however many: the tail is
/// read a page at a time until a page comes back short.
async function tailLines(): Promise<RunLogLine[]> {
  const out: RunLogLine[] = [];
  for (;;) {
    const after = out[out.length - 1]?.seq ?? win!.rows[0]?.seq ?? 0;
    const got = await fetchLog({ q: query.value, afterSeq: after, limit: TAIL_PAGE });
    out.push(...got);
    if (got.length < TAIL_PAGE) return out;
  }
}

async function load(fresh: boolean) {
  if (inflight) {
    if (fresh) freshPending = true;
    else tailPending = true;
    return;
  }
  inflight = true;
  // Nothing held yet, after a first load that failed, say: the tail has
  // nothing to follow on from.
  fresh ||= win === null;
  if (fresh) {
    generation++;
    win = null;
    lineCount.value = 0;
    busy.value = true;
  }
  error.value = null;
  try {
    // A fresh load opens on the newest lines; the older ones come as the
    // reader scrolls up to them.
    const got = fresh ? await fetchLog({ q: query.value, limit: LOG_PAGE }) : await tailLines();
    await untilLetAlone();
    win = fresh
      ? firstWindow(newestFirst(got, LOG_PAGE, bySeq))
      : withNewer(win!, [...got].reverse());
    if (got.length > 0) {
      lineCount.value += got.length;
      // The box is shown once there is a count; the grid must be built
      // or resized after that paint, not before it.
      await nextTick();
      if (!bundle) {
        createGrid(got);
        if (props.jumpToEnd) jumpToEnd(got);
        else bundle!.slickGrid.scrollRowIntoView(got.length - 1);
      } else if (fresh) {
        bundle.dataset = got;
        bundle.slickGrid.scrollRowIntoView(got.length - 1);
      } else {
        // Appended rather than handed over as a new dataset, which would
        // redraw every row and lose the scroll; only the rows the new
        // lines move are redrawn.
        const { slickGrid, dataView } = bundle;
        // Follow the tail only while the reader is already at it: a
        // scroll up to read something must not be yanked back down.
        const follow = atBottom(slickGrid);
        keepActiveOnRecord(slickGrid, dataView, () => {
          redrawChanged(slickGrid, dataView, () => {
            dataView.beginUpdate();
            dataView.addItems(got);
            dataView.reSort();
            dataView.endUpdate();
          });
          if (follow) slickGrid.scrollRowIntoView(slickGrid.getDataLength() - 1);
        });
      }
    } else if (fresh && bundle) {
      bundle.dataset = [];
    }
  } catch (e) {
    error.value = (e as Error).message;
  } finally {
    busy.value = false;
    inflight = false;
    if (freshPending) {
      freshPending = false;
      tailPending = false;
      void load(true);
    } else if (tailPending) {
      tailPending = false;
      void load(false);
    }
  }
}

/// The line that says how the step ended: the one the runner wrote at
/// finish, else the last warning or error. Scrolled to on the first
/// paint, with a few lines of what led up to it above.
function jumpToEnd(lines: RunLogLine[]) {
  const isFinish = (l: RunLogLine) => !!l.fields && /"finished"/.test(l.fields);
  const isProblem = (l: RunLogLine) => l.level === "error" || l.level === "warn";
  const target = [...lines].reverse().find(isFinish) ?? [...lines].reverse().find(isProblem);
  if (!target || !bundle) return;
  jumpedTo = target.seq;
  const row = bundle.dataView.getRowById(target.seq);
  if (row == null) return;
  const grid = bundle.slickGrid;
  const vp = grid.getViewportNode();
  const visible = vp ? Math.floor(vp.clientHeight / ROW_HEIGHT) : 10;
  grid.scrollRowToTop(Math.max(0, row - Math.floor(visible / 2)));
  grid.invalidateRow(row);
  grid.render();
}

/// Read off the viewport when asked, not kept from the last scroll
/// event: the grid hears a scroll a frame after it happens, later still
/// on a busy page, and a line arriving in between would pull a reader
/// who had just scrolled up back down to the end.
function atBottom(grid: SlickGrid): boolean {
  const vp = grid.getViewportNode();
  return !vp || vp.scrollTop + vp.clientHeight >= vp.scrollHeight - 2 * ROW_HEIGHT;
}

function onScroll() {
  void loadOlder();
}

/// Lines from before the oldest one held, once the reader scrolls near
/// it. Only while the lines are in the log's own order: sorted by another
/// column or grouped, the top of the grid is not the oldest line, and the
/// sort or the groups cover the lines held.
async function loadOlder() {
  if (!bundle || !win) return;
  const grid = bundle.slickGrid;
  if (grid.getSortColumns().length > 0 || (groupingPlugin?.columnsGroupBy.length ?? 0) > 0) {
    return;
  }
  const top = grid.getViewport().top;
  const fetch = nextFetch(win, win.rows.length - 1 - top + MARGIN, LOG_PAGE);
  if (!fetch) return;
  const asked = generation;
  win = asking(win, fetch);
  try {
    const got = await fetchLog({ q: query.value, beforeSeq: fetch.from, limit: fetch.limit });
    await untilLetAlone();
    if (asked !== generation || !win || !bundle) return;
    // A log page carries no commit (`at` is null on both), so it never
    // comes back as "moved".
    win = withPage(win, fetch.from, newestFirst(got, fetch.limit, bySeq)) as typeof win;
    if (got.length === 0) return;
    lineCount.value += got.length;
    const { slickGrid, dataView } = bundle;
    // The line at the top stays at the top: the older ones go above it,
    // out of sight until the reader scrolls on.
    const anchor = (dataView.getItem(slickGrid.getViewport().top) as RunLogLine | undefined)?.seq;
    keepActiveOnRecord(slickGrid, dataView, () => {
      redrawChanged(slickGrid, dataView, () => {
        dataView.beginUpdate();
        dataView.insertItems(0, got);
        dataView.endUpdate();
      });
      const row = anchor == null ? undefined : dataView.getRowById(anchor);
      if (row != null) slickGrid.scrollRowToTop(row);
    });
  } catch (e) {
    if (asked === generation && win) win = withoutPage(win, fetch.from);
    error.value = (e as Error).message;
  }
}

function setQuery(q: string) {
  query.value = q;
  void load(true);
}

/// A token added from outside — the inspector's keep / exclude.
function addToken(token: string) {
  setQuery(withToken(query.value, token));
}

defineExpose({ addToken });

/// Typing waits for a pause; a token from the menu applies at once.
function onQueryInput(q: string) {
  if (queryTimer) clearTimeout(queryTimer);
  queryTimer = setTimeout(() => setQuery(q), 250);
}

async function loadRuns() {
  try {
    [runs.value, launches.value, runners.value, pages.value] = await Promise.all([
      fetchRuns({ step: props.step ?? undefined, limit: 30 }),
      fetchProcesses({ process: "http", limit: 20 }),
      fetchProcesses({ process: "dag", limit: 20 }),
      fetchProcesses({ process: "ui", limit: 20 }),
    ]);
  } catch {
    // The pickers are a convenience; the opened run still shows.
  }
}

/// What the second picker offers for `run`: a request's or a job's
/// invocations, or an older build's run's processes.
async function loadProcesses(run: string | null) {
  if (!run) {
    runInvocations.value = [];
    runProcesses.value = [];
    return;
  }
  try {
    runInvocations.value = await fetchInvocations(run);
    runProcesses.value = runInvocations.value.length
      ? []
      : await fetchProcesses({ run, limit: 1000 });
  } catch {
    runInvocations.value = [];
    runProcesses.value = [];
  }
}

/// A run, opened on a step: its newest invocation there; for an older
/// build's run, its newest attempt; or the step by name before it has
/// either.
function onStep(run: string, step: string): Scope {
  const invocation = runInvocations.value.filter((i) => i.step === step).at(-1);
  if (invocation) return { ...EVERYTHING, run, invocation: invocation.invocation_id };
  const newest = runProcesses.value.find((p) => p.step === step);
  return { ...EVERYTHING, run, step, attempt: newest?.attempt ?? null };
}

function announce() {
  if (launchId.value) {
    if (launch.value) emit("scope-changed", { kind: "launch", launch: launch.value });
    return;
  }
  const run = runs.value.find((r) => r.run_id === runId.value);
  emit(
    "scope-changed",
    run
      ? {
          kind: "run",
          run,
          invocation: currentInvocation.value,
          process: currentProcess.value,
        }
      : { kind: "all" },
  );
}

/// Show `next` instead of what is on screen: written into the query,
/// which is what the panel reads.
function rescope(next: Scope) {
  query.value = withScope(query.value, next);
  announce();
  void load(true);
}

async function pickScope(ev: Event) {
  const value = (ev.target as HTMLSelectElement).value;
  const next: Scope =
    value === ALL_RUNS
      ? EVERYTHING
      : value.startsWith(LAUNCH_PREFIX)
        ? { ...EVERYTHING, processId: value.slice(LAUNCH_PREFIX.length) }
        : { ...EVERYTHING, run: value };
  await loadProcesses(next.run);
  rescope(next.run && props.step ? onStep(next.run, props.step) : next);
}

function pickInvocation(ev: Event) {
  const id = (ev.target as HTMLSelectElement).value;
  rescope({ ...EVERYTHING, run: scope.value.run, invocation: id || null });
}

/// How an invocation reads in its picker: its step, when it started, and
/// how it stands.
function invocationLabel(i: InvocationInfo): string {
  const verb = i.verb ? ` --${i.verb}` : "";
  const attempts = i.attempt > 1 ? ` · ${i.attempt} attempts` : "";
  return `${i.step}${verb} · ${formatShortStamp(i.started_at_utc)} · ${i.state}${attempts}`;
}

function pickProcess(ev: Event) {
  const id = (ev.target as HTMLSelectElement).value;
  const p = runProcesses.value.find((x) => x.process_id === id);
  const run = scope.value.run;
  // A step's attempt by subject: what came out of it and what the
  // runner said about it. The runner by author.
  rescope(
    !p
      ? { ...EVERYTHING, run }
      : p.step
        ? { ...EVERYTHING, run, step: p.step, attempt: p.attempt ?? null }
        : { ...EVERYTHING, run, processId: p.process_id },
  );
}

/// How a process reads in its picker: which step and attempt, or the
/// runner, and how it ended.
function processLabel(p: ProcessInfo): string {
  const who = p.step ? `${p.step} · attempt ${p.attempt ?? "?"}` : "the runner";
  return `${who} · ${processEnd(p)}`;
}

function processEnd(p: ProcessInfo): string {
  if (p.finished_at_utc == null) return "running";
  if (p.signal != null) return `ended by signal ${p.signal}`;
  if (p.exit_code != null) return p.exit_code === 0 ? "exited 0" : `exited ${p.exit_code}`;
  return "finished";
}

/// A picker entry's start: relative for "how stale", then the day and
/// minute, since a dozen runs are all "3 days ago".
function pickerWhen(iso: string): string {
  return `${formatRelative(iso, Date.now())} · ${formatShortStamp(iso)}`;
}

/// How a launch reads: when it started, and whether it is the server
/// serving this page.
function launchLabel(l: ProcessInfo): string {
  const when = pickerWhen(l.started_at_utc);
  const state = l.finished_at_utc == null ? "running" : "ended";
  const mine = l.process_id === healthSnapshot()?.process_id ? " · this server" : "";
  return `server started ${when} · ${state}${mine}`;
}

/// How a runner reads: when it started, and whether it still runs.
function runnerLabel(r: ProcessInfo): string {
  const when = pickerWhen(r.started_at_utc);
  const state = r.finished_at_utc == null ? "running" : "ended";
  return `runner started ${when} · ${state}`;
}

/// How a page reads: when it opened, whether it is still open, and
/// whether it is the one this panel is on.
function pageLabel(p: ProcessInfo): string {
  const when = pickerWhen(p.started_at_utc);
  const state = p.finished_at_utc == null ? "open" : "closed";
  const mine = p.process_id === thisPage.process_id ? " · this page" : "";
  return `page opened ${when} · ${state}${mine}`;
}

/// The run id as the column shows it: the first block of the UUID, which
/// is what someone reads off the header to tell two runs apart. The whole
/// id is in the tooltip.
function shortRunId(id: string): string {
  return id.split("-")[0] ?? id;
}

/// How a run reads in the picker: what it was, when it started, and how
/// it stands — the id itself is in the header for whoever needs it.
function runLabel(r: RunInfo): string {
  const when = pickerWhen(r.started_at_utc);
  const kind = RUN_KINDS[r.kind ?? ""] ?? "";
  const by = r.by ? ` by ${r.by}` : "";
  const state = r.finished_at_utc == null ? " · running" : r.outcome ? ` · ${r.outcome}` : "";
  const old = r.old ? " · from an older Datalib" : "";
  return `${kind}${by} · ${when}${state}${old}`;
}

/// What a run was, as its picker entry starts: a sync someone asked for,
/// a job, or a run an older build recorded under its own word.
const RUN_KINDS: Record<string, string> = {
  sync: "Sync",
  reset: "Reset",
  purge: "Removing a source",
  compact: "Giving back disk",
  collect: "Giving back disk",
  prepare: "Updating data",
  migrate: "Updating data",
  shrink: "Giving back disk",
};

function levelClass(line: RunLogLine | undefined): string {
  const l = line?.level;
  const level = l === "error" ? "rl-error" : l === "warn" ? "rl-warn" : "";
  return line && line.seq === jumpedTo ? `${level} rl-jumped` : level;
}

const ROW_HEIGHT = 24;

/// A cell's text, with the row's level colour and the whole value on
/// hover. Text, never HTML: the grid is `TEXT_ONLY_GRID`, so a
/// log line that contains markup is shown as the characters it is.
const plain: Formatter<RunLogLine> = (_r, _c, value, _col, line) => ({
  text: value == null ? "" : String(value),
  toolTip: value == null ? "" : String(value),
  addClasses: levelClass(line),
});

/// The Group and Step cells are chips (docs/dev/chips.md): the name
/// the config gives the group or step now, its mark and its status, from
/// `entities`, or the id where it has none. The line's level class
/// stays on the cell.
const groupChip: Formatter<RunLogLine> = (r, c, value, col, line, grid) =>
  typeof value === "string" && value && line.group_node
    ? chipResult(line.group_node, value, line)
    : plain(r, c, value, col, line, grid);
const stepChip: Formatter<RunLogLine> = (r, c, value, col, line, grid) =>
  typeof value === "string" && value && line.step_node
    ? chipResult(line.step_node, value, line)
    : plain(r, c, value, col, line, grid);
function chipResult(uri: string, shown: string, line: RunLogLine) {
  return {
    html: entityCell(uri, shown, entities.lookup(uri), null),
    addClasses: levelClass(line),
  };
}

/// The line's structured fields, less the two the Source column shows.
const otherFields: Formatter<RunLogLine> = (_r, _c, value, _col, line) => {
  const text = fieldsWithoutSource(value == null ? null : String(value));
  return { text, toolTip: text, addClasses: levelClass(line) };
};

/// The commit's first ten characters; the whole hash on hover.
const commitShort: Formatter<RunLogLine> = (_r, _c, value, _col, line) => ({
  text: value ? String(value).slice(0, 10) : "",
  toolTip: value ? String(value) : "",
  addClasses: levelClass(line),
});

/// What a `rl-clip-left` cell holds: an isolated left-to-right run, so
/// the cell's right-to-left direction clips the text's start and does
/// not reorder it (see the class's CSS).
function clippedFromLeft(text: string): HTMLElement {
  const el = document.createElement("span");
  el.className = "rl-ltr";
  el.textContent = text;
  return el;
}

/// A date chip to the millisecond, which a narrow column cuts from the
/// left; from T0 while one is set, right-justified so the units line up.
const dateTime: Formatter<RunLogLine> = (_r, _c, value) => {
  const iso = value ? String(value) : "";
  if (!parseStamp(iso)) return { html: clippedFromLeft(iso), toolTip: iso };
  return { html: millisDateCell(iso), addClasses: timeView.value.t0 ? "rl-from-t0" : "" };
};

const runIdShort: Formatter<RunLogLine> = (_r, _c, value) => ({
  text: shortRunId(String(value ?? "")),
  toolTip: String(value ?? ""),
});

/// `file:line`, as a link to that line on GitHub at the process's
/// commit when one is known, else at `main`; text only for a file
/// outside the repo. Clipped from the left like Time: the file's name
/// and the line tell the lines apart, the directories are the same for
/// most.
const source: Formatter<RunLogLine> = (_r, _c, _value, _col, line) => {
  const src = sourceOf(line?.fields);
  if (!src) return { text: "", toolTip: "", addClasses: levelClass(line) };
  const shown = sourceLabel(src);
  const commit = line?.git_hash ?? null;
  const href = sourceUrl(commit, src);
  if (!href) return { html: clippedFromLeft(shown), toolTip: shown, addClasses: levelClass(line) };
  const a = document.createElement("a");
  a.className = "rl-source rl-ltr";
  a.textContent = shown;
  a.href = href;
  a.target = "_blank";
  a.rel = "noopener";
  const at = commit ? commit.slice(0, 10) : `${SOURCE_DEFAULT_REF} (commit unknown)`;
  return { html: a, toolTip: `${shown} at ${at}`, addClasses: levelClass(line) };
};

/// What a cell copies as when its line is copied: the whole value where
/// the cell shortens it, the stamp as stored.
function copyCell(column: Column<RunLogLine>, line: RunLogLine): string {
  if (column.id === "source") {
    const src = sourceOf(line.fields);
    return src ? sourceLabel(src) : "";
  }
  if (column.id === "fields") return fieldsWithoutSource(line.fields);
  const value = line[column.field as keyof RunLogLine];
  return value == null ? "" : String(value);
}

/// What a group row says: the column, its value and how many lines
/// share it. An element rather than a string for the reason `plain`
/// gives.
function groupTitle(name: string, kind: "group" | "step" | null = null) {
  return (g: GroupingFormatterItem) => {
    const el = document.createElement("span");
    el.className = "rl-group";
    const value = g.value === "" || g.value == null ? null : String(g.value);
    // Every line of the group has the one value, and so the one node. The
    // grid's group carries its rows; its declared type leaves them out.
    const first = (g as GroupingFormatterItem & { rows?: RunLogLine[] }).rows?.[0];
    const uri = kind === "group" ? first?.group_node : kind === "step" ? first?.step_node : null;
    if (value && uri) {
      el.append(`${name}: `, entityCell(uri, value, entities.lookup(uri), null));
    } else {
      el.textContent = `${name}: ${value ?? "—"}`;
    }
    const count = document.createElement("span");
    count.className = "rl-group-count";
    count.textContent = ` (${g.count})`;
    el.appendChild(count);
    return el as unknown as string;
  };
}

/// A column the drag-to-group bar accepts. Only a column carrying
/// `grouping` can be dropped there, which is how Time and Fields (one of
/// a kind per line: a group per row) stay out of it.
function groupable(name: string, field: keyof RunLogLine, kind: "group" | "step" | null = null) {
  return { grouping: { getter: field, formatter: groupTitle(name, kind), collapsed: false } };
}

function buildColumns(): Column<RunLogLine>[] {
  // `col-id` on every header and cell, for a test to find a column by.
  return columnSet().map((c) => ({
    ...c,
    cellAttrs: { "col-id": String(c.id) },
    headerCellAttrs: { "col-id": String(c.id) },
  }));
}

/// Every column the log has, in the order they sit. The seven a reader
/// wants on every line are shown; the rest — which run, which process,
/// which commit, which thread, which module — say the same thing on
/// line after line of one process's log, so they start hidden. So does
/// the group: the Step chip names it ("Slack · Download"). The
/// grid menu puts any of them back, and the line opened beside the
/// grid carries them all whether or not their column is up.
function columnSet(): Column<RunLogLine>[] {
  return [
    {
      id: "ts_utc",
      name: "Time",
      field: "ts_utc",
      width: 120,
      // The whole stamp to the millisecond, in the clock's zone (a
      // step's own lines are stamped in UTC, the runner's in local time).
      // Clipped from the left, and 120px shows the time of day: the
      // seconds and milliseconds are what tell one line from the next,
      // the date is the same for most; widen the column for it.
      cssClass: "rl-clip-left",
      formatter: dateTime,
      sortable: true,
      sortComparer: (a, b, dir) => compareStamps(a, b) * (dir ?? 1),
    },
    {
      id: "invocation_id",
      name: "Invocation",
      field: "invocation_id",
      width: 100,
      hidden: true,
      formatter: runIdShort,
      sortable: true,
      ...groupable("Invocation", "invocation_id"),
    },
    {
      id: "run_id",
      name: "Run",
      field: "run_id",
      width: 100,
      hidden: true,
      formatter: runIdShort,
      sortable: true,
      ...groupable("Run", "run_id"),
    },
    {
      id: "process",
      name: "Process",
      field: "process",
      width: 90,
      hidden: true,
      formatter: plain,
      sortable: true,
      ...groupable("Process", "process"),
    },
    {
      id: "git_hash",
      name: "Commit",
      field: "git_hash",
      width: 100,
      hidden: true,
      formatter: commitShort,
      sortable: true,
      ...groupable("Commit", "git_hash"),
    },
    {
      id: "group_id",
      name: "Group",
      field: "group_id",
      width: 110,
      hidden: true,
      formatter: groupChip,
      sortable: true,
      ...groupable("Group", "group_id", "group"),
    },
    {
      id: "step",
      name: "Step",
      field: "step",
      width: 140,
      formatter: stepChip,
      sortable: true,
      ...groupable("Step", "step", "step"),
    },
    {
      id: "level",
      name: "Level",
      field: "level",
      width: 80,
      formatter: plain,
      sortable: true,
      ...groupable("Level", "level"),
    },
    {
      id: "stream",
      name: "Stream",
      field: "stream",
      width: 84,
      formatter: plain,
      sortable: true,
      ...groupable("Stream", "stream"),
    },
    {
      id: "thread",
      name: "Thread",
      field: "thread",
      width: 150,
      hidden: true,
      formatter: plain,
      sortable: true,
      ...groupable("Thread", "thread"),
    },
    {
      id: "target",
      name: "Target",
      field: "target",
      width: 200,
      hidden: true,
      formatter: plain,
      sortable: true,
      ...groupable("Target", "target"),
    },
    {
      id: "source",
      name: "Source",
      // The value is read out of `fields`; the column has no field of its
      // own, and the id is what the header and the test find it by.
      field: "fields",
      width: 120,
      cssClass: "rl-clip-left",
      formatter: source,
      sortable: false,
    },
    {
      id: "msg",
      name: "Message",
      field: "msg",
      width: 600,
      formatter: plain,
      sortable: true,
      ...groupable("Message", "msg"),
    },
    {
      id: "fields",
      name: "Fields",
      field: "fields",
      width: 220,
      formatter: otherFields,
      sortable: true,
    },
  ];
}

// Right-click on a cell: keep only the lines sharing its value, or drop
// them — a token on the query bar, as in the unified grid. The key is the
// column's name in the log's vocabulary (`datalib_runs::query::KEYS`);
// a column with none, like Time, offers nothing.
const QUERY_KEYS: Partial<Record<keyof RunLogLine, string>> = {
  invocation_id: "invocation",
  run_id: "run",
  process: "process",
  git_hash: "commit",
  group_id: "group",
  step: "step",
  level: "level",
  stream: "stream",
  target: "target",
  thread: "thread",
  msg: "msg",
};

/// The column and the line under the right-click. `onBeforeMenuShow` is
/// handed the cell's coordinates and nothing else; the command callbacks
/// get the column and the row as well.
function underMenu(args: MenuFromCellCallbackArgs) {
  const column = (args.column ?? args.grid.getColumns()[args.cell ?? -1]) as
    Column<RunLogLine> | undefined;
  const line = (args.dataContext ?? args.grid.getDataItem(args.row ?? -1)) as
    RunLogLine | undefined;
  return { column, line };
}

/// The cell under the right-click, as the menu needs it: the query key
/// for its column, the raw value and the value as shown. Null when the
/// column has no key or the cell is empty.
function cellUnderMenu(args: MenuFromCellCallbackArgs): {
  header: string;
  key: string;
  value: string;
  shown: string;
} | null {
  const { column, line } = underMenu(args);
  const field = column?.field as keyof RunLogLine | undefined;
  const key = field && QUERY_KEYS[field];
  if (!column || !line || !field || !key) return null;
  const raw = line[field];
  if (raw == null || raw === "") return null;
  const value = String(raw);
  const shown = field === "run_id" || field === "invocation_id" ? shortRunId(value) : value;
  return { header: String(column.name ?? key), key, value, shown };
}

/// The chip in the cell under the right-click, the Group's or the Step's.
function chipUnderMenu(args: MenuFromCellCallbackArgs): Chip | null {
  const node =
    args.row != null && args.cell != null ? args.grid.getCellNode(args.row, args.cell) : null;
  const el = node?.querySelector<HTMLElement>(CHIP_SELECTOR);
  return el ? chipOf(el) : null;
}

/// The chip's own menu, as it is everywhere.
function chipEntries(chip: Chip): MenuEntry[] {
  const host = { openCard: (source: string) => emit("open-card", source) };
  return asMenuEntries(chipMenuOf(chip), (id) => void runChipAction(id, chip, host));
}

/// The menu for the cell under the right-click: its chip's entries, then
/// the cell's. Read on each opening, since the entries name the cell's
/// value.
function menuEntries(args: MenuFromCellCallbackArgs): MenuEntry[] {
  const cell = cellUnderMenu(args);
  const chip = chipUnderMenu(args);
  const entries: MenuEntry[] = chip ? chipEntries(chip) : [];
  const { column, line } = underMenu(args);
  if (line && typeof line.seq === "number") {
    if (entries.length) entries.push({ name: "", separator: true });
    const seq = line.seq;
    entries.push({ name: "Open this line", action: () => emit("line-opened", seq) });
  }
  if (cell) {
    if (entries.length) entries.push({ name: "", separator: true });
    entries.push(
      {
        name: `Keep only ${cell.header}=${cell.shown}`,
        action: () => setQuery(withToken(query.value, filterToken(cell.key, cell.value, false))),
      },
      {
        name: `Exclude all ${cell.header}=${cell.shown}`,
        action: () => setQuery(withToken(query.value, filterToken(cell.key, cell.value, true))),
      },
    );
  }
  const text = column && line && typeof line.seq === "number" ? copyCell(column, line) : "";
  if (text) {
    if (entries.length) entries.push({ name: "", separator: true });
    entries.push({
      name: `Copy ${String(column!.name ?? column!.id)}`,
      action: () => void copyToClipboard(text),
    });
  }
  if (query.value.trim()) {
    if (entries.length) entries.push({ name: "", separator: true });
    entries.push({ name: "Clear the query", action: () => setQuery("") });
  }
  return entries;
}

function isDark(): boolean {
  return document.documentElement.dataset.theme === "dark";
}

function gridOptions(): GridOption {
  return {
    datasetIdPropertyName: "seq",
    // Cells and group rows are text (see `plain`), never markup.
    ...TEXT_ONLY_GRID,
    // A click only selects (grid/rowIdioms.ts): several with ⌘ or
    // Shift, for ⌘C to copy as TSV. A line opens in full beside the
    // card on a double-click, Enter or its menu.
    enableCellNavigation: true,
    enableSelection: true,
    multiSelect: true,
    selectionOptions: { selectActiveRow: true },
    enableTextSelectionOnCells: true,
    enableAutoTooltip: false,
    enableEmptyDataWarningMessage: false,
    multiColumnSort: false,
    rowHeight: ROW_HEIGHT,
    headerRowHeight: 30,
    darkMode: isDark(),
    // The grid fills its container, whatever the panel's size, rather
    // than measuring the window: the panel is a dialog over the page.
    enableAutoResize: true,
    ...KEEP_COLUMN_WIDTHS,
    autoResize: {
      // The frame around the box, not the box: the resizer sizes the box
      // to what it measures, and a box it also measured would then stop
      // following the panel.
      container: boxEl.value!.parentElement!,
      calculateAvailableSizeBy: "container",
      resizeDetection: "container",
      autoHeight: false,
      bottomPadding: 0,
      minHeight: 200,
    },
    // Grouping by run, by process, by level, by target — the questions a
    // log answers once it holds more than one run. Groups open expanded:
    // the point is to organise the lines, not to hide them, and the counts
    // on the group rows read the same either way.
    enableGrouping: true,
    enableDraggableGrouping: true,
    createPreHeaderPanel: true,
    showPreHeaderPanel: true,
    preHeaderPanelHeight: 30,
    draggableGrouping: {
      dropPlaceHolderText:
        "Drag a column here to group the lines by it — Group, Step, Level, Stream",
      hideToggleAllButton: false,
      toggleAllButtonText: "Expand / collapse all",
      // The theme ships these icons but draws nothing for the plugin's
      // default classes; the chip's controls are invisible without them.
      deleteIconCssClass: "mdi mdi-close",
      sortAscIconCssClass: "mdi mdi-arrow-up",
      sortDescIconCssClass: "mdi mdi-arrow-down",
      onExtensionRegistered: (plugin) => {
        groupingPlugin = plugin;
      },
    },
    // The five columns `columnSet` starts hidden are put back from
    // here, the way the Explore grid's are.
    enableGridMenu: true,
    enableColumnPicker: true,
    enableContextMenu: true,
    contextMenu: {
      // Following the tail scrolls, and a menu open on a line stays
      // open until the reader is done with it.
      hideMenuOnScroll: false,
      // Ours copies the cell as a copied line has it; the grid's copies
      // the raw field, the whole of `fields` for Source.
      hideCommands: ["copy"],
      ...menuSlots(28, menuEntries),
    },
  };
}

let groupingPlugin: SlickDraggableGrouping | null = null;

function createGrid(first: RunLogLine[]) {
  if (bundle || !boxEl.value) return;
  const options = gridOptions();
  // Inside a card the grid's own stylesheet — row heights, column
  // widths — has to land in the shadow root, or the rows have no
  // height.
  const root = boxEl.value.getRootNode();
  if (root instanceof ShadowRoot) options.shadowRoot = root;
  const b = new SlickVanillaGridBundle<RunLogLine>(
    boxEl.value,
    buildColumns(),
    options,
    first,
  ) as Grid;
  bundle = b;
  b.slickGrid.onScroll.subscribe(onScroll);
  // A chip is a link: a click on it selects the line, and its href,
  // which names something in this app, is never followed. A double-click
  // on it opens the group's dashboard or the step's log, not the line.
  const entityAt = (e: SlickEventData) =>
    (e.getNativeEvent<MouseEvent>()?.target as Element | null)?.closest?.<HTMLElement>(
      "a.chip[data-entity]",
    ) ?? null;
  b.slickGrid.onClick.subscribe((e) => {
    if (entityAt(e)) e.getNativeEvent<MouseEvent>()?.preventDefault();
  });
  b.slickGrid.onDblClick.subscribe((e) => {
    const el = entityAt(e);
    const chip = el ? chipOf(el, e.getNativeEvent<MouseEvent>()?.target) : null;
    if (!chip || !openChip(chip, null, (source) => emit("open-card", source))) return;
    e.stopImmediatePropagation();
  });
  const lineAt = (row: number): RunLogLine | null => {
    const line = b.dataView.getItem(row) as RunLogLine | undefined;
    // A group row is no line.
    return line && typeof line.seq === "number" ? line : null;
  };
  openRowsOn(b.slickGrid, lineAt, (line) => emit("line-opened", line.seq));
  selectAllRowsOnKey(b.slickGrid, lineAt);
  copySelectedRowsOnKey(b.slickGrid, lineAt, copyCell);
  (window as unknown as { __fwRunLogApi?: unknown }).__fwRunLogApi = {
    // Whether lines older than the oldest held are still to be read: a
    // test scrolls up until they are not, and the top is the log's start.
    hasOlder: () => win !== null && (win.next !== null || win.pending !== null),
  };
}

/// The app's theme is an attribute on `<html>`; the grid's is an option.
let themeWatch: MutationObserver | null = null;

onMounted(async () => {
  // On the window, so a release outside the grid still ends the press.
  window.addEventListener("pointerup", onPointerUp, true);
  window.addEventListener("pointercancel", onPointerUp, true);
  // What the panel was opened on, written into its query. The run's
  // processes first, so a step opens on its attempt rather than on the
  // run and then jumps; the pickers' lists with them, so the header can
  // say what opened.
  // A scope the opening query names (`invocation:` from a commit's
  // history) is kept, within the run it was opened on.
  const asked = scopeOf(query.value);
  let opening: Scope = props.launchId
    ? { ...EVERYTHING, processId: props.launchId }
    : props.runId === ALL_RUNS
      ? asked
      : { ...asked, run: props.runId };
  await Promise.all([loadProcesses(opening.run), loadRuns()]);
  // A step opened with no run — a step chip's "Show its log" — opens on
  // the step's newest run, as its Sources row does; one that never ran,
  // on the step alone. Never on everything, which loses the step.
  if (props.step && !opening.run && !opening.processId) {
    const newest = runs.value[0]?.run_id ?? null;
    if (newest) {
      opening = { ...EVERYTHING, run: newest };
      await loadProcesses(newest);
    } else {
      opening = { ...EVERYTHING, step: props.step };
    }
  }
  rescope(opening.run && props.step ? onStep(opening.run, props.step) : opening);
  unsubscribe = subscribeLive(
    {
      root: (e) => {
        if (changed(e, "log") && live.value) void load(false);
        // A step's new attempt is a new process for the picker to offer.
        if (changed(e, "processes")) void loadProcesses(runId.value);
      },
      resync: () => {
        void loadRuns();
        void loadProcesses(runId.value);
        if (live.value) void load(false);
      },
    },
    { onScreen: panelEl.value ?? undefined },
  );
  themeWatch = new MutationObserver(() => bundle?.setDarkMode(isDark()));
  themeWatch.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme"],
  });
});

onUnmounted(stopEntities);
onUnmounted(() => {
  window.removeEventListener("pointerup", onPointerUp, true);
  window.removeEventListener("pointercancel", onPointerUp, true);
  onPointerUp();
  unsubscribe?.();
  unsubscribe = null;
  themeWatch?.disconnect();
  themeWatch = null;
  bundle?.dispose();
  bundle = null;
  groupingPlugin = null;
  delete (window as unknown as { __fwRunLogApi?: unknown }).__fwRunLogApi;
});
</script>

<template>
  <div ref="panelEl" class="rl-panel" :aria-busy="busy">
    <div class="rl-bar">
      <SearchField
        class="rl-search"
        base="/api/log"
        placeholder='Search the log — words, or level:warn -target:sqlx "a phrase"'
        label="Search the log"
        :model-value="query"
        :open-card="(source: string) => emit('open-card', source)"
        @update:model-value="onQueryInput"
      />
      <label class="rl-level">
        at least
        <select
          class="rl-run"
          :value="minLevel"
          aria-label="Lowest level to show"
          @change="pickLevel"
        >
          <option v-for="l in LEVELS" :key="l" :value="l">{{ l }}</option>
        </select>
      </label>
      <select class="rl-run" :value="picked" aria-label="Which run or launch" @change="pickScope">
        <optgroup v-if="runs.length" label="Runs">
          <option v-for="r in runs" :key="r.run_id" :value="r.run_id">
            {{ runLabel(r) }}
          </option>
        </optgroup>
        <optgroup v-if="launches.length" label="The server">
          <option v-for="l in launches" :key="l.process_id" :value="LAUNCH_PREFIX + l.process_id">
            {{ launchLabel(l) }}
          </option>
        </optgroup>
        <optgroup v-if="runners.length" label="The runner">
          <option v-for="r in runners" :key="r.process_id" :value="LAUNCH_PREFIX + r.process_id">
            {{ runnerLabel(r) }}
          </option>
        </optgroup>
        <optgroup v-if="pages.length" label="Pages of the app">
          <option v-for="p in pages" :key="p.process_id" :value="LAUNCH_PREFIX + p.process_id">
            {{ pageLabel(p) }}
          </option>
        </optgroup>
        <option :value="ALL_RUNS">everything the store holds</option>
      </select>
      <select
        v-if="runId && runInvocations.length"
        class="rl-run"
        :value="currentInvocation?.invocation_id ?? ''"
        aria-label="Which invocation of the run"
        @change="pickInvocation"
      >
        <option value="">every invocation of the run</option>
        <option v-for="i in runInvocations" :key="i.invocation_id" :value="i.invocation_id">
          {{ invocationLabel(i) }}
        </option>
      </select>
      <select
        v-else-if="runId && runProcesses.length"
        class="rl-run"
        :value="currentProcess?.process_id ?? ''"
        aria-label="Which process of the run"
        @change="pickProcess"
      >
        <option value="">the whole run</option>
        <option v-for="p in runProcesses" :key="p.process_id" :value="p.process_id">
          {{ processLabel(p) }}
        </option>
      </select>
      <span class="rl-count">
        {{ lineCount }} line{{ lineCount === 1 ? "" : "s" }}
        <span v-if="live"> · following</span>
      </span>
    </div>
    <p v-if="error" class="rl-note bad">{{ error }}</p>
    <p v-else-if="busy" class="rl-note">Reading the run store…</p>
    <p v-else-if="lineCount === 0" class="rl-note">
      <template v-if="query.trim()">Nothing matches the query.</template>
      <template v-else>
        Nothing logged yet<span v-if="launch?.process === 'ui'"> by this page</span
        ><span v-else-if="launch?.process === 'dag'"> by this runner</span
        ><span v-else-if="launchId"> by this server</span
        ><span v-else-if="currentInvocation"> by this invocation</span
        ><span v-else-if="currentProcess"> by this process</span
        ><span v-else-if="runId"> for this run</span>.
      </template>
    </p>
    <div v-show="lineCount > 0" class="rl-grid" @pointerdown="onGridPointerDown">
      <div ref="boxEl" class="rl-box" />
    </div>
  </div>
</template>

<style scoped>
.rl-panel {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-height: 0;
}
.rl-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 16px;
  border-bottom: 1px solid var(--datalib-border);
  flex: 0 0 auto;
}
.rl-search {
  flex: 1 1 auto;
  min-width: 180px;
  padding: 4px 8px;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-bg);
  color: inherit;
  font: inherit;
  font-size: var(--datalib-font-size);
}
.rl-search:focus-within,
.rl-run:focus {
  outline: none;
  border-color: var(--datalib-accent);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--datalib-accent) 18%, transparent);
}
.rl-run {
  max-width: 28vw;
  text-overflow: ellipsis;
  padding: 4px 8px;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-bg);
  color: inherit;
  font: inherit;
  font-size: var(--datalib-font-size);
}
.rl-level {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: var(--datalib-font-size-small);
  color: var(--datalib-muted);
  white-space: nowrap;
}
.rl-count {
  font-size: var(--datalib-font-size-small);
  color: var(--datalib-muted);
  white-space: nowrap;
}
.rl-note {
  margin: 0;
  padding: 16px;
  font-size: var(--datalib-font-size);
  color: var(--datalib-muted);
}
.rl-note.bad {
  color: var(--datalib-log-error);
}
.rl-grid {
  flex: 1 1 auto;
  min-height: 320px;
  min-width: 0;
  position: relative;
}
.rl-box {
  position: absolute;
  inset: 0;
}
</style>

<style>
/* Cell classes are set by the grid, so they can't be scoped. */
/* Overflow hides the start of the text rather than its end: the cell
   runs right-to-left, so the ellipsis lands on the left. The text
   itself sits in an isolated left-to-right run (`.rl-ltr`, what the
   cell's formatter emits): without the isolate the bidi algorithm
   reads "2026-09-22 14:07:47.190" as two numbers in a right-to-left
   line and draws the time before the date. */
.rl-grid .slick-cell.rl-clip-left {
  direction: rtl;
  text-align: left;
}
.rl-grid .rl-ltr {
  direction: ltr;
  unicode-bidi: isolate;
}
.rl-grid .slick-cell.rl-from-t0 {
  text-align: right;
}
.rl-grid .slick-cell.rl-warn {
  color: var(--datalib-log-warn);
}
.rl-grid .slick-cell.rl-error {
  color: var(--datalib-log-error);
}
/* The line the panel opened on: the one that says how the step ended. */
.rl-grid .slick-cell.rl-jumped {
  background: color-mix(in srgb, var(--datalib-log-error) 14%, transparent);
  font-weight: 600;
}
.rl-grid .rl-group-count {
  color: var(--datalib-muted);
}
.rl-grid .rl-source {
  color: inherit;
  text-decoration: underline dotted;
}
.rl-grid .slick-cell {
  font-family: var(--datalib-mono);
  font-size: var(--datalib-font-size-small);
}
</style>
