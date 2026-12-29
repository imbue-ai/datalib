import { test, expect, type Locator } from "@playwright/test";
import {
  backButton,
  cardOf,
  paneOf,
  setTreeOpen,
  shownCards,
  stubClipboard,
  treeRow,
  viewTab,
} from "./grid-helpers";

// A GPX file, and each thing in it, opens as the track view
// (cards/TrackCard.ce.vue) on that thing, over the TNG library's recordings.

const DRAWN = 30_000;
const TRACK = "trackView(";
const UUID = "[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}";

/// What the list beside the map marks as shown.
const marked = (card: Locator) => card.locator(".side [aria-current]");

/// The list, which starts shut where the card is narrow.
async function openList(card: Locator) {
  await expect(card.locator(".side")).toBeVisible({ timeout: DRAWN });
  const show = card.getByRole("button", { name: "Show the list" });
  if (await show.isVisible()) await show.click();
  await expect(card.locator(".list")).toBeVisible();
}

test("a file opens from its folder in the Library as its track, with its page beside", async ({
  page,
}) => {
  await page.goto("/");
  await setTreeOpen(treeRow(page, 1, "Data"), true);
  await setTreeOpen(treeRow(page, 2, "tng_tracks"), true);
  await treeRow(page, 3, "enterprise").click();
  await cardOf(page, "nodeView(")
    .getByRole("option", { name: /Away team, Presidio/ })
    .click();

  const card = cardOf(page, TRACK);
  await openList(card);
  await expect(card.locator(".side")).toContainText("Tricorder reading");
  await expect(card.locator(".time"), "all of its time").toContainText("6 points");
  await expect(marked(card), "nothing in it was asked for").toHaveCount(0);

  await viewTab(paneOf(page, TRACK), "Page").click();
  await expect(cardOf(page, "documentView(")).toBeVisible();
  await backButton(page).click();
  await expect(card.locator(".side")).toBeVisible({ timeout: DRAWN });
});

test("a waypoint opens on the map at itself, and its link opens it again", async ({ page }) => {
  await page.goto(`/${encodeURIComponent('searchView({"q":"kind:\\"GPX Waypoint\\""})')}`);
  const results = shownCards(page).getByRole("listbox", { name: "Results" });
  await results.getByRole("option", { name: /Beam-up point/ }).click({ timeout: DRAWN });

  const card = cardOf(page, TRACK);
  const popup = card.getByRole("dialog", { name: "Beam-up point" });
  await expect(popup).toContainText("Riker & Worf waiting", { timeout: DRAWN });
  await openList(card);
  await expect(marked(card)).toContainText("Beam-up point");

  const copied = await stubClipboard(page);
  await popup.getByRole("button", { name: "Copy link" }).click();
  const link = await copied();
  await card.getByRole("button", { name: "Copy link to Tricorder reading" }).click();
  await expect.poll(copied, "each waypoint has its own").not.toBe(link);

  const id = new RegExp(`^datalib:node/(?:[^/?]*-)?(${UUID})`).exec(link ?? "")?.[1];
  expect(id, `${link} names a node`).toBeTruthy();
  await page.goto(`/name/node/${id}`);
  await expect(popup).toBeVisible({ timeout: DRAWN });
});

test("a segment opens with its own time selected, and a route with none", async ({ page }) => {
  const search = "/applet/unified_grid_and_search_index/search?limit=50&q=";
  const found = async (q: string) => {
    const answer = await page.request.get(search + encodeURIComponent(q));
    expect(answer.ok()).toBe(true);
    return ((await answer.json()) as { rows: { uuid: string; name: string }[] }).rows;
  };
  const second = (await found('kind:"GPX Segment"')).find((s) => s.name === "Segment 2");
  expect(second, "the drive to Bozeman has two").toBeTruthy();
  const [route] = await found('kind:"GPX Route"');

  const card = cardOf(page, TRACK);
  await page.goto(`/name/node/${second!.uuid}`);
  await openList(card);
  await expect(marked(card)).toContainText("Driving @ Bozeman");
  const held = card.locator(".facts").getByText("3 points", { exact: true });
  await expect(held, "of the seven in both").toBeVisible();

  await page.goto(`/name/node/${route.uuid}`);
  await expect(card.locator(".time")).toContainText("None of its points has a time", {
    timeout: DRAWN,
  });
  await openList(card);
  await expect(marked(card)).toContainText("Course to Starbase 74");
});

test("every time in it follows the status bar's clock, in a popup already open too", async ({
  page,
}) => {
  await page.goto(`/${encodeURIComponent('searchView({"q":"kind:\\"GPX Waypoint\\""})')}`);
  const results = shownCards(page).getByRole("listbox", { name: "Results" });
  await results.getByRole("option", { name: /Beam-up point/ }).click({ timeout: DRAWN });
  const card = cardOf(page, TRACK);
  const popup = card.getByRole("dialog", { name: "Beam-up point" });
  const start = card.locator(".end-of").first();
  await expect(popup).toBeVisible({ timeout: DRAWN });

  const clock = page.getByTestId("time-view-clock");
  await clock.click();
  await page.getByRole("menuitemradio", { name: /^UTC/ }).click();
  await expect(popup).toContainText(" 08:00");
  await expect(start).toContainText("08:00:00");

  await clock.click({ button: "right" });
  await page.getByLabel("Find a time zone").fill("tokyo");
  await page.keyboard.press("Enter");
  await expect(popup).toContainText(" 17:00");
  await expect(start).toContainText("17:00:00");

  await clock.click();
  await page.getByTestId("time-view-pick-t0").click();
  await page.getByLabel("T0 date and time").fill("2364-04-13T08:00:00");
  await page.getByLabel("T0 time zone").selectOption("UTC");
  await page.getByRole("button", { name: "Set T0" }).click();
  await expect(start).toContainText("From T0");
  await expect(start).toContainText("0.000");
  await expect(card.locator(".axis")).toContainText("T0");
});
