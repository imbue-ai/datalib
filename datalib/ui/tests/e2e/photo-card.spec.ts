import { test, expect, type APIRequestContext, type Locator, type Page } from "@playwright/test";
import { mkdirSync, writeFileSync } from "node:fs";
import { cardOf, openRowByUuid, shownCards, stubClipboard, untilGridLoaded } from "./grid-helpers";

// A photo is drawn by the document card like any other document: the
// card's title bar, with its name and the control that copies its link,
// over a body that scrolls, where the photos applet draws the photo
// (cards/DocCard.ce.vue). It once became the applet's own card, which
// had neither, wherever it was opened. On a root with the TNG Photos
// library and the photos applet (`photosRoot` in playwright.config.ts).

type Listed = { uuid: string; title: string; kind: string };
type Pictures = { library: string; directory: string; uuid: string };

const SYNC_DONE = 180_000;
const DRAWN = 30_000;

/// Syncs the Apple Photos source, and waits for that sync to end.
async function syncPhotos(request: APIRequestContext) {
  const opened = await request.post("/api/requests", {
    data: { roots: ["apple_photos/ingest"], by: "photo-card" },
  });
  expect(opened.ok()).toBeTruthy();
  const ids = ((await opened.json()) as { id: string }[]).map((r) => r.id);
  await expect
    .poll(
      async () => {
        const all = (await (await request.get("/api/requests")).json()) as {
          id: string;
          state: string;
        }[];
        return all.filter((r) => ids.includes(r.id)).map((r) => r.state);
      },
      { message: "the Apple Photos sync ends", timeout: SYNC_DONE },
    )
    .toEqual(ids.map(() => "done"));
}

/// A photo, not a video, of the synced library, with a picture taller
/// than any window put where Photos keeps its edited one, so its card has
/// something to scroll. The picture is drawn by the browser, since nothing
/// in this suite writes an image.
async function aPhotoWithATallPicture(page: Page): Promise<Listed> {
  // The gateway starts the applet on its first request, and answers that
  // it is starting until it is up.
  let photo: Listed | undefined;
  await expect
    .poll(
      async () => {
        const resp = await page.request.get("/applet/photos/photos");
        if (!resp.ok()) return `${resp.status()}`;
        photo = ((await resp.json()) as { photos: Listed[] }).photos.find(
          (p) => p.kind === "photo",
        );
        return photo ? "a photo" : "no photo";
      },
      { message: "the photos applet lists a photo of the TNG Photos library", timeout: DRAWN },
    )
    .toBe("a photo");
  const one = (await (await page.request.get(`/applet/photos/photo/${photo!.uuid}`)).json()) as {
    photo: { pictures: Pictures };
  };
  const { library, directory, uuid } = one.photo.pictures;
  const png = await page.evaluate(() => {
    const canvas = document.createElement("canvas");
    canvas.width = 300;
    canvas.height = 3000;
    const g = canvas.getContext("2d")!;
    const fill = g.createLinearGradient(0, 0, 0, canvas.height);
    fill.addColorStop(0, "#2040ff");
    fill.addColorStop(1, "#ffb020");
    g.fillStyle = fill;
    g.fillRect(0, 0, canvas.width, canvas.height);
    return canvas.toDataURL("image/png").split(",")[1];
  });
  const dir = `${library}/resources/derivatives/${directory}`;
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    `${dir}/${uuid}_1_105_c.jpeg`,
    Uint8Array.from(atob(png), (c) => c.charCodeAt(0)),
  );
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
    .toBe(3000);

  const copied = await stubClipboard(page);
  await card.getByRole("button", { name: "Copy link" }).click();
  await expect.poll(copied).toMatch(new RegExp(`^datalib:doc/.*${photo.uuid}`));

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
  request,
}) => {
  test.setTimeout(SYNC_DONE + 120_000);
  await syncPhotos(request);
  await page.goto("/");
  const photo = await aPhotoWithATallPicture(page);
  const q = `source:apple_photos is:document`;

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

test("the photos applet's card for one photo becomes that photo's document card", async ({
  page,
  request,
}) => {
  test.setTimeout(SYNC_DONE + 60_000);
  await syncPhotos(request);
  await page.goto("/");
  const photo = await aPhotoWithATallPicture(page);
  await page.goto(cardAt(`comp.photos.photos("photos", ${JSON.stringify(photo.uuid)})`));
  await expectDrawnAsADocument(page, cardOf(page, "documentView(").locator(".chat-preview"), photo);
});
