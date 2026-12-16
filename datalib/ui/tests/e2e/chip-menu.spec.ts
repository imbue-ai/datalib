import { test, expect } from "@playwright/test";
import { EVERY_ROW, openRowByUuid, inDocFrame, stubClipboard } from "./grid-helpers";

// A person in a document is a chip (docs/dev/chips.md). Right-click
// on one opens the chip's own menu rather than the document's; its
// entries open the person's card, write to an email address, copy the
// name or the identifier and open a search for everything with that
// person; a double-click opens the person's card, led by this
// document's source. The fixture has no contacts app, so
// the chips are unresolved and the menu offers to add nobody — the copies,
// the search and the card are what every root has.

type Row = {
  uuid: string;
  kind: string;
  document_uuid: string | null;
  is_document: boolean;
  above_uuid: string | null;
  author: string;
};

// The search box of the Search card an "everything with" opens (its source
// names a query), not that of the search the page opened on.
const SEARCH_INPUT = '[data-testid="search-input"]';

async function openADocumentWithAChip(
  page: import("@playwright/test").Page,
  request: import("@playwright/test").APIRequestContext,
  // Slack's authors all carry a handle, so any of its messages has a chip;
  // an email's author is an email address.
  source = "slack",
) {
  const resp = await request.get(
    `/applet/unified_grid_and_search_index/search?q=source%3A${source}&limit=200`,
  );
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as { rows: Row[] };
  const message = rows.find(
    (r) =>
      !/(Chat|Thread|Reaction)$/.test(r.kind) &&
      !r.is_document &&
      r.above_uuid === r.document_uuid &&
      r.author,
  );
  expect(message, `the ${source} fixture must have a message row with an author`).toBeTruthy();
  await page.goto(EVERY_ROW);
  await page.locator(".grid-box .slick-row").first().waitFor({ timeout: 10_000 });
  await openRowByUuid(page, message!.uuid);
  const chips = await inDocFrame(page, "a.chip[data-handle]");
  const chip = chips.first();
  await expect(chip).toBeVisible();
  return chip;
}

test("right-click on a chip opens its menu, and the copies carry name and identifier", async ({
  page,
  request,
}) => {
  const chip = await openADocumentWithAChip(page, request);
  const handle = (await chip.getAttribute("data-handle"))!;
  const value = handle.slice(handle.indexOf(":") + 1);
  await stubClipboard(page);

  // The menu is drawn in the app's window, over the frame, where the
  // click was. Without its stylesheet in the card's shadow root it still
  // counts as visible, as unstyled lines below the document.
  await chip.click({ button: "right" });
  const menu = page.locator(".chip-menu");
  await expect(menu).toBeInViewport();
  const at = (await chip.boundingBox())!;
  const drawn = (await menu.boundingBox())!;
  expect(Math.abs(drawn.y - (at.y + at.height / 2)), "menu top vs the click").toBeLessThan(40);
  await expect(menu.locator(".chip-menu-item")).toContainText([
    /^Open$/,
    /^Copy /,
    /^Everything with /,
  ]);
  await menu.locator(".chip-menu-item", { hasText: `Copy ${value}` }).click();
  await expect(menu).toBeHidden();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { __copied?: string }).__copied))
    .toBe(value);

  // Escape closes it without picking.
  await chip.click({ button: "right" });
  await expect(menu).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toBeHidden();
});

/// The document's `img` rule, sized `auto` for attachments, outranked the
/// mark's own size: a Slack chip's SVG grew to the layout, overlapping
/// the words beside it and swelling to a hand's width under the pointer.
test("a chip's mark or photo stays the size of a letter, hovered or not", async ({
  page,
  request,
}) => {
  const chip = await openADocumentWithAChip(page, request);
  // The mark is drawn when the chip's look-up answers, after the chip itself.
  await expect(chip.locator("img")).toBeVisible();
  const leadSize = () =>
    chip.evaluate((a) => {
      const lead = a.querySelector("img")!.getBoundingClientRect();
      const fontPx = parseFloat(getComputedStyle(a).fontSize);
      return { w: lead.width / fontPx, h: lead.height / fontPx };
    });
  for (const hovered of [false, true]) {
    if (hovered) await chip.hover();
    const { w, h } = await leadSize();
    expect(h, `lead height in ems, hovered: ${hovered}`).toBeGreaterThan(0);
    expect(h, `lead height in ems, hovered: ${hovered}`).toBeLessThanOrEqual(1.5);
    expect(w, `lead width in ems, hovered: ${hovered}`).toBeLessThanOrEqual(1.5);
  }
});

test("the menu's first entry opens the person's card", async ({ page, request }) => {
  const chip = await openADocumentWithAChip(page, request);
  await chip.click({ button: "right" });
  const first = page.locator(".chip-menu .chip-menu-item").first();
  await expect(first).toHaveText("Open");
  await first.click();
  const card = page.locator(".person");
  await expect(card.locator(".person-name")).not.toHaveText("", { timeout: 10_000 });
  await expect(card.locator(".person-section").first()).toHaveClass(/person-seen-here/);
});

test("compose hands an email address to the mail app", async ({ page, request }) => {
  const chip = await openADocumentWithAChip(page, request, "tng_email");
  const value = (await chip.getAttribute("data-handle"))!.replace(/^email:/, "");
  // In a browser the mail app is reached through window.open.
  await page.evaluate(() => {
    const w = window as unknown as { __opened?: string[] };
    w.__opened = [];
    window.open = (url?: string | URL) => {
      w.__opened!.push(String(url));
      return null;
    };
  });
  // The right-click itself opens nothing: its auxclick once handed the
  // chip's mailto: to the mail app.
  await chip.click({ button: "right" });
  const compose = page.locator(".chip-menu .chip-menu-item", {
    hasText: `Compose mail to ${value}`,
  });
  await expect(compose).toBeInViewport();
  expect(
    await page.evaluate(() => (window as unknown as { __opened?: string[] }).__opened),
  ).toEqual([]);
  await compose.click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { __opened?: string[] }).__opened))
    .toEqual([`mailto:${value}`]);
});

test("the menu's search opens everything with the person", async ({ page, request }) => {
  const chip = await openADocumentWithAChip(page, request);
  await expect(page.locator('.shadow-card-host[data-card-source*="searchView({"]')).toHaveCount(0);

  await chip.click({ button: "right" });
  await page.locator(".chip-menu .chip-menu-item", { hasText: /^Everything with / }).click();
  // By the handle itself, which the search bar draws as the person's chip.
  await expect(page.locator(SEARCH_INPUT)).toHaveAttribute("data-query", /^with:slack:/, {
    timeout: 10_000,
  });
});

test("a double-click opens the person's card, led by the document's source", async ({
  page,
  request,
}) => {
  const chip = await openADocumentWithAChip(page, request);
  await chip.dblclick();
  await expect(page.locator(".chip-menu")).toHaveCount(0);

  const card = page.locator(".person");
  await expect(card.locator(".person-name")).not.toHaveText("", { timeout: 10_000 });
  // The heading is the person's chip, grey: no contacts app to be in, and
  // none to be added to.
  await expect(card.locator(".person-name a.chip")).toHaveClass(/handle-unresolved/);
  await expect(card.getByRole("button", { name: "Add to a contact…" })).toHaveCount(0);
  // Slack's record of its own author, from the document's source.
  const first = card.locator(".person-section").first();
  await expect(first).toHaveClass(/person-seen-here/);
  await expect(first.locator(".person-badge")).toHaveText("seen here");

  // Everything with them is a search, opened beside the card.
  await card.getByRole("button", { name: "Everything with them" }).click();
  // By the handle itself, which the search bar draws as the person's chip.
  await expect(page.locator(SEARCH_INPUT)).toHaveAttribute("data-query", /^with:slack:/, {
    timeout: 10_000,
  });
});
