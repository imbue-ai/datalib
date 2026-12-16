// An open document follows the index. Its body and its problems banner
// are both read from the index, and a card that fetched them once kept
// showing an error a later render had already cleared.
//
// The live stream is stubbed here: nothing in the fixture commits to
// the index on cue, and the frame is all the card listens for.

import { test, expect } from "@playwright/test";
import { docBody, EVERY_ROW, SEARCH_ROWS, openRowByUuid, stubStream } from "./grid-helpers";

const PROBLEM = {
  uuid: "00000000-0000-4000-8000-00000000d0c5",
  severity: "error",
  code: "render_failed",
  message: "This document could not be rendered",
  item_uuid: null,
  first_seen_at: "2026-01-01T00:00:00Z",
  muted: false,
};

test.afterEach(({ page }) => page.unrouteAll({ behavior: "ignoreErrors" }));

test("an index commit clears a problem the open document no longer has", async ({ page }) => {
  const resp = await page.request.get("/applet/unified_grid_and_search_index/search?q=&limit=1000");
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as {
    rows: {
      uuid: string;
      document_uuid: string | null;
      is_document: boolean;
      above_uuid: string | null;
    }[];
  };
  const pick = rows.find(
    (r) => r.document_uuid && !r.is_document && r.above_uuid === r.document_uuid,
  );
  expect(pick, "the fixture has a message row").toBeDefined();

  const commit = await stubStream(page);
  let stale = true;
  const chat = `/applet/unified_grid_and_search_index/doc/${pick!.document_uuid}`;
  await page.route(
    (url) => url.pathname === chat,
    async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as { problems?: unknown[] };
      if (stale) body.problems = [PROBLEM, ...(body.problems ?? [])];
      await route.fulfill({ response, json: body });
    },
  );

  await page.goto(EVERY_ROW);
  await expect(page.locator(SEARCH_ROWS).first()).toBeVisible({ timeout: 15_000 });
  await openRowByUuid(page, pick!.uuid);
  const card = page.locator(`.chat-preview[data-document-uuid="${pick!.document_uuid}"]`);
  await expect(docBody(card)).toBeVisible();
  const banner = card.locator(`[data-problem-uuid="${PROBLEM.uuid}"]`);
  await expect(banner).toBeVisible();

  stale = false;
  commit();
  await expect(banner).toHaveCount(0, { timeout: 10_000 });
  await expect(docBody(card)).toBeVisible();
});
