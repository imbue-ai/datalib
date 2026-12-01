// Loading a document's remote images (issue #648, second half): a
// click records an allow row — one URL, one host, this document, this
// source — and the rows survive a reload and can be deleted from the
// banner. An email names each image by its key, so a click also starts
// the email source's download, and the image loads from the source's own
// blob store once that has fetched it; the download is stood in for
// here. A body that names a remote URL instead goes through the
// server's `/api/remote_media`. Writes the allow store, so it runs on its
// own root.

import { test, expect, type Page } from "@playwright/test";
import { createServer } from "node:http";
import { docBody, EVERY_ROW, SEARCH_ROWS, openRowByUuid } from "./grid-helpers";

declare const Buffer: { from(data: string, encoding: "base64"): Uint8Array };
declare const process: { env: Record<string, string | undefined> };
// A 1×1 transparent PNG, standing in for the server's answer: the
// fixture's hosts resolve to nothing, and what the server does with a
// URL is the Rust suite's business (http/tests/remote_media.rs).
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

type EmailRow = { uuid: string; kind: string; conversation_name: string; markdown_uuid: string };

async function marketingEmail(page: Page): Promise<EmailRow> {
  const resp = await page.request.get("/applet/unified_grid_and_search_index/search?q=&limit=1000");
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as { rows: EmailRow[] };
  const email = rows.find(
    (r) => r.kind === "Email" && r.conversation_name === "Your shore leave awaits!",
  );
  expect(email, "the fixture's Risa marketing email").toBeDefined();
  return email!;
}

async function marketingEmailUuid(page: Page): Promise<string> {
  return (await marketingEmail(page)).markdown_uuid;
}

/// Opens the fixture's Risa marketing email; returns its markdown uuid.
async function openMarketingEmail(page: Page): Promise<string> {
  const email = await marketingEmail(page);
  await page.goto(EVERY_ROW);
  await expect(page.locator(SEARCH_ROWS).first()).toBeVisible({ timeout: 15_000 });
  await openRowByUuid(page, email.uuid);
  await expect(docBody(page)).toBeVisible();
  return email.markdown_uuid;
}

/// This spec's tests share a root, and each starts from no rows.
async function deleteEveryRule(page: Page): Promise<void> {
  const resp = await page.request.get("/api/remote_media/allow");
  const { rows } = (await resp.json()) as { rows: { allow_uuid: string }[] };
  for (const { allow_uuid } of rows) {
    await page.request.delete(`/api/remote_media/allow/${allow_uuid}`);
  }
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
  const proxied: string[] = [];
  page.on("request", (req) => {
    if (isRemoteHost(req.url())) remoteRequests.push(req.url());
    if (new URL(req.url()).pathname === "/api/remote_media") proxied.push(req.url());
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

  // Nothing went through the proxy, and nothing reached the sender.
  expect(proxied).toEqual([]);
  expect(remoteRequests).toEqual([]);
});

test.describe("with only the session cookie", () => {
  test.use({ extraHTTPHeaders: {} });

  /// Nothing stands in here but the sender's host, which is on this machine
  /// (`DATALIB_REMOTE_MEDIA_ALLOW_PRIVATE`, playwright.config.ts). An image
  /// the document's frame loads is no navigation, so the rule that keeps a
  /// link from another site off this route has to leave it alone.
  test("an allowed image reaches the document's frame through the server", async ({
    page,
    baseURL,
  }) => {
    let hits = 0;
    const sender = createServer((_req, res) => {
      hits += 1;
      res.writeHead(200, { "content-type": "image/png" });
      res.end(PNG);
    });
    await new Promise<void>((ready) => sender.listen(0, "127.0.0.1", ready));
    try {
      await page.goto(`${baseURL}/?token=${process.env.DATALIB_TOKEN}`);
      const image = `http://127.0.0.1:${sender.address().port}/lagoon.png`;
      const md = await marketingEmailUuid(page);
      const chat = `/applet/unified_grid_and_search_index/chat/${md}`;
      await page.route(
        (url) => url.pathname === chat,
        async (route) => {
          const resp = await route.fetch();
          const md = `<img alt="Temtibi Lagoon at sunset" src="${image}">`;
          const pieces = [{ uuid: null, md }];
          await route.fulfill({ response: resp, json: { ...(await resp.json()), pieces } });
        },
      );
      await page.goto(`/chat/${md}`);

      const load = page.waitForResponse((r) =>
        new URL(r.url()).pathname.endsWith("/api/remote_media"),
      );
      await page
        .locator(".chat-preview .remote-banner")
        .getByRole("button", { name: "Load all" })
        .click();
      const answer = await load;
      expect(answer.request().resourceType()).toBe("image");
      expect(answer.request().isNavigationRequest()).toBe(false);
      expect(answer.status()).toBe(200);

      const drawn = docBody(page).locator(`img[alt="Temtibi Lagoon at sunset"]`);
      await expect.poll(() => drawn.evaluate((i) => (i as HTMLImageElement).naturalWidth)).toBe(1);
      expect(hits).toBe(1);
    } finally {
      sender.close();
      await deleteEveryRule(page);
    }
  });
});
