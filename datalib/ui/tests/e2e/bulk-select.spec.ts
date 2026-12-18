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
  firstPane,
  setTreeOpen,
  viewTab as paneTab,
} from "./grid-helpers";

const SEARCH = "/applet/unified_grid_and_search_index/search";
const LABELS = "/applet/datalib_annotations/labels";
/// Few enough to be all on the first page of either view.
const QUERY = "source:tng_calendar is:document";

// A view tab of the leftmost pane, which is the search's in this spec.
const viewTab = (page: Page, name: string) => paneTab(firstPane(page), name);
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
  await arrow(level(1, "Annotations")).click();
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
  // Polled: the list is another card, which has no results the moment it
  // takes the table's place.
  await expect.poll(() => selectedInList(page)).toEqual(picked);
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

test("contacts are labelled together, and a label's own row takes a drop and a new name", async ({
  page,
  request,
}) => {
  const stamp = Date.now();
  const label = `Bajoran militia ${stamp}`;
  const made: string[] = [];
  for (const name of [`Kira Nerys ${stamp}`, `Li Nalas ${stamp}`]) {
    const r = await request.post("/applet/datalib_contacts/contacts", { data: { name } });
    expect(r.ok(), await r.text()).toBe(true);
    made.push(((await r.json()) as { contact_id: string }).contact_id);
  }
  const contacts = made.map((id) => `datalib:contact/${id}`).sort();
  const filedOf = async (name: string) => {
    const all = (await (await request.get(LABELS)).json()) as {
      labels: { name: string; filed: number }[];
    };
    return all.labels.find((l) => l.name === name)?.filed ?? null;
  };

  await page.goto("/" + encodeURIComponent("contactsView()"));
  const card = shownCards(page);
  await card.getByLabel("Filter contacts").fill(`${stamp}`);
  const rows = card.locator(".slick-row");
  await expect(rows).toHaveCount(2);
  const cell = (i: number) => rows.nth(i).locator(".slick-cell").nth(1);
  await cell(0).click();
  await cell(1).click({ modifiers: ["Shift"] });
  await cell(1).click({ button: "right" });
  await searchMenuItem(page, /^Label/).click();
  await searchMenuItem(page, "New label…").click();
  await page.locator("#name-ask-input").fill(label);
  await page.locator("#name-ask-input").press("Enter");
  await expect(toast(page, label)).toContainText("Filed 2 things under");
  const said = (await (
    await request.post("/applet/datalib_annotations/about", { data: { targets: contacts } })
  ).json()) as { about: Record<string, { shown_as: string }[]> };
  expect(contacts.map((c) => said.about[c]![0]!.shown_as).sort()).toEqual([
    `Kira Nerys ${stamp}`,
    `Li Nalas ${stamp}`,
  ]);

  await page.goto("/" + encodeURIComponent("annotationsView()"));
  const row = card.locator(".annotations-card li", { hasText: label }).first();
  await expect(row).toBeVisible();
  // A drag from outside the app: links, as another app puts them.
  const links = await page.evaluateHandle(() => {
    const data = new DataTransfer();
    data.setData("text/uri-list", "mailto:shakaar@bajor.test\r\nmailto:odo@ds9.test");
    return data;
  });
  await row.dispatchEvent("dragover", { dataTransfer: links });
  await row.dispatchEvent("drop", { dataTransfer: links });
  await expect.poll(() => filedOf(label)).toBe(4);

  await row.getByText(label).click();
  await card.getByRole("button", { name: "Rename" }).click();
  const box = page.locator("#name-ask-input");
  await expect(box).toHaveValue(label);
  await box.fill(`${label} reserves`);
  await box.press("Enter");
  await expect.poll(() => filedOf(`${label} reserves`)).toBe(4);

  await removeLabel(request, `${label} reserves`);
  for (const id of made) {
    await request.delete(`/applet/datalib_contacts/contact/${id}`);
  }
});

/// A label moved elsewhere in the tree is shown where it now is, not under
/// the label it left.
test("a pane's crumbs follow a label moved elsewhere", async ({ page, request }) => {
  const stamp = Date.now();
  const outer = `Away missions ${stamp}`;
  const inner = `Shore leave ${stamp}`;
  const make = async (name: string, parent_uuid: string | null) => {
    const made = await request.post(LABELS, { data: { name, parent_uuid } });
    expect(made.ok(), await made.text()).toBe(true);
    return ((await made.json()) as { label_uuid: string }).label_uuid;
  };
  const outerUuid = await make(outer, null);
  const innerUuid = await make(inner, outerUuid);

  await page.goto("/");
  await setTreeOpen(await labelInTree(page, outer), true);
  await page.locator("vs-tree .monaco-list-row", { hasText: inner }).first().click();
  const above = firstPane(page).locator(".ph-crumb", { hasText: outer });
  await expect(above).toBeVisible();

  // Not through this window: the header hears of it as the tree does.
  const moved = await request.post(`/applet/datalib_annotations/label/${innerUuid}/move`, {
    data: { parent_uuid: null },
  });
  expect(moved.ok(), await moved.text()).toBe(true);
  await expect(above).toHaveCount(0, { timeout: 15_000 });
  await expect(firstPane(page).locator(".ph-crumb", { hasText: inner })).toBeVisible();

  await removeLabel(request, inner);
  await removeLabel(request, outer);
});

/// ☆ files what a pane shows under the label with the role bookmarks, where
/// the label's pane lists it; ★ takes the filing away. The tree's "Add to
/// Bookmarks" files the same way.
test("☆ files what a pane shows under Bookmarks, and ★ takes it out", async ({ page, request }) => {
  const all = (await (await request.get(LABELS)).json()) as {
    labels: { label_uuid: string; role: string | null }[];
  };
  const bookmarks = all.labels.find((l) => l.role === "bookmarks")!.label_uuid;
  const kept = async () => {
    const r = await request.get(`/applet/datalib_annotations/label/${bookmarks}`);
    const filed = ((await r.json()) as { filed: { shown_as: string | null }[] }).filed;
    return filed.map((f) => f.shown_as).sort();
  };
  expect(await kept()).toEqual([]);

  await page.goto("/");
  const row = (level: number, name: string) =>
    page.locator(`vs-tree .monaco-list-row[aria-level="${level}"][aria-label="${name}"]`);
  await setTreeOpen(row(2, "slack"), true);
  await setTreeOpen(row(3, "USS Enterprise NCC-1701-D"), true);
  const shown = (name: string) => firstPane(page).locator(".ph-crumb", { hasText: name });
  await row(4, "bridge").click();
  // The pane shows Data until the click lands, and ☆ files what it shows.
  await expect(shown("bridge")).toBeVisible();
  await firstPane(page).getByRole("button", { name: "Add to Bookmarks" }).click();
  const starred = firstPane(page).getByRole("button", { name: "Remove from Bookmarks" });
  await expect(starred).toBeVisible();
  await expect.poll(kept).toEqual(["bridge"]);

  await row(4, "ten-forward").click({ button: "right" });
  await page.locator(".chip-menu-item", { hasText: "Add to Bookmarks" }).click();
  await expect.poll(kept).toEqual(["bridge", "ten-forward"]);

  // The label's own pane lists both, and its row counts them.
  await (await labelInTree(page, "Bookmarks")).click();
  await expect(firstPane(page).getByText("ten-forward").first()).toBeVisible();
  await expect(firstPane(page).getByText("bridge").first()).toBeVisible();

  await setTreeOpen(row(1, "Data"), true);
  await row(4, "bridge").click();
  await expect(shown("bridge")).toBeVisible();
  await starred.click();
  await expect(firstPane(page).getByRole("button", { name: "Add to Bookmarks" })).toBeVisible();
  await expect.poll(kept).toEqual(["ten-forward"]);

  // Left as found, for the specs after this one.
  const left = await request.get(`/applet/datalib_annotations/label/${bookmarks}`);
  const targets = ((await left.json()) as { filed: { target: string }[] }).filed.map(
    (f) => f.target,
  );
  const unfiled = await request.post("/applet/datalib_annotations/file", {
    data: { targets, role: "bookmarks", in: null },
  });
  expect(unfiled.ok(), await unfiled.text()).toBe(true);
});

/// A row that arrives lands at the top, as new mail does: a person there
/// sees it, and one who has scrolled down keeps the row they are reading.
/// The row the keyboard is on is never pushed out of sight.
test("a newer result shows at the top, and moves nobody who has scrolled down", async ({
  page,
  request,
}) => {
  const label = `Subspace messages ${Date.now()}`;
  // Messages: a label on a person or a place finds more than that one row.
  const messages = encodeURIComponent('kind:"Discord Message"');
  const r = await request.get(`${SEARCH}?q=${messages}&limit=60`);
  const newestFirst = ((await r.json()) as { rows: { uuid: string }[] }).rows.map((x) => x.uuid);
  const [newest, ...rest] = newestFirst;
  const many = rest.slice(0, 20);
  const [next, newer, ...older] = rest.slice(20);
  expect(older.length, "enough rows to scroll").toBeGreaterThan(20);
  const file = async (uuids: string[]) => {
    const done = await request.post("/applet/datalib_annotations/file", {
      data: { targets: uuids.map((u) => `datalib:node/${u}`), label, in: true },
    });
    expect(done.ok(), await done.text()).toBe(true);
  };
  await file(older);

  const grid = page.locator(".grid-box .slick-viewport").first();
  const atTop = () =>
    grid.evaluate((view) => {
      const top = view.getBoundingClientRect().top;
      const row = [...view.querySelectorAll(".slick-row")]
        .map((el) => ({ at: Number(el.getAttribute("data-row")), box: el.getBoundingClientRect() }))
        .filter(({ box }) => box.bottom > top + 1)
        .sort((a, b) => a.at - b.at)[0];
      const api = (window as unknown as { __fwGridApi: GridApi }).__fwGridApi;
      return row ? api.uuidAt(row.at) : null;
    });
  const first = () =>
    // No grid yet right after the switch to the table: a list has none.
    page.evaluate(
      () => (window as unknown as { __fwGridApi?: GridApi }).__fwGridApi?.uuidAt(0) ?? null,
    );

  const q = `label:"${label}"`;
  await page.goto("/" + encodeURIComponent(`searchView(${JSON.stringify({ q })})`));
  await viewTab(page, "Table").click();
  await expect.poll(first).toBe(older[0]);
  await expect.poll(atTop).toBe(older[0]);

  await file([newer!]);
  await expect.poll(first).toBe(newer);
  expect(await atTop(), "someone at the top sees what arrives").toBe(newer);

  const active = () =>
    page.evaluate(() => (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.activeUuid());
  await actOnRowByUuid(
    page,
    newer!,
    (row) => row.locator('[col-id="touched_at"]').click({ timeout: 3_000 }),
    "touched_at",
  );
  await expect.poll(active).toBe(newer);
  await file([next!]);
  await expect.poll(first).toBe(next);
  expect(await atTop(), "the row picked is still in view, so this one shows").toBe(next);
  expect(await active()).toBe(newer);
  await file(many);
  await expect.poll(first).toBe(many[0]);
  expect(await atTop(), "showing these would hide the row picked").toBe(next);
  expect(await active(), "the keyboard lost its row").toBe(newer);

  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight / 3));
  await expect.poll(atTop).not.toBe(next);
  const reading = await atTop();
  await file([newest!]);
  await expect.poll(first).toBe(newest);
  expect(await atTop(), "someone further down stays where they were").toBe(reading);
  await removeLabel(request, label);
});
