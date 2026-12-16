// Many results at once: picked in the List as in the Table, one selection
// for both, and labelled, rated or dragged onto a label together.
import { test, expect, type APIRequestContext, type Locator, type Page } from "@playwright/test";
import {
  SEARCH_MENU,
  contextMenuRowByUuid,
  actOnRowByUuid,
  searchMenuItem,
  shownCards,
  untilGridLoaded,
  type GridApi,
} from "./grid-helpers";

const SEARCH = "/applet/unified_grid_and_search_index/search";
const LABELS = "/applet/datalib_annotations/labels";
/// Few enough to be all on the first page of either view.
const QUERY = "source:tng_calendar is:document";

const viewTab = (page: Page, name: string) =>
  shownCards(page).getByRole("tab", { name, exact: true });
const results = (page: Page) =>
  shownCards(page).getByRole("listbox", { name: "Results" }).getByRole("option");
const toast = (page: Page, text: string | RegExp) =>
  page.locator(".datalib-toast", { hasText: text });

const uuidAt = (page: Page, i: number) => results(page).nth(i).getAttribute("data-uuid");

const found = async (request: APIRequestContext, q: string) => {
  const r = await request.get(`${SEARCH}?q=${encodeURIComponent(q)}&limit=500`);
  expect(r.ok(), await r.text()).toBe(true);
  return ((await r.json()) as { rows: { uuid: string }[] }).rows.map((x) => x.uuid).sort();
};

const tablePicks = (page: Page) =>
  page.evaluate(() => {
    const api = (window as unknown as { __fwGridApi: GridApi }).__fwGridApi;
    return (api.rows() as { uuid: string }[])
      .map((r) => r.uuid)
      .filter((u) => api.isSelected(u))
      .sort();
  });

async function openList(page: Page) {
  await page.goto("/" + encodeURIComponent(`searchView(${JSON.stringify({ q: QUERY })})`));
  await viewTab(page, "List").click();
  await expect.poll(() => results(page).count()).toBeGreaterThan(4);
}

const selectedInList = (page: Page) =>
  results(page).evaluateAll((els) =>
    els
      .filter((e) => e.getAttribute("aria-selected") === "true")
      .map((e) => e.getAttribute("data-uuid")!)
      .sort(),
  );

async function makeLabel(request: APIRequestContext, name: string) {
  const made = await request.post(LABELS, { data: { name } });
  expect(made.ok(), await made.text()).toBe(true);
}
async function removeLabel(request: APIRequestContext, name: string) {
  const all = (await (await request.get(LABELS)).json()) as {
    labels: { label_uuid: string; name: string }[];
  };
  for (const l of all.labels.filter((x) => x.name === name)) {
    await request.delete(`/applet/datalib_annotations/label/${l.label_uuid}`);
  }
}

/// The label's row in the sidebar's tree, with Data closed so the
/// sources' rows do not push it out of view.
async function labelInTree(page: Page, name: string) {
  const level = (n: number, label: string) =>
    page.locator(`vs-tree .monaco-list-row[aria-level="${n}"][aria-label="${label}"]`);
  const data = level(1, "Data");
  await expect(data).toHaveAttribute("aria-expanded", "true");
  // By its arrow: a click on the row opens what it names.
  const arrow = (row: Locator) => row.locator(".monaco-tl-twistie");
  await arrow(data).click();
  await expect(data).toHaveAttribute("aria-expanded", "false");
  await arrow(level(1, "Applets")).click();
  await arrow(level(2, "Annotations")).click();
  const row = page.locator("vs-tree .monaco-list-row", { hasText: name }).first();
  await expect(row).toBeVisible({ timeout: 15_000 });
  return row;
}

/// The List took one result at a time, and neither view knew what the
/// other had selected (#2502).
test("the List selects many, and the Table has the same ones selected", async ({ page }) => {
  await openList(page);
  const at = async (...is: number[]) =>
    (await Promise.all(is.map((i) => uuidAt(page, i)))).map((u) => u!).sort();

  await results(page)
    .nth(0)
    .click({ modifiers: ["ControlOrMeta"] });
  await results(page)
    .nth(2)
    .click({ modifiers: ["ControlOrMeta"] });
  expect(await selectedInList(page)).toEqual(await at(0, 2));
  await results(page)
    .nth(4)
    .click({ modifiers: ["Shift"] });
  expect(await selectedInList(page)).toEqual(await at(2, 3, 4));
  await results(page)
    .nth(3)
    .click({ modifiers: ["ControlOrMeta"] });
  const picked = await at(2, 4);
  expect(await selectedInList(page)).toEqual(picked);

  await viewTab(page, "Table").click();
  await untilGridLoaded(page);
  await expect.poll(() => tablePicks(page)).toEqual(picked);

  await viewTab(page, "List").click();
  expect(await selectedInList(page)).toEqual(picked);
  await results(page).nth(2).focus();
  await page.keyboard.press("ControlOrMeta+a");
  const all = await selectedInList(page);
  expect(all).toHaveLength(await results(page).count());
  await viewTab(page, "Table").click();
  await expect.poll(() => tablePicks(page)).toEqual(all);
});

test("a right-click in the List labels every result selected, and ⌘Z takes it back", async ({
  page,
  request,
}) => {
  const label = `Away team reading ${Date.now()}`;
  await openList(page);
  await results(page)
    .nth(0)
    .click({ modifiers: ["ControlOrMeta"] });
  await results(page)
    .nth(2)
    .click({ modifiers: ["Shift"] });
  const picked = await selectedInList(page);
  expect(picked).toHaveLength(3);

  await results(page).nth(1).click({ button: "right" });
  await expect(page.locator(SEARCH_MENU)).toBeVisible();
  // By the keyboard, as a desktop menu goes: L, →, N, Enter.
  await page.keyboard.press("l");
  await page.keyboard.press("ArrowRight");
  await expect(searchMenuItem(page, "New label…")).toBeVisible();
  await page.keyboard.press("n");
  await page.keyboard.press("Enter");
  const box = page.locator("#name-ask-input");
  await box.fill(label);
  await box.press("Enter");
  await expect(toast(page, label)).toContainText("Filed 3 things under");
  expect(await found(request, `label:"${label}"`)).toEqual(picked);
  await expect(results(page).nth(1).locator(".sc-said")).toContainText(label);

  // The keyboard went back to the results, so a digit rates them all.
  await page.keyboard.press("4");
  await expect(toast(page, "Gave 3 things ★★★★")).toBeVisible();
  expect(await found(request, `label:"${label}" rating:4`)).toEqual(picked);

  await page.keyboard.press("ControlOrMeta+z");
  await expect.poll(() => found(request, `label:"${label}" rating:4`)).toEqual([]);
  expect(await found(request, `label:"${label}"`)).toEqual(picked);
  await page.keyboard.press("ControlOrMeta+z");
  await expect.poll(() => found(request, `label:"${label}"`)).toEqual([]);
  await removeLabel(request, label);
});

test("results dragged onto a label are filed under it, from either view", async ({
  page,
  request,
}) => {
  const label = `Senior staff briefing ${Date.now()}`;
  await makeLabel(request, label);
  await openList(page);
  const row = await labelInTree(page, label);

  await results(page)
    .nth(0)
    .click({ modifiers: ["ControlOrMeta"] });
  await results(page)
    .nth(1)
    .click({ modifiers: ["ControlOrMeta"] });
  const picked = await selectedInList(page);
  await results(page).nth(1).dragTo(row);
  await expect(toast(page, label)).toContainText("Filed 2 things under");
  expect(await found(request, `label:"${label}"`)).toEqual(picked);

  // One not selected is dragged by itself, and the selection stays.
  const alone = (await uuidAt(page, 3))!;
  await results(page).nth(3).dragTo(row);
  await expect.poll(() => found(request, `label:"${label}"`)).toEqual([...picked, alone].sort());

  // The toast of the drag before is fading out, with a button of its own.
  await expect(toast(page, /Filed “/)).toBeVisible();
  await expect(toast(page, label)).toHaveCount(1);
  await page.getByRole("button", { name: "Undo", exact: true }).click();
  await expect.poll(() => found(request, `label:"${label}"`)).toEqual(picked);
  await page.keyboard.press("ControlOrMeta+z");
  await expect.poll(() => found(request, `label:"${label}"`)).toEqual([]);

  // The Table drags what is selected; its menu says the same things.
  await viewTab(page, "Table").click();
  await untilGridLoaded(page);
  const inTable = await tablePicks(page);
  expect(inTable.length).toBeGreaterThan(0);
  await actOnRowByUuid(page, inTable[0]!, (r) =>
    r.dragTo(row, { sourcePosition: { x: 40, y: 10 }, timeout: 5_000 }),
  );
  await expect.poll(() => found(request, `label:"${label}"`)).toEqual(inTable);
  await contextMenuRowByUuid(page, inTable[0]!);
  await searchMenuItem(page, /^Label/).hover();
  await expect(searchMenuItem(page, new RegExp(label))).toHaveAttribute("aria-checked", "true");
  await page.keyboard.press("Escape");
  await removeLabel(request, label);
});
