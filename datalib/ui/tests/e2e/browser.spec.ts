import { test, expect, type Page } from "@playwright/test";
import {
  backButton,
  cardOf,
  forwardButton,
  paneOf,
  panes,
  setTreeOpen,
  shownCards,
  shownName,
  tabLabels,
  treeRow,
  viewTab,
} from "./grid-helpers";

// The browser (src/views/BrowserView.vue, rules in views/browser.ts): tabs
// along the top, each a history of steps; the Library tree down the side;
// in a tab, a row of panes, each a card under a header with its crumbs and
// its view tabs. The main window keeps it in the library
// (system/ui-state/browser.json), which this spec writes, so it runs
// against a root of its own (config-mutating.ts).

test.beforeEach(async ({ page }) => {
  for (const state of ["browser", "view-order"]) {
    const cleared = await page.request.put(`/api/ui/state/${state}`, {
      data: "null",
      headers: { "content-type": "application/json" },
    });
    expect(cleared.status()).toBe(204);
  }
});

const tabs = (page: Page) => page.locator(".br-tab");
// A document in the Dashboard's latest activity, by its title, so a click
// lands on the row rather than on the source's chip in it.
const recentDocument = (page: Page) =>
  shownCards(page).locator(".row.recent .recent-title").first();
const BRIDGE = 'nodeView({"node":"datalib:node/';
const results = (page: Page) => paneOf(page, BRIDGE).locator(".sc-result");
const document_ = (page: Page) => paneOf(page, 'documentView("');

async function openBridge(page: Page) {
  await setTreeOpen(treeRow(page, 1, "Data"), true);
  await setTreeOpen(treeRow(page, 2, "slack"), true);
  await setTreeOpen(treeRow(page, 3, "USS Enterprise NCC-1701-D"), true);
  await treeRow(page, 4, "bridge").click();
  await expect(shownName(page)).toHaveText("bridge");
  await expect(results(page).filter({ hasText: "Shields up." })).toHaveCount(1);
}

test("a new window is one tab on the Dashboard, beside the Library tree", async ({ page }) => {
  await page.goto("/");
  await expect(tabLabels(page)).toHaveText(["Data · Dashboard"]);
  await expect(panes(page)).toHaveCount(1);
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
  // Closed, so the rows below Data are in the tree's view.
  await setTreeOpen(treeRow(page, 1, "Data"), false);
  const top = page.locator("vs-tree .monaco-list-row[aria-level='1'] .label");
  await expect(top.first()).toHaveText("Data");
  await expect(top.last()).toHaveText("Manage");
  await expect(page.getByRole("button", { name: "Open Sources" })).toBeVisible();
  await expect(backButton(page)).toBeDisabled();
});

test("a row of the tree opens on its name and shows what is under it on its chevron", async ({
  page,
}) => {
  await page.goto("/");
  const data = treeRow(page, 1, "Data");
  await setTreeOpen(data, false);
  await data.click();
  await data.dblclick();
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
  await expect(data).toHaveAttribute("aria-expanded", "false");
  await setTreeOpen(data, true);
  await expect(treeRow(page, 2, "slack")).toBeVisible();
});

test("the views of a node are tabs in its pane, and the tab is named for both", async ({
  page,
}) => {
  await page.goto("/");
  const pane = panes(page);
  await expect(pane.getByRole("tab")).toHaveText([
    "Dashboard",
    "List",
    "Table",
    "Map",
    "Time series",
  ]);
  await expect(viewTab(pane, "Dashboard")).toHaveAttribute("aria-selected", "true");
  await viewTab(pane, "Table").click();
  await expect(cardOf(page, '"view":"table"')).toHaveCount(1);
  await expect(tabLabels(page)).toHaveText(["Data · Table"]);
  await expect(viewTab(pane, "Table")).toHaveAttribute("aria-selected", "true");
  await backButton(page).click();
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
});

/// The first view tab is what a pick of such a node opens, and a person
/// chooses it by dragging.
test("a view tab dragged to the front is what the next pick opens, across a reload", async ({
  page,
}) => {
  await page.goto("/");
  const pane = panes(page);
  const from = (await viewTab(pane, "Table").boundingBox())!;
  const to = (await viewTab(pane, "Dashboard").boundingBox())!;
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(to.x + 2, to.y + to.height / 2, { steps: 8 });
  await page.mouse.up();
  const order = ["Table", "Dashboard", "List", "Map", "Time series"];
  await expect(pane.getByRole("tab")).toHaveText(order);
  // Dragging a tab picks nothing: the pane still shows the Dashboard.
  await expect(viewTab(pane, "Dashboard")).toHaveAttribute("aria-selected", "true");

  await treeRow(page, 1, "Data").click();
  await expect(viewTab(pane, "Table")).toHaveAttribute("aria-selected", "true");

  // Kept in the library, once the save that follows a change has landed.
  await expect
    .poll(async () => (await page.request.get("/api/ui/state/view-order")).text())
    .toContain("table");
  await page.reload();
  await expect(panes(page).getByRole("tab")).toHaveText(order);
});

test("Manage › Packages is a card of its own", async ({ page }) => {
  await page.goto("/");
  await setTreeOpen(treeRow(page, 1, "Data"), false);
  await setTreeOpen(treeRow(page, 1, "Manage"), true);
  await treeRow(page, 2, "Packages").click();
  await expect(cardOf(page, "packagesView()").locator(".pkd")).toBeVisible();
  await expect(panes(page).getByRole("tab")).toHaveCount(0);
});

/// A latest-activity row was its panel's width plus its own padding, so
/// the panel cut off the date at its end ("in 344 yea").
test("a latest-activity row keeps its whole date", async ({ page }) => {
  await page.goto("/");
  const row = shownCards(page).locator(".row.recent").first();
  await expect(row).toBeVisible();
  const panel = (await shownCards(page)
    .locator('section.panel[aria-label="Latest activity"]')
    .boundingBox())!;
  const date = (await row.locator(":scope > .muted").boundingBox())!;
  expect(date.x + date.width).toBeLessThanOrEqual(panel.x + panel.width + 1);
});

test("an open is a step of the tab, which Back and Forward walk", async ({ page }) => {
  await page.goto("/");
  await recentDocument(page).click();
  await expect(cardOf(page, 'documentView("')).toHaveCount(1);
  await expect(tabs(page)).toHaveCount(1);
  await expect(cardOf(page, "dashboardView()")).toHaveCount(0);

  await backButton(page).click();
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
  await expect(cardOf(page, 'documentView("')).toHaveCount(0);
  await forwardButton(page).click();
  await expect(cardOf(page, 'documentView("')).toHaveCount(1);
});

test("⌘-click opens a tab behind this one, and ⌥-click a pane beside", async ({ page }) => {
  await page.goto("/");
  await recentDocument(page).click({ modifiers: ["ControlOrMeta"] });
  await expect(tabs(page)).toHaveCount(2);
  await expect(tabs(page).first()).toHaveClass(/is-on/);
  await expect(tabLabels(page).nth(1)).not.toHaveText("");
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);

  await recentDocument(page).click({ modifiers: ["Alt"] });
  await expect(panes(page)).toHaveCount(2);
  await expect(paneOf(page, "dashboardView()")).toHaveCount(1);
  await document_(page).getByTitle("Close this pane").click();
  await expect(panes(page)).toHaveCount(1);
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
});

test("a place picked in the tree lists its contents, and a pick takes the list's place", async ({
  page,
}) => {
  await page.goto("/");
  await openBridge(page);
  await expect(panes(page).locator(".ph-crumbs")).toContainText("slack");

  // The app adds no pane by itself: a result picked takes the list's place,
  // and Back brings the list back.
  await results(page).filter({ hasText: "Shields up." }).click();
  await expect(document_(page)).toHaveCount(1);
  await expect(panes(page)).toHaveCount(1);
  await backButton(page).click();
  await expect(results(page).filter({ hasText: "Shields up." })).toHaveCount(1);

  // A place picked in the tree replaces the one picked before it there.
  await treeRow(page, 4, "engineering").click();
  await expect(shownName(page)).toHaveText("engineering");
  await backButton(page).click();
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
});

// A chat can be titled by a whole message. The places before it were
// squeezed to nothing, their icons drawn over the title.
test("a very long title ends in an ellipsis and leaves the places before it whole", async ({
  page,
}) => {
  const long = "Tea, Earl Grey, hot, and whatever else the replicator has. ".repeat(12);
  await page.route("**/library/nodes", async (route) => {
    const response = await route.fetch();
    const body = await response.json();
    for (const node of Object.values<{ doc?: string; label: string; people?: unknown[] }>(
      body.nodes,
    )) {
      if (node.doc) Object.assign(node, { label: long, people: [] });
    }
    await route.fulfill({ response, json: body });
  });
  await page.goto("/");
  await recentDocument(page).click();
  await expect(document_(page)).toHaveCount(1);
  await expect(shownName(page)).toContainText(long.trim());

  const crumbs = panes(page).locator(".ph-crumb");
  await expect(crumbs.locator(".handle-chip").first()).toBeVisible();
  const measured = await crumbs.evaluateAll((els) =>
    els.map((el) => ({
      box: el.getBoundingClientRect().right,
      drawn: Math.max(...[...el.querySelectorAll("*")].map((c) => c.getBoundingClientRect().right)),
      cut: [...el.querySelectorAll(".chip-text, button, .is-here")].some(
        (c) => c.scrollWidth > c.clientWidth,
      ),
    })),
  );
  expect(measured.length).toBeGreaterThan(1);
  expect(measured.at(-1)!.cut).toBe(true);
  for (const place of measured.slice(0, -1)) {
    expect(place.cut).toBe(false);
    expect(place.drawn).toBeLessThanOrEqual(place.box + 1);
  }
});

test("a result opened beside a list is where the list's next picks go", async ({ page }) => {
  await page.goto("/");
  await openBridge(page);
  const shields = results(page).filter({ hasText: "Shields up." });
  await shields.hover();
  await shields.getByRole("button", { name: "Open beside this list" }).click();
  await expect(panes(page)).toHaveCount(2);
  await expect(document_(page)).toHaveCount(1);
  await expect(shields).toHaveClass(/is-picked/);
  const link = page.getByRole("button", { name: "What is picked on the left opens on the right" });
  await expect(link).toHaveAttribute("aria-pressed", "true");

  // The next pick replaces the last, so one Back leaves the list alone.
  const status = results(page).filter({ hasText: "Mr. Data, status report." });
  await status.click();
  await expect(status).toHaveClass(/is-picked/);
  await expect(panes(page)).toHaveCount(2);

  // Unlinked, the list opens what is picked in its own pane.
  await link.click();
  await expect(link).toHaveAttribute("aria-pressed", "false");
  await shields.click();
  await expect(paneOf(page, BRIDGE)).toHaveCount(0);
  await expect(document_(page)).toHaveCount(2);
  await backButton(page).click();
  await backButton(page).click();
  await expect(panes(page)).toHaveCount(1);
  await expect(results(page).filter({ hasText: "Shields up." })).toHaveCount(1);
});

test("the tabs are kept in the library across a reload", async ({ page }) => {
  await page.addInitScript(() => localStorage.removeItem("datalib-layout-unsaved"));
  await page.goto("/");
  await recentDocument(page).click({ modifiers: ["ControlOrMeta"] });
  await expect(tabs(page)).toHaveCount(2);
  await expect
    .poll(
      async () => {
        const r = await page.request.get("/api/ui/state/browser");
        const kept = r.ok() ? ((await r.json()) as { tabs?: unknown[] } | null) : null;
        return kept?.tabs?.length ?? -1;
      },
      { timeout: 10_000 },
    )
    .toBe(2);

  await page.reload();
  await expect(tabs(page)).toHaveCount(2);
  await expect(tabs(page).first()).toHaveClass(/is-on/);
});

// A tab switched away from used to have its cards' DOM moved out of the
// page and back, which rebuilt the Sources table's stylesheet under
// SlickGrid: its column rules went stale and every cell of a row piled
// up at one place.
test("a tab switched away from and back keeps its table drawn", async ({ page }) => {
  await page.goto("/data_sources");
  const grid = page.locator(".br-panes .tg-grid");
  const row = grid.locator(".slick-row", { hasText: "slack" }).first();
  await expect(row).toBeVisible({ timeout: 20_000 });
  const lefts = () =>
    row
      .locator(".slick-cell")
      .evaluateAll((cells) => cells.map((c) => Math.round(c.getBoundingClientRect().left)));
  // Every cell at a place of its own; piled up, they share one. (The
  // grid may re-create a row's cells in another order, so not in order.)
  const spread = async () => {
    const xs = await lefts();
    return xs.length > 2 && new Set(xs).size === xs.length;
  };
  await expect.poll(spread).toBe(true);

  await tabs(page).first().click();
  await tabs(page).filter({ hasText: "Sources" }).click();
  await expect.poll(spread).toBe(true);
});

test("Contacts, in a library with no contacts app, says how to add one", async ({ page }) => {
  await page.goto("/contactsView()");
  await expect(shownCards(page).locator(".contacts-absent")).toContainText("has no contacts app");
  await expect(shownCards(page).locator(".contacts-error")).toHaveCount(0);
});
