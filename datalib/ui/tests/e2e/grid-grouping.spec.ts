// Grouping the search grid groups on the server (grid/serverGroups.ts):
// every group is there at once with its true count, and a group's rows
// are read only once it is on screen. The fixture has more rows than a
// page, so the counts cannot come from the rows the grid holds.

import { test, expect, type APIRequestContext, type Page } from "@playwright/test";
import { GRID, untilGridLoaded, groupByDragging, SEARCH_ROWS, type GridApi } from "./grid-helpers";

type Group = { values: (string | null)[]; count: number };

async function groupsOf(request: APIRequestContext, by: string, q = ""): Promise<Group[]> {
  const params = new URLSearchParams({ q, by });
  const r = await request.get(`/applet/unified_grid_and_search_index/search/groups?${params}`);
  expect(r.ok()).toBe(true);
  return ((await r.json()) as { groups: Group[] }).groups;
}

/// The group rows the grid draws, as "Type: Chat (12)" → ["Chat", 12].
const titles = (page: Page) =>
  page.locator(".grid-box .slick-group .slick-group-title").evaluateAll((els) =>
    els.map((el) => {
      const m = /^[^:]+: (.*) \((\d+)\)$/.exec((el.textContent ?? "").trim());
      return m ? [m[1], Number(m[2])] : null;
    }),
  );

test("every group is there with its true count before its rows are read", async ({
  page,
  request,
}) => {
  const byKind = await groupsOf(request, "kind");
  expect(byKind.length).toBeGreaterThan(1);
  await page.goto(GRID);
  await page.locator(SEARCH_ROWS).first().waitFor({ timeout: 15_000 });
  // No group's rows arrive: every request for them is held.
  await page.route(/\/search\?.*within=/, () => {});
  await groupByDragging(page, "kind");

  // Until the server's groups land, the grid groups the rows it already
  // holds, and on this small fixture those counts are right too.
  const held = () =>
    page.evaluate(() => (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.rows().length);
  await expect.poll(held, { message: "the counts came from rows the grid had read" }).toBe(0);

  const count = new Map(byKind.map((g) => [g.values[0] ?? "—", g.count]));
  await expect.poll(async () => (await titles(page)).length).toBeGreaterThan(1);
  for (const t of await titles(page)) {
    expect(t, "a group row the grid drew").not.toBeNull();
    const [value, n] = t as [string, number];
    expect(n, `the group ${value}`).toBe(count.get(value));
  }
});

/// Opening a group reads its rows, and only its: the rows under it all
/// share its value. The group opened is the smallest the grid drew: the
/// fixture has more kinds than fit on screen, and the grid draws only
/// the group rows in view.
test("opening a group reads its rows", async ({ page }) => {
  await page.goto(GRID);
  await page.locator(SEARCH_ROWS).first().waitFor({ timeout: 15_000 });
  await groupByDragging(page, "kind");
  await untilGridLoaded(page);
  await page.locator(".grid-box .slick-group-toggle-all").click();

  await expect.poll(async () => (await titles(page)).length).toBeGreaterThan(1);
  const drawn = (await titles(page)).filter((t): t is [string, number] => t !== null);
  const [kind, count] = drawn.sort((a, b) => a[1] - b[1])[0]!;
  const group = page.locator(".grid-box .slick-group").filter({ hasText: `Type: ${kind} (` });
  await group.locator(".slick-group-toggle").click();
  await expect
    .poll(() =>
      page.evaluate(
        (kind) =>
          (window as unknown as { __fwGridApi: GridApi }).__fwGridApi
            .rows()
            .filter((r) => r.kind === kind).length,
        kind,
      ),
    )
    .toBe(count);
  await expect(page.locator(".grid-box .datalib-more")).toHaveCount(0);
});

/// The groups the page asks for rows of, in the order it asks.
function groupsAsked(page: Page): string[] {
  const asked: string[] = [];
  page.on("request", (r) => {
    const within = new URL(r.url()).searchParams.get("within");
    if (within) asked.push((JSON.parse(within) as [string, string | null][])[0]![1] ?? "—");
  });
  return asked;
}

/// The kinds the grid holds rows of.
const kindsHeld = (page: Page) =>
  page.evaluate(() => [
    ...new Set(
      (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.rows().map((r) => r.kind),
    ),
  ]);

/// Group the grid's search by kind, and wait for what it reads: the groups
/// it asked for.
async function groupedByKind(page: Page): Promise<string[]> {
  const asked = groupsAsked(page);
  await page.goto(GRID);
  await page.locator(SEARCH_ROWS).first().waitFor({ timeout: 15_000 });
  await groupByDragging(page, "kind");
  await untilGridLoaded(page);
  expect(asked.length, "the groups on screen are read").toBeGreaterThan(0);
  return [...asked];
}

/// Every unread group is one row, so dozens are on screen at once, but the
/// first few groups' rows push the rest off it. Asking for them all was
/// thirty searches for one drop, seconds of them on a busy machine.
test("grouping reads only the groups that stay on screen", async ({ page, request }) => {
  const asked = await groupedByKind(page);
  const groups = await groupsOf(request, "kind", "is:document");
  const count = new Map(groups.map((g) => [g.values[0], g.count]));
  // Each but the last left room on screen, or within the 50 rows read past
  // it, for the one after.
  const before = asked.slice(0, -1).map((kind) => count.get(kind) ?? NaN);
  expect(
    before.reduce((n, rows) => n + 1 + rows, 0),
    asked.join(", "),
  ).toBeLessThan(100);
  await expect(page.locator(".grid-box .datalib-more")).toHaveCount(0);
});

/// Folding the groups above brings one into view with no scroll to say so.
test("folding groups reads the ones that come into view", async ({ page }) => {
  const first = await groupedByKind(page);
  const opened = page.locator(".grid-box .slick-group .slick-group-toggle.expanded");
  for (const _ of first) await opened.first().click();
  await expect
    .poll(async () => (await kindsHeld(page)).filter((k) => !first.includes(k as string)).length, {
      message: "no group past the first ones was read",
    })
    .toBeGreaterThan(0);
  await expect(page.locator(".grid-box .datalib-more")).toHaveCount(0);
});
