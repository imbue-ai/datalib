import { test, expect } from "@playwright/test";
import { cardOf, docBody, shownTabName } from "./grid-helpers";

// Clicking a spot on the places map shows the cards of what is there over
// the map, one at a time, swiped through sideways (cards/PlacesPopup.ce.vue).
// On the TNG library, whose Google Takeout holds a review of Ten Forward and
// more than one other thing at the same place.

const DRAWN = 30_000;
const TEN_FORWARD = { lat: 51.5, lng: -0.1 };

test("clicking a spot on the map shows the cards of what is there", async ({ page }) => {
  await page.goto(`/${encodeURIComponent(`placesView({at:${JSON.stringify(TEN_FORWARD)}})`)}`);
  const card = cardOf(page, "placesView");
  await expect(card.locator(".places-status"), "the cells are drawn").toContainText(
    /[1-9]\d* located rows in view/,
    { timeout: DRAWN },
  );

  // The map opens centred on the place it was given.
  await card.locator(".places-map").click();
  const popup = card.getByRole("dialog", { name: "What is here" });
  const where = popup.locator(".places-popup-where");
  await expect(where).toHaveText(/^1 of \d+$/, { timeout: DRAWN });
  const count = Number((await where.textContent())!.split(" of ")[1]);
  expect(count).toBeGreaterThan(1);

  // Which card comes first is the search's to say; the review is among them.
  const title = (n: number) =>
    popup.locator(".places-popup-slide").nth(n).locator(".doc-bar-title");
  const titles: string[] = [];
  for (let n = 0; n < count; n++) {
    await expect(where).toHaveText(`${n + 1} of ${count}`);
    await expect(title(n)).toHaveText(/\S/, { timeout: DRAWN });
    titles.push((await title(n).textContent())!.trim());
    if (n + 1 < count) await popup.getByRole("button", { name: "Next" }).click();
  }
  expect(titles).toContain("Ten Forward");

  // A sideways swipe moves one card, back to the first from the second.
  await popup.locator(".places-popup-strip").evaluate((el) => el.scrollTo({ left: 0 }));
  await expect(where).toHaveText(`1 of ${count}`);
  // It was let go of out of view, and is drawn again: a swipe that lands as
  // its frame is put in goes nowhere.
  await expect(docBody(popup.locator(".places-popup-slide").first())).toBeVisible();
  await popup.locator(".places-popup-strip").hover();
  await page.mouse.wheel(300, 0);
  await expect(where).toHaveText(`2 of ${count}`);

  await page.keyboard.press("Escape");
  await expect(popup).toBeHidden();
  await expect(shownTabName(page)).toHaveText(/^Places/);
});
