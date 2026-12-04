import { test, expect, type Page } from "@playwright/test";
import { stubStream } from "./grid-helpers";

// The Library card on the TNG root (cards/LibraryCard.ce.vue): Datalib's
// areas and Home as a tree, each source's places under Data and its
// steps under Manage › Sources, a level at a time, each drawn as its chip,
// and the node picked there shown beside it: a place as a node card (the
// search list held to it, with its preview), a source as its card, a
// Manage entry as its table or file. Home takes the
// folders and links a person makes. What is open survives a reload.

const treeRow = (page: Page, text: string) =>
  page.locator("vs-tree .monaco-list-row", { hasText: text }).first();
// The Library card's own pane, not a node card opened from it.
const pane = (page: Page) => page.locator("[data-testid=library-node]");
const nodeRows = (page: Page) => pane(page).locator(".sc-result");
const previewTitle = (page: Page) => pane(page).locator(".sc-preview-body .doc-bar-title");
const chipMenu = (page: Page) => page.locator(".chip-menu");
/// A row by its level and its whole name, for a name two levels share.
const rowAt = (page: Page, level: number, name: string) =>
  page.locator(`vs-tree .monaco-list-row[aria-level="${level}"][aria-label="${name}"]`);

// The whole Library is one card per window, so a link to it shows the
// pinned one, as it was left. Each test starts from a layout of its own.
test.beforeEach(async ({ page }) => {
  const cleared = await page.request.put("/api/ui/state/layout", {
    data: "null",
    headers: { "content-type": "application/json" },
  });
  expect(cleared.status()).toBe(204);
});

type Level = { children: { name: string; source?: string }[] };

/// The name of a source's data node, as the tree route answers it under
/// Data, the top's first area.
async function sourceDataName(page: Page, source: string): Promise<string> {
  const level = async (node: string | null): Promise<Level> => {
    const query = node === null ? "" : `?node=${encodeURIComponent(node)}`;
    const resp = await page.request.get(
      `/applet/unified_grid_and_search_index/library/children${query}`,
    );
    expect(resp.status()).toBe(200);
    return (await resp.json()) as Level;
  };
  const data = (await level(null)).children[0].name;
  const found = (await level(data)).children.find((c) => c.source === source);
  if (!found) throw new Error(`no data node under Data names the source ${source}`);
  return found.name;
}

async function openLibrary(page: Page) {
  await page.goto("/" + encodeURIComponent("libraryTreeView()"));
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
  await page.goto("/" + encodeURIComponent("libraryTreeView()"));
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

test("a channel opened in the tree is listed beside it, a thread read in place", async ({
  page,
}) => {
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "Slack Workspace").click();
  await expect(treeRow(page, "bridge")).toBeVisible();
  // A thread is no place: the channel has nothing below it in the tree.
  await expect(treeRow(page, "Slack Thread")).toHaveCount(0);
  // The DMs are under one place beside the channels, not among them.
  await expect(treeRow(page, "Lt. Cmdr. Data")).toHaveCount(0);
  await treeRow(page, "Slack DMs").click();
  await expect(treeRow(page, "Lt. Cmdr. Data")).toBeVisible();

  await treeRow(page, "bridge").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("bridge");
  // A channel's threads are each named for their first line, not for
  // the channel.
  await expect(nodeRows(page).filter({ hasText: "Shields up." })).toHaveCount(1);
  await expect(nodeRows(page).filter({ hasText: /^bridge/ })).toHaveCount(0);

  // The newest is read beside the list at once, and another when picked.
  await expect(nodeRows(page).first()).toHaveClass(/is-picked/);
  const report = nodeRows(page).filter({ hasText: "Mr. Data, status report." });
  await report.click();
  await expect(report).toHaveClass(/is-picked/);
  await expect(previewTitle(page)).toContainText("Mr. Data, status report.");

  // The keyboard stays in the tree: the pane's box does not take it.
  await treeRow(page, "engineering").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("engineering");
  await expect(nodeRows(page).first()).toBeVisible();
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("Enter");
  await expect(page.locator(".lib-pane-title")).not.toHaveText("engineering");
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
  await expect(treeRow(page, "Slack Workspace")).toHaveCount(0);

  empty = false;
  commit();
  await expect(treeRow(page, "Slack Workspace")).toBeVisible({ timeout: 10_000 });

  // Each later frame reads the open levels again, and what is open stays
  // open.
  await treeRow(page, "Slack Workspace").click();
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

test("what is typed in a place's box searches within it", async ({ page }) => {
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "Slack Workspace").click();
  // The channels are in the workspace; their threads are in them.
  await expect(pane(page)).toContainText("Nothing is directly in here");
  await treeRow(page, "bridge").click();
  await expect(nodeRows(page).filter({ hasText: "Shields up." })).toHaveCount(1);
  const all = await nodeRows(page).count();
  const box = pane(page).getByTestId("grid-search-input");
  // The place is the card's, so it is not among the words to edit.
  await expect(box).toHaveText("is:document");
  await box.click();
  await page.keyboard.press("End");
  await page.keyboard.type(' "shields up"');
  await expect(nodeRows(page)).toHaveCount(1);
  expect(all).toBeGreaterThan(1);
  await expect(nodeRows(page)).toContainText("Shields up.");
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
  await treeRow(page, "Email Account").click();
  await expect(treeRow(page, "Inbox")).toBeVisible();
  await treeRow(page, "Inbox").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("Inbox");
  await expect(nodeRows(page).filter({ hasText: "Mission Briefing" })).toHaveCount(1);
});

test("a Notion page is a place in the tree, and shows its own text beside it", async ({ page }) => {
  await openLibrary(page);
  await treeRow(page, "notion").click();
  await treeRow(page, "Bridge Operations Handbook").click();
  // A page under a page is a place as Notion's sidebar has it.
  await expect(treeRow(page, "Shift Roster")).toBeVisible();
  await treeRow(page, "Shift Roster").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("Shift Roster");
  // It holds nothing below it, so its own text is all the pane shows.
  await expect(previewTitle(page)).toContainText("Shift Roster");
  await expect(pane(page).getByRole("list", { name: "Results" })).toBeHidden();

  // A page with a page in it: both are listed, its own text read first.
  await treeRow(page, "Bridge Operations Handbook").click();
  await expect(nodeRows(page).filter({ hasText: "Shift Roster" })).not.toHaveCount(0);
  await expect(previewTitle(page)).toContainText("Bridge Operations Handbook");
});

test("what was open in the tree and beside it comes back after a reload", async ({ page }) => {
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "Slack Workspace").click();
  await treeRow(page, "engineering").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("engineering");
  // The card saves its state a frame after the change, and the layout
  // keeps it (in this window's session storage, as the suite runs it).
  await expect
    .poll(() =>
      page.evaluate(() => Object.values(sessionStorage).some((v) => v.includes("engineering"))),
    )
    .toBe(true);

  await page.reload();
  await expect(treeRow(page, "engineering")).toBeVisible();
  await expect(page.locator(".lib-pane-title")).toHaveText("engineering");
  await expect(nodeRows(page).first()).toBeVisible();
});

test("a source is its chip, with its Sources row's menu", async ({ page }) => {
  await openLibrary(page);
  const slack = treeRow(page, "slack").locator("a.chip[data-entity='datalib:group/slack']");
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
  const slack = treeRow(page, "slack").locator("a.chip[data-entity='datalib:group/slack']");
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

  await page.goto("/" + encodeURIComponent("libraryTreeView()"));
  await expect(slack).toBeVisible();
  await pick("Edit settings…");
  await expect(page.getByRole("heading", { name: "Edit slack" })).toBeVisible();
});

test("a place's chip opens its own card", async ({ page }) => {
  await openLibrary(page);
  await treeRow(page, "slack").click();
  await treeRow(page, "Slack Workspace").click();
  const engineering = treeRow(page, "engineering").locator("a.chip[data-node]");
  await engineering.click({ button: "right" });
  await expect(chipMenu(page).locator(".chip-menu-item")).toContainText([
    "Open “engineering”",
    "Copy ID",
  ]);
  await page.keyboard.press("Escape");
  await engineering.dblclick();
  await expect(page.locator('.ct-card[data-card-source^="nodeView("]')).toHaveCount(1);
  // A card opened from the pinned Library is a tab of its own.
  await expect(page.locator(".ct-tab.is-selected .ct-tab-label")).toHaveText("engineering");
});

/// The top is Datalib's areas and Home, Data open the first time; a
/// source's data holds its places alone, and its group under Manage ›
/// Sources its steps; Manage holds the Sources table and config.toml, each
/// shown beside the tree when picked (docs/dev/plans/library_tree.md §2).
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
  await expect(top).toHaveText(["Data", "Applets", "Home", "Manage"]);
  await data.click();
  await expect(data).toHaveAttribute("aria-expanded", "true");

  // A source's data opens on its places alone, and shows its card on its
  // documents.
  await treeRow(page, "slack").click();
  await expect(treeRow(page, "Slack Workspace")).toBeVisible();
  await expect(page.locator("vs-tree a.chip[data-entity^='datalib:step/']")).toHaveCount(0);
  await expect(pane(page).getByRole("tab", { name: "Documents", selected: true })).toBeVisible();

  // A click on an open node closes it, which brings Manage into view.
  await rowAt(page, 1, "Data").click();
  await rowAt(page, 1, "Manage").click();
  await rowAt(page, 2, "Sources").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("Sources");
  await expect(pane(page).getByRole("button", { name: "Add source" })).toBeVisible();

  // Manage › Sources holds each source's group, which shows its card on
  // the Sync tab and opens on its steps, each its chip named as the
  // Sources table names it.
  await rowAt(page, 3, "slack").click();
  await expect(pane(page).getByRole("tab", { name: "Sync", selected: true })).toBeVisible();
  const step = page
    .locator('vs-tree .monaco-list-row[aria-level="4"]')
    .locator("a.chip[data-entity='datalib:step/slack/render_markdown']");
  await expect(step).toBeVisible();
  await step.click();
  await expect(pane(page).getByRole("tab", { name: "Sync", selected: true })).toBeVisible();

  await rowAt(page, 2, "Sources").click();
  await rowAt(page, 2, "config.toml").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("config.toml");
  await expect(pane(page).getByRole("button", { name: "Save", exact: true })).toBeVisible();

  // An area holds what is under it, and shows nothing of its own.
  await rowAt(page, 1, "Applets").click();
  await expect(page.locator(".lib-pane-title")).toHaveText("Applets");
  await expect(page.locator(".lib-pane")).toContainText("What it holds is under it in the tree.");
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
  await page.locator(".lib-ask input").fill(name);
  await page.keyboard.press("Enter");
  const folder = rowAt(page, 2, name);
  await expect(folder, "the folder it was made in opens").toBeVisible();

  await rowAt(page, 1, "Data").click();
  await rowAt(page, 2, "slack").click({ button: "right" });
  await menuEntry("Add a link to Home").click();
  await rowAt(page, 1, "Data").click();
  const link = rowAt(page, 2, "slack");
  await expect(link.locator("a.chip[data-entity='datalib:group/slack']")).toBeVisible();
  await expect(link.locator(".lib-link")).toBeVisible();

  await link.dragTo(folder);
  // The folder a drop lands in opens.
  await expect(rowAt(page, 2, "slack")).toHaveCount(0);
  const moved = rowAt(page, 3, "slack");
  await expect(moved.locator("a.chip[data-entity='datalib:group/slack']")).toBeVisible();
  await moved.click();
  await expect(rowAt(page, 4, "USS Enterprise NCC-1701-D")).toBeVisible();
  await expect(pane(page).getByRole("tab", { name: "Documents" })).toBeVisible();

  await page.reload();
  await expect(rowAt(page, 3, "slack")).toBeVisible();

  await folder.click({ button: "right" });
  await menuEntry("Rename…").click();
  await page.locator(".lib-ask input").fill(`${name} (renamed)`);
  await page.keyboard.press("Enter");
  const renamed = rowAt(page, 2, `${name} (renamed)`);
  await expect(renamed).toBeVisible();
  await renamed.click({ button: "right" });
  await menuEntry("Remove folder").click();
  await expect(renamed).toHaveCount(0);
  await rowAt(page, 1, "Data").click();
  await expect(rowAt(page, 2, "slack")).toBeVisible();
});

/// Any node with a name is pinned from its menu: a pinned tab of the tree
/// under it, called what it is called, which shows its own card first and
/// comes back after a reload (docs/dev/plans/library_tree.md §4).
test("a node pinned from the tree is a tab of the tree under it", async ({ page }) => {
  await openLibrary(page);
  await rowAt(page, 2, "slack").click({ button: "right" });
  await chipMenu(page).locator(".chip-menu-item", { hasText: "Pin to sidebar" }).click();
  const tab = page.locator(".ct-tabs-pinned .ct-tab", { hasText: "slack" });
  await expect(tab).toHaveClass(/is-selected/);
  // Its top is the source's places, and beside it the source.
  await expect(rowAt(page, 1, "USS Enterprise NCC-1701-D")).toBeVisible();
  await expect(rowAt(page, 1, "Data")).toHaveCount(0);
  await expect(pane(page).getByRole("tab", { name: "Documents" })).toBeVisible();

  await page.reload();
  await expect(rowAt(page, 1, "USS Enterprise NCC-1701-D")).toBeVisible();
  await tab.getByTitle("unpin").click();
  await expect(page.locator(".ct-tabs-pinned .ct-tab", { hasText: "slack" })).toHaveCount(0);
});

/// "Show in canonical location" shows a thing where it lives: from a link
/// under Home, the place it names, opened down to and selected; from a
/// chip anywhere else, the one whole Library, which the tab already open
/// shows (docs/dev/plans/library_tree.md §3, "Reveal original").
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
  await expect(page.locator(".lib-pane-title")).toHaveText("ten-forward");
  await setOpen(rowAt(page, 1, "Data"), false);
  await link.click({ button: "right" });
  await entry("Remove link").click();
  await expect(link).toHaveCount(0);

  // From a chip elsewhere: the Dashboard's (the layout reopens on the tab
  // last shown, so it is picked).
  await page.goto("/");
  await page.locator(".ct-tab-label", { hasText: /^Dashboard$/ }).click();
  // The one whole Library shows it: no tab is added.
  const libraryLabels = page.locator(".ct-tab-label", { hasText: /^Library$/ });
  const before = await libraryLabels.count();
  expect(before, "the Library is pinned").toBeGreaterThan(0);
  await locate(
    page.locator('section[aria-label="Sources"] a.chip[data-entity="datalib:group/slack"]'),
  );
  await expect(page.locator(".ct-tab.is-selected .ct-tab-label")).toHaveText("Library");
  // A source's chip names its group, which lives under Manage › Sources.
  await expect(located(3, "slack")).toBeVisible();
  await expect(libraryLabels).toHaveCount(before);
});

/// The whole Library is one card per window: picking it from the gallery,
/// or following a link to it, shows the one already open rather than a
/// second.
test("opening the Library again shows the one already open", async ({ page }) => {
  await page.goto("/");
  const libraryTabs = page.locator(".ct-tab-label", { hasText: /^Library$/ });
  await expect(libraryTabs).toHaveCount(1);
  await page.locator(".ct-new").click();
  await page.locator(".gv-row", { hasText: "Your library as a tree" }).click();
  await expect(page.locator(".ct-tab.is-selected .ct-tab-label")).toHaveText("Library");
  await expect(libraryTabs).toHaveCount(1);
  await expect(page.locator('.ct-card[data-card-source="galleryView()"]')).toHaveCount(0);

  await page.goto("/" + encodeURIComponent("libraryTreeView()"));
  await expect(page.locator(".ct-tab.is-selected .ct-tab-label")).toHaveText("Library");
  await expect(libraryTabs).toHaveCount(1);
});
