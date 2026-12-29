// A search result opens where its quote is: a long event whose
// description holds the word typed opened at its first line, with the
// description far below the pane.

import { test, expect, type Page } from "@playwright/test";
import { cardOf } from "./grid-helpers";

// Short, so the event's page is longer than the pane.
test.use({ viewport: { width: 1200, height: 420 } });

type Row = { document_uuid: string; snippet: string; quoted_at?: object };

const QUERY = "gagh semantic:off";
const QUOTED = "no one serve gagh";

/// What the open document marks as quoted, and whether it is in sight.
const quoted = (page: Page) =>
  page
    .locator("iframe.doc-frame")
    .last()
    .evaluate((el: HTMLIFrameElement) => {
      const win = el.contentWindow as Window & typeof globalThis;
      const [range] = win.CSS.highlights.get("quoted") ?? [];
      if (!range) return null;
      const { top, bottom } = (range as Range).getBoundingClientRect();
      return { says: range.toString(), inSight: top >= 0 && bottom <= win.innerHeight };
    });

test("a result opens at the words it quotes, marked", async ({ page, request }) => {
  const resp = await request.get(
    `/applet/unified_grid_and_search_index/search?q=${encodeURIComponent(QUERY)}`,
  );
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as { rows: Row[] };
  const row = rows.find((r) => r.snippet.includes(QUOTED));
  expect(row, "the fixture must have an event that says so in its description").toBeTruthy();
  expect(row!.quoted_at).toBeTruthy();

  await page.goto(`/${encodeURIComponent(`searchView(${JSON.stringify({ q: QUERY })})`)}`);
  await page.locator(".sc-result", { hasText: QUOTED }).first().click();
  await expect(cardOf(page, `documentView(${JSON.stringify(row!.document_uuid)}`)).toBeVisible();
  await expect
    .poll(() => quoted(page))
    .toEqual({ says: expect.stringContaining(QUOTED), inSight: true });
  // Saved tabs, links and the run log keep a card's source.
  const source = await cardOf(page, "documentView(").getAttribute("data-card-source");
  expect(source).toContain(JSON.stringify(row!.quoted_at));
  expect(source).not.toContain(QUOTED);
});
