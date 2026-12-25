// Every grid is a SlickGrid inside a card's shadow root (Playwright's
// locators pierce that). The search grid's rows carry `data-row` — the
// index the grid renders them at — and nothing naming the record, so a
// row is found by asking the card's grid api (`window.__fwGridApi`,
// see cards/GridCard.ce.vue) where a uuid's row is. The grid loads a
// search a page at a time, so a row further down is sought first. The typed table
// viewer's rows (the Manage tree, the commit history) carry their key
// as `data-key`; those helpers are further down. Before writing a spec,
// read docs/dev/testing.md §"Writing a spec that does not flake".

import {
  expect,
  type APIRequestContext,
  type Dialog,
  type Locator,
  type Page,
} from "@playwright/test";

// The browser (src/views/BrowserView.vue): tabs along the top, the
// Library tree down the side, and in the tab shown a row of panes, each a
// card under a header of its own. Only the tab shown is drawn, so its
// cards are every card host under the panes. (Not `:visible`: a card that
// draws nothing is zero-high.)
export const SHOWN_CARDS = ".br-panes .shadow-card-host";
export const shownCards = (page: Page) => page.locator(SHOWN_CARDS);
export const tabLabels = (page: Page) => page.locator(".br-tab .br-tab-title");
// The shown card whose source contains `source`.
export const cardOf = (page: Page, source: string) =>
  page.locator(`${SHOWN_CARDS}[data-card-source*=${JSON.stringify(source)}]`);
// The shown tab's name.
export const shownTabName = (page: Page) => page.locator(".br-tab.is-on .br-tab-title");
// The panes of the tab shown, left to right.
export const panes = (page: Page) => page.locator(".br-pane");
// The leftmost and the rightmost.
export const firstPane = (page: Page) => panes(page).first();
export const lastPane = (page: Page) => panes(page).last();
// The pane whose card's source contains `source`.
export const paneOf = (page: Page, source: string) =>
  panes(page).filter({
    has: page.locator(`.shadow-card-host[data-card-source*=${JSON.stringify(source)}]`),
  });
// What a pane shows, as the last of the crumbs in its header names it.
export const nameIn = (pane: Locator) => pane.locator(".ph-crumbs .is-here");
// The same for the rightmost pane: the only one, in most specs.
export const shownName = (page: Page) => nameIn(panes(page).last());
// Where a search card says which query its rows answer: its list, or its
// table when that is the view it shows.
export const shownQueryOf = (card: Locator) => card.locator(".sc-main, .table-view .grid-wrap");
// One of the view tabs in a pane's header, by its name.
export const viewTab = (pane: Locator, name: string) =>
  pane.getByRole("tab", { name, exact: true });
// A row of the Library tree, by how deep it is and what it is called.
export const treeRow = (page: Page, level: number, name: string) =>
  page.locator(`vs-tree .monaco-list-row[aria-level="${level}"][aria-label="${name}"]`);
/// The Sources table, from the tree. Data is closed first: open, its rows
/// push Manage out of the tree's view, and a row out of view is not drawn.
export async function openSourcesInTree(page: Page): Promise<void> {
  await setTreeOpen(treeRow(page, 1, "Data"), false);
  await treeRow(page, 1, "Manage").click();
}

/// Opens or closes what is under a row of the tree with its chevron,
/// which is the only part of the row that does; the tree comes back as it
/// was left, so the row may be either way.
export async function setTreeOpen(row: Locator, open: boolean): Promise<void> {
  await expect(row).toHaveAttribute("aria-expanded", /true|false/);
  if ((await row.getAttribute("aria-expanded")) !== String(open)) {
    await row.locator(".monaco-tl-twistie").click();
  }
  await expect(row).toHaveAttribute("aria-expanded", String(open));
}
export const backButton = (page: Page) => page.getByRole("button", { name: "Back", exact: true });
export const forwardButton = (page: Page) =>
  page.getByRole("button", { name: "Forward", exact: true });

/// The search grid's rows, wherever it is on the page.
export const SEARCH_ROWS = ".grid-box .slick-row";

/// A search as its table, which most specs are about: a search opens as
/// its list unless its source asks for the table.
export const GRID_CARD = 'searchView({"view":"table"})';

/// The search grid on its default query, documents only. `/` opens on
/// the Dashboard card, so a spec about the grid goes here.
export const GRID = `/${encodeURIComponent(GRID_CARD)}`;

/// The search grid with its query cleared: every row, the messages
/// inside a document included. `GRID` opens on documents only.
export const EVERY_ROW = `${GRID}::q%3D`;

/// The Manage header's sync button, whichever way it faces: Sync
/// everything, or Stop everything while anything syncs.
export const syncAllButton = (page: Page) =>
  page.getByRole("button", { name: /^(Sync|Stop|Stopping) everything$/ });
/// One of its column headers.
export const searchHeader = (page: Page, colId: string) =>
  page.locator(`.grid-box .slick-header-column[col-id="${colId}"]`);
/// Group the search grid by a column the way a person does: its header
/// dragged onto the row-group bar, with the browser's own drag-and-drop.
export async function groupByDragging(page: Page, colId: string) {
  await searchHeader(page, colId).dragTo(
    page.locator(".grid-box .slick-preheader-panel .slick-dropzone"),
  );
  await expect(page.locator(".grid-box .slick-dropped-grouping")).toHaveCount(1);
}
/// The grid itself, for a "did it paint" check.
export const searchGrid = (page: Page) => page.locator(".grid-box .slickgrid-container");
/// The right-click menu, the same one on every grid, list, tree and chip.
export const SEARCH_MENU = ".chip-menu";
/// The menu a right-click opened, and not a submenu beside it: a row's
/// menu opens its Label submenu when the pointer is over that entry.
export const TOP_MENU = ".chip-menu:not(.chip-submenu)";
/// One of its entries, by its text.
export const searchMenuItem = (page: Page, name: string | RegExp) =>
  page.locator(`${SEARCH_MENU} .chip-menu-item`).filter({
    has: page.locator(".chip-menu-label").filter({ hasText: name }),
  });

/// The card's grid api on `window.__fwGridApi`, for `page.evaluate`.
export type GridApi = {
  rowIndexOf: (uuid: string) => number | null;
  /// Load pages until the row is held; its index, or null.
  seek: (uuid: string) => Promise<number | null>;
  /// A search, a page, or a group's page on its way; not a refresh of
  /// the rows on screen.
  busy: () => boolean;
  uuidAt: (row: number) => string | null;
  rows: () => Record<string, unknown>[];
  scrollToRow: (row: number) => void;
  scrollToColumn: (id: string) => void;
  isSelected: (uuid: string) => boolean;
  /// The record under the active cell, where the arrow keys start.
  activeUuid: () => string | null;
  hiddenColumns: () => string[];
  showColumns: (ids: string[]) => void;
};

/// Wait until nothing the grid asked for is still on its way.
export async function untilGridLoaded(page: Page) {
  await expect
    .poll(
      // No grid counts as loading: between two views of a search, the
      // one card is gone before the other has made its grid.
      () =>
        page.evaluate(
          () => (window as unknown as { __fwGridApi?: GridApi }).__fwGridApi?.busy() ?? true,
        ),
      {
        message: "the grid never finished loading",
      },
    )
    .toBe(false);
}

/// The uuid of the first row the grid has, whatever is at the top of
/// the viewport — a stable handle for a row that a scroll or a sort
/// would otherwise move out from under `.first()`.
export async function firstRowUuid(page: Page): Promise<string> {
  await page.locator(SEARCH_ROWS).first().waitFor({ timeout: 10_000 });
  const uuid = await page.evaluate(() =>
    (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.uuidAt(0),
  );
  expect(uuid, "the grid must have a first row").toBeTruthy();
  return uuid!;
}

// The DOM node for a row index. One definition, so the wait and the
// click can never drift onto different selectors.
const rowLocator = (page: Page, rowIndex: number): Locator =>
  page.locator(`${SEARCH_ROWS}[data-row="${rowIndex}"]`);

// Ask the grid to put `uuid`'s row in view, and report the index it
// lives at (null if no row carries that uuid).
//
// `colId` nudges the horizontal axis too. The grid virtualizes both, so
// a caller that wants to read one particular cell has to name its
// column — otherwise the row is there and the cell it came for is not.
const nudgeRowIntoView = (page: Page, uuid: string, colId?: string): Promise<number | null> =>
  page.evaluate(
    async ({ uuid, colId }) => {
      const a = (window as unknown as { __fwGridApi: GridApi }).__fwGridApi;
      const row = a.rowIndexOf(uuid) ?? (await a.seek(uuid));
      if (row != null) a.scrollToRow(row);
      if (colId) a.scrollToColumn(colId);
      return row;
    },
    { uuid, colId },
  );

// Scroll a (possibly virtualized-away) row into view via the grid api
// the GridCard exposes on window, and return its row index once the DOM
// node for it actually exists.
//
// The scroll and the wait cannot be one step: the grid renders the
// newly-visible window on its own schedule, so the node at that index
// may not be in the DOM yet when `evaluate` returns, and if the
// viewport did not end up where the call asked (a re-layout, a grid
// that has just been resized), waiting alone never converges. So the
// nudge is inside the poll, and gets repeated until the row is there.
async function scrollRowIntoView(page: Page, uuid: string, colId?: string): Promise<number> {
  // The index is read afresh on every try: rows loading above this one,
  // as they do when the grid is scrolled towards its older end, move it.
  let rowIndex: number | null = null;
  await expect
    .poll(
      async () => {
        rowIndex = await nudgeRowIntoView(page, uuid, colId);
        return rowIndex == null ? -1 : rowLocator(page, rowIndex).count();
      },
      {
        timeout: 15_000,
        intervals: [100, 250, 250, 500],
        message: `row uuid=${uuid} was not found, or never rendered after being scrolled to`,
      },
    )
    .toBeGreaterThan(0);
  return rowIndex as unknown as number;
}

// Scroll a row into view and act on it, retrying the *pair*.
//
// `scrollRowIntoView` returning means the row was rendered **then**.
// The grid can virtualize it away again before the action re-resolves
// the locator, and once the node is gone only another nudge brings it
// back — so retrying the action alone spins against a DOM that will
// never contain it, and retrying without a per-attempt timeout never
// gets to a second attempt at all. Both halves are load-bearing.
export async function actOnRowByUuid<T>(
  page: Page,
  uuid: string,
  act: (row: Locator) => Promise<T>,
  colId?: string,
): Promise<T> {
  let out!: T;
  await expect(async () => {
    const rowIndex = await scrollRowIntoView(page, uuid, colId);
    out = await act(rowLocator(page, rowIndex));
  }, `row uuid=${uuid} never took the action`).toPass({
    timeout: 15_000,
    intervals: [100, 250, 500],
  });
  return out;
}

// Where a click on a row lands: near its left end, not its middle. The
// columns keep their widths, so a row can be wider than the grid, and
// its middle scrolled out of sight — Playwright then finds whatever is
// drawn there (the "add a card" button, in one CI run), scrolls the
// grid sideways to reach the row, and the click lands on a row the
// grid has redrawn under it.
const ROW_CLICK_POINT = { x: 40, y: 10 };

// Select a row and confirm the grid agrees that it is selected — asked
// of the grid's own selection model, not read off a styling class.
//
// Every attempt asks the grid first and clicks only if it says no. A
// click whose mouse events landed can still throw: on a loaded runner
// WebKit has answered the click three seconds late. A second click on
// the row would then scroll the Columns row back to it — undoing the
// reveal of the document column the first click opened — and select
// nothing new. So a thrown click is not retried as a pair; the next
// attempt starts from the grid's answer. A click only selects: to read
// the row's document, `openRowByUuid`.
export async function selectRowByUuid(page: Page, uuid: string): Promise<Locator> {
  const selected = () =>
    page.evaluate(
      (u) => (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.isSelected(u),
      uuid,
    );
  await expect(async () => {
    if (await selected()) return;
    const rowIndex = await scrollRowIntoView(page, uuid);
    await rowLocator(page, rowIndex).click({ position: ROW_CLICK_POINT, timeout: 3_000 });
    await expect.poll(selected, { timeout: 1_000 }).toBe(true);
  }, `row ${uuid} never became selected`).toPass({
    timeout: 15_000,
    intervals: [100, 250, 500],
  });
  const rowIndex = await scrollRowIntoView(page, uuid);
  return rowLocator(page, rowIndex);
}

// Open a row's document in a pane beside the grid: select it, then
// ⌥Enter. Enter opens the selected row and ⌥ asks for the pane beside; a
// plain Enter puts the document in the grid's place. Not a double-click:
// the press lands on the row's first cell, and a chip there opens what
// the chip names instead. The select's click leaves the keyboard in the
// grid; a row the grid already had selected gets no click, and its Enter
// goes nowhere.
export async function openRowByUuid(page: Page, uuid: string): Promise<void> {
  await selectRowByUuid(page, uuid);
  // Once the grid feeds a pane, a plain Enter opens there; ⌥ would add
  // another pane each time.
  const fed = await page.locator('.br-link[aria-pressed="true"]').count();
  await page.keyboard.press(fed ? "Enter" : "Alt+Enter");
}

// Whether the node of `uuid` has a box of its own in `body`, its
// document's drawn text: a message has one, a reaction drawn inside a
// message has none. A box opens with its node's anchor (`box_open` in
// etl/render/src/section.rs). A search row names no parent, so this is
// how a spec tells a message from what sits inside one.
export const hasOwnBox = (body: string, uuid: string) => body.includes(`<div id="m-${uuid}"`);

// The first of `rows` inside a document that has a box of its own there
// (`hasOwnBox`), each document's body fetched once.
export async function firstBoxedRow<
  T extends { uuid: string; document_uuid: string | null; is_document: boolean },
>(request: APIRequestContext, rows: T[]): Promise<T | undefined> {
  const bodies = new Map<string, string>();
  for (const r of rows) {
    if (r.is_document || !r.document_uuid) continue;
    let body = bodies.get(r.document_uuid);
    if (body === undefined) {
      const resp = await request.get(
        `/applet/unified_grid_and_search_index/doc/${encodeURIComponent(r.document_uuid)}`,
      );
      body = resp.ok() ? ((await resp.json()) as { body: string }).body : "";
      bodies.set(r.document_uuid, body);
    }
    if (hasOwnBox(body, r.uuid)) return r;
  }
  return undefined;
}

// Right-click a row located by uuid. Same virtualization dance as
// `selectRowByUuid` — a row scrolled out of the viewport has no DOM
// node to dispatch at — but opens the context menu instead of
// selecting.
export async function contextMenuRowByUuid(page: Page, uuid: string) {
  await actOnRowByUuid(page, uuid, (row) =>
    row.click({ button: "right", position: ROW_CLICK_POINT, timeout: 3_000 }),
  );
  await expect(page.locator(TOP_MENU)).toBeVisible({ timeout: 5_000 });
}

// Replace `navigator.clipboard.writeText` with a recorder, so a copy
// action can be asserted on without granting clipboard permissions
// (which differ per browser engine) or reading the real system
// clipboard (which would make the test order-dependent and flaky under
// parallelism). Returns a reader for whatever the page last copied.
export async function stubClipboard(page: Page) {
  await page.evaluate(() => {
    const w = window as unknown as { __copied?: string };
    w.__copied = undefined;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: (t: string) => {
          w.__copied = t;
          return Promise.resolve();
        },
      },
    });
  });
  return async () =>
    page.evaluate(() => (window as unknown as { __copied?: string }).__copied ?? null);
}

// Assert that a grid actually *painted*, not merely mounted.
export async function expectGridPainted(grid: Locator, what: string, timeout = 10_000) {
  await expect(grid).toBeVisible({ timeout });
  await expect
    .poll(async () => (await grid.boundingBox())?.height ?? 0, {
      message: `${what}: the grid must have real height, not a collapsed box`,
      timeout,
    })
    .toBeGreaterThan(100);
}

// How long a search may take to come back.
export const SEARCH_TIMEOUT = 90_000;

// Type a query and wait until the grid has actually painted *its*
// results.
export async function searchAndAwaitResults(
  page: Page,
  q: string,
  opts: { grid?: Locator; timeout?: number } = {},
) {
  const grid = opts.grid ?? page.locator(".grid-wrap");
  await runSearch(page, q);
  await expect(grid).toHaveAttribute("data-shown-query", q, {
    timeout: opts.timeout ?? SEARCH_TIMEOUT,
  });
}

// ── The typed table viewer's rows ─────────────────────────────────────

/// The rows of any `TableGrid` on the page — the Manage tree, the
/// commit history — scoped by a caller that has more than one open.
export const TABLE_ROWS = ".tg-grid .slick-row";
/// A row's Name cell.
export const nameCell = (page: Page, key: string) =>
  page.locator(`.tg-grid .slick-row[data-key="${key}"] [col-id="name"]`);
/// The right-click menu and its entries.
export const TABLE_MENU = SEARCH_MENU;
export const menuEntry = searchMenuItem;
/// The class an entry carries when it cannot be taken.
export const MENU_DISABLED = /chip-menu-disabled/;
/// A row the grid has selected: its cells carry the class.
export const SELECTED_ROWS = `${TABLE_ROWS}:has(.slick-cell.selected)`;

/// The config as the server holds it, for a spec to put back when it is
/// done. Read from the API rather than the editor: the editor fills in
/// after the card paints, and a read that beats it snapshots nothing —
/// the spec then writes a config with no applet, and every spec after it
/// in the file opens on the config-error screen.
export async function savedConfig(request: APIRequestContext): Promise<string> {
  const { text } = (await (await request.get("/api/config")).json()) as { text: string };
  expect(text, "the server should hold a config to put back").toContain("[[applets]]");
  return text;
}

/// Put `text` in the config editor. A read landing just as `fill` has
/// selected the old text drops the selection, and the fill then goes after
/// that text. Once the editor holds an edit, reads leave it alone.
export async function fillConfigEditor(page: Page, text: string) {
  const editor = page.locator(".m2-editor");
  await expect(async () => {
    await editor.fill(text);
    await expect(editor).toHaveValue(text, { timeout: 1_000 });
  }).toPass();
}

/// The config editor (`.m2-editor`) open beside the sources card.
/// `/data_sources` opens the sources card alone, which is what a person
/// gets; a spec that reads or writes `config.toml` through the editor
/// asks for both cards by their stack.
export const MANAGE_WITH_CONFIG = "/sourcesView()/configView()";

/// Both cards, with the sidebar hidden so the sources table keeps the
/// width its row buttons need beside the editor.
export async function gotoManageWithConfig(page: Page): Promise<void> {
  await page.goto(MANAGE_WITH_CONFIG);
  // Kept tabs are in place once the cards the address names are shown.
  await expect(paneOf(page, "configView()").locator(".m2-editor")).toBeVisible({
    timeout: 15_000,
  });
  await showSidebar(page, false);
}

/// Shows or hides the sidebar, which the window keeps as it was across a
/// `goto` in the same test.
export async function showSidebar(page: Page, shown: boolean): Promise<void> {
  const toggle = page.getByRole("button", { name: /^Show or hide the sidebar/ });
  const now = (await toggle.getAttribute("aria-pressed")) === "true";
  if (now !== shown) await toggle.click();
  await expect(toggle).toHaveAttribute("aria-pressed", String(shown));
}

/// How long a save of the config may take to answer. The server checks
/// every step's params before it writes, running each step's program
/// once (`datalib_dag::check`), and the fixture library has a download,
/// a render and an embed per source: on a runner busy with other specs'
/// syncs that is several seconds, past the default five.
export const SAVE_ANSWERED = 15_000;

/// How long a Reset may take to answer: the server waits up to ten
/// seconds for the loop to empty the steps (`WIPE_WAIT`) before it says
/// it will finish later.
export const RESET_ANSWERED = 15_000;

/// How long the sources card may take to draw and load its rows after a
/// navigation. Each sandboxed spec is a project of its own, so its first
/// page is a cold browser's, and the first four start together on a
/// four-core runner beside syncs that embed: on CI the card has drawn,
/// and has shown "Loading the sources…", a second or more past the
/// default five.
export const CARD_DRAWN = 15_000;

/// Wait for the sources card to have drawn and loaded its rows, with
/// "Sync everything" showing, which it does only while nothing syncs.
/// When it has not, fail with what the card and the server say instead,
/// so the report names the state rather than "element(s) not found".
export async function expectSyncEverything(page: Page, timeout = CARD_DRAWN): Promise<void> {
  const started = Date.now();
  try {
    await expect(page.getByRole("button", { name: "Sync everything" })).toBeVisible({ timeout });
    await expect(page.getByRole("status").filter({ hasText: "Loading the sources" })).toHaveCount(
      0,
      { timeout: Math.max(timeout - (Date.now() - started), 1) },
    );
    const waited = Date.now() - started;
    if (waited > 5_000) console.log(`[e2e] the sources card took ${waited} ms to draw`);
  } catch (err) {
    const waited = Date.now() - started;
    throw new Error(
      `${(err as Error).message}\n\nAfter ${waited} ms, instead of a loaded card with "Sync everything":\n` +
        (await describeManage(page)),
    );
  }
}

async function describeManage(page: Page): Promise<string> {
  const head = page.locator(".sx-head");
  const lines = [`page: ${page.url()}`];
  if ((await head.count()) === 0) {
    lines.push("the sources card has no header yet: it has not drawn");
  } else {
    lines.push(`header: ${JSON.stringify(await head.first().innerText())}`);
    const buttons = await head.first().getByRole("button").allInnerTexts();
    lines.push(`header buttons: ${JSON.stringify(buttons)}`);
  }
  try {
    const config = await (await page.request.get("/api/config")).json();
    lines.push(`launch pass settled: ${JSON.stringify(config.upgrade?.settled)}`);
    const manage = await (await page.request.get("/api/manage/rows")).json();
    const steps = (manage.rows ?? [])
      .filter((r: { kind: string }) => r.kind === "step")
      .map((r: { id: string; status: { label: string } }) => `${r.id}: ${r.status.label}`);
    lines.push(
      `sync paused: ${JSON.stringify(manage.sync_paused)}`,
      `run open: ${manage.run !== null}`,
      `steps:\n  ${steps.join("\n  ")}`,
    );
  } catch (err) {
    lines.push(`the server did not answer: ${(err as Error).message}`);
  }
  return lines.join("\n");
}

/// A Pipeline row, by the key its record carries. A step under a
/// group has a row only while the group is open — see `expandGroup`.
export const pipelineRow = (page: Page, id: string) =>
  page.locator(`${TABLE_ROWS}[data-key="${id}"]`);

/// A group's row. Keyed `group:<id>` because an applet may share the
/// group's id (`unified_grid_and_search_index` does) and both are rows.
export const groupRow = (page: Page, id: string) => pipelineRow(page, `group:${id}`);

/// Open a tree row so the rows under it exist. Idempotent, and the
/// grid remembers what was opened across a remount — which
/// `untilRowFinishesAndSyncIdle` does — so one call per group per test
/// is enough.
///
/// The click and the check are retried as a pair. A save remounts the
/// table, and a click that lands on the chevron of a row the grid is
/// about to replace opens nothing; the row that takes its place is
/// folded again, and a check on its own would wait on it forever.
export async function expandRow(page: Page, key: string, what: string): Promise<void> {
  const name = nameCell(page, key);
  await expect(name, `${what} should have a row`).toBeVisible();
  await expect(async () => {
    const closed = name.locator(".slick-tree-toggle.collapsed");
    if ((await closed.count()) > 0) await closed.click({ timeout: 1_000 });
    await expect(name.locator(".slick-tree-toggle.expanded")).toBeVisible({ timeout: 1_000 });
  }, `${what} never opened`).toPass({ timeout: 15_000, intervals: [100, 250, 500] });
}

export async function expandGroup(page: Page, id: string): Promise<void> {
  await expandRow(page, `group:${id}`, `group ${id}`);
}

/// One entry of a Manage row's right-click menu, opened on its Status
/// cell. The row's menu is where its actions live; Sync is the one
/// button left.
export function rowMenuEntry(page: Page, row: Locator, entry: string | RegExp) {
  return {
    open: async () => {
      await row.locator('[col-id="status"]').click({ button: "right" });
      const option = menuEntry(page, entry);
      await expect(option).toBeVisible({ timeout: 2_000 });
      return option;
    },
  };
}

/// Pick a Manage row's menu entry and wait for what the click shows,
/// retrying the pair. A save remounts the table, and a menu opened on a
/// row the grid is about to replace closes with it, so one attempt is a
/// race. `effect` already visible means an earlier attempt landed, so
/// nothing is picked twice. `effect` has to be something the page shows
/// without waiting on the server, such as a dialog or a card: an attempt
/// gives it two seconds. For an entry that asks before it writes, use
/// `pickRowMenuAndConfirm`.
export async function pickRowMenu(
  page: Page,
  row: Locator,
  entry: string | RegExp,
  effect: Locator,
  modifiers: ("Alt" | "ControlOrMeta")[] = [],
): Promise<void> {
  await expect(
    async () => {
      if (await effect.isVisible()) return;
      await page.keyboard.press("Escape");
      const option = await rowMenuEntry(page, row, entry).open();
      await option.click({ timeout: 2_000, modifiers });
      await expect(effect).toBeVisible({ timeout: 2_000 });
    },
    `${String(entry)} never took`,
  ).toPass({
    timeout: 15_000,
    intervals: [250, 500, 1_000],
  });
}

/// Pick a Manage row's menu entry that asks a confirm before it writes
/// (Remove, Reset), accept the confirm, and return its question. Only
/// the pick is retried, and only until the confirm is asked: the page
/// asks it before sending anything, so once it is asked the entry ran.
/// What the entry writes is then the server's to answer, which can take
/// longer than an attempt; wait for that after this returns, with
/// `SAVE_ANSWERED` or `RESET_ANSWERED`.
export async function pickRowMenuAndConfirm(
  page: Page,
  row: Locator,
  entry: string | RegExp,
): Promise<string> {
  const asked: string[] = [];
  const accept = (dialog: Dialog) => {
    asked.push(dialog.message());
    void dialog.accept();
  };
  page.on("dialog", accept);
  try {
    await expect(
      async () => {
        if (asked.length > 0) return;
        await page.keyboard.press("Escape");
        const option = await rowMenuEntry(page, row, entry).open();
        await option.click({ timeout: 2_000 });
        await expect
          .poll(() => asked.length, { message: "the entry asked no confirm", timeout: 2_000 })
          .toBeGreaterThan(0);
      },
      `${String(entry)} never asked to confirm`,
    ).toPass({
      timeout: 15_000,
      intervals: [250, 500, 1_000],
    });
  } finally {
    page.off("dialog", accept);
  }
  expect(asked, `${String(entry)} asked more than once`).toHaveLength(1);
  return asked[0];
}

/// One drawing of a Pipeline row: every cell a spec reads, taken in one
/// pass over the DOM so no two values come from different paints. The
/// server sends a row with its config and the loop's store already
/// joined, so in a drawn row a null means the value is really absent.
export type RowReading = {
  /// The status icon's accessible name — the word a person gets by
  /// hovering.
  status: string;
  /// The exact instants, off the stamps' `title`. Not the visible
  /// "5 minutes ago", which drifts on its own. `lastSynced` is the stamp
  /// beside the Status glyph, which on a step is its last sync.
  /// Null: the step never ran (or never succeeded), or its column is
  /// hidden — `lastSuccessOf` shows it first.
  lastSynced: string | null;
  lastSuccess: string | null;
  /// The Bytes label over the sparkline, as drawn. Null: nothing on disk.
  disk: string | null;
  /// The queue and the ETA as the Status cell draws them after the
  /// status — a figure, or a word such as "stalled"; "" when absent.
  queue: string;
  eta: string;
};

/// The time beside the Status glyph; absent on a row that never ran.
export const LAST_UPDATE_AT = '[col-id="status"] .tg-status-at';

/// How long a row may take to be drawn: a remount fetches the rows after
/// the shell has painted.
export const ROW_DRAWN = 15_000;

/// A row as drawn right now, or null while it is not drawn: its group is
/// closed, the page is remounting, or the grid is repainting it. Only for
/// a poll that treats the null as "not yet"; everything else reads
/// through `readRow`, which waits it out.
export async function sampleRow(page: Page, id: string): Promise<RowReading | null> {
  const [reading] = await pipelineRow(page, id).evaluateAll(
    (rows, at) =>
      rows.slice(0, 1).map((row) => {
        const status = row
          .querySelector('[col-id="status"] [role="img"]')
          ?.getAttribute("aria-label");
        if (!status) return null;
        const quantity = (el: Element, col: string) => {
          const text = el
            .querySelector(`[col-id="status"] .sx-${col} .tg-quantity`)
            ?.textContent?.trim();
          return !text || text === "—" ? "" : text;
        };
        const stamp = (col: string) =>
          row.querySelector(`[col-id="${col}"] [title]`)?.getAttribute("title") ?? null;
        return {
          status,
          lastSynced: row.querySelector(at)?.getAttribute("title") ?? null,
          lastSuccess: stamp("last_success"),
          disk: row.querySelector('[col-id="disk"] .tg-plot-value')?.textContent?.trim() ?? null,
          queue: quantity(row, "queue"),
          eta: quantity(row, "eta"),
        };
      }),
    LAST_UPDATE_AT,
  );
  return reading ?? null;
}

/// A row once it is drawn. Returns the reading the wait matched, never a
/// fresh read, which could land on the next repaint.
export async function readRow(page: Page, id: string, timeout = ROW_DRAWN): Promise<RowReading> {
  let reading: RowReading | null = null;
  await expect
    .poll(async () => (reading = await sampleRow(page, id)) !== null, {
      timeout,
      intervals: [100, 200],
      message: `${id} was never drawn: is its group open?`,
    })
    .toBe(true);
  return reading!;
}

export async function statusOf(page: Page, id: string): Promise<string> {
  return (await readRow(page, id)).status;
}

/// Null only for a row that has never run.
export async function stampOf(page: Page, id: string): Promise<string | null> {
  return (await readRow(page, id)).lastSynced;
}

/// A column the Sources card hides until asked for, shown through the
/// header's right-click picker.
export async function showColumn(page: Page, field: string) {
  const header = (col: string) => page.locator(`.tg-grid .slick-header-column[col-id="${col}"]`);
  if ((await header(field).count()) > 0) return;
  await header("status").click({ button: "right" });
  const picker = page.locator(".slick-column-picker");
  await picker.locator("label", { has: page.locator(`input[data-columnid="${field}"]`) }).click();
  await picker.locator("button.close").click();
  await expect(header(field)).toHaveCount(1);
}

/// Null only for a row that has never succeeded.
export async function lastSuccessOf(page: Page, id: string): Promise<string | null> {
  await showColumn(page, "last_success");
  return (await readRow(page, id)).lastSuccess;
}

/// States a run will not move a step out of.
export const TERMINAL = /^(Succeeded|Up to date|Failed|Blocked|Interrupted|Stopped)$/;

/// How long a row may take to show a terminal status with a new stamp: a
/// real `datalib-pipeline` run over the fixture corpus on a cold action
/// cache.
export const ROW_RUN_TIMEOUT = 60_000;

/// Record every status a set of rows *passes through*, from now until
/// the page navigates.
export async function recordStatuses(page: Page, ids: readonly string[]) {
  await page.evaluate((ids: string[]) => {
    const w = window as unknown as {
      __statusLog?: Record<string, string[]>;
      __sampleStatuses?: () => void;
    };
    const log: Record<string, string[]> = {};
    w.__statusLog = log;
    // The Sources grid lives in a card's shadow root, which neither
    // `document.querySelector` nor an observer on `document.body` can
    // see into: query every open shadow root, and observe them too.
    const roots = (): (Document | ShadowRoot)[] => {
      const out: (Document | ShadowRoot)[] = [document];
      for (const el of document.querySelectorAll("*")) {
        if (el.shadowRoot) out.push(el.shadowRoot);
      }
      return out;
    };
    const deepQuery = (sel: string): Element | null => {
      for (const r of roots()) {
        const el = r.querySelector(sel);
        if (el) return el;
      }
      return null;
    };
    const sample = () => {
      for (const id of ids) {
        const el = deepQuery(
          `.slick-row[data-key="${CSS.escape(id)}"] [col-id="status"] [role="img"]`,
        );
        const s = el?.getAttribute("aria-label");
        const seen = (log[id] ??= []);
        if (s && label(seen[seen.length - 1]) !== s) {
          // The cell's tooltip carries *why* the status is what it is —
          // which upstream step a queued row is behind, how a run died.
          // Recording it costs nothing and is the difference between
          // "went backwards: [Queued, Running, Queued]" and knowing
          // which branch produced that third frame. The status is
          // everything up to the first " — ", so `label` splits it
          // back off for the comparison and for callers that only want
          // the word.
          const why = el?.closest("[title]")?.getAttribute("title") ?? "";
          seen.push(why.startsWith(`${s} — `) ? why : s);
        }
      }
    };
    /// The status word out of a recorded frame, which may carry its
    /// tooltip after an em dash.
    const label = (frame: string | undefined) => frame?.split(" — ")[0];
    sample();
    // Exposed so `statusLog` can take a reading of its own — see there.
    w.__sampleStatuses = sample;
    const observer = new MutationObserver(sample);
    for (const r of roots()) {
      observer.observe(r === document ? document.body : r, {
        subtree: true,
        childList: true,
        attributes: true,
        attributeFilter: ["aria-label"],
      });
    }
  }, ids as string[]);
}

/// The status word out of a frame `statusLog` returned. Frames carry
/// their tooltip after an em dash, so the whole frame is what you want
/// in a failure message and this is what you want to compare.
export function statusWord(frame: string): string {
  return frame.split(" — ")[0];
}

/// What `recordStatuses` has seen for one row, oldest first, ending
/// with what the row reads *now*.
export async function statusLog(page: Page, id: string): Promise<string[]> {
  return page.evaluate((id: string) => {
    const w = window as unknown as {
      __statusLog?: Record<string, string[]>;
      __sampleStatuses?: () => void;
    };
    w.__sampleStatuses?.();
    return w.__statusLog?.[id] ?? [];
  }, id);
}

/// Wait for a row to finish a run newer than the one it was showing.
async function pollUntilRowFinishesNewRun(
  page: Page,
  id: string,
  before: string | null,
  timeout: number,
): Promise<string> {
  let last = "(no status)";
  await expect
    .poll(
      async () => {
        // Status and stamp from one paint: read apart, "Stopped" from
        // before a sync beside the stamp that sync just wrote reads as
        // the sync having stopped.
        const reading = await sampleRow(page, id);
        if (!reading) return "(not drawn)";
        last = reading.status;
        const stamp = reading.lastSynced;
        return TERMINAL.test(last) && stamp !== before ? "finished" : `${last} @ ${stamp}`;
      },
      {
        timeout,
        intervals: [200],
        message: `${id} never finished a run newer than ${before ?? "(never run)"}`,
      },
    )
    .toBe("finished");
  // The value the poll matched, never a fresh read: the row can be
  // wanted by the next request between the two, and the function would
  // then return "Queued" from a call whose contract is a terminal
  // status.
  return last;
}

/// Wait until no sync is running — the server's loop is idle, or, before
/// it has the lock, no `datalib-pipeline` holds it — then remount so the page
/// is not a beat behind it.
export async function untilNoSyncThenReload(page: Page, timeout = ROW_RUN_TIMEOUT) {
  await expect
    .poll(
      async () => {
        const dag = await (await page.request.get("/api/dag")).json();
        return dag.run?.live === true;
      },
      { timeout, intervals: [200], message: "a sync is still running" },
    )
    .toBe(false);
  await page.reload();
  await expect(syncAllButton(page)).toBeVisible();
}

/// Resolves once the wall clock is in a later second than when it was
/// called. A stamp is to the second, and the server's loop starts a sync
/// the moment it is asked: without this, a run started straight after
/// another can carry the same stamp, and `untilRowFinishesNewRun`, which
/// waits for the stamp to move, waits for ever. Every stamp read before calling this is
/// of a run already over, so a run started after it stamps later.
export async function untilTheSecondTurns() {
  const now = Math.floor(Date.now() / 1000);
  await expect.poll(() => Math.floor(Date.now() / 1000), { intervals: [50] }).toBeGreaterThan(now);
}

/// Every row's stamp, keyed by id — the reading `untilRowFinishesNewRun`
/// compares against. Taken for the whole set before the click that starts a run,
/// which it holds until a run started then would stamp later.
export async function stampsBefore(
  page: Page,
  ids: readonly string[],
): Promise<Record<string, string | null>> {
  const out: Record<string, string | null> = {};
  for (const id of ids) out[id] = await stampOf(page, id);
  await untilTheSecondTurns();
  return out;
}

/// Wait until every row a run was expected to reach shows a terminal
/// status beside a stamp other than its `before`, then until no sync is
/// running, and reload the page. Returns each row's terminal status,
/// keyed by id.
export async function untilRowsFinishAndSyncIdle(
  page: Page,
  ids: readonly string[],
  before: Record<string, string | null>,
  timeout = ROW_RUN_TIMEOUT,
): Promise<Record<string, string>> {
  const out: Record<string, string> = {};
  for (const id of ids)
    out[id] = await pollUntilRowFinishesNewRun(page, id, before[id] ?? null, timeout);
  await untilNoSyncThenReload(page, timeout);
  for (const id of ids) await readRow(page, id, timeout);
  return out;
}

/// `untilRowsFinishAndSyncIdle` for one row, without the remount.
export async function untilRowFinishesNewRun(
  page: Page,
  id: string,
  before: string | null,
  timeout = ROW_RUN_TIMEOUT,
): Promise<string> {
  return pollUntilRowFinishesNewRun(page, id, before, timeout);
}

/// One row's form of `untilRowsFinishAndSyncIdle`.
export async function untilRowFinishesAndSyncIdle(
  page: Page,
  id: string,
  before: string | null,
  timeout = ROW_RUN_TIMEOUT,
): Promise<string> {
  return (await untilRowsFinishAndSyncIdle(page, [id], { [id]: before }, timeout))[id];
}

/** A document card's rendered body. It is drawn inside the card's
 *  own frame (`src/cards/docFrame.ts`), so a page-level locator
 *  does not reach it. `scope` narrows to one card when several are open. */
export function docBody(scope: Page | Locator): Locator {
  return scope.frameLocator("iframe.doc-frame").locator("body.chat-body");
}

/** `selector` in whichever document frame holds it, waiting until one
 *  does. One locator cannot reach across frames, and each document card
 *  has its own frame. */
export async function inDocFrame(page: Page, selector: string, timeout = 10_000): Promise<Locator> {
  let hit: Locator | null = null;
  await expect
    .poll(
      async () => {
        for (const f of page.frames()) {
          if (f === page.mainFrame()) continue;
          const loc = f.locator(selector);
          if ((await loc.count().catch(() => 0)) > 0) {
            hit = loc;
            return true;
          }
        }
        return false;
      },
      { timeout, message: `no document frame holds ${selector}` },
    )
    .toBe(true);
  return hit!;
}

/// Serve the live stream as one frame per connection, reconnecting fast:
/// heartbeats until `commit()`, an index commit after it.
export async function stubStream(page: Page): Promise<() => void> {
  let committed = false;
  await page.route("**/api/sync/stream", (route) => {
    const frame = committed ? { kind: "index_changed" } : { kind: "heartbeat" };
    return route.fulfill({
      status: 200,
      headers: { "content-type": "text/event-stream", "cache-control": "no-cache" },
      body: `retry: 200\nevent: root\ndata: ${JSON.stringify(frame)}\n\n`,
    });
  });
  return () => {
    committed = true;
  };
}

/// Puts `text` in a search field over what it held, as a person typing
/// would. Playwright's `fill` leaves the field's CodeMirror editor as it
/// was in WebKit, with no error, so a spec never fills one.
export async function typeInto(field: Locator, text: string) {
  await field.click();
  await field.press("ControlOrMeta+a");
  if (text === "") await field.press("Backspace");
  else await field.page().keyboard.insertText(text);
}

/// Runs `text` from the toolbar's search box, which asks only on Enter.
export async function runSearch(page: Page, text: string) {
  const field = page.getByTestId("search-input");
  // On a page that opens on a search card, wait until the box speaks for it:
  // until then, Enter has no search to change and opens a new tab.
  if (decodeURIComponent(page.url()).includes("searchView(")) {
    await expect(page.locator(".command-box")).toHaveAttribute("data-on-search-card", "true", {
      timeout: SEARCH_TIMEOUT,
    });
  }
  await typeInto(field, text);
  await field.press("Enter");
}

// ---- a group's or step's chip ----

/// The selector of a group's or step's chip, by its config id. The server
/// names its node `datalib:node/<the id as words>-<uuid>`, and every such
/// uuid begins with zeros (docs/dev/entity_ids.md), so the words and that
/// start pick out the one chip.
export function entryChip(id: string): string {
  const words = (id.match(/[A-Za-z0-9]+/g) ?? []).join("-");
  return `a.chip[data-entity^="datalib:node/${words}-00000000-"]`;
}

/// The config id of the group or step `chip` draws: the Sources row whose
/// node the chip names.
export async function entryIdOf(page: Page, chip: Locator): Promise<string> {
  const node = await chip.getAttribute("data-entity");
  const id = await page.evaluate(async (node) => {
    type Row = { id: string; node: string | null };
    const rows = ((await (await fetch("/api/manage/rows")).json()) as { rows: Row[] }).rows;
    return rows.find((r) => r.node === node)?.id ?? null;
  }, node);
  expect(id, `the Sources row of ${node}`).toBeTruthy();
  return id!;
}

// ---- problems ----

export type Problem = {
  uuid: string;
  source_id: string;
  step_id: string;
  severity: string;
  document_uuid: string | null;
  above_uuid: string | null;
  muted: string;
};

/// Every problem a search finds.
export async function problems(request: APIRequestContext, q: string): Promise<Problem[]> {
  const r = await request.get(
    `/applet/unified_grid_and_search_index/search?q=${encodeURIComponent(q)}&limit=2000`,
  );
  expect(r.ok()).toBe(true);
  return ((await r.json()) as { rows: Problem[] }).rows;
}

/// The search a source's count counts, and opens.
export const problemsOf = (source: string) => `kind:Problem source:${source} muted:no`;

/// The card listing problems, and the rows its table holds.
export const problemsCard = (page: Page) => cardOf(page, 'searchView({"q":"kind:Problem');
export async function heldProblems(page: Page): Promise<Problem[]> {
  await problemsCard(page).locator(SEARCH_ROWS).first().waitFor({ timeout: 15_000 });
  await untilGridLoaded(page);
  return (await page.evaluate(() =>
    (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.rows(),
  )) as Problem[];
}
