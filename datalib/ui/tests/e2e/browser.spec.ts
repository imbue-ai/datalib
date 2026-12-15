import { test, expect, type Page } from "@playwright/test";
import {
  backButton,
  besidePane,
  cardOf,
  SIDEBAR_ENTRIES,
  sidebarEntry,
  forwardButton,
  listColumn,
  shownCards,
  shownName,
  tabLabels,
  viewPane,
} from "./grid-helpers";

// The browser (src/views/BrowserView.vue, rules in views/browser.ts): tabs
// along the top, each a history of steps; a few fixed entries and the
// Library tree down the side; in a tab, the list column beside the view, and a pane
// beside the view for a card opened with ⌥. The main window keeps it in the
// library (system/ui-state/browser.json), which this spec writes, so it runs
// against a root of its own (config-mutating.ts).

test.beforeEach(async ({ page }) => {
  const cleared = await page.request.put("/api/ui/state/browser", {
    data: "null",
    headers: { "content-type": "application/json" },
  });
  expect(cleared.status()).toBe(204);
});

const tabs = (page: Page) => page.locator(".br-tab");
// A document in the Dashboard's latest activity, by its title, so a click
// lands on the row rather than on the source's chip in it.
const recentDocument = (page: Page) =>
  shownCards(page).locator(".row.recent .recent-title").first();
const treeRow = (page: Page, text: string) =>
  page.locator("vs-tree .monaco-list-row", { hasText: text }).first();
const results = (page: Page) => listColumn(page).locator(".sc-result");

async function openBridge(page: Page) {
  await treeRow(page, "slack").click();
  await treeRow(page, "USS Enterprise NCC-1701-D").click();
  await treeRow(page, "bridge").click();
  // slack's own list is a place's too, and holds the same result: wait for
  // bridge by name.
  await expect(page.locator(".br-crumbs .is-here")).toHaveText("bridge");
  await expect(listColumn(page).locator('[data-card-source^="nodeView("]')).toHaveCount(1);
  await expect(results(page).filter({ hasText: "Shields up." })).toHaveCount(1);
}

test("a new window is one tab on the Dashboard, beside the sidebar's entries and the Library", async ({
  page,
}) => {
  await page.goto("/");
  await expect(tabLabels(page)).toHaveText(["Dashboard"]);
  await expect(shownCards(page)).toHaveCount(1);
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
  await expect(page.locator("button.br-entry")).toHaveText(SIDEBAR_ENTRIES);
  await expect(treeRow(page, "slack")).toBeVisible();
  await expect(page.getByRole("button", { name: "Open Sources" })).toBeVisible();
  await expect(backButton(page)).toBeDisabled();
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

test("⌘-click opens a tab behind this one, and ⌥-click the pane beside the view", async ({
  page,
}) => {
  await page.goto("/");
  await recentDocument(page).click({ modifiers: ["ControlOrMeta"] });
  await expect(tabs(page)).toHaveCount(2);
  await expect(tabs(page).first()).toHaveClass(/is-on/);
  await expect(tabLabels(page).nth(1)).not.toHaveText("");
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);

  await recentDocument(page).click({ modifiers: ["Alt"] });
  await expect(besidePane(page).locator('[data-card-source^="documentView("]')).toHaveCount(1);
  await expect(viewPane(page).locator('[data-card-source="dashboardView()"]')).toHaveCount(1);
  await besidePane(page).getByTitle("close card").click();
  await expect(besidePane(page)).toHaveCount(0);
});

test("a place picked in the tree lists its contents, and a pick replaces a pick", async ({
  page,
}) => {
  await page.goto("/");
  await openBridge(page);
  await expect(page.locator(".br-crumbs")).toContainText("slack");
  await expect(page.locator(".br-crumbs .is-here")).toHaveText("bridge");

  // A result picked from the list is read beside it; the next pick replaces
  // it, so one Back leaves the list as it was.
  await results(page).filter({ hasText: "Shields up." }).click();
  await expect(viewPane(page).locator('[data-card-source^="documentView("]')).toHaveCount(1);
  await expect(results(page).filter({ hasText: "Shields up." })).toHaveClass(/is-picked/);
  await results(page).filter({ hasText: "Mr. Data, status report." }).click();
  await expect(results(page).filter({ hasText: "Mr. Data, status report." })).toHaveClass(
    /is-picked/,
  );
  await backButton(page).click();
  await expect(viewPane(page)).toHaveCount(0);
  await expect(listColumn(page).locator('[data-card-source^="nodeView("]')).toHaveCount(1);

  // A place picked in the tree replaces the one picked before it there.
  await treeRow(page, "engineering").click();
  await expect(page.locator(".br-crumbs .is-here")).toHaveText("engineering");
  await backButton(page).click();
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
});

/// ☆ links what the tab shows in Home › Favorites, which it makes; the
/// link opens the place, and ★ there takes the link away.
test("☆ links what the tab shows in Home's Favorites, and ★ takes it away", async ({ page }) => {
  const rowAt = (level: number, name: string) =>
    page.locator(`vs-tree .monaco-list-row[aria-level="${level}"][aria-label="${name}"]`);
  await page.goto("/");
  await openBridge(page);
  await page.getByRole("button", { name: "Add to favorites" }).click();
  await expect(page.getByRole("button", { name: "Remove from favorites" })).toBeVisible();

  // Data closed, so Home is in the tree's view.
  await rowAt(1, "Data").click();
  await expect(rowAt(1, "Data")).toHaveAttribute("aria-expanded", "false");
  // Home holds nothing until the tree reads it again after ☆ made the
  // folder; only then does a click open it.
  await expect(rowAt(1, "Home")).toHaveAttribute("aria-expanded", "false");
  await rowAt(1, "Home").click();
  // The tree keeps Favorites open from an earlier test on this library,
  // and a click on an open folder closes it.
  const favorites = rowAt(2, "Favorites");
  await expect(favorites).toHaveAttribute("aria-expanded", /true|false/);
  if ((await favorites.getAttribute("aria-expanded")) === "false") await favorites.click();
  const link = rowAt(3, "bridge");
  await expect(link).toBeVisible();

  await sidebarEntry(page, "Dashboard").click();
  await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
  await link.click();
  await expect(shownName(page)).toHaveText("bridge");
  await page.getByRole("button", { name: "Remove from favorites" }).click();
  await expect(page.getByRole("button", { name: "Add to favorites" })).toBeVisible();
  await expect(link).toHaveCount(0);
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
  const grid = page.locator(".br-page .tg-grid");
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

  await tabs(page).filter({ hasText: "Dashboard" }).click();
  await tabs(page).filter({ hasText: "Sources" }).click();
  await expect.poll(spread).toBe(true);
});

test("Contacts, in a library with no contacts app, says how to add one", async ({ page }) => {
  await page.goto("/");
  await sidebarEntry(page, "Contacts").click();
  await expect(shownCards(page).locator(".contacts-absent")).toContainText("has no contacts app");
  await expect(shownCards(page).locator(".contacts-error")).toHaveCount(0);
});
