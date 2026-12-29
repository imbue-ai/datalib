// Problems are found, counted and listed in one way: by a search. Every
// count of them — on a source, on a step, on a chip — opens the search it
// counted, as a table of exactly those rows; a cell's right-click narrows
// that as it narrows any search; and a problem opens what it is about.

import { test, expect, type APIRequestContext, type Page } from "@playwright/test";
import {
  actOnRowByUuid,
  cardOf,
  entryChip,
  expandGroup,
  GRID,
  heldProblems,
  nameCell,
  problems,
  problemsCard,
  problemsOf,
  searchMenuItem,
  untilGridLoaded,
  type Problem,
} from "./grid-helpers";

// Every source in view: the Manage grid redraws as it scrolls to a row low
// in it, and the second click of a double-click lands on what it redrew.
test.use({ viewport: { width: 1280, height: 1300 } });

const uuids = (rows: Problem[]) => rows.map((p) => p.uuid).sort();

/// The red and yellow numbers a set of problems makes.
function numbers(rows: Problem[]): string[] {
  const n = (severity: string) => rows.filter((p) => p.severity === severity).length;
  return [n("error"), n("warning")].filter((x) => x > 0).map(String);
}

/// The counts after a row's name: a group's, or with a step's key its own.
const counts = (page: Page, key: string) =>
  nameCell(page, key).locator(".tg-badges").locator(".tg-chip-error, .tg-chip-warning");

const queryShown = (page: Page) => page.getByTestId("search-input");

/// The source whose render found the most problems in the fixture.
async function busiest(request: APIRequestContext): Promise<string> {
  const by = new Map<string, number>();
  for (const p of await problems(request, "kind:Problem muted:no")) {
    if (p.step_id !== `${p.source_id}/render_markdown`) continue;
    by.set(p.source_id, (by.get(p.source_id) ?? 0) + 1);
  }
  const [first] = [...by.entries()].sort((a, b) => b[1] - a[1]);
  expect(first, "the fixture has problems a render found").toBeDefined();
  return first[0];
}

test("a source's count opens the table of exactly what it counts", async ({ page, request }) => {
  const source = await busiest(request);
  const theirs = await problems(request, problemsOf(source));
  await page.goto("/data_sources");
  const key = `group:${source}`;
  await expect(counts(page, key)).toHaveText(numbers(theirs));
  await counts(page, key).first().dblclick();

  await expect(queryShown(page)).toHaveAttribute("data-query", problemsOf(source));
  // The badges are inside the Name cell, which a double-click would
  // otherwise open for renaming.
  await expect(nameCell(page, key).locator("input")).toHaveCount(0);
  expect(uuids(await heldProblems(page))).toEqual(uuids(theirs));
});

/// A step's Name is its chip, and its counts stay beside the chip: they
/// were dropped once when the chip replaced the whole cell, which no test
/// caught because only a group row's counts were checked. A double-click
/// on them still opens the step's problems, not the chip's card.
test("a step's count sits beside its chip, and opens what it found", async ({ page, request }) => {
  const source = await busiest(request);
  const step = `${source}/render_markdown`;
  const query = `kind:Problem step:${step} muted:no`;
  const theirs = await problems(request, query);
  await page.goto("/data_sources");
  await expandGroup(page, source);
  await expect(nameCell(page, step).locator(entryChip(step))).toBeVisible();
  await expect(counts(page, step)).toHaveText(numbers(theirs));
  await counts(page, step).first().dblclick();
  await expect(queryShown(page)).toHaveAttribute("data-query", query);
  expect(uuids(await heldProblems(page))).toEqual(uuids(theirs));
});

/// A source's chip carries the same numbers wherever it is drawn, and a
/// double-click on one opened the source's card instead of the list.
test("a count inside a source's chip opens the same table", async ({ page, request }) => {
  const source = await busiest(request);
  const theirs = await problems(request, problemsOf(source));
  await page.goto(`${GRID}::q%3D${encodeURIComponent(`source:${source}`)}`);
  // A row wholly in view: the grid scrolls one that is not between the
  // two clicks, and the second lands elsewhere.
  await page.locator(".grid-box .slick-row").first().waitFor({ timeout: 15_000 });
  await untilGridLoaded(page);
  await actOnRowByUuid(
    page,
    theirs[0].uuid,
    async (row) => {
      const pills = row.locator(`${entryChip(source)} .chip-count`);
      await expect(pills).toHaveText(numbers(theirs), { timeout: 5_000 });
      await pills.first().dblclick({ timeout: 3_000 });
    },
    "source_ref",
  );
  await expect(queryShown(page)).toHaveAttribute("data-query", problemsOf(source));
  await expect(problemsCard(page)).toBeVisible();
});

/// The Library tree shows what its first click selects a moment later,
/// which replaced the list the second click had opened.
test("a count in the Library tree opens the same table, and it stays", async ({
  page,
  request,
}) => {
  const source = await busiest(request);
  const theirs = await problems(request, problemsOf(source));
  await page.goto("/data_sources");
  const pills = page
    .locator(`vs-tree ${entryChip(source)}`)
    .first()
    .locator(".chip-count");
  await expect(pills).toHaveText(numbers(theirs), { timeout: 15_000 });
  await pills.first().dblclick();
  expect(uuids(await heldProblems(page))).toEqual(uuids(theirs));
  await expect(queryShown(page)).toHaveAttribute("data-query", problemsOf(source));
});

/// In a short window too: the menu is taller than the room above or below
/// a row in the middle of it, and must still be reachable end to end.
test("a problem's right-click keeps only its code", async ({ page, request }) => {
  const source = await busiest(request);
  await page.goto("/data_sources");
  await counts(page, `group:${source}`).first().dblclick();
  const [target] = (await heldProblems(page)) as (Problem & { code: string })[];
  await page.setViewportSize({ width: 1280, height: 480 });
  await untilGridLoaded(page);
  await page.evaluate(() =>
    (
      window as unknown as { __fwGridApi: { showColumns: (ids: string[]) => void } }
    ).__fwGridApi.showColumns(["code"]),
  );

  await actOnRowByUuid(
    page,
    target.uuid,
    (row) => row.locator('[col-id="code"]').click({ button: "right", timeout: 3_000 }),
    "code",
  );
  await searchMenuItem(page, new RegExp(`Keep only Problem=${target.code}`)).click();
  const narrowed = `${problemsOf(source)} code:${target.code}`;
  await expect(queryShown(page)).toHaveAttribute("data-query", narrowed);
  await untilGridLoaded(page);
  expect(uuids(await heldProblems(page))).toEqual(uuids(await problems(request, narrowed)));
});

test("a problem in a document opens the document beside the table", async ({ page, request }) => {
  const target = (await problems(request, "kind:Problem muted:no")).find((p) => p.document_uuid);
  expect(target, "the fixture has a problem in a document").toBeDefined();
  const { source_id: source, uuid, document_uuid } = target!;
  await page.goto("/data_sources");
  await counts(page, `group:${source}`).first().dblclick();
  await heldProblems(page);
  await actOnRowByUuid(
    page,
    uuid,
    (row) => row.locator('[col-id="snippet"]').dblclick({ timeout: 3_000 }),
    "snippet",
  );
  await expect(cardOf(page, `documentView(${JSON.stringify(document_uuid)}`)).toBeVisible({
    timeout: 10_000,
  });
  expect(page.context().pages()).toHaveLength(1);
});

/// A problem about a step or a place is in no document. It opened a
/// document card on its own id, which said nothing was there.
test("a problem in no document opens what it is about", async ({ page, request }) => {
  const target = (await problems(request, "kind:Problem muted:no")).find((p) => !p.document_uuid);
  expect(target, "the fixture has a problem in no document").toBeDefined();
  const { source_id: source, uuid } = target!;
  await page.goto("/data_sources");
  await counts(page, `group:${source}`).first().dblclick();
  await heldProblems(page);
  await actOnRowByUuid(
    page,
    uuid,
    (row) => row.locator('[col-id="snippet"]').dblclick({ timeout: 3_000 }),
    "snippet",
  );
  await expect(
    cardOf(page, `sourceView({"group":"${source}"`).or(
      cardOf(page, `nodeView({"node":"datalib:node/${target!.above_uuid}`),
    ),
  ).toBeVisible({ timeout: 10_000 });
});
