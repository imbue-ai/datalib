// A document's problems banner shows its first few lines and folds the
// rest away: eighteen "not in the export" lines once pushed a group
// chat's body off the pane.
//
// The document's problems are stubbed: the fixture holds no document
// with that many.

import { test, expect } from "@playwright/test";
import { docBody, EVERY_ROW, SEARCH_ROWS, openRowByUuid } from "./grid-helpers";

const PROBLEMS = Array.from({ length: 8 }, (_, i) => ({
  problem_uuid: `00000000-0000-4000-8000-0000000f01d${i}`,
  severity: "warning",
  stage: "fetch",
  outcome: "skipped",
  reason: "not_found",
  field: null,
  rule: null,
  sample: `File-${i}.jpg is not in the export`,
  item_uuid: null,
  first_seen_at_utc: "2026-01-01T00:00:00Z",
}));

test.afterEach(({ page }) => page.unrouteAll({ behavior: "ignoreErrors" }));

test("a long problems list folds past its first lines", async ({ page }) => {
  const resp = await page.request.get("/applet/unified_grid_and_search_index/search?q=&limit=1000");
  expect(resp.ok()).toBeTruthy();
  const { rows } = (await resp.json()) as {
    rows: { uuid: string; markdown_uuid: string | null; message_index: number | null }[];
  };
  const pick = rows.find((r) => r.message_index != null && r.markdown_uuid);
  expect(pick, "the fixture has a message row").toBeDefined();

  const chat = `/applet/unified_grid_and_search_index/chat/${pick!.markdown_uuid}`;
  await page.route(
    (url) => url.pathname === chat,
    async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as { problems?: unknown[]; errors?: unknown[] };
      body.problems = PROBLEMS;
      body.errors = [];
      await route.fulfill({ response, json: body });
    },
  );

  await page.goto(EVERY_ROW);
  await expect(page.locator(SEARCH_ROWS).first()).toBeVisible({ timeout: 15_000 });
  await openRowByUuid(page, pick!.uuid);
  const card = page.locator(`.chat-preview[data-markdown-uuid="${pick!.markdown_uuid}"]`);
  await expect(docBody(card)).toBeVisible();

  const lines = card.locator(".problems [data-problem-uuid]");
  const fold = card.locator(".problem-fold-button");
  await expect(lines).toHaveCount(3);
  await expect(fold).toHaveText("Show 5 more");

  await fold.click();
  await expect(lines).toHaveCount(8);
  await expect(fold).toHaveText("Show fewer");

  await fold.click();
  await expect(lines).toHaveCount(3);
});
