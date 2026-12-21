import { test, expect } from "@playwright/test";
import { cardOf, GRID, SHOWN_CARDS, shownTabName, tabLabels, lastPane } from "./grid-helpers";

// A URL naming cards — a link, a popped-out card, a `/chat/<uuid>` link
// every renderer writes into a document body — opens those cards as a
// tab of their own. What is open is kept in the browser, not the URL, so
// the address goes back to "/".

const chatPreview = `${SHOWN_CARDS} .chat-preview`;

test("a URL naming cards opens them as a tab, and the address goes back to /", async ({ page }) => {
  await page.goto(GRID);
  await expect(cardOf(page, "searchView(")).toHaveCount(1);
  // The Dashboard a window opens on, then the grid's, in front.
  await expect(tabLabels(page)).toHaveText(["Data · Dashboard", "Search"]);
  await expect(shownTabName(page)).toHaveText("Search");
  await expect.poll(() => page.evaluate(() => location.pathname)).toBe("/");
});

test("the page title names the tab shown", async ({ page }) => {
  await page.goto(GRID);
  await expect(page).toHaveTitle("Search · Datalib");
  await tabLabels(page).first().click();
  await expect(page).toHaveTitle("Data · Dashboard · Datalib");
});

test("a /chat/<uuid> link opens the document", async ({ page, request }) => {
  const resp = await request.get("/applet/unified_grid_and_search_index/search?q=&limit=20");
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as { rows: { document_uuid: string | null }[] };
  const md = rows.find((r) => r.document_uuid)?.document_uuid;
  expect(md, "fixture must have a row with a rendered document").toBeTruthy();

  for (const href of [`/chat/${md}`, `/#/chat/${md}`]) {
    await page.goto(href);
    await expect(page.locator(chatPreview)).toBeVisible({ timeout: 10_000 });
    await expect(lastPane(page).locator(`[data-card-source='documentView("${md}")']`)).toHaveCount(
      1,
    );
  }
});

/** A path segment holding JavaScript once ran as card source. */
test("a URL holding JavaScript opens a card that shows it and runs nothing", async ({ page }) => {
  const code = "(() => { window.__cardRan = 1; return searchView() })()";
  await page.goto("/" + encodeURIComponent(code));
  const card = cardOf(page, code);
  await expect(card).toContainText("does not parse");
  await expect(card).toContainText(code);
  expect(await page.evaluate(() => (window as unknown as { __cardRan?: number }).__cardRan)).toBe(
    undefined,
  );
});

test("card source arguments may be JSON5", async ({ page }) => {
  const source = "searchView({q: 'warp'})";
  await page.goto("/" + encodeURIComponent(source));
  await expect(shownTabName(page)).toHaveText("Search: warp");
  await expect(cardOf(page, source)).not.toContainText("does not parse");
});
