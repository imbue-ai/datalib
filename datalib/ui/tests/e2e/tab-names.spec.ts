// A tab is named by the card it shows, and a card's requests say which
// card made them.

import { test, expect, type Page } from "@playwright/test";
import { GRID, SEARCH_TIMEOUT, cardOf, runSearch, shownTabName } from "./grid-helpers";

async function search(page: Page, q: string) {
  await runSearch(page, q);
  await expect(cardOf(page, "searchView(").locator(".grid-wrap")).toHaveAttribute(
    "data-shown-query",
    q,
    { timeout: SEARCH_TIMEOUT },
  );
}

test("a card's requests name the card and its type", async ({ page }) => {
  // The search itself: the field's `/search/keys` asks for the page, not
  // for a card.
  const search = page.waitForRequest((r) =>
    r.url().includes("/applet/unified_grid_and_search_index/search?"),
  );
  await page.goto(GRID);
  const headers = (await search).headers();
  expect(headers["x-datalib-card"]).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab]/);
  expect(headers["x-datalib-card-type"]).toBe("searchView");
});

test("a search's tab is named after its query, and so is the window", async ({ page }) => {
  await page.goto(GRID);
  await expect(shownTabName(page)).toHaveText(/^Search/);
  await search(page, "kraken");
  await expect(shownTabName(page)).toHaveText("Search: kraken");
  await expect(page).toHaveTitle("Search: kraken · Datalib");
});

/// A tab named after a long unbroken query widened to fit it; the name is
/// cut short instead.
test("a long tab name is cut short", async ({ page }) => {
  await page.goto(GRID);
  const tab = page.locator(".br-tab.is-on");
  const q = `with:email:${"a".repeat(80)}@enterprise.starfleet`;
  await search(page, q);
  await expect(shownTabName(page)).toHaveText(`Search: ${q}`);
  // No wider than a tab with a short name.
  const short = page.locator(".br-tab:not(.is-on)", { hasText: "Dashboard" });
  const shortWidth = (await short.boundingBox())!.width;
  expect((await tab.boundingBox())!.width).toBeLessThanOrEqual(shortWidth);
});
