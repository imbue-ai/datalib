// The run-log card: opened on the server launch serving the page, it
// shows that launch's lines in a column beside Manage, a
// right-click on a cell narrows the query to that cell's value (and
// clears it again), the bar above the grid groups the lines by a
// column, and a selected line opens in full in the next column.
//
// The grid is built straight on the vanilla SlickGrid bundle, like the
// cards' grids; this is the one place its menu, grouping bar and query
// round-trip are exercised end to end.

import { test, expect, type Locator, type Page } from "@playwright/test";
import { menuEntry, shownCards, shownTabName, stubClipboard } from "./grid-helpers";

// The commit playwright.config.ts handed the backends. Node's globals
// are not in this tsconfig, as in api-token.spec.ts.
declare const process: { env: Record<string, string | undefined> };
const GIT_HASH = process.env.DATALIB_GIT_HASH;

const ROWS = ".rl-grid .slick-row:not(.slick-group)";

/// A value as the query bar writes it into a `key:value` token, the way
/// `src/grid/query.ts` does — spelled out here because a spec runs
/// outside the app's module graph.
const quoted = (v: string) =>
  /[\s"]/.test(v) || v === "" || v.startsWith("-")
    ? `"${v.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`
    : v;

/// The status bar's "Logs" opens the log as the column after the
/// Manage card; picking this server's launch retitles it. The lines
/// already shown stay until the launch's replace them, so this waits
/// for that load to finish before anything reads a row.
/// The log opens at its bottom, on the newest lines, and reads older
/// pages as it is scrolled up. This scrolls up until there are none left
/// to read, so the top row is the log's first line — the server's own
/// start-up — and stays that row while the tail grows below.
async function scrollLogToStart(dialog: Locator) {
  const viewport = dialog.locator(".rl-grid .slick-viewport").first();
  await expect
    .poll(
      async () => {
        await viewport.evaluate((el) => (el.scrollTop = 0));
        return dialog
          .page()
          .evaluate(() =>
            (
              window as unknown as { __fwRunLogApi: { hasOlder: () => boolean } }
            ).__fwRunLogApi.hasOlder(),
          );
      },
      // One older page is read per scroll to the top, and how many pages
      // there are grows with everything the suite has made this server
      // log before this spec runs. So the wait is per page, at a steady
      // pace, with room for a long log; the default backs off to a
      // second between tries and gives up after a handful of pages.
      { message: "the log's first line was never read", timeout: 20_000, intervals: [150] },
    )
    .toBe(false);
  await viewport.evaluate((el) => (el.scrollTop = 0));
  await expect(dialog.locator(`${ROWS}[data-row="0"]`)).toBeVisible();
}

// By a link, which opens the log in a tab of its own, in the list column,
// so a line opens beside it.
async function openServerLog(page: Page) {
  await page.goto("/logView()");
  const dialog = shownCards(page).filter({ has: page.locator(".rl-panel") });
  await expect(dialog).toBeVisible();
  const scope = dialog.getByLabel("Which run or launch");
  const mine = scope.locator("option", { hasText: /this server$/ });
  await expect(mine).toHaveCount(1);
  const value = (await mine.getAttribute("value"))!;
  const launch = value.replace(/^launch:/, "");
  // Picking the launch writes it into the query the log is read with.
  const loaded = page.waitForResponse(
    (r) =>
      r.url().includes("/api/log?") && decodeURIComponent(r.url()).includes(`process_id:${launch}`),
  );
  await scope.selectOption(value);
  await loaded;
  await expect(dialog.locator(".rl-panel")).toHaveAttribute("aria-busy", "false");
  await expect(shownTabName(page)).toHaveText("Server log");
  await expect(dialog.locator(ROWS).first()).toBeVisible({ timeout: 10_000 });
  return dialog;
}

/// The launch the server log is open on, as the scope picker holds it.
const launchOf = async (dialog: Locator) =>
  (await dialog.getByLabel("Which run or launch").inputValue()).replace(/^launch:/, "");

const lineCount = (page: Page) =>
  page
    .locator(".rl-count")
    .evaluate((el) => Number(/(\d+) line/.exec(el.textContent ?? "")?.[1] ?? NaN));

/// Right-clicks `target` once the grid has heard any scroll that
/// brings it into view. The Message cell sits partly past the grid's
/// right edge, and a click scrolls it in first; the scroll event is
/// delivered at the next frame, after the press has opened the menu, and
/// the grid's context menu closes on any scroll of the grid. Scroll
/// events are dispatched before a frame's animation callbacks, so one
/// frame is enough. Retried until `entry` shows, because a new line can
/// re-render the row and detach the cell before the press.
async function rightClick(target: Locator, entry: Locator) {
  await expect(async () => {
    await target.scrollIntoViewIfNeeded({ timeout: 1_000 });
    await target.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => done())));
    await target.click({ button: "right", timeout: 1_000 });
    await expect(entry).toBeVisible({ timeout: 1_000 });
  }).toPass();
}

test("a cell's right-click keeps only its value, and the query clears again", async ({ page }) => {
  const dialog = await openServerLog(page);
  // Opened on this server's launch — a process, picked like a run.
  const scope = dialog.getByLabel("Which run or launch");
  await expect(scope).toHaveValue(/^launch:/);
  await expect(scope.locator("option:checked")).toHaveText(/this server$/);
  // The launch is a term in the query, beside the level: the query is
  // the whole of what the panel shows.
  const launch = await launchOf(dialog);
  const query = dialog.locator(".rl-search");
  await expect(query).toHaveAttribute("data-query", `min_level:info process_id:${launch}`);
  const all = await lineCount(page);
  expect(all).toBeGreaterThan(1);

  // The menu names the value under the click. Message is the column it
  // is opened on because `msg:` matches a line's message exactly, so
  // keeping only the first line's own message narrows to a set this
  // test can predict without knowing what the server logged. Not
  // trimmed, for the same reason: the token has to carry the value the
  // cell holds. The top line, which the tail arriving below leaves be.
  await scrollLogToStart(dialog);
  const msgCell = dialog.locator(`${ROWS}[data-row="0"] .slick-cell[col-id="msg"]`);
  const msg = (await msgCell.textContent()) ?? "";
  expect(msg.trim(), "the first line should have a message").not.toBe("");
  // One right-click is enough: the panel holds the tail back while a
  // button is down on the grid, so the row is not re-rendered under it.
  const keepOnly = menuEntry(page, `Keep only Message=${msg}`);
  await rightClick(msgCell, keepOnly);
  await expect(menuEntry(page, `Exclude all Message=${msg}`)).toBeVisible();
  await keepOnly.click();

  await expect(query).toHaveAttribute(
    "data-query",
    `min_level:info process_id:${launch} msg:${quoted(msg)}`,
  );
  // A reload empties the count before it refills, so "fewer than all"
  // alone is met mid-way; wait for the narrowed lines to be there.
  await expect
    .poll(async () => {
      const n = await lineCount(page);
      return n > 0 && n < all;
    })
    .toBe(true);
  await expect
    .poll(async () => {
      const msgs = await dialog.locator(`${ROWS} .slick-cell[col-id="msg"]`).allTextContents();
      return [...new Set(msgs)];
    })
    .toEqual([msg]);

  const clear = menuEntry(page, "Clear the query");
  await rightClick(dialog.locator(ROWS).first().locator('.slick-cell[col-id="msg"]'), clear);
  await clear.click();
  await expect(query).toHaveAttribute("data-query", "");
  // With no query at all, the whole store's newest lines, and the
  // picker says so: the launch was a term, and went with the rest.
  await expect(scope).toHaveValue("*");
  await expect.poll(() => lineCount(page)).toBeGreaterThan(0);

  // The level picker writes its word into the query, where it can be
  // read back, edited or cleared like anything typed.
  const level = dialog.getByLabel("Lowest level to show");
  await expect(level).toHaveValue("trace");
  await level.selectOption("warn");
  await expect(query).toHaveAttribute("data-query", "min_level:warn");
  await level.selectOption("trace");
  await expect(query).toHaveAttribute("data-query", "");
});

// A log longer than a page opens on its newest lines, at the bottom, and
// reads older ones as it is scrolled up, until its first line is there.
// The lines are a page's own reports (`POST /api/ui/events`), eight
// hundred of them, numbered so their order can be read off the grid.
test("a long log opens on its newest lines and reads older ones as it is scrolled up", async ({
  page,
  request,
}) => {
  const id = crypto.randomUUID();
  const started = new Date().toISOString();
  const report = (from: number) =>
    Array.from({ length: 400 }, (_, i) => ({
      at: new Date().toISOString(),
      name: "navigate",
      msg: `stardate ${String(from + i).padStart(4, "0")}`,
    }));
  for (const [from, closing] of [
    [1, false],
    [401, true],
  ] as const) {
    const r = await request.post("/api/ui/events", {
      data: { page: { process_id: id, started_at: started }, events: report(from), closing },
    });
    expect(r.status()).toBe(204);
  }
  // The store's writer flushes on an interval.
  await expect
    .poll(
      async () =>
        (await (await request.get(`/api/log?q=process_id:${id}&limit=1000`)).json()).length,
    )
    .toBe(800);

  await page.goto("/data_sources");
  await page.locator(".cards-statusbar").getByRole("button", { name: "Logs" }).click();
  const dialog = shownCards(page).filter({ has: page.locator(".rl-panel") });
  await dialog.getByLabel("Which run or launch").selectOption(`launch:${id}`);
  const msgs = () => dialog.locator(`${ROWS} .slick-cell[col-id="msg"]`).allTextContents();

  await expect.poll(() => lineCount(page)).toBe(500);
  await expect.poll(async () => (await msgs()).includes("stardate 0800")).toBe(true);
  expect(await msgs(), "the oldest page was read first").not.toContain("stardate 0001");

  await expect
    .poll(
      async () => {
        await dialog
          .locator(".rl-grid .slick-viewport")
          .first()
          .evaluate((el) => (el.scrollTop = 0));
        return lineCount(page);
      },
      { message: "scrolling up never read the older lines" },
    )
    .toBe(800);
  await scrollLogToStart(dialog);
  await expect(dialog.locator(`${ROWS}[data-row="0"] .slick-cell[col-id="msg"]`)).toHaveText(
    "stardate 0001",
  );
});

// The log opens on the seven columns a reader wants on every line. The
// other six are hidden rather than gone, and the grid menu's column
// picker is the only way back to them — so this checks both halves:
// what is up by default, and that a hidden one can be put back.
test("the grid menu puts back a column the log starts without", async ({ page }) => {
  const dialog = await openServerLog(page);
  const headers = dialog.locator(".rl-grid .slick-header-column");
  await expect(headers).toHaveText([
    "Time",
    "Step",
    "Level",
    "Stream",
    "Source",
    "Message",
    "Fields",
  ]);

  await dialog.locator(".slick-grid-menu-button").click();
  // The picker lists the hidden seven as well, each with its box clear.
  const picker = page.locator(".slick-grid-menu .slick-column-picker-list").filter({
    hasText: "Thread",
  });
  for (const name of ["Invocation", "Run", "Process", "Commit", "Group", "Thread", "Target"]) {
    await expect(picker.getByLabel(name, { exact: true })).not.toBeChecked();
  }
  await expect(picker.getByLabel("Time", { exact: true })).toBeChecked();
  await picker.getByText("Thread", { exact: true }).click();
  await page.keyboard.press("Escape");

  // Thread comes back where it sits in the set, not on the end.
  await expect(headers).toHaveText([
    "Time",
    "Step",
    "Level",
    "Stream",
    "Thread",
    "Source",
    "Message",
    "Fields",
  ]);
});

// A tracing line carries the file and line that wrote it; the Source
// column shows them and, since the server knows which commit it came
// from (playwright.config.ts hands it one), links them to that line on
// GitHub. The link is the UI's to build: the store holds only the path
// rustc saw and the commit.
test("a line's source links to its file and line at the server's commit", async ({ page }) => {
  expect(GIT_HASH, "playwright.config.ts should have pinned DATALIB_GIT_HASH").toBeTruthy();
  const dialog = await openServerLog(page);
  const link = dialog.locator(`${ROWS} .slick-cell[col-id="source"] a`).first();
  await expect(link).toBeVisible();
  // The log is live: a new line can become the first row between two
  // reads of `link`, so the text, href and target come from one element.
  const { shown, href, target } = await link.evaluate((a: HTMLAnchorElement) => ({
    shown: a.textContent ?? "",
    href: a.getAttribute("href"),
    target: a.getAttribute("target"),
  }));
  const m = /^(datalib\/backend\/.+\.rs):(\d+)$/.exec(shown.trim());
  expect(m, `source cell reads ${JSON.stringify(shown)}`).not.toBeNull();
  expect(href).toBe(`https://github.com/imbue-ai/datalib/blob/${GIT_HASH}/${m![1]}#L${m![2]}`);
  expect(target).toBe("_blank");
});

// A click only selects a line. A double-click opens it in full in the
// column after the log — as do Enter and its menu's "Open this line" —
// and the inspector's "keep" narrows the log through the bus.
test("a clicked line is only selected; a double-click opens it, and it can narrow the log", async ({
  page,
}) => {
  const dialog = await openServerLog(page);
  await scrollLogToStart(dialog);
  // By row, not by the first element: the grid adds a row's element when
  // it first scrolls in, so the page's order is not the grid's.
  const row = (n: number) => dialog.locator(`${ROWS}[data-row="${n}"]`);
  const msgOf = async (n: number) =>
    (await row(n).locator('.slick-cell[col-id="msg"]').textContent())?.trim() ?? "";
  const first = row(0);
  const msg = await msgOf(0);
  const inspector = shownCards(page).filter({ has: page.locator(".ll") });

  // The regression: a click selected the line and opened it. The menu
  // the right-click opens comes after the click's handlers have run, so
  // a card the click had opened would be on its way by then.
  await first.locator('.slick-cell[col-id="msg"]').click();
  await expect(first.locator(".slick-cell.selected").first()).toBeVisible();
  const openEntry = menuEntry(page, "Open this line");
  await rightClick(first.locator('.slick-cell[col-id="msg"]'), openEntry);
  await expect(inspector).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(openEntry).toBeHidden();

  // ⌥, so the line opens beside the log and not in its place.
  await first.locator('.slick-cell[col-id="msg"]').dblclick({ modifiers: ["Alt"] });
  // The card mounts in a new pane after the double-click; on a loaded
  // runner give it what the first row got above.
  await expect(inspector).toBeVisible({ timeout: 10_000 });
  await expect(inspector.locator(".ll-msg")).toHaveText(msg);
  await expect(inspector.locator(".ll-level")).toHaveText("info");
  await expect(inspector.locator(".ll-meta")).toContainText("the server");
  // The source link, at the server's commit.
  await expect(inspector.locator(".ll-meta a.ll-link").first()).toHaveAttribute(
    "href",
    new RegExp(`^https://github.com/imbue-ai/datalib/blob/${GIT_HASH}/datalib/backend/`),
  );

  // "keep" on the thread chip narrows the log beside it.
  const narrowed = page.waitForResponse(
    (r) => r.url().includes("/api/log?") && decodeURIComponent(r.url()).includes("thread:main"),
  );
  await inspector
    .locator(".ll-meta")
    .getByRole("button", { name: /^main$/ })
    .click();
  await expect(dialog.locator(".rl-search")).toHaveAttribute(
    "data-query",
    `min_level:info process_id:${await launchOf(dialog)} thread:main`,
  );
  // The query shows at once; the narrowed lines replace the grid's rows,
  // and its selection, only when they land. Keys pressed before that
  // move a selection the reload then puts back.
  await narrowed;
  await expect(dialog.locator(".rl-panel")).toHaveAttribute("aria-busy", "false");

  // The arrow key moves the selection and opens nothing; Enter opens
  // the line it moved to.
  await row(0).locator('.slick-cell[col-id="msg"]').click();
  await page.keyboard.press("ArrowDown");
  await expect(row(1).locator(".slick-cell.selected").first()).toBeVisible();
  await expect(inspector.locator(".ll-msg")).toHaveText(msg);
  const second = await msgOf(1);
  await page.keyboard.press("Enter");
  await expect(inspector.locator(".ll-msg")).toHaveText(second);

  // And the right-click menu's entry opens the line under it.
  await rightClick(row(0).locator('.slick-cell[col-id="msg"]'), openEntry);
  await openEntry.click();
  await expect(inspector.locator(".ll-msg")).toHaveText(msg);
});

/// The copy key after a shift-click range: the grid's own Ctrl+C copies
/// the one active cell, and the shift-click leaves a text selection
/// across the rows, which the browser's copy would take instead.
test("the copy key puts the selected lines on the clipboard as TSV", async ({ page }) => {
  const dialog = await openServerLog(page);
  await scrollLogToStart(dialog);
  const msgCell = (n: number) =>
    dialog.locator(`${ROWS}[data-row="${n}"] .slick-cell[col-id="msg"]`);
  const msgs: string[] = [];
  for (const n of [0, 1, 2]) msgs.push((await msgCell(n).textContent())?.trim() ?? "");
  const readClipboard = await stubClipboard(page);

  await msgCell(0).click();
  await msgCell(2).click({ modifiers: ["Shift"] });
  await page.keyboard.press("ControlOrMeta+c");

  await expect.poll(readClipboard, { message: "nothing was copied" }).not.toBeNull();
  const lines = (await readClipboard())!.split("\n");
  expect(lines[0]).toBe("Time\tStep\tLevel\tStream\tSource\tMessage\tFields");
  expect(lines.slice(1).map((l) => l.split("\t")[5])).toEqual(msgs);
});

/// The menu's copy is the copy key's: whole lines as TSV, not the one cell.
/// Source is drawn from `fields`, so it must copy as it reads and not as
/// the raw JSON.
test("the right-click menu copies lines as the copy key does", async ({ page }) => {
  const dialog = await openServerLog(page);
  await scrollLogToStart(dialog);
  const cell = dialog.locator(`${ROWS}[data-row="0"] .slick-cell[col-id="source"]`);
  const shown = (await cell.textContent())?.trim() ?? "";
  expect(shown, "the first line should have a source").not.toBe("");
  const readClipboard = await stubClipboard(page);

  // Nothing selected: the line under the click.
  const copyOne = menuEntry(page, /^Copy row to clipboard$/);
  await rightClick(cell, copyOne);
  await expect(menuEntry(page, /^Copy/)).toHaveCount(1);
  await copyOne.click();
  await expect.poll(readClipboard, { message: "nothing was copied" }).not.toBeNull();
  const one = (await readClipboard())!.split("\n");
  expect(one).toHaveLength(2);
  expect(one[1].split("\t")[4]).toBe(shown);

  // On one of several selected lines: all of them, as the key copies them.
  await cell.click();
  await dialog
    .locator(`${ROWS}[data-row="2"] .slick-cell[col-id="source"]`)
    .click({ modifiers: ["Shift"] });
  await page.keyboard.press("ControlOrMeta+c");
  await expect
    .poll(async () => (await readClipboard())!.split("\n").length, {
      message: "lines the copy key copied",
    })
    .toBe(4);
  const byKey = (await readClipboard())!;
  await page.evaluate(() => navigator.clipboard.writeText(""));
  const copyThree = menuEntry(page, /^Copy 3 rows to clipboard$/);
  await rightClick(cell, copyThree);
  await copyThree.click();
  await expect.poll(readClipboard, { message: "clipboard after Copy 3 rows" }).toBe(byKey);
});

/// The Level header dragged onto the row-group bar, with the browser's
/// own drag-and-drop, folds the lines under group rows.
test("grouped by a column, the lines fold under group rows", async ({ page }) => {
  const dialog = await openServerLog(page);
  const bar = dialog.locator(".slick-preheader-panel .slick-dropzone");
  await expect(bar).toContainText("Drag a column here");
  await expect(dialog.locator(".slick-group-toggle-all")).toBeHidden();

  await dialog.locator('.rl-grid .slick-header-column[col-id="level"]').dragTo(bar);

  // A chip for the column takes the placeholder's place in the bar…
  await expect(bar.locator(".slick-dropped-grouping")).toContainText("Level");
  await expect(bar.locator(".slick-draggable-dropzone-placeholder")).toBeHidden();
  // The first group's row heads the grid.
  await dialog
    .locator(".rl-grid .slick-viewport")
    .first()
    .evaluate((el) => (el.scrollTop = 0));
  // …and the lines sit under group rows that say what they share and
  // how many there are.
  const group = dialog.locator(".rl-grid .slick-row.slick-group").first();
  await expect(group).toBeVisible();
  await expect(group).toHaveText(/^Level: \w+ \(\d+\)$/);
  await expect(dialog.locator(".slick-group-toggle-all")).toContainText("Expand / collapse all");
});

/// A line that lands after a scroll up but before the grid hears it must
/// leave the reader where they went. The grid hears a scroll a frame
/// late, later on a busy page; the panel used to decide whether to follow
/// the tail from the last scroll it heard, and on a full e2e run, where
/// every spec's requests are lines in this log, it pulled the grouped
/// test above back to the end, past its group rows. The scroll event is
/// held back here so that the line lands first every time.
test("a line landing before a scroll up is heard leaves the reader there", async ({
  page,
  request,
}) => {
  // Opened at the end, where the tail is followed.
  const dialog = await openServerLog(page);
  const viewport = dialog.locator(".rl-grid .slick-viewport").first();
  // Within a couple of rows of the end, as the panel itself judges it.
  const atEnd = () =>
    viewport.evaluate((el) => el.scrollTop + el.clientHeight >= el.scrollHeight - 50);
  await expect
    .poll(() => viewport.evaluate((el) => el.scrollHeight > 2 * el.clientHeight), {
      message: "the log is not longer than the grid, so its end is its top",
    })
    .toBe(true);
  await expect.poll(atEnd).toBe(true);

  await viewport.evaluate((el) => {
    const hold = (e: Event) => {
      if (e.target === el) e.stopPropagation();
    };
    (el as unknown as { hold: EventListener }).hold = hold;
    el.parentElement!.addEventListener("scroll", hold, true);
    el.scrollTop = 0;
  });
  const before = await lineCount(page);
  // A request that was refused is a line in this view of the log; one that
  // only read is `debug`, under it.
  expect((await request.get("/api/no-such-route")).status()).toBe(404);
  await expect.poll(() => lineCount(page)).toBeGreaterThan(before);
  await viewport.evaluate((el) => {
    el.parentElement!.removeEventListener(
      "scroll",
      (el as unknown as { hold: EventListener }).hold,
      true,
    );
    el.dispatchEvent(new Event("scroll"));
  });
  // Older lines may load above and keep the top line where it is; the
  // reader is not taken back to the end either way.
  await expect(dialog.locator(ROWS).first()).toBeVisible();
  await expect.poll(atEnd, { message: "the new line took the reader back to the end" }).toBe(false);
});

test("a dragged column width outlives the panel resizing", async ({ page }) => {
  const dialog = await openServerLog(page);
  const level = dialog.locator('.rl-grid .slick-header-column[col-id="level"]');
  const before = (await level.boundingBox())!.width;
  // Under the column's declared 80px, which used to be its floor. The
  // grab is on the header's own side of the handle: the half past the
  // edge sits under the next header. Retried as a whole: a drag that
  // lands while the header is still being built moves nothing.
  await expect(async () => {
    const grip = (await level.locator(".slick-resizable-handle").boundingBox())!;
    const header = (await level.boundingBox())!;
    const x = Math.min(grip.x + grip.width / 2, header.x + header.width - 2);
    const y = grip.y + grip.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x - 35, y, { steps: 5 });
    await page.mouse.up();
    expect((await level.boundingBox())!.width).toBeLessThan(before - 25);
  }, "the Level column never narrowed").toPass({ timeout: 10_000, intervals: [250, 500] });
  const dragged = (await level.boundingBox())!.width;

  // Drag the log's own column wider, the way a person does. The fit that
  // ran on every resize of the grid used to put every column back.
  const grid = dialog.locator(".rl-grid .slickgrid-container");
  const gridBefore = (await grid.boundingBox())!.width;
  // The log fills the tab, so a narrower sidebar widens it.
  const edge = (await page.getByRole("separator", { name: "Resize the sidebar" }).boundingBox())!;
  const ex = edge.x + edge.width / 2;
  const ey = edge.y + edge.height / 2;
  await page.mouse.move(ex, ey);
  await page.mouse.down();
  await page.mouse.move(ex - 60, ey);
  await page.mouse.move(ex - 120, ey);
  await page.mouse.up();
  await expect
    .poll(async () => (await grid.boundingBox())!.width)
    .toBeGreaterThan(gridBefore + 100);
  expect((await level.boundingBox())!.width).toBe(dragged);
});
