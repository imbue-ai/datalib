// The Pipeline table on /data_sources (the sources card) actually paints.

import { test, expect, type Locator, type Page } from "@playwright/test";
import { TABLE_ROWS, expectGridPainted } from "./grid-helpers";

test("the Pipeline table paints at full height", async ({ page }) => {
  await page.goto("/data_sources");
  await expect(page.getByRole("button", { name: "Sync everything" })).toBeVisible();

  // Rows are bound. That stays true when the grid collapses to no
  // height, so it is the precondition — not the check.
  await expect(page.locator(TABLE_ROWS)).not.toHaveCount(0, { timeout: 10_000 });

  // The check: the grid occupies real space on screen.
  await expectGridPainted(page.locator(".tg-grid .slickgrid-container"), "sources card grid");

  // Headers too — they live in their own header viewport, and a
  // container that collapses takes both with it.
  await expect(page.locator('.tg-grid .slick-header-column[col-id="name"]')).toBeVisible();
});

/// Hovering a row lights all of it, the pinned Name and the cells that
/// scroll alike. When pinned columns drew each row in two panes, the
/// theme's `:hover` lit only the half under the pointer (#881).
test("hovering a row lights its pinned cells and the rest alike", async ({ page }) => {
  await page.goto("/data_sources");
  const rows = page.locator(TABLE_ROWS);
  await expect(rows).not.toHaveCount(0, { timeout: 10_000 });
  // The colour a cell shows: its own background, or the first one behind it.
  const shade = (cell: Locator) =>
    cell.evaluate((el) => {
      for (let at: Element | null = el; at; at = at.parentElement) {
        const bg = getComputedStyle(at).backgroundColor;
        if (bg !== "rgba(0, 0, 0, 0)" && bg !== "transparent") return bg;
      }
      return "";
    });
  const row = rows.nth(1);
  const name = row.locator('[col-id="name"]');
  const last = row.locator(".slick-cell").last();
  const resting = await shade(last);

  await name.hover();
  await expect.poll(() => shade(last)).not.toBe(resting);
  const lit = await shade(last);
  expect(await shade(name)).toBe(lit);

  await last.hover();
  await expect.poll(() => shade(name)).toBe(lit);
});

const header = (page: Page, col: string) =>
  page.locator(`.tg-grid .slick-header-column[col-id="${col}"]`);

/// Pick from the "Column Pinning" part of a header's menu.
async function pinning(page: Page, col: string, command: string) {
  await header(page, col).hover();
  await header(page, col).locator(".slick-header-menu-button").click();
  await page.locator(".slick-header-menu .slick-menu-item", { hasText: "Column Pinning" }).hover();
  await page.locator(".slick-menu-item", { hasText: command }).click();
}

/// How far a wheel turned sideways over the table moves a column's
/// header. Status, which nothing here pins, says the table did scroll.
async function movedBySideways(page: Page, col: string) {
  const at = async (c: string) => (await header(page, c).boundingBox())!.x;
  const before = await at(col);
  const others = await at("status");
  await page.locator(".tg-grid .slick-viewport").hover();
  await page.mouse.wheel(150, 0);
  await expect.poll(() => at("status"), "the table did not scroll").toBeLessThan(others - 100);
  const moved = Math.round((await at(col)) - before);
  await page.mouse.wheel(-1000, 0);
  await expect.poll(() => at("status"), "the table did not scroll back").toBe(others);
  return moved;
}

/// No table but Sources pins a column until a person asks for it.
test("a column is pinned and unpinned from its header menu", async ({ page }) => {
  await page.setViewportSize({ width: 1000, height: 700 });
  await page.goto(`/${encodeURIComponent('tableView({"url":"/api/manage/rows"})')}`);
  await expect(page.locator(TABLE_ROWS)).not.toHaveCount(0, { timeout: 10_000 });
  expect(await movedBySideways(page, "name")).toBeLessThan(-100);

  await pinning(page, "name", "Pin to Left");
  await expect(header(page, "name")).toHaveClass(/\bslick-column-pinned-left\b/);
  expect(await movedBySideways(page, "name")).toBe(0);

  await pinning(page, "name", "Unpin Column");
  await expect(header(page, "name")).not.toHaveClass(/\bslick-column-pinned-left\b/);
  expect(await movedBySideways(page, "name")).toBeLessThan(-100);
});

/// Sources starts with its Name pinned, and a person can let it go.
test("the Pipeline table's Name can be unpinned", async ({ page }) => {
  await page.setViewportSize({ width: 1000, height: 700 });
  await page.goto("/data_sources");
  await expect(page.locator(TABLE_ROWS)).not.toHaveCount(0, { timeout: 10_000 });
  expect(await movedBySideways(page, "name")).toBe(0);

  await pinning(page, "name", "Unpin Column");
  expect(await movedBySideways(page, "name")).toBeLessThan(-100);
});
