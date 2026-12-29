// A page links another page by its `datalib:node/…` name
// (datalib/backend/uri/README.md), and a plain click on that link in the
// document opens the other page in the tab, a step Back undoes. The TNG Notion
// pages link each other: "Shift Roster" names "Bridge Operations Handbook".

import { test, expect } from "@playwright/test";

import { backButton, cardOf } from "./grid-helpers";

type Doc = { document_uuid: string; title: string | null; kind: string };

/// The page titled `title`. A discussion on a page is a document titled
/// with its page's name, so the kind tells them apart.
async function pageTitled(docs: Doc[], title: string): Promise<string> {
  const doc = docs.find((d) => d.title === title && d.kind === "Notion Page");
  expect(doc, `the TNG fixture's "${title}" page`).toBeTruthy();
  return doc!.document_uuid;
}

test("a link to another page opens that page in the tab, and Back returns", async ({ page }) => {
  const resp = await page.request.get("/applet/unified_grid_and_search_index/docs");
  expect(resp.ok()).toBe(true);
  const docs = (await resp.json()) as Doc[];
  const from = await pageTitled(docs, "Shift Roster");
  const to = await pageTitled(docs, "Bridge Operations Handbook");

  await page.goto(`/name/node/${from}`);
  const link = page
    .frameLocator("iframe.doc-frame")
    .locator(`a[href="datalib:node/${to}"]`)
    .first();
  await expect(link, "the page links the handbook by its name").toBeAttached({
    timeout: 10_000,
  });
  await link.click();

  const opened = cardOf(page, `documentView(${JSON.stringify(to)}`);
  await expect(opened).toBeVisible({ timeout: 10_000 });
  await expect(opened).toContainText("Bridge Operations Handbook");
  await expect(cardOf(page, `documentView(${JSON.stringify(from)}`)).toHaveCount(0);
  await backButton(page).click();
  await expect(cardOf(page, `documentView(${JSON.stringify(from)}`)).toBeVisible();
});
