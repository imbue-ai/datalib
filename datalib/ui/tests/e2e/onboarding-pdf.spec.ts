// The whole first hour, in one test: an empty folder becomes a data
// library with a source in it, that source is synced, and what it
// produced is in the grid — then a file lands in the watched folder and
// the second sync picks it up.

import { test, expect, type APIRequestContext, type Page } from "@playwright/test";
import { openAdvanced, reviewToml } from "./wizard-helpers";
import { copyFileSync } from "node:fs";
import {
  cardOf,
  expandGroup,
  expectGridPainted,
  GRID,
  type GridApi,
  LAST_UPDATE_AT,
  nameCell,
  pipelineRow as row,
  readRow,
  SEARCH_ROWS,
  searchAndAwaitResults,
  searchGrid,
  untilRowFinishesAndSyncIdle,
  untilRowsFinishAndSyncIdle,
  stampOf,
  stampsBefore,
  statusOf,
  TABLE_ROWS,
} from "./grid-helpers";

// Declared locally rather than pulling in @types/node — same reason as
// api-token.spec.ts: tsconfig's `types` is deliberately narrow.
declare const process: { env: Record<string, string | undefined> };

const BASE = process.env.DATALIB_TEST_E2E_ONBOARDING_URL;
/// Keeps the source the wizard is adding out of the keyword search. The
/// `unified_grid_and_search_index` step cuts a searched source's chunks with the embedding model's
/// tokenizer, and a library made from an empty folder has no model and
/// may not fetch one here. What this spec checks reads the grid alone.
async function leaveOutOfSearch(page: Page) {
  await openAdvanced(page);
  await page
    .getByRole("dialog")
    .locator(".wiz-section .wiz-choice", { hasText: "Keyword-index the markdown" })
    .locator("input.wiz-bool")
    .uncheck();
}

/// The folder the source scans. Seeded by playwright.config.ts with the
/// two Captain's Log PDFs; the third arrives mid-test.
const SCAN_DIR = process.env.DATALIB_TEST_E2E_PDF_SCAN_DIR;
/// The held-back document, copied in at step 12.
const LATECOMER = process.env.DATALIB_TEST_E2E_PDF_LATECOMER;
/// The folder holding the generated `signal-backup-*` snapshot, which
/// is what a Signal source's "Backup folder" field wants — the
/// downloader scans it for the newest snapshot rather than being handed
/// one. Built by playwright.config.ts from the checked-in TNG spec.
const SIGNAL_BACKUP_DIR = process.env.DATALIB_TEST_E2E_SIGNAL_BACKUP_DIR;

/// The three rows a sync of `pdfs/ingest` drives: the source, its render
/// sibling, and the fan-in that makes the documents searchable.
const SYNCED_ROWS = [
  "pdfs/ingest",
  "pdfs/render_markdown",
  "unified_grid_and_search_index/unified_grid_and_search_index",
];

/// The "Size" column as a number, read back off the label drawn over the
/// sparkline — the number a person actually sees. `null` for a row with
/// nothing on disk, which the column renders as an em dash rather than
/// as a flat line at zero.
async function bytesOf(page: Page, id: string): Promise<number | null> {
  const text = (await readRow(page, id)).disk;
  if (text === null) return null;
  const m = /^([\d.]+)\s*(B|kB|MB|GB|TB)$/.exec(text);
  expect(m, `unparsable size in the Bytes column: ${JSON.stringify(text)}`).not.toBeNull();
  const scale = { B: 1, kB: 1e3, MB: 1e6, GB: 1e9, TB: 1e12 }[m![2]]!;
  return Number(m![1]) * scale;
}

/// How many items the render step counted in its store when it last
/// sealed it: the number the Items cell shows. Not the Size column: a
/// doltlite store can keep up to 1 MiB of zeros past its end until a
/// later sync's close gives them back, so its file can shrink while it
/// gains a document (docs/dev/doltlite.md § Disk space and `dolt_gc`).
async function itemsOf(request: APIRequestContext, id: string): Promise<number | null> {
  const res = await request.get(`${BASE}/api/manage/rows`);
  expect(res.ok(), `reading the rows answered ${res.status()}`).toBe(true);
  const { rows } = (await res.json()) as {
    rows: { key: string; items: { value: number | null } }[];
  };
  const found = rows.find((r) => r.key === id);
  expect(found, `no row ${id} in /api/manage/rows`).toBeDefined();
  return found!.items.value;
}

/// How many PDFs the raw store holds at its newest commit, read from the
/// store's own history.
async function pdfsHeld(request: APIRequestContext): Promise<number> {
  const res = await request.get(`${BASE}/api/pipeline/history?tree=pdfs/ingest&limit=1`);
  expect(res.ok(), `reading pdfs/ingest's history answered ${res.status()}`).toBe(true);
  const { stores } = (await res.json()) as {
    stores: { commits: { tables: { table: string; rows: number }[] }[] }[];
  };
  const held = stores
    .flatMap((s) => s.commits[0]?.tables ?? [])
    .find((t) => t.table === "pdf_documents");
  expect(held, "pdfs/ingest's newest commit should have a pdf_documents table").toBeDefined();
  return held!.rows;
}

/// Every row the Explore grid is holding, read through the grid api the
/// GridCard exposes.
async function gridRows(page: Page): Promise<
  {
    sender: string;
    name: string | null;
    above: { name: string | null }[];
    source: string;
    source_id: string;
  }[]
> {
  return await page.evaluate(
    () =>
      (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.rows() as {
        sender: string;
        name: string | null;
        above: { name: string | null }[];
        source: string;
        source_id: string;
      }[],
  );
}

/// Open Explore and wait for it to have painted rows from the applet.
async function openExplore(page: Page) {
  await page.goto(`${BASE}${GRID}`);
  await expect(page.locator(SEARCH_ROWS).first()).toBeVisible({
    timeout: 20_000,
  });
  await expectGridPainted(searchGrid(page).first(), "Explore grid");
}

// Record this file, always — video and trace, passing or failing.
//
// `"on"` rather than `"retain-on-failure"` on purpose: a recording that
// only exists after a failure cannot answer "what did this look like
// before?", which is the question a regression usually raises. The rest
// of the suite keeps the cheaper `retain-on-failure` from the top-level
// `use` block; this is the one file that pays for always-on.
test.use({ video: "on", trace: "on" });

test.describe("onboarding: empty folder → indexed PDFs", () => {
  // One real `datalib-pipeline` run per sync, on a cold data root. The first
  // one creates the doltlite stores, which is most of its cost.
  test.setTimeout(120_000);

  test.skip(
    !BASE || !SCAN_DIR || !LATECOMER,
    "needs DATALIB_TEST_E2E_ONBOARDING_URL + DATALIB_TEST_E2E_PDF_SCAN_DIR + DATALIB_TEST_E2E_PDF_LATECOMER from playwright.config.ts",
  );

  test("a new library indexes a PDF folder, and picks up a file added later", async ({
    page,
    request,
  }) => {
    // Both destructive row actions go through `window.confirm`, which
    // Playwright otherwise auto-dismisses — a dismissed confirm reads
    // as "no" and the click would silently do nothing.
    page.on("dialog", (d) => void d.accept());

    // ── 1-2. an empty folder, and the gate that fills it ─────────────
    const before = await request.get(`${BASE}/api/config`);
    expect(
      (await before.json()).exists,
      "this root must start with no config — it is the state under test",
    ).toBe(false);

    await page.goto(`${BASE}/`);
    await expect(page.getByRole("heading", { name: "Initialize data library" })).toBeVisible();
    await page.getByRole("button", { name: "Initialize data library" }).click();

    // ── 3. landing on the sources card ───────────────────────────────
    await expect(page.getByRole("button", { name: "Sync everything" })).toBeVisible();
    await expect(cardOf(page, "sourcesView(")).toHaveCount(1);
    // The scaffold's one group, and the System group every root has,
    // are the table's whole content; the scaffold's three entries are
    // under it.
    await expect(nameCell(page, "group:unified_grid_and_search_index")).toContainText(
      "Grid and Search Index",
    );
    await expect(page.locator(TABLE_ROWS)).toHaveCount(2);
    await expect(nameCell(page, "system")).toContainText("System");
    await expandGroup(page, "unified_grid_and_search_index");
    for (const id of [
      "unified_grid_and_search_index/unified_grid_and_search_index",
      "unified_grid_and_search_index",
      "datalib_contacts",
    ]) {
      await expect(row(page, id)).toHaveCount(1);
    }
    // The index step is labelled by its function, not by the generic
    // "Index" the label map falls back to for a key it does not know.
    await expect(
      nameCell(page, "unified_grid_and_search_index/unified_grid_and_search_index"),
    ).toContainText("Grid and search index");

    // ── 4-6. the wizard ──────────────────────────────────────────────
    await page.getByRole("button", { name: "Add source" }).click();
    const wizard = page.getByRole("dialog");
    await wizard.getByRole("searchbox").fill("pdf");
    await wizard.getByRole("button", { name: /PDFs/ }).click();

    await wizard.locator("input.wiz-path").fill(SCAN_DIR!);

    // Rendering to markdown is what makes the documents searchable, and
    // it is part of the source rather than an offer: the form says so
    // under its Rendering heading — `pdf`'s render step has no settings
    // of its own — and the preview shows both steps.
    await expect(wizard.locator(".wiz-section-head")).toHaveText("Rendering");

    // What the two steps will be, named from the catalog's default id,
    // shown before anything is written.
    await reviewToml(page);
    const toml = wizard.locator("pre");
    await expect(toml).toContainText('id = "pdfs"');
    await expect(toml).toContainText('type = "pdf"');
    await expect(toml).toContainText('id = "pdfs/ingest"');
    await expect(toml).toContainText(`path = "${SCAN_DIR}"`);
    await expect(toml).toContainText('id = "pdfs/render_markdown"');
    await expect(toml).toContainText('inputs = ["pdfs/ingest"]');

    await leaveOutOfSearch(page);
    await wizard.getByRole("button", { name: "Add source" }).click();
    await expect(wizard).toHaveCount(0);

    // One group row, with two steps under it, and none of them has ever
    // run: no status history, nothing on disk. This is the state the
    // sync below has to move. The group reads off its steps, so it
    // says the same.
    // The group's Name is its chip, which says its type.
    await expect(nameCell(page, "group:pdfs").locator("a.chip")).toHaveAttribute(
      "aria-label",
      /, PDFs \(Local\) source/,
    );
    expect(await statusOf(page, "group:pdfs")).toBe("Never run");
    expect(await bytesOf(page, "group:pdfs")).toBeNull();
    await expandGroup(page, "pdfs");
    await expect(row(page, "pdfs/ingest")).toHaveCount(1);
    await expect(row(page, "pdfs/render_markdown")).toHaveCount(1);
    expect(await statusOf(page, "pdfs/ingest")).toBe("Never run");
    expect(await bytesOf(page, "pdfs/ingest")).toBeNull();
    await expect(row(page, "pdfs/ingest").locator(LAST_UPDATE_AT)).toHaveCount(0);

    // The surviving fan-in reads every render by pattern, which is what
    // gets these documents indexed rather than merely converted; the
    // render step needs no edit there.
    const wired = await (await request.get(`${BASE}/api/config`)).json();
    expect(wired.parsed_ok, wired.error ?? "config must load").toBe(true);
    expect(wired.text).toContain('"*/render_markdown"');
    expect(wired.text).not.toMatch(/inputs = \[[^\]]*"pdfs\/render_markdown"/);

    // ── 7-8. run it ──────────────────────────────────────────────────
    const firstRun = await stampsBefore(page, SYNCED_ROWS);
    await row(page, "pdfs/ingest").getByRole("button", { name: "Sync now" }).click();

    // Download, render and index all run — a sync of a source also runs
    // everything downstream of it, and the index step is the reason the
    // grid below has anything in it.
    const firstDone = await untilRowsFinishAndSyncIdle(page, SYNCED_ROWS, firstRun);
    expect(firstDone["pdfs/ingest"]).toBe("Succeeded");
    expect(firstDone["pdfs/render_markdown"]).toMatch(/^(Succeeded|Up to date)$/);
    expect(firstDone["unified_grid_and_search_index/unified_grid_and_search_index"]).toMatch(
      /^(Succeeded|Up to date)$/,
    );

    // ── 9. the two columns that report it ────────────────────────────
    const cell = row(page, "pdfs/ingest").locator(LAST_UPDATE_AT);
    await expect(cell).toHaveText("seconds ago");
    const stamp = await stampOf(page, "pdfs/ingest");
    expect(stamp, "the relative text must not be the only record").toBeTruthy();
    expect(
      Math.abs(Date.now() - Date.parse(stamp!)),
      `Status claims ${stamp}, which is not a moment ago`,
    ).toBeLessThan(5 * 60_000);

    const shownRawBytes = await bytesOf(page, "pdfs/ingest");
    expect(shownRawBytes, "the raw store should be on disk now").toBeGreaterThan(0);
    expect(await bytesOf(page, "pdfs/render_markdown"), "so should the markdown").toBeGreaterThan(
      0,
    );
    expect(await pdfsHeld(request), "the raw store should hold the two PDFs").toBe(2);
    await expect
      .poll(async () => (await itemsOf(request, "pdfs/render_markdown")) ?? 0, {
        timeout: 10_000,
        intervals: [250],
        message: "the render step should have counted what it holds",
      })
      .toBeGreaterThan(0);
    const renderedItems = await itemsOf(request, "pdfs/render_markdown");

    // ── 10-11. the documents, in the grid ────────────────────────────
    await openExplore(page);
    const first = await gridRows(page);
    expect(first.length, "the PDFs should be indexed").toBeGreaterThan(0);
    // `source_id`, not `source`: the question is whether a row leaked
    // in from another *configured source*, and this library has exactly
    // one. `source` is the provider label. `datalib` is not a second
    // source — it is where the storage rows every source emits are
    // filed, so that a measurement never sits in the same bucket as
    // what it measures. See docs/dev/datalib_nodes.md.
    expect(
      first.every((r) => r.source_id === "pdfs" || r.source_id === "datalib"),
      `every row should come from the one source configured: ${JSON.stringify(first)}`,
    ).toBe(true);
    expect(first.map((r) => r.name ?? r.above.at(-1)?.name)).toContain("Captain's Log");
    // …and the document held back from the folder is not there, which
    // is what makes its arrival below mean something.
    expect(first.map((r) => r.sender)).not.toContain("Geordi La Forge");

    // ── 12-14. a file appears in the folder ──────────────────────────
    copyFileSync(LATECOMER!, `${SCAN_DIR}/warp_core_manual.pdf`);

    await page.goto(`${BASE}/data_sources`);
    await expect(page.getByRole("button", { name: "Sync everything" })).toBeVisible();
    // Re-read rather than reuse: this is a fresh page, and the numbers
    // it shows are the ones the assertion below is about. Polled, since
    // the button paints before the rows do.
    await expect
      .poll(() => bytesOf(page, "pdfs/ingest"), {
        message: "the fresh page should show the size the first sync left",
      })
      .toBe(shownRawBytes);

    const secondRun = await stampsBefore(page, SYNCED_ROWS);
    await row(page, "pdfs/ingest").getByRole("button", { name: "Sync now" }).click();
    const secondDone = await untilRowsFinishAndSyncIdle(page, SYNCED_ROWS, secondRun);
    expect(secondDone["pdfs/ingest"]).toBe("Succeeded");
    expect(secondDone["pdfs/render_markdown"]).toMatch(/^(Succeeded|Up to date)$/);
    expect(secondDone["unified_grid_and_search_index/unified_grid_and_search_index"]).toMatch(
      /^(Succeeded|Up to date)$/,
    );

    // A document more in each store, counted from what each one sealed.
    expect(await pdfsHeld(request), "the raw store should have gained the new PDF").toBe(3);
    await expect
      .poll(async () => (await itemsOf(request, "pdfs/render_markdown")) ?? 0, {
        timeout: 10_000,
        intervals: [250],
        message: `the render step never counted more than ${renderedItems} items`,
      })
      .toBeGreaterThan(renderedItems!);

    // ── 15. and it is searchable ─────────────────────────────────────
    await openExplore(page);
    const second = await gridRows(page);
    expect(second.length, "the new document should have added rows").toBeGreaterThan(first.length);
    expect(
      second.map((r) => r.name ?? r.above.at(-1)?.name),
      "the document added to the folder should be in the grid",
    ).toContain("warp_core_manual.pdf");
    expect(second.map((r) => r.sender)).toContain("Geordi La Forge");
  });

  test("a second source joins the first, and Sync everything brings both up to date", async ({
    page,
  }) => {
    // Runs against the root the test above built, in declaration order
    // under `workers: 1`. That is the point rather than a shortcut: a
    // library with *one* source cannot show any of what follows. Only a
    // second source makes "this row synced and that one never did" a
    // distinguishable state, and only then does a button that runs
    // everything mean something a per-row Sync does not.
    test.skip(
      !SIGNAL_BACKUP_DIR,
      "needs DATALIB_TEST_E2E_SIGNAL_BACKUP_DIR — signal_make_fixture from run_e2e.sh",
    );
    page.on("dialog", (d) => void d.accept());

    await page.goto(`${BASE}/data_sources`);
    await expect(page.getByRole("button", { name: "Sync everything" })).toBeVisible();
    // A fresh browser context: the groups are folded again.
    await expandGroup(page, "pdfs");

    // ── 1. add Signal through the wizard ─────────────────────────────
    const wizard = page.getByRole("dialog");
    await page.getByRole("button", { name: "Add source" }).click();
    await wizard.getByRole("searchbox").fill("signal");
    await wizard
      .locator(".wiz-tile", { hasText: "Decrypt and copy an Android Signal backup" })
      .click();
    await wizard.locator("input.wiz-path").fill(SIGNAL_BACKUP_DIR!);

    // The render step has a `period` option, shown under the Rendering
    // heading of the same form. Its default is what we want.
    await expect(wizard.locator(".wiz-section-head")).toHaveText("Rendering");
    await leaveOutOfSearch(page);
    await wizard.getByRole("button", { name: "Add source" }).click();
    await expect(wizard).toHaveCount(0);

    // ── 2. two sources in the table ──────────────────────────────────
    await expandGroup(page, "signal");
    for (const id of [
      "pdfs/ingest",
      "pdfs/render_markdown",
      "signal/ingest",
      "signal/render_markdown",
    ]) {
      await expect(row(page, id), `${id} should be a row`).toHaveCount(1);
    }

    // ── 3. one has history, the other has none ───────────────────────
    //
    // The distinction the whole test rests on, so it is asserted on
    // both columns: a never-run row has no state to report *and* no
    // instant to report it at.
    expect(await statusOf(page, "pdfs/ingest")).toBe("Succeeded");
    expect(await statusOf(page, "signal/ingest")).toBe("Never run");
    await expect(row(page, "signal/ingest").locator(LAST_UPDATE_AT)).toHaveCount(0);
    expect(
      await stampOf(page, "signal/ingest"),
      "a row that never ran has no instant to reveal",
    ).toBeNull();
    expect(
      await bytesOf(page, "signal/ingest"),
      "a source that never ran has written nothing",
    ).toBeNull();

    // ── 4. re-running one source leaves the other alone ──────────────
    const pdfBefore = await stampOf(page, "pdfs/ingest");
    await row(page, "pdfs/ingest").getByRole("button", { name: "Sync now" }).click();
    expect(await untilRowFinishesAndSyncIdle(page, "pdfs/ingest", pdfBefore)).toBe("Succeeded");
    expect(
      await statusOf(page, "signal/ingest"),
      "a sync of pdfs must not give signal a history it never earned",
    ).toBe("Never run");
    expect(await stampOf(page, "signal/ingest")).toBeNull();

    // ── 5. Sync everything reaches both ──────────────────────────────
    const ALL = ["pdfs/ingest", "pdfs/render_markdown", "signal/ingest", "signal/render_markdown"];
    const was = await stampsBefore(page, ALL);

    await page.getByRole("button", { name: "Sync everything" }).click();
    const done = await untilRowsFinishAndSyncIdle(page, ALL, was);
    for (const id of ALL) {
      expect(done[id], `${id} after Sync everything`).toMatch(/^(Succeeded|Up to date)$/);
    }

    // Everything now has a history and something on disk. `signal/ingest`
    // is the row that proves it: it had neither a moment ago, and no
    // per-row button was pressed for it.
    for (const id of ALL) {
      await expect(
        row(page, id).locator(LAST_UPDATE_AT),
        `${id} should report when it last ran`,
      ).toHaveCount(1);
      expect(await bytesOf(page, id), `${id} should have bytes on disk`).toBeGreaterThan(0);
    }

    // ── 6. and the Signal messages are searchable ────────────────────
    await openExplore(page);
    await searchAndAwaitResults(page, "source:signal");
    const signalRows = await gridRows(page);
    // `source_id`, not `source`: the source's own steps and data node are
    // rows of it too, and open in Datalib, not in Signal.
    expect(
      signalRows.every((r) => r.source_id === "signal"),
      `every row should be the Signal source's: ${JSON.stringify(signalRows.slice(0, 5))}`,
    ).toBe(true);
    expect(
      signalRows.some((r) => r.source === "Signal"),
      "the Signal messages should be indexed",
    ).toBe(true);
  });
});
