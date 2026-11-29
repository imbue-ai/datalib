// The Manage screen's right-click menu: every row action in one place,
// with Lightroom selection semantics, and a rename done in the cell.
// Config-mutating (the rename writes config.toml), so it runs against a
// sandbox root of its own — see `config-mutating.ts`.

import { test, expect, type Page } from "@playwright/test";
import {
  fillConfigEditor,
  savedConfig,
  nameCell,
  MENU_DISABLED,
  SELECTED_ROWS,
  expandGroup,
  groupRow,
  menuEntry,
  pipelineRow,
  MANAGE_WITH_CONFIG,
  expectSyncEverything,
  SAVE_ANSWERED,
} from "./grid-helpers";

/// The menu's entries by their text — separators carry none.
const menuEntries = (page: Page) => page.locator(".slick-context-menu .slick-menu-content");

async function openManager(page: Page) {
  await page.goto(MANAGE_WITH_CONFIG);
  await expectSyncEverything(page);
}

test("a row's menu offers the actions for its kind, grouped, wherever the pointer is", async ({
  page,
}) => {
  await openManager(page);
  const row = groupRow(page, "unified_grid_and_search_index");
  await expect(row).toBeVisible({ timeout: 10_000 });

  await row.locator('[col-id="status"]').click({ button: "right" });
  await expect(menuEntries(page)).toHaveText([
    "Browse every source",
    "Sync now",
    "Turn off",
    "Edit settings…",
    "Rename…",
    "Show step log",
    "Show sync dashboard",
    "Copy path",
    "Copy id",
    "Remove from config, with everything under it",
  ]);
  // Compare and Reset are for a source: the index mirrors nothing to
  // compare, and it rebuilds from the sources rather than being reset.
  // It keeps no commit history either: its grid is plain SQLite.
  await page.keyboard.press("Escape");

  // The Name cell offers the same menu as any other.
  await nameCell(page, "group:unified_grid_and_search_index").click({ button: "right" });
  await expect(menuEntries(page)).toHaveCount(10);
  await page.keyboard.press("Escape");
});

/// The dashboard is the row laid out vertically: the group's section
/// first, one per step under it. Each step's actions are its chip's menu,
/// the row's; the row of buttons each section once had is gone.
test("Show sync dashboard opens the group step by step, each step's chip with its row's menu", async ({
  page,
}) => {
  await openManager(page);
  const row = groupRow(page, "unified_grid_and_search_index");
  await expect(row).toBeVisible({ timeout: 10_000 });
  await row.locator('[col-id="status"]').click({ button: "right" });
  await menuEntry(page, "Show sync dashboard").click();

  const section = (id: string) => page.locator(`.sd-section[data-step="${id}"]`);
  await expect(section("unified_grid_and_search_index")).toBeVisible();
  const grid = section("unified_grid_and_search_index/unified_grid_and_search_index");
  await expect(grid.getByRole("navigation")).toHaveCount(0);
  const chip = grid.locator(
    'a.chip[data-entity="datalib:step/unified_grid_and_search_index/unified_grid_and_search_index"]',
  );
  const items = page.locator(".chip-menu .chip-menu-item");
  await expect(async () => {
    await page.keyboard.press("Escape");
    await chip.click({ button: "right" });
    await expect(items.filter({ hasText: "Sync now" })).toBeVisible({ timeout: 1000 });
  }).toPass();
  await expect(items.filter({ hasText: "Show step log" })).toBeVisible();
  await page.keyboard.press("Escape");
});

/// The same card, from the row's own button rather than its menu.
test("a row's chart button opens its group's sync dashboard", async ({ page }) => {
  await openManager(page);
  const row = groupRow(page, "unified_grid_and_search_index");
  await expect(row).toBeVisible({ timeout: 10_000 });
  await row.locator('[col-id="actions"] button[aria-label="Show sync dashboard"]').click();
  await expect(
    page.locator('.sd-section[data-step="unified_grid_and_search_index"]'),
  ).toBeVisible();
});

test("right-clicking inside a selection targets all of it; outside it, the one row", async ({
  page,
}) => {
  await openManager(page);
  await expandGroup(page, "slack");
  await expandGroup(page, "unified_grid_and_search_index");
  const render = pipelineRow(page, "slack/render_markdown");
  const gridIndexRow = pipelineRow(
    page,
    "unified_grid_and_search_index/unified_grid_and_search_index",
  );
  await expect(render).toBeVisible();
  await render.locator('[col-id="status"]').click();
  await gridIndexRow.locator('[col-id="status"]').click({ modifiers: ["ControlOrMeta"] });
  await expect(page.locator(SELECTED_ROWS)).toHaveCount(2);

  await gridIndexRow.locator('[col-id="status"]').click({ button: "right" });
  await expect(menuEntries(page).last()).toHaveText("Remove 2 entries from config");
  // The one-row actions are left out, and an entry only some rows take
  // is disabled with a reason naming the row it came from.
  await expect(menuEntry(page, "Show step log")).toHaveCount(0);
  const history = menuEntry(page, "Show commit history");
  await expect(history).toHaveClass(MENU_DISABLED);
  await expect(history.locator(".slick-menu-content")).toHaveAttribute(
    "title",
    /Grid and search index: The grid index is plain SQLite, with no commit history/,
  );
  await page.keyboard.press("Escape");

  // A row outside the selection is the one target, and the selection
  // is left exactly as it was — a right-click aims, it does not select.
  const group = groupRow(page, "unified_grid_and_search_index");
  await group.locator('[col-id="status"]').click({ button: "right" });
  await expect(menuEntries(page).last()).toHaveText("Remove from config, with everything under it");
  await expect(page.locator(SELECTED_ROWS)).toHaveCount(2);
  await expect(group.locator(".slick-cell.selected")).toHaveCount(0);
  await page.keyboard.press("Escape");
});

test("Rename edits the group's name in the cell and writes it to the config", async ({
  page,
  request,
}) => {
  await openManager(page);
  const editor = page.locator(".m2-editor");
  const original = await savedConfig(request);
  const row = groupRow(page, "unified_grid_and_search_index");
  await expect(row).toBeVisible({ timeout: 10_000 });

  await nameCell(page, "group:unified_grid_and_search_index").click({ button: "right" });
  await menuEntry(page, "Rename…").click();
  const input = page.locator(".tg-grid input.editor-text");
  await expect(input).toBeVisible();
  // The table repaints cells on a clock ("12 seconds ago" goes stale),
  // and a repaint of the cell being edited would put back the stored
  // name under the typist. Type, force a repaint of this very column
  // (synchronous, so it is over when `evaluate` returns), and expect
  // what was typed to survive it.
  await input.fill("Everything, indexed");
  await page
    .locator(".tg-grid")
    .first()
    .evaluate((el) => {
      (el as HTMLElement & { __api: { refreshCells(f: string[]): void } }).__api.refreshCells([
        "name",
      ]);
    });
  await expect(input).toBeFocused();
  await expect(input).toHaveValue("Everything, indexed");
  await input.press("Enter");

  await expect(
    page.getByText("Renamed unified_grid_and_search_index to Everything, indexed."),
  ).toBeVisible({ timeout: SAVE_ANSWERED });
  // The group's Name is its chip, which shows the new name.
  await expect(nameCell(page, "group:unified_grid_and_search_index").locator("a.chip")).toHaveText(
    "Everything, indexed",
  );
  await expect(editor).toHaveValue(/name = "Everything, indexed"/);

  // Put the root back for the next spec on this sandbox.
  await fillConfigEditor(page, original);
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByText("Saved the config.")).toBeVisible({ timeout: SAVE_ANSWERED });
});
