import { test, expect } from "@playwright/test";
import {
  cardOf,
  expandGroup,
  shownCards,
  shownTabName,
  stubClipboard,
  tabLabels,
  typeInto,
  PINNED,
  SEARCH_TIMEOUT,
} from "./grid-helpers";

// The chrome around the cards: the toolbar's search box opens a search
// card on what was typed, and ⌘K (Ctrl+K) reaches it from anywhere;
// the status bar's "Logs" reveals the log once. Each opens a tab of
// its own. A new window opens on the Dashboard, the first of its
// pinned tabs.

const searchBox = (page: import("@playwright/test").Page) =>
  page.getByRole("searchbox", { name: "Search your data" });

test.describe("toolbar", () => {
  test("a new window opens on the Dashboard", async ({ page }) => {
    await page.goto("/");
    await expect(tabLabels(page)).toHaveText(PINNED);
    await expect(shownTabName(page)).toHaveText("Dashboard");
    await expect(shownCards(page)).toHaveCount(5);
  });

  // Every source the Dashboard names is its chip: the Sources section's
  // rows double-click open that source's sync dashboard.
  test("a source on the Dashboard is its chip", async ({ page }) => {
    await page.goto("/");
    const chip = cardOf(page, "sourcesOverviewView()")
      .locator('.grid-row a.chip[data-entity^="datalib:group/"]')
      .first();
    await expect(chip).toBeVisible({ timeout: 10_000 });
    const group = (await chip.getAttribute("data-entity"))!.slice("datalib:group/".length);
    await chip.dblclick();
    await expect(cardOf(page, `sourceView({"group":"${group}"})`)).toBeVisible({
      timeout: 10_000,
    });
  });

  // A source's card leads with what it holds: its documents, filtered to
  // it with the columns that suit its type, and its sync a tab away.
  test("a source's card shows its documents, and its sync a tab away", async ({ page }) => {
    await page.goto("/");
    // A source whose Browse is on: one with a render step, so its
    // documents reach the search.
    type Row = {
      id: string;
      kind: string;
      type: unknown;
      actions: { id: string; enabled: boolean }[];
    };
    const group = await page.evaluate(async () => {
      const rows = ((await (await fetch("/api/manage/rows")).json()) as { rows: Row[] }).rows;
      return rows.find(
        (r) =>
          r.kind === "group" && r.type && r.actions.some((a) => a.id === "browse" && a.enabled),
      )?.id;
    });
    expect(group, "a source the fixture lets browse").toBeTruthy();
    const chip = cardOf(page, "sourcesOverviewView()").locator(
      `.grid-row a.chip[data-entity="datalib:group/${group}"]`,
    );
    await expect(chip).toBeVisible({ timeout: 10_000 });
    await chip.dblclick();
    const card = cardOf(page, `sourceView({"group":"${group}"})`);
    await expect(card.getByRole("tab", { name: "Documents" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    // A source's documents keep a box of their own, a filter on one list.
    await expect(card.getByTestId("grid-search-input")).toHaveAttribute(
      "data-query",
      new RegExp(`source:${group}`),
    );
    await card.getByRole("tab", { name: "Sync" }).click();
    await expect(card.locator(`.sd-section[data-step^="${group}/"]`).first()).toBeVisible();
  });

  // A source's chip's menu is its Sources row's: what syncs it, stops
  // it, turns it off and shows its history, beside the chip's own Open
  // and copies; an entry runs as the row's does.
  test("a source chip's menu is its Sources row's", async ({ page }) => {
    await page.goto("/");
    const chip = cardOf(page, "sourcesOverviewView()")
      .locator('.grid-row a.chip[data-entity^="datalib:group/"]')
      .first();
    await expect(chip).toBeVisible({ timeout: 10_000 });
    const group = (await chip.getAttribute("data-entity"))!.slice("datalib:group/".length);
    // The menu is the row's once the chip's answer has landed, which its
    // label then ends with: "Work Slack, Slack source, Succeeded". Opened
    // before, it has the chip's own entries alone.
    await expect(chip).toHaveAttribute("aria-label", / source, [^,]+$/);
    await chip.click({ button: "right" });
    const menu = page.locator(".chip-menu");
    await expect(menu.getByRole("menuitem")).toContainText([
      "Open this source",
      "Sync now",
      /^Turn (off|on)$/,
      "Show commit history",
      "Reset…",
      `Copy ${group}`,
    ]);
    await menu.getByRole("menuitem", { name: "Show commit history" }).click();
    await expect(cardOf(page, `historyView({"trees":["${group}"]`)).toBeVisible({
      timeout: 10_000,
    });
  });

  // A source's sync dashboard is one tab, however it is opened again: from
  // the Dashboard a second time, or from a step's chip in the Sources
  // table (under Manage), which shows that step's section of the tab already open.
  test("a source's sync dashboard opens once, and a step's chip goes to its section", async ({
    page,
  }) => {
    await page.goto("/");
    const chip = cardOf(page, "sourcesOverviewView()")
      .locator('.grid-row a.chip[data-entity^="datalib:group/"]')
      .first();
    await expect(chip).toBeVisible({ timeout: 10_000 });
    const group = (await chip.getAttribute("data-entity"))!.slice("datalib:group/".length);
    const dash = cardOf(page, `sourceView({"group":"${group}"})`);

    await chip.dblclick();
    await expect(dash).toBeVisible({ timeout: 10_000 });
    const tabs = await tabLabels(page).count();

    await tabLabels(page)
      .filter({ hasText: /^Dashboard$/ })
      .click();
    await chip.dblclick();
    await expect(dash).toBeVisible();
    await expect(tabLabels(page)).toHaveCount(tabs);

    // Manage, pinned, shows the Sources table.
    await tabLabels(page)
      .filter({ hasText: /^Manage$/ })
      .click();
    await expandGroup(page, group);
    const stepChip = page
      .locator(`.tg-grid .slick-row[data-key^="${group}/"] [col-id="name"] a.chip`)
      .last();
    await expect(stepChip).toBeVisible();
    const step = (await stepChip.getAttribute("data-entity"))!.slice("datalib:step/".length);
    await stepChip.dblclick();
    await expect(dash).toBeVisible();
    await expect(tabLabels(page)).toHaveCount(tabs);
    // The dashboard draws a step's section only once its rows load, which
    // on a busy runner takes longer than the default five seconds.
    await expect(dash.locator(`.sd-section[data-step="${step}"]`)).toBeInViewport({
      timeout: 15_000,
    });
  });

  test("a search opens a tab from elsewhere, and changes the one it is on", async ({ page }) => {
    await page.goto("/");
    await expect(tabLabels(page)).toHaveText(PINNED);

    // Off the search cards there is nothing to change, so it opens a tab.
    await typeInto(searchBox(page), "warp");
    await searchBox(page).press("Enter");
    const warp = cardOf(page, 'searchView({"q":"warp"})');
    await expect(warp.locator(".grid-wrap")).toHaveAttribute("data-shown-query", "warp", {
      timeout: SEARCH_TIMEOUT,
    });
    await expect(shownTabName(page)).toHaveText("Search: warp");
    await expect(tabLabels(page)).toHaveCount(PINNED.length + 1);
    await expect(searchBox(page)).toHaveAttribute("data-query", "warp");

    // On one, what is typed waits for Enter, and then changes that tab.
    await typeInto(searchBox(page), "warp core");
    await expect(warp.locator(".grid-wrap")).toHaveAttribute("data-shown-query", "warp", {
      timeout: SEARCH_TIMEOUT,
    });
    // The first closes any suggestions; the next puts back what is shown.
    await searchBox(page).press("Escape");
    await searchBox(page).press("Escape");
    await expect(searchBox(page)).toHaveAttribute("data-query", "warp");

    await typeInto(searchBox(page), "warp core");
    await searchBox(page).press("Enter");
    await expect(warp.locator(".grid-wrap")).toHaveAttribute("data-shown-query", "warp core", {
      timeout: SEARCH_TIMEOUT,
    });
    await expect(tabLabels(page), "changing a search adds no tab").toHaveCount(PINNED.length + 1);

    // ⌘Enter keeps it and opens another.
    await typeInto(searchBox(page), "tea");
    await searchBox(page).press("ControlOrMeta+Enter");
    const tea = cardOf(page, 'searchView({"q":"tea"})');
    await expect(tea).toBeVisible();
    await expect(shownTabName(page)).toHaveText("Search: tea");
    await expect(tabLabels(page)).toHaveCount(PINNED.length + 2);

    // The box is the box of the tab on screen, and empty on any other.
    await tabLabels(page).first().click();
    await expect(searchBox(page)).toHaveAttribute("data-query", "");
    await tabLabels(page).nth(PINNED.length).click();
    await expect(searchBox(page)).toHaveAttribute("data-query", "warp core");
    // A search from elsewhere left the pinned Search tab as it was.
    await tabLabels(page).nth(1).click();
    await expect(searchBox(page)).toHaveAttribute("data-query", "is:document");
  });

  test("Enter with nothing typed, off the search cards, shows the Search card", async ({
    page,
  }) => {
    await page.goto("/");
    await searchBox(page).click();
    await searchBox(page).press("Enter");
    await expect(cardOf(page, "searchView()")).toBeVisible();
    await expect(tabLabels(page)).toHaveText(PINNED);
  });

  /// The toolbar works before the card view has loaded. Enter then used to put
  /// the card in the address, and the layout, once loaded, opened it as a tab
  /// beside the pinned Search tab. The card view's code is held back here, so
  /// the Enter always lands in that gap.
  test("Enter before the cards have loaded shows the pinned Search tab", async ({ page }) => {
    let release = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    let asked = false;
    await page.route("**/assets/CardsView-*.js", async (route) => {
      asked = true;
      await held;
      await route.continue();
    });
    await page.goto("/");
    await searchBox(page).click();
    await expect(tabLabels(page)).toHaveCount(0);
    await searchBox(page).press("Enter");
    release();

    await expect(cardOf(page, "searchView()")).toBeVisible();
    await expect(tabLabels(page)).toHaveText(PINNED);
    expect(asked, "the card view's code was held back").toBe(true);
  });

  test("the panel says what Enter does here", async ({ page }) => {
    await page.goto("/");
    await page.getByTestId("search-advanced").click();
    const hint = page.getByTestId("search-new-tab-hint");
    await expect(hint).toHaveText("Enter opens the search in a new tab.");
    await tabLabels(page).nth(1).click();
    await page.getByTestId("search-advanced").click();
    await expect(hint).toContainText("Enter searches in this tab.");
    await expect(hint).toContainText(/(⌘|Ctrl\+)Enter opens a new one/);
  });

  test("Ctrl+K puts the caret in the search box", async ({ page }) => {
    await page.goto("/");
    await expect(searchBox(page)).not.toBeFocused();
    await page.keyboard.press("Control+k");
    await expect(searchBox(page)).toBeFocused();
  });

  test("the status bar's Logs opens the log over every run, once", async ({ page }) => {
    await page.goto("/");
    await page.getByRole("button", { name: "Logs" }).click();
    const col = shownCards(page).filter({ has: page.locator(".rl-panel") });
    await expect(col).toBeVisible({ timeout: 10_000 });
    await expect(shownTabName(page)).toHaveText("Log · everything");
    await expect(cardOf(page, "logView()")).toHaveCount(1);

    await page.getByRole("button", { name: "Logs" }).click();
    await expect(tabLabels(page)).toHaveCount(PINNED.length + 1);
    await expect(cardOf(page, "logView()")).toHaveCount(1);
  });

  test("the status bar's density resizes the chrome, and is kept", async ({ page }) => {
    await page.goto("/");
    const toolbar = page.locator(".datalib-toolbar");
    const group = page.getByRole("group", { name: "density" });
    const slider = group.getByRole("slider", { name: "Density" });
    await expect(slider).toHaveValue("0");
    await expect(group.getByRole("button", { name: "More compact" })).toBeDisabled();
    const before = (await toolbar.boundingBox())!.height;

    for (let i = 0; i < 4; i++) await group.getByRole("button", { name: "More spacious" }).click();
    await expect(slider).toHaveValue("0.5");
    expect((await toolbar.boundingBox())!.height).toBeGreaterThan(before);

    // The slider sets a step directly, and the step is kept.
    await slider.fill("0.75");
    await expect(slider).toHaveValue("0.75");
    await page.reload();
    await expect(slider).toHaveValue("0.75");
  });

  test("the status bar copies the data root's path in a browser", async ({ page }) => {
    await page.goto("/");
    const path = page.getByTestId("root-storage").locator(".root-bar-path");
    await expect(path).not.toHaveText("", { timeout: 10_000 });
    const copied = await stubClipboard(page);
    await page.getByRole("button", { name: "Copy path" }).click();
    await expect(page.locator(".datalib-toast", { hasText: "path copied" })).toBeVisible();
    expect(await copied()).toBe(await path.textContent());
  });

  // The window's minimum width in the desktop shell (MIN_WINDOW_WIDTH)
  // assumes the search box shrinks first and to no less than 180px, and
  // that the library name then ellipsizes rather than sliding under it.
  test("the search box sits at the right end and shrinks with the window", async ({ page }) => {
    await page.goto("/");
    const box = page.locator(".command-box");
    const lib = page.locator(".crumb-lib");
    const name = page.locator(".crumb-name");
    await expect(box).toBeVisible();
    const wide = (await box.boundingBox())!;
    expect(wide.width).toBe(440);
    expect(1280 - (wide.x + wide.width)).toBeLessThan(16);
    // Whether the name is cut short: its text's width against its box's,
    // both fractional. Not `scrollWidth > clientWidth`: those round
    // differently, and a name that happens to measure n.5px reads as
    // clipped when nothing is.
    const truncated = () =>
      name.evaluate((el) => {
        const text = document.createRange();
        text.selectNodeContents(el);
        return text.getBoundingClientRect().width > el.getBoundingClientRect().width + 0.5;
      });

    // Density 0, then 0.5 (four steps more spacious).
    for (const larger of [0, 4]) {
      await page.setViewportSize({ width: 1280, height: 800 });
      for (let i = 0; i < larger; i++)
        await page.getByRole("button", { name: "More spacious" }).click();
      // Once the free space beside the search box is gone, the box gives
      // way first: at `mid` it has given up 80px and the name keeps its
      // room; at `narrow` it is at its 180px floor and the name has given
      // up 40px. Both are measured, not fixed, because the free space is
      // whatever the toolbar's text leaves in this browser's fonts.
      const atFull = (await box.boundingBox())!;
      const libAtFull = (await lib.boundingBox())!;
      const free = atFull.x - (libAtFull.x + libAtFull.width);
      const mid = Math.floor(1280 - free - 80);
      const narrow = Math.floor(1280 - free - (440 - 180) - 40);
      for (const width of [mid, narrow]) {
        await page.setViewportSize({ width, height: 800 });
        const b = (await box.boundingBox())!;
        const l = (await lib.boundingBox())!;
        expect(b.width).toBeLessThan(440);
        expect(b.width).toBeGreaterThanOrEqual(180);
        expect(b.x + b.width).toBeLessThanOrEqual(width);
        expect(b.x).toBeGreaterThanOrEqual(l.x + l.width);
        await expect.poll(truncated).toBe(width === narrow);
      }
    }
  });

  test("the syncing pill counts the sources and lists them with a Stop", async ({ page }) => {
    // Two sources made to look mid-sync: an open request each, named on
    // the rows the Sources table is served.
    const stopped: string[] = [];
    await page.route("**/api/requests", (route) =>
      route.fulfill({
        json: ["r1", "r2"].map((id) => ({
          id,
          roots: [],
          by: "ui",
          state: "open",
          stop_requested_by: null,
          failed_step: null,
        })),
      }),
    );
    await page.route("**/api/requests/*/stop", (route) => {
      stopped.push(new URL(route.request().url()).pathname);
      return route.fulfill({ json: {} });
    });
    let names: string[] = [];
    await page.route("**/api/manage/rows*", async (route) => {
      const body = await (await route.fetch()).json();
      const sources = body.rows.filter(
        (r: { kind: string; type: unknown }) => r.kind === "group" && r.type,
      );
      sources[0].stop_request_ids = ["r1"];
      sources[0].eta = { value: 180, unit: "seconds" };
      sources[1].stop_request_ids = ["r2"];
      names = [sources[0].name.label, sources[1].name.label];
      return route.fulfill({ json: body });
    });
    await page.goto("/");
    const pill = page.locator(".sync-indicator");
    await expect(pill).toHaveText("Syncing 2 sources");
    await expect(page.locator(".sync-menu")).toHaveCount(0);

    await pill.click();
    const rows = page.locator(".sync-menu .sync-row");
    await expect(rows).toHaveCount(2);
    await expect(rows.nth(0)).toContainText(names[0]);
    await expect(rows.nth(0)).toContainText("3 min left");
    await expect(rows.nth(1)).toContainText(names[1]);
    await rows.nth(1).getByRole("menuitem", { name: "Stop" }).click();
    await expect.poll(() => stopped).toEqual(["/api/requests/r2/stop"]);

    await page.getByRole("menuitem", { name: "Open Sources" }).click();
    await expect(page.locator(".sync-menu")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Sync everything" })).toBeVisible();
    // The Sources card is still asking for its rows through the route.
    await page.unrouteAll({ behavior: "ignoreErrors" });
  });

  test("the syncing pill is absent when nothing runs", async ({ page }) => {
    await page.goto("/");
    await expect(page.locator(".datalib-toolbar")).toBeVisible();
    await expect(page.locator(".sync-indicator")).toHaveCount(0);
  });
});
