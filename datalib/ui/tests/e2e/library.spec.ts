import { test, expect, type Page } from "@playwright/test";
import {
  CARD_DRAWN,
  cardOf,
  sidebarEntry,
  listColumn,
  shownCards,
  shownName,
  stubStream,
  tabLabels,
  typeInto,
  viewPane,
  entryChip,
} from "./grid-helpers";

// The Library tree down the sidebar on the TNG root (cards/LibraryCard.ce.vue):
// Datalib's areas and Home, each source's places under Data and its
// steps under Manage › Sources, a level at a time, each drawn as its chip,
// and the node picked there opened in the tab: a place as a node card (the
// search list held to it) in the list column, a source as its card, a
// Manage entry as its table or file. Home takes the folders and links a
// person makes. What is open survives a reload.

const treeRow = (page: Page, text: string) =>
  page.locator("vs-tree .monaco-list-row", { hasText: text }).first();
const nodeRows = (page: Page) => listColumn(page).locator(".sc-result");
const docTitle = (page: Page) => viewPane(page).locator(".doc-bar-title");
const chipMenu = (page: Page) => page.locator(".chip-menu");
/// A row by its level and its whole name, for a name two levels share.
const rowAt = (page: Page, level: number, name: string) =>
  page.locator(`vs-tree .monaco-list-row[aria-level="${level}"][aria-label="${name}"]`);

type Level = { children: { name: string; label: string; source?: string }[] };

const APPLET = "/applet/unified_grid_and_search_index";

/// One level of the tree as its route answers it: the top, or what is
/// under `node`.
async function treeLevel(page: Page, node: string | null): Promise<Level["children"]> {
  const query = node === null ? "" : `?node=${encodeURIComponent(node)}`;
  const resp = await page.request.get(`${APPLET}/library/children${query}`);
  expect(resp.status()).toBe(200);
  return ((await resp.json()) as Level).children;
}

/// The name of the node `label` is on, one level of the tree.
function nameOf(level: Level["children"], label: string): string {
  const found = level.find((c) => c.label === label);
  if (!found) throw new Error(`no ${label} among ${level.map((c) => c.label).join(", ")}`);
  return found.name;
}

/// The name of a source's data node, as the tree route answers it under
/// Data, the top's first area.
async function sourceDataName(page: Page, source: string): Promise<string> {
  const data = (await treeLevel(page, null))[0].name;
  const found = (await treeLevel(page, data)).find((c) => c.source === source);
  if (!found) throw new Error(`no data node under Data names the source ${source}`);
  return found.name;
}

/// How many rows a search finds below a node, at any depth: `under:` finds
/// the node itself too.
async function rowsBelow(page: Page, name: string): Promise<number> {
  const uuid = name.slice(name.lastIndexOf("/") + 1);
  const q = encodeURIComponent(`under:${uuid}`);
  const resp = await page.request.get(`${APPLET}/search?q=${q}&limit=1`);
  expect(resp.status()).toBe(200);
  return ((await resp.json()) as { total: number }).total - 1;
}

async function openLibrary(page: Page) {
  await page.goto("/");
  await expect(treeRow(page, "slack")).toBeVisible();
}

// `<vs-tree>` draws nothing until it has its first level, so a slow answer
// once left the card blank with nothing to say why.
test("the tree says it is loading until its sources answer, and why when they cannot", async ({
  page,
}) => {
  let release = () => {};
  const released = new Promise<void>((resolve) => (release = resolve));
  // The top alone: a level below is asked for with `?node=`.
  const top = "**/applet/unified_grid_and_search_index/library/children";
  let asked = 0;
  await page.route(top, async (route) => {
    asked++;
    await released;
    await route.continue();
  });
  await page.goto("/");
  const loading = page.locator("[data-testid=library-loading]");
  await expect(loading).toBeVisible();
  release();
  await expect(treeRow(page, "slack")).toBeVisible();
  await expect(loading).toHaveCount(0);
  expect(asked, "one request tells which sources open").toBe(1);

  await page.unroute(top);
  await page.route(top, (route) => route.fulfill({ status: 500, body: "no" }));
  await page.reload();
  await expect(page.locator(".lib-failed")).toContainText("The library could not be read");
  await expect(loading).toHaveCount(0);
});

test("a channel picked in the tree is listed in the tab, a thread read beside it", async ({
  page,
}) => {
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "USS Enterprise NCC-1701-D").click();
  await expect(treeRow(page, "bridge")).toBeVisible();
  // A thread is no place: the channel has nothing below it in the tree.
  await expect(treeRow(page, "bridge")).not.toHaveAttribute("aria-expanded");
  // The DMs are under one place beside the channels, not among them.
  await expect(treeRow(page, "Lt. Cmdr. Data")).toHaveCount(0);
  await rowAt(page, 4, "DMs").click();
  await expect(treeRow(page, "Lt. Cmdr. Data")).toBeVisible();

  await treeRow(page, "bridge").click();
  await expect(shownName(page)).toHaveText("bridge");
  // A channel's threads are each named for their first line, not for
  // the channel.
  await expect(nodeRows(page).filter({ hasText: "Shields up." })).toHaveCount(1);
  await expect(nodeRows(page).filter({ hasText: /^bridge/ })).toHaveCount(0);

  // A thread picked is read beside the list.
  const report = nodeRows(page).filter({ hasText: "Mr. Data, status report." });
  await report.click();
  await expect(report).toHaveClass(/is-picked/);
  await expect(docTitle(page)).toContainText("Mr. Data, status report.");

  // The keyboard stays in the tree: the list does not take it.
  await treeRow(page, "engineering").click();
  await expect(shownName(page)).toHaveText("engineering");
  await expect(nodeRows(page).first()).toBeVisible();
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("Enter");
  await expect(shownName(page)).not.toHaveText("engineering");
});

// A source's places are rows of the grid index, which an upgrade empties
// and the index step fills while the tree is open. The tree kept the
// level it read while the index was empty, nothing under the source's
// data, until the window was reloaded. The live stream is stubbed: nothing
// in the fixture commits to the index on cue.
test("a source's places appear in the open tree when the index moves", async ({ page }) => {
  const commit = await stubStream(page);
  const slackData = await sourceDataName(page, "slack");
  let empty = true;
  let emptyReads = 0;
  await page.route(
    (url) =>
      url.pathname.endsWith("/library/children") && url.searchParams.get("node") === slackData,
    async (route) => {
      if (!empty) return route.continue();
      emptyReads++;
      await route.fulfill({ json: { children: [] } });
    },
  );
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await expect.poll(() => emptyReads, { timeout: 10_000 }).toBeGreaterThan(0);
  await expect(treeRow(page, "USS Enterprise NCC-1701-D")).toHaveCount(0);

  empty = false;
  commit();
  await expect(treeRow(page, "USS Enterprise NCC-1701-D")).toBeVisible({ timeout: 10_000 });

  // Each later frame reads the open levels again, and what is open stays
  // open.
  await treeRow(page, "USS Enterprise NCC-1701-D").click();
  await expect(treeRow(page, "bridge")).toBeVisible();
  let workspaceReads = 0;
  page.on("request", (r) => {
    const url = new URL(r.url());
    const node = url.searchParams.get("node") ?? "";
    if (url.pathname.endsWith("/library/children") && node.startsWith("datalib:node/")) {
      workspaceReads++;
    }
  });
  // One read at a time: a second has begun only once the first was drawn.
  await expect.poll(() => workspaceReads, { timeout: 10_000 }).toBeGreaterThan(1);
  await expect(treeRow(page, "bridge")).toBeVisible();
});

/// A pick in the Library writes the place into the search as its first
/// term, `under:`: a Slack workspace holds only channels, so a place's
/// own list ("Nothing is directly in here") hid every message below it,
/// and a pick dropped the words that were being searched for.
test("a pick in the Library searches the place and everything under it", async ({ page }) => {
  const box = page.getByTestId("search-input");
  const placeChip = box.getByRole("link", { name: /^USS Enterprise NCC-1701-D/ });
  const results = nodeRows(page);
  const fromSlack = (meta: string) => /^\s*slack(\s*·|\s*$)/.test(meta);
  const sources = () => results.locator(".sc-meta").allTextContents();
  // The suite opens a search on its table; this one reads the list.
  await page.addInitScript(() => localStorage.setItem("datalib-search-view", "list"));
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "USS Enterprise NCC-1701-D").click();
  await expect(shownName(page)).toHaveText("USS Enterprise NCC-1701-D");
  // The place is a chip in the box, ahead of the query it came with.
  await expect(placeChip).toBeVisible();
  await expect(box).toHaveAttribute("data-query", /^under:[0-9a-f-]+ is:document$/);
  await expect(results.filter({ hasText: "Shields up." })).not.toHaveCount(0);
  expect((await sources()).every(fromSlack)).toBe(true);

  // Words typed after the place search it.
  await typeInto(box, `${await box.getAttribute("data-query")} shields`);
  await box.press("Enter");
  // The card is the place's still, under its crumbs; the tab says what it searches.
  await expect(tabLabels(page)).toHaveText(["Search: shields in USS Enterprise NCC-1701-D"]);
  await expect(shownName(page)).toHaveText("USS Enterprise NCC-1701-D");
  await expect(results.filter({ hasText: "Shields up." })).not.toHaveCount(0);
  expect((await sources()).every(fromSlack)).toBe(true);

  // Another pick keeps the words and puts its own place in front.
  await treeRow(page, "engineering").click();
  await expect(tabLabels(page)).toHaveText(["Search: shields in engineering"]);
  await expect(box).toHaveAttribute("data-query", /^under:[0-9a-f-]+ is:document shields$/);

  // Words typed and not yet run go with a pick too.
  await typeInto(box, `${await box.getAttribute("data-query")} warp`);
  await treeRow(page, "ten-forward").click();
  await expect(tabLabels(page)).toHaveText(["Search: shields warp in ten-forward"]);
  await expect(box).toHaveAttribute("data-query", /^under:[0-9a-f-]+ is:document shields warp$/);

  // Without the place, the search is of all your data: a search of its own,
  // and Back is the place again.
  await typeInto(box, "shields");
  await box.press("Enter");
  await expect(shownName(page)).toHaveText("Search: shields");
  await expect(cardOf(page, "searchView(")).toBeVisible();
  await expect.poll(async () => (await sources()).some((m) => !fromSlack(m))).toBe(true);
});

test("a mailbox's labels are places, and a label lists the threads filed under it", async ({
  page,
}) => {
  await openLibrary(page);
  // A folder of PDFs opens onto its folders, each one a PDF is in:
  // holodeck/ holds only scans, which never render, and is one too.
  await treeRow(page, "tng_pdfs").click();
  await expect(treeRow(page, "engineering")).toBeVisible();
  await expect(treeRow(page, "archive")).toBeVisible();
  await expect(treeRow(page, "holodeck")).toBeVisible();
  await treeRow(page, "tng_email").click();
  await treeRow(page, "picard@enterprise.starfleet").click();
  await expect(treeRow(page, "Inbox")).toBeVisible();
  await treeRow(page, "Inbox").click();
  await expect(shownName(page)).toHaveText("Inbox");
  await expect(nodeRows(page).filter({ hasText: "Mission Briefing" })).toHaveCount(1);
});

test("a Notion page is a place in the tree, and shows its own text beside it", async ({ page }) => {
  await openLibrary(page);
  await treeRow(page, "notion").click();
  await treeRow(page, "Bridge Operations Handbook").click();
  // A page under a page is a place as Notion's sidebar has it.
  await expect(treeRow(page, "Shift Roster")).toBeVisible();
  await treeRow(page, "Shift Roster").click();
  // It holds nothing below it, so its own text is what the tab reads.
  await expect(docTitle(page)).toContainText("Shift Roster");
  await expect(listColumn(page).getByRole("listbox", { name: "Results" })).toBeHidden();

  // A page with a page in it: both are listed, its own text read first.
  await treeRow(page, "Bridge Operations Handbook").click();
  await expect(nodeRows(page).filter({ hasText: "Shift Roster" })).not.toHaveCount(0);
  await expect(docTitle(page)).toContainText("Bridge Operations Handbook");
});

// A note was no place, so the tree stopped at its folder. A heading holds
// no document, so picking one listed nothing until it opened its note.
test("a note opens in the tree to its headings, and one picked opens the note there", async ({
  page,
}) => {
  // The tree draws only the rows in view, and the notes are far down it.
  await page.setViewportSize({ width: 1280, height: 2400 });
  await openLibrary(page);
  await treeRow(page, "tng_notes").click();
  await treeRow(page, "Sickbay").click();
  await treeRow(page, "Medical log").click();
  await expect(docTitle(page)).toContainText("Medical log");
  const followUp = treeRow(page, "Follow-up");
  // The note's first heading says its title again, and is no level.
  await expect(followUp).toHaveAttribute("aria-level", "5");
  await followUp.click();
  await expect(docTitle(page)).toContainText("Medical log");
  const picked = page.frameLocator("iframe.doc-frame").locator("[data-section-uuid].selected");
  await expect(picked).toContainText("Follow-up");
  await expect(nodeRows(page).filter({ hasText: "Medical log" })).toHaveCount(1);
});

test("what was open in the tree and in the tab comes back after a reload", async ({ page }) => {
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "USS Enterprise NCC-1701-D").click();
  await treeRow(page, "engineering").click();
  await expect(shownName(page)).toHaveText("engineering");
  // The browser keeps its tabs a moment after a change (in this window's
  // session storage, as the suite runs it); the tree's own state, kept
  // there too, names engineering sooner than the step does.
  await expect
    .poll(() =>
      page.evaluate(() =>
        (sessionStorage.getItem("datalib-browser") ?? "").includes(
          String.raw`\"name\":\"engineering\"`,
        ),
      ),
    )
    .toBe(true);

  await page.reload();
  await expect(treeRow(page, "engineering")).toBeVisible();
  await expect(shownName(page)).toHaveText("engineering");
  await expect(nodeRows(page).first()).toBeVisible();
});

test("a source is its chip, with its Sources row's menu", async ({ page }) => {
  await openLibrary(page);
  const slack = treeRow(page, "slack").locator(entryChip("slack"));
  await expect(slack).toBeVisible();
  // The row's entries come with what the server says of the source; until
  // then the menu holds the chip's own.
  await expect(async () => {
    await page.keyboard.press("Escape");
    await slack.click({ button: "right" });
    await expect(chipMenu(page)).toContainText("Sync now", { timeout: 1000 });
  }).toPass();
  await page.keyboard.press("Escape");
  await expect(chipMenu(page)).toHaveCount(0);
});

/// The tree's menu on a source lacked Edit settings, Rename and Remove,
/// which need the config's text and the Sources card's editors: they open
/// the Sources card and start there. Rename once opened its editor and lost
/// it a moment later, when the grid measured the card it had just drawn.
test("a source's Rename and Edit settings in the tree open the Sources card on it", async ({
  page,
}) => {
  await openLibrary(page);
  const slack = treeRow(page, "slack").locator(entryChip("slack"));
  const entry = (name: string) => chipMenu(page).locator(".chip-menu-item", { hasText: name });
  const pick = async (name: string) => {
    await expect(async () => {
      await page.keyboard.press("Escape");
      await slack.click({ button: "right" });
      await expect(entry(name)).toBeVisible({ timeout: 1000 });
    }).toPass();
    await entry(name).click();
  };

  await pick("Rename…");
  const editor = page.locator(".sx input.editor-name");
  await expect(editor).toBeVisible();
  await expect(editor).toHaveValue("slack");
  await expect(editor).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(editor).toHaveCount(0);

  await page.goto("/");
  await expect(slack).toBeVisible();
  await pick("Edit settings…");
  // The form opens once the Sources card has read the config.
  await expect(page.getByRole("heading", { name: "Edit slack" })).toBeVisible({
    timeout: CARD_DRAWN,
  });
});

test("a place's chip opens its own card", async ({ page }) => {
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "USS Enterprise NCC-1701-D").click();
  const engineering = treeRow(page, "engineering").locator("a.chip[data-node]");
  await engineering.click({ button: "right" });
  await expect(chipMenu(page).locator(".chip-menu-item")).toContainText([
    "Open “engineering”",
    "Copy ID",
  ]);
  await page.keyboard.press("Escape");
  await engineering.dblclick();
  await expect(listColumn(page).locator('[data-card-source^="nodeView("]')).toHaveCount(1);
  await expect(shownName(page)).toHaveText("engineering");
  await expect(tabLabels(page)).toHaveCount(1);
});

/// The top is Datalib's areas and Home, Data open the first time; a
/// source's data holds its places alone, and its group under Manage ›
/// Sources its steps; Manage holds the Sources table and config.toml, each
/// opened in the tab when picked.
test("the top is Data, Applets, Home and Manage, and Manage shows the Sources table", async ({
  page,
}) => {
  await openLibrary(page);
  // Data opens with every source under it, which can push the rows below
  // it out of the tree's view, and a row out of view is not drawn: close
  // it to read the top, then open it again.
  const data = rowAt(page, 1, "Data");
  await expect(data).toHaveAttribute("aria-expanded", "true");
  await data.click();
  await expect(data).toHaveAttribute("aria-expanded", "false");
  const top = page.locator('vs-tree .monaco-list-row[aria-level="1"]');
  await expect(top.locator(".label")).toHaveText(["Data", "Applets", "Home", "Manage"]);
  await expect(data.locator(".count")).toHaveText(/^[\d,]+$/);
  await data.click();
  await expect(data).toHaveAttribute("aria-expanded", "true");

  // A source's data opens on its places alone, and shows what the source
  // holds: its documents listed, under Data in the crumbs, and nothing of
  // how it syncs.
  await treeRow(page, "slack").click();
  await expect(treeRow(page, "USS Enterprise NCC-1701-D")).toBeVisible();
  for (const step of ["slack/ingest", "slack/render_markdown"]) {
    await expect(page.locator(`vs-tree ${entryChip(step)}`)).toHaveCount(0);
  }
  await expect(cardOf(page, '"name":"slack","doc":null,"q":"under:')).toBeVisible();
  await expect(page.locator(".br-crumbs")).toContainText("Data");
  await expect(page.locator(".br-crumbs")).not.toContainText("Manage");
  await expect(cardOf(page, "sourceView(")).toHaveCount(0);

  // A click on an open node closes it, which brings Manage into view.
  await rowAt(page, 1, "Data").click();
  await rowAt(page, 1, "Manage").click();
  await rowAt(page, 2, "Sources").click();
  await expect(shownCards(page).getByRole("button", { name: "Add source" })).toBeVisible();

  // Manage › Sources holds each source's group, which shows its card,
  // how it syncs, and opens on its steps, each its chip named as the
  // Sources table names it; a step shows its section of that card.
  await rowAt(page, 3, "slack").click();
  await expect(cardOf(page, 'sourceView({"group":"slack"})')).toBeVisible();
  const step = page
    .locator('vs-tree .monaco-list-row[aria-level="4"]')
    .locator(entryChip("slack/render_markdown"));
  await expect(step).toBeVisible();
  await step.click();
  await expect(
    cardOf(page, 'sourceView({"group":"slack","step":"slack/render_markdown"})'),
  ).toBeVisible();

  await rowAt(page, 2, "Sources").click();
  await rowAt(page, 2, "config.toml").click();
  await expect(shownCards(page).getByRole("button", { name: "Save", exact: true })).toBeVisible();
});

/// The index keeps the count drawn beside an area; the search counts the
/// rows themselves, so the two agree only while the kept one is right.
test("each area counts the rows below it", async ({ page }) => {
  await openLibrary(page);
  // Closed, so the rows below Data are in view.
  await rowAt(page, 1, "Data").click();
  await expect(rowAt(page, 1, "Data")).toHaveAttribute("aria-expanded", "false");
  await rowAt(page, 1, "Manage").click();
  await expect(rowAt(page, 1, "Manage")).toHaveAttribute("aria-expanded", "true");

  const top = await treeLevel(page, null);
  const manage = nameOf(top, "Manage");
  const inManage = await treeLevel(page, manage);
  const areas = [
    { level: 1, label: "Data", name: nameOf(top, "Data") },
    { level: 1, label: "Manage", name: manage },
    { level: 2, label: "Sources", name: nameOf(inManage, "Sources") },
    { level: 2, label: "Indexes", name: nameOf(inManage, "Indexes") },
  ];
  for (const { level, label, name } of areas) {
    const below = await rowsBelow(page, name);
    expect(below, `${label} holds rows`).toBeGreaterThan(0);
    await expect(rowAt(page, level, label).locator(".count"), label).toHaveText(
      below.toLocaleString("en-US"),
    );
  }
});

/// A folder made in Home holds links: a source's data linked from its
/// menu, then dragged into the folder, draws as the source's chip and opens
/// onto the source's places; renaming and removing the folder leave the
/// source where it was (docs/dev/plans/library_tree.md §3).
test("Home keeps the folders and links a person makes", async ({ page }) => {
  // Other tests share the library: this one's folder is its own.
  const name = `Away team ${test.info().parallelIndex}-${Date.now()}`;
  page.on("dialog", (d) => void d.accept());
  const menuEntry = (label: string) =>
    chipMenu(page).locator(".chip-menu-item", { hasText: label });
  await openLibrary(page);
  await rowAt(page, 1, "Data").click();

  await rowAt(page, 1, "Home").click({ button: "right" });
  await menuEntry("New folder…").click();
  await page.locator(".name-ask input").fill(name);
  await page.keyboard.press("Enter");
  const folder = rowAt(page, 2, name);
  await expect(folder, "the folder it was made in opens").toBeVisible();

  await rowAt(page, 1, "Data").click();
  await rowAt(page, 2, "slack").click({ button: "right" });
  await menuEntry("Add a link to Home").click();
  await rowAt(page, 1, "Data").click();
  const link = rowAt(page, 2, "slack");
  await expect(link.locator(entryChip("slack"))).toBeVisible();
  await expect(link.locator(".lib-link")).toBeVisible();

  await link.dragTo(folder);
  // The folder a drop lands in opens.
  await expect(rowAt(page, 2, "slack")).toHaveCount(0);
  const moved = rowAt(page, 3, "slack");
  await expect(moved.locator(entryChip("slack"))).toBeVisible();
  await moved.click();
  await expect(rowAt(page, 4, "USS Enterprise NCC-1701-D")).toBeVisible();
  await expect(cardOf(page, '"name":"slack","doc":null,"q":"under:')).toBeVisible();

  await page.reload();
  await expect(rowAt(page, 3, "slack")).toBeVisible();

  await folder.click({ button: "right" });
  await menuEntry("Rename…").click();
  await page.locator(".name-ask input").fill(`${name} (renamed)`);
  await page.keyboard.press("Enter");
  const renamed = rowAt(page, 2, `${name} (renamed)`);
  await expect(renamed).toBeVisible();
  await renamed.click({ button: "right" });
  await menuEntry("Remove folder").click();
  await expect(renamed).toHaveCount(0);
  await rowAt(page, 1, "Data").click();
  await expect(rowAt(page, 2, "slack")).toBeVisible();
});

/// "Show in canonical location" shows a thing where it lives: from a link
/// under Home, the place it names, opened down to and selected; from a
/// chip anywhere else, the same, in the sidebar's tree.
test("Show in canonical location opens the tree down to where a thing lives", async ({ page }) => {
  const located = (level: number, name: string) =>
    rowAt(page, level, name).and(page.locator(".monaco-list-row.selected"));
  const locate = async (chip: ReturnType<Page["locator"]>) => {
    await chip.click({ button: "right" });
    await chipMenu(page)
      .locator(".chip-menu-item", { hasText: "Show in canonical location" })
      .click();
  };
  // The tree comes back as it was left, open or closed.
  const setOpen = async (row: ReturnType<Page["locator"]>, open: boolean) => {
    await expect(row).toBeVisible();
    if ((await row.getAttribute("aria-expanded")) !== String(open)) await row.click();
    await expect(row).toHaveAttribute("aria-expanded", String(open));
  };
  const entry = (label: string) => chipMenu(page).locator(".chip-menu-item", { hasText: label });
  await openLibrary(page);
  await setOpen(rowAt(page, 1, "Data"), true);
  await setOpen(rowAt(page, 2, "slack"), true);
  await setOpen(rowAt(page, 3, "USS Enterprise NCC-1701-D"), true);
  await rowAt(page, 4, "ten-forward").locator("a.chip[data-node]").click({ button: "right" });
  await entry("Add a link to Home").click();
  await setOpen(rowAt(page, 1, "Data"), false);
  // Home opens by itself on what was added to it.
  const link = rowAt(page, 2, "ten-forward");
  await expect(rowAt(page, 1, "Home")).toHaveAttribute("aria-expanded", "true");
  await expect(link).toBeVisible();
  await locate(link.locator("a.chip[data-node]"));
  await expect(located(4, "ten-forward")).toBeVisible();
  await expect(shownName(page)).toHaveText("ten-forward");
  await setOpen(rowAt(page, 1, "Data"), false);
  await link.click({ button: "right" });
  await entry("Remove link").click();
  await expect(link).toHaveCount(0);

  // From a chip elsewhere: the Dashboard's. No tab is added.
  await sidebarEntry(page, "Dashboard").click();
  await locate(page.locator(`section[aria-label="Sources"] ${entryChip("slack")}`));
  // A source's chip names its group, which lives under Manage › Sources.
  await expect(located(3, "slack")).toBeVisible();
  await expect(tabLabels(page)).toHaveCount(1);
});
