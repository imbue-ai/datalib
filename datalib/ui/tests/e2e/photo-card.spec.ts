import { test, expect, type Locator, type Page } from "@playwright/test";
import { cardOf, openRowByUuid, shownCards, stubClipboard, untilGridLoaded } from "./grid-helpers";

// A photo is drawn by the document card like any other document: the
// card's title bar, with its name and the control that copies its link,
// over a body that scrolls, where the photos applet draws the photo
// (cards/DocCard.ce.vue). It once became the applet's own card, which
// had neither, wherever it was opened. On the TNG library, whose
// `tng_photos` source is the TNG Photos library and which runs the
// photos applet.

type Listed = { uuid: string; title: string; kind: string };

const DRAWN = 30_000;
// Worf at tactical, whose picture is tests/fixtures/loc_photos/2015650821.jpg,
// 322 × 400.
const TITLE = "Worf, tactical";
const PICTURE_HEIGHT = 400;
// A window shorter than the picture and the lines under it, so the
// card's body has something to scroll.
const SHORT_WINDOW = { width: 1280, height: 360 };

async function worf(page: Page): Promise<Listed> {
  // The gateway starts the applet on its first request, and answers that
  // it is starting until it is up.
  let photo: Listed | undefined;
  await expect
    .poll(
      async () => {
        const resp = await page.request.get("/applet/photos/photos");
        if (!resp.ok()) return `${resp.status()}`;
        photo = ((await resp.json()) as { photos: Listed[] }).photos.find((p) => p.title === TITLE);
        return photo ? "listed" : "not listed";
      },
      { message: `the photos applet lists ${TITLE}`, timeout: DRAWN },
    )
    .toBe("listed");
  return photo!;
}

/// What a document card shows of `photo`: its title bar's name, its
/// picture drawn, a link copied from the bar, and a body that scrolls.
async function expectDrawnAsADocument(page: Page, card: Locator, photo: Listed) {
  await expect(card.locator(".doc-bar-title")).toHaveText(photo.title, { timeout: DRAWN });
  const picture = card.locator("[data-testid=photo-view] img").first();
  await expect
    .poll(() => picture.evaluate((img: HTMLImageElement) => img.naturalHeight), {
      message: "the photos applet's picture is drawn in the card's body",
      timeout: DRAWN,
    })
    .toBe(PICTURE_HEIGHT);

  const copied = await stubClipboard(page);
  await card.getByRole("button", { name: "Copy link" }).click();
  await expect.poll(copied).toMatch(new RegExp(`^datalib:node/.*${photo.uuid}`));

  const body = card.locator(".doc-scroll");
  await expect
    .poll(() => body.evaluate((el) => el.scrollHeight - el.clientHeight), {
      message: "the photo is taller than the card",
    })
    .toBeGreaterThan(0);
  await body.hover();
  await page.mouse.wheel(0, 2000);
  await expect
    .poll(() => body.evaluate((el) => el.scrollTop), { message: "the body scrolls" })
    .toBeGreaterThan(0);
  await expect(card.locator(".doc-bar-title"), "the title bar stays").toBeInViewport();
}

const cardAt = (source: string) => "/" + encodeURIComponent(source);

test("a photo has the document card's title bar and scrolls, from search and from the grid", async ({
  page,
}) => {
  await page.setViewportSize(SHORT_WINDOW);
  await page.goto("/");
  const photo = await worf(page);
  const q = `source:tng_photos is:document`;

  const view = (name: string) => shownCards(page).getByRole("tab", { name, exact: true });

  // The search list's preview.
  await page.goto(cardAt(`searchView(${JSON.stringify({ q })})`));
  await view("List and preview").click();
  await shownCards(page)
    .getByRole("list", { name: "Results" })
    .locator(".sc-result", { hasText: photo.title })
    .click({ timeout: DRAWN });
  const preview = shownCards(page)
    .getByRole("region", { name: "Preview" })
    .locator(".chat-preview");
  await expectDrawnAsADocument(page, preview, photo);

  // A row of the grid, opened as a card of its own.
  await page.goto(cardAt(`searchView(${JSON.stringify({ q })})`));
  await view("Table").click();
  // The grid's API is there once it has shown its first answer.
  await expect(shownCards(page).locator(".grid-wrap")).toHaveAttribute("data-shown-query", q, {
    timeout: DRAWN,
  });
  await untilGridLoaded(page);
  await openRowByUuid(page, photo.uuid);
  await expectDrawnAsADocument(page, cardOf(page, "documentView(").locator(".chat-preview"), photo);
});
