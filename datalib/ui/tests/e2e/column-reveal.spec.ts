import { test, expect } from "@playwright/test";
import { GRID, firstRowUuid, openRowByUuid, viewPane } from "./grid-helpers";

// A document a card opens (a grid row's) is on screen. The old layout's
// columns scrolled sideways, and one wider than the window used to open
// its new column off the right edge with nothing moving to show it — the
// click looked like it did nothing. The view beside the list column must
// stay inside the window however narrow it is.

// Narrow enough that the grid and the document cannot both have a
// comfortable width.
test.use({ viewport: { width: 900, height: 700 } });

test("opening a document in a narrow window shows it inside the window", async ({ page }) => {
  await page.goto(GRID);
  const rowId = await firstRowUuid(page);
  await openRowByUuid(page, rowId);
  await expect(viewPane(page).locator(".chat-preview")).toBeVisible();
  // ±1 for sub-pixel layout.
  await expect
    .poll(async () => {
      const box = (await viewPane(page).boundingBox())!;
      return box.x >= 0 && box.x + box.width <= 900 + 1 && box.width > 200;
    })
    .toBe(true);
});
