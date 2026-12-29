import { test, expect } from "@playwright/test";
import { cardOf } from "./grid-helpers";

// The places map shades the hexagons recorded tracks went through
// (cards/PlacesCard.ce.vue), on the TNG library's daily recordings: three of
// Picard's four days in La Barre went by the vines, and nothing else is there.

const DRAWN = 30_000;
const VINES = { lat: 47.4262, lng: 6.1121 };

test("the map shows where recorded tracks went, and when", async ({ page }) => {
  await page.goto(`/${encodeURIComponent(`placesView({at:${JSON.stringify(VINES)}})`)}`);
  const card = cardOf(page, "placesView");
  const status = card.locator(".places-status");
  const went = /tracks through [1-9]\d* cells?/;
  await expect(status, "the tracks are drawn").toContainText(went, { timeout: DRAWN });

  // The map opens centred on the place it was given.
  const popup = card.getByRole("dialog", { name: "What is here" });
  const where = popup.locator(".places-popup-where");
  await card.locator(".places-map").click();
  await expect(where).toHaveText("1 of 3", { timeout: DRAWN });
  await page.keyboard.press("Escape");
  await expect(popup).toBeHidden();

  await card.getByRole("button", { name: "Tracks: on" }).click();
  await expect(status).not.toContainText(went, { timeout: DRAWN });
  await card.getByRole("button", { name: "Tracks: off" }).click();
  await expect(status).toContainText(went, { timeout: DRAWN });

  const search = card.getByRole("searchbox");
  await search.fill("after:2367-07-01 before:2367-07-02");
  await expect(status, "nothing was recorded that day").not.toContainText(went, {
    timeout: DRAWN,
  });
  await search.fill("after:2367-06-20T00:00:00Z before:2367-06-21T00:00:00Z");
  await expect(status).toContainText(went, { timeout: DRAWN });
  await card.locator(".places-map").click();
  await expect(popup.locator(".doc-bar-title")).toHaveText("2367-06-20", { timeout: DRAWN });
});
