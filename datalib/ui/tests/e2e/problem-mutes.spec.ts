// Muting problems a person has seen: select them in the table
// the Dashboard's "Review" opens, right-click, Mute. "Review" opens on
// exactly the rows the source's count counts, which leave out the muted
// ones, so the rows leave the grid (still listed, marked, under
// `muted:yes`), and the source's count, and so its line in "Needs you",
// goes. Files in the Annotations app's store and syncs, so it runs on a
// root of its own (`config-mutating.ts`).

import { test, expect, type APIRequestContext, type Page } from "@playwright/test";
import {
  actOnRowByUuid,
  backButton,
  entryChip,
  heldProblems,
  problems,
  problemsOf,
  searchMenuItem,
  selectRowByUuid,
  SEARCH_MENU,
  type GridApi,
  type Problem,
} from "./grid-helpers";

/// Unmute as the app does: take the problems out of the label for them.
const unmute = (request: APIRequestContext, uuids: string[]) =>
  request.post("/applet/datalib_annotations/file", {
    data: { targets: uuids.map((u) => `datalib:node/${u}`), role: "muted", in: null },
  });

type SyncRequest = { id: string; roots: string[]; state: string };

const ids = (rows: Problem[]) => rows.map((p) => p.uuid).sort();

const isSelected = (page: Page, uuid: string) =>
  page.evaluate(
    (u) => (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.isSelected(u),
    uuid,
  );

const needsYou = (page: Page) => page.locator('section[aria-label="Needs you"]');
const lineOf = (page: Page, source: string) =>
  needsYou(page)
    .locator(".row")
    .filter({ has: page.locator(entryChip(source)) });

/// Of the sources whose render found problems, the one with the fewest of
/// any kind, so its every problem is loaded and selected at once.
async function quietestRendered(request: APIRequestContext): Promise<string> {
  const all = await problems(request, "kind:Problem muted:no");
  const rendered = new Set(
    all.filter((p) => p.step_id === `${p.source_id}/render_markdown`).map((p) => p.source_id),
  );
  const count = (source: string) => all.filter((p) => p.source_id === source).length;
  const [quietest] = [...rendered].sort((a, b) => count(a) - count(b));
  expect(quietest, "the fixture has a source whose render found problems").toBeDefined();
  return quietest;
}

/// Sync `step` and what reads it, and wait for the request to close.
async function sync(request: APIRequestContext, step: string) {
  const opened = await request.post("/api/requests", { data: { roots: [step] } });
  expect(opened.ok(), await opened.text()).toBe(true);
  const [mine] = (await opened.json()) as SyncRequest[];
  await expect
    .poll(
      async () =>
        ((await (await request.get("/api/requests")).json()) as SyncRequest[]).find(
          (r) => r.id === mine.id,
        )?.state,
      { timeout: 120_000, message: `the sync of ${step} never closed` },
    )
    .toBe("done");
}

let muted: string[] = [];

test.afterEach(async ({ request }) => {
  if (muted.length === 0) return;
  await unmute(request, muted);
  muted = [];
});

test("muting a source's problems in their table takes it off Needs you", async ({
  page,
  request,
}) => {
  // The source's download, its render and the index after it run first.
  // The library has never run a download, so a sync of the render alone
  // fails on a download that has never published.
  test.setTimeout(180_000);
  const source = await quietestRendered(request);
  await sync(request, `${source}/ingest`);
  const query = problemsOf(source);
  const theirs = await problems(request, query);
  // Rendered again from an emptied render store, every problem has the
  // id it had: a mute keyed on the id holds across syncs.
  const reset = await request.post("/api/reset", {
    data: { targets: [`${source}/render_markdown`] },
  });
  expect(reset.ok(), await reset.text()).toBe(true);
  await sync(request, `${source}/render_markdown`);
  expect(ids(await problems(request, query))).toEqual(ids(theirs));
  expect(theirs.every((p) => p.muted === "no")).toBe(true);

  await page.goto("/");
  await expect(lineOf(page, source)).toHaveCount(1, { timeout: 15_000 });
  const heading = needsYou(page).locator(".section-title");
  const listed = await needsYou(page).locator(".row").count();
  await expect(heading).toHaveText(new RegExp(`· ${listed}$`));

  await lineOf(page, source).getByRole("button", { name: "Review" }).click();
  await expect(page.getByTestId("search-input")).toHaveAttribute("data-query", query);
  const held = await heldProblems(page);
  expect(ids(held)).toEqual(ids(theirs));

  // Every row selected: the first by a click, the rest by ⌘/Ctrl-click.
  const [first, ...rest] = theirs;
  await selectRowByUuid(page, first.uuid);
  for (const p of rest) {
    await actOnRowByUuid(page, p.uuid, async (row) => {
      if (await isSelected(page, p.uuid)) return;
      await row.click({ modifiers: ["ControlOrMeta"], position: { x: 40, y: 10 }, timeout: 3_000 });
      await expect.poll(() => isSelected(page, p.uuid), { timeout: 1_000 }).toBe(true);
    });
  }

  await actOnRowByUuid(page, first.uuid, (row) =>
    row.click({ button: "right", position: { x: 40, y: 10 }, timeout: 3_000 }),
  );
  await expect(page.locator(SEARCH_MENU)).toBeVisible({ timeout: 5_000 });
  const mute = new RegExp(`^Mute${theirs.length === 1 ? "" : ` \\(${theirs.length}\\)`}$`);
  muted = ids(theirs);
  await searchMenuItem(page, mute).click();

  // The store has them, each still listed and marked; the grid, which
  // lists what the count counts, no longer holds them.
  const marked = async () =>
    (await problems(request, `kind:Problem source:${source} muted:yes`)).filter((p) =>
      theirs.some((t) => t.uuid === p.uuid),
    );
  await expect.poll(async () => ids(await marked())).toEqual(ids(theirs));
  expect((await marked()).every((p) => p.muted === "yes")).toBe(true);
  // Muted is filed: the label the app made for it finds them too.
  const filed = await problems(request, `label:"Muted problems" source:${source}`);
  expect(ids(filed)).toEqual(expect.arrayContaining(ids(theirs)));
  await expect
    .poll(
      async () =>
        (
          (await page.evaluate(() =>
            (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.rows(),
          )) as Problem[]
        ).length,
      { timeout: 15_000, message: "the muted rows never left the grid" },
    )
    .toBe(0);

  // The Dashboard, a step back, no longer lists the source. Its library
  // section is the proof the Dashboard is what is on screen.
  await backButton(page).click();
  await expect(page.getByRole("region", { name: "Your library" })).toBeVisible();
  await expect(lineOf(page, source)).toHaveCount(0, { timeout: 15_000 });
  if (listed > 1) await expect(heading).toHaveText(new RegExp(`· ${listed - 1}$`));
  else await expect(needsYou(page)).toHaveCount(0);

  // Unmuted through the gateway, it is back, on the page as it stands:
  // the mute is a commit the app hears, and the counts are read again.
  await unmute(request, muted);
  muted = [];
  await expect(lineOf(page, source)).toHaveCount(1, { timeout: 15_000 });
});
