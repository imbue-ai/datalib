// A page links another page by its `datalib:doc/…` name
// (datalib/backend/uri/README.md), and a plain click on that link in the
// document opens the other page beside the one it is in. The TNG Notion
// pages link each other: "Shift Roster" names "Bridge Operations Handbook".

import { test, expect } from "@playwright/test";

import { cardOf } from "./grid-helpers";

type Doc = { document_uuid: string; title: string | null };

async function docTitled(docs: Doc[], title: string): Promise<string> {
  const doc = docs.find((d) => d.title === title);
  expect(doc, `the TNG fixture's "${title}" page`).toBeTruthy();
  return doc!.document_uuid;
}

test("a link to another page opens that page beside this one", async ({ page }) => {
  const resp = await page.request.get("/applet/unified_grid_and_search_index/docs");
  expect(resp.ok()).toBe(true);
  const docs = (await resp.json()) as Doc[];
  const from = await docTitled(docs, "Shift Roster");
  const to = await docTitled(docs, "Bridge Operations Handbook");

  await page.goto(`/name/doc/${from}`);
  const link = page.frameLocator("iframe.doc-frame").locator(`a[href="datalib:doc/${to}"]`).first();
  await expect(link, "the page links the handbook by its name").toBeAttached({
    timeout: 10_000,
  });
  await link.click();

  const opened = cardOf(page, `documentView(${JSON.stringify(to)}`);
  await expect(opened).toBeVisible({ timeout: 10_000 });
  await expect(opened).toContainText("Bridge Operations Handbook");
  await expect(cardOf(page, `documentView(${JSON.stringify(from)}`)).toBeVisible();
});
