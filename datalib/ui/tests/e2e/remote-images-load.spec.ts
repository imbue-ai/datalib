// Loading a document's remote images (issue #648, second half): a
// click records an allow row — one URL, one host, this document, this
// source — and the rows survive a reload and can be deleted from the
// banner. An email names each image by its key, so a click also starts
// the email source's download, and the image loads from the source's own
// blob store once that has fetched it; the download is stood in for
// here. A body that names a remote image only by its URL names one no
// source keeps, and it never loads. Writes the allow store, so it runs on
// its own root.

import { test, expect, type Page } from "@playwright/test";
import { createServer } from "node:http";
import { docBody, EVERY_ROW, SEARCH_ROWS, openRowByUuid } from "./grid-helpers";

declare const Buffer: { from(data: string, encoding: "base64"): Uint8Array };
// A 1×1 transparent PNG, standing in for an image the source's download
// fetched: the fixture's hosts resolve to nothing.
const PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
  "base64",
);
const HERO = "https://risa.tourism/images/temtibi-lagoon.jpg";
const PIXEL = "https://pixel.ferengi-marketing.example/open.gif?m=risa-promo-001";

function isRemoteHost(url: string): boolean {
  try {
    const u = new URL(url);
    return (
      /^https?:$/.test(u.protocol) && !["localhost", "127.0.0.1", "[::1]"].includes(u.hostname)
    );
  } catch {
    return false;
  }
}

type EmailRow = {
  uuid: string;
  kind: string;
  name: string | null;
  above: { name: string | null }[];
  document_uuid: string;
};

async function marketingEmail(page: Page): Promise<EmailRow> {
  const resp = await page.request.get("/applet/unified_grid_and_search_index/search?q=&limit=1000");
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as { rows: EmailRow[] };
  const email = rows.find(
    (r) => r.kind === "Email" && (r.name ?? r.above.at(-1)?.name) === "Your shore leave awaits!",
  );
  expect(email, "the fixture's Risa marketing email").toBeDefined();
  return email!;
}

/// Opens the fixture's Risa marketing email; returns its document uuid.
async function openMarketingEmail(page: Page): Promise<string> {
  const email = await marketingEmail(page);
  await page.goto(EVERY_ROW);
  await expect(page.locator(SEARCH_ROWS).first()).toBeVisible({ timeout: 15_000 });
  await openRowByUuid(page, email.uuid);
  await expect(docBody(page)).toBeVisible();
  return email.document_uuid;
}

async function allowRows(page: Page): Promise<{ scope: string; key: string }[]> {
  const resp = await page.request.get("/api/remote_media/allow");
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as { rows: { scope: string; key: string }[] };
  return rows.map(({ scope, key }) => ({ scope, key }));
}

/// The email's images by the URL each key names, and the requests that
/// reached the source's blob store or asked for a sync, with the source's
/// download stood in for: a URL in `landed` is one it has fetched.
async function standInDownload(page: Page) {
  const landed = new Set<string>();
  const syncs: string[][] = [];
  const keyUrl = (address: string) =>
    decodeURIComponent(new URL(address, "http://x").pathname.split("/").pop() ?? "");
  await page.route("**/api/data/held", async (route) => {
    const { addresses } = route.request().postDataJSON() as { addresses: string[] };
    const held = addresses.filter(
      (a) => a.includes("/ref/email_remote_media/") && landed.has(keyUrl(a)),
    );
    await route.fulfill({ json: { held } });
  });
  await page.route("**/data/*/*/ref/email_remote_media/**", async (route) => {
    const url = keyUrl(route.request().url());
    if (landed.has(url)) await route.fulfill({ status: 200, contentType: "image/png", body: PNG });
    else await route.fulfill({ status: 404, body: "not held" });
  });
  await page.route("**/api/requests", async (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    syncs.push((route.request().postDataJSON() as { roots: string[] }).roots);
    await route.fulfill({ json: [] });
  });
  return { landed, syncs };
}

test("a click records an allow and starts the download; a fetched image loads from the source", async ({
  page,
}) => {
  const remoteRequests: string[] = [];
  page.on("request", (req) => {
    if (isRemoteHost(req.url())) remoteRequests.push(req.url());
  });
  const { landed, syncs } = await standInDownload(page);
  await openMarketingEmail(page);

  const banner = page.locator(".chat-preview .remote-banner");
  const chips = docBody(page).locator("button.remote-media");
  const waiting = docBody(page).locator("button.remote-media--waiting");
  const loaded = docBody(page).locator('img[src*="/ref/email_remote_media/"]');
  const rules = banner.locator(".remote-rule");
  await expect(chips).toHaveCount(2);
  expect(await allowRows(page)).toEqual([]);

  // One placeholder → a `url` row and a sync of the email source's
  // download; the image waits for it.
  await chips.nth(1).click();
  await expect(waiting).toHaveCount(1);
  await expect(chips).toHaveCount(2);
  await expect(loaded).toHaveCount(0);
  await expect(banner).toContainText("1 remote image not loaded");
  await expect(rules).toHaveText([new RegExp(PIXEL.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))]);
  expect(await allowRows(page)).toEqual([{ scope: "url", key: PIXEL }]);
  expect(syncs).toEqual([["tng_email/ingest"]]);

  // The download fetched it; the next decision finds its key held.
  landed.add(PIXEL);
  await banner.locator("button.remote-host", { hasText: "risa.tourism" }).click();
  await expect(loaded).toHaveCount(1);
  await expect(chips).toHaveCount(1);
  await expect(waiting).toHaveCount(1);
  await expect(banner).toContainText("1 remote image let load");
  await expect(rules.filter({ hasText: "everything on risa.tourism" })).toHaveCount(1);

  // Once both are held, a fresh page draws them loaded from the start.
  landed.add(HERO);
  await openMarketingEmail(page);
  await expect(loaded).toHaveCount(2);
  await expect(chips).toHaveCount(0);
  await expect(banner).toContainText("Remote images loaded.");
  const hero = docBody(page).locator(`img[alt="Temtibi Lagoon at sunset"]`);
  await expect.poll(() => hero.evaluate((i) => (i as HTMLImageElement).naturalWidth)).toBe(1);

  // A rule is forgotten from the banner. What the source holds is its
  // own copy, and still shows.
  await rules.filter({ hasText: "everything on risa.tourism" }).locator("button").click();
  await rules.first().locator("button").click();
  expect(await allowRows(page)).toEqual([]);
  await expect(loaded).toHaveCount(2);

  // With nothing held, the source-wide switch and the document-wide one
  // each let both load and start the download.
  landed.clear();
  await openMarketingEmail(page);
  await expect(chips).toHaveCount(2);
  await banner.getByRole("button", { name: "Always for tng_email" }).click();
  await expect(waiting).toHaveCount(2);
  await expect(rules).toHaveText(["everything from tng_email ✕"]);
  expect(await allowRows(page)).toEqual([{ scope: "source", key: "tng_email" }]);
  await rules.first().locator("button").click();
  await expect(waiting).toHaveCount(0);

  await banner.getByRole("button", { name: "Load all" }).click();
  await expect(waiting).toHaveCount(2);
  await expect(rules).toHaveText(["everything in this document ✕"]);
  const [doc] = await allowRows(page);
  expect(doc.scope).toBe("document");
  await rules.first().locator("button").click();
  await expect(chips).toHaveCount(2);
  expect(syncs.length).toBeGreaterThanOrEqual(4);
  expect(new Set(syncs.flat())).toEqual(new Set(["tng_email/ingest"]));

  // The rules are a table like any other.
  await banner.getByRole("link", { name: "all rules" }).click();
  await expect(page.locator(".tg-grid").last()).toBeVisible();

  // Nothing reached the sender.
  expect(remoteRequests).toEqual([]);
});

/// The sender's host is on this machine, so a request that reached it
/// would be counted: the fixture's hosts resolve to nothing.
test("an image named only by its URL shows its host and never loads", async ({ page }) => {
  let hits = 0;
  const sender = createServer((_req, res) => {
    hits += 1;
    res.writeHead(200, { "content-type": "image/png" });
    res.end(PNG);
  });
  await new Promise<void>((ready) => sender.listen(0, "127.0.0.1", ready));
  try {
    const image = `http://127.0.0.1:${sender.address().port}/lagoon.png`;
    const email = await marketingEmail(page);
    const chat = `/applet/unified_grid_and_search_index/doc/${email.document_uuid}`;
    await page.route(
      (url) => url.pathname === chat,
      async (route) => {
        const resp = await route.fetch();
        const md = `<img alt="Temtibi Lagoon at sunset" src="${image}">`;
        const pieces = [{ uuid: null, md }];
        await route.fulfill({ response: resp, json: { ...(await resp.json()), pieces } });
      },
    );
    await page.goto(`/chat/${email.document_uuid}`);

    const chip = docBody(page).locator(".remote-media--not-kept");
    await expect(chip).toHaveCount(1);
    await expect(chip.locator(".remote-media-host")).toContainText("127.0.0.1");
    await expect(docBody(page).locator("button.remote-media")).toHaveCount(0);
    const banner = page.locator(".chat-preview .remote-banner");
    await expect(banner).toContainText("1 remote image not shown");
    await expect(banner.getByRole("button", { name: "Load all" })).toHaveCount(0);
    await expect(docBody(page).locator(`img[src="${image}"]`)).toHaveCount(0);
    expect(hits).toBe(0);
  } finally {
    sender.close();
  }
});
