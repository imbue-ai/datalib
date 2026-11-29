// The unified grid and search index grid's "Source" column, and the `source:`
// filter behind it.
//
// The column answers which *configured source* a row came from, led by
// the mark of the service it mirrors. Two Slack workspaces share the
// mark and are two sources. The value on the row is the source's id
// (`grid_rows.source_id`); the text in the cell is the
// `name` that source's steps declare in config.toml, joined
// client-side. That join is the thing worth an end-to-end test — it
// crosses the backend, the config file and the grid, and it is the
// reason renaming a source never needs a re-index.
import { test, expect, type Page } from "@playwright/test";
import {
  fillConfigEditor,
  GRID,
  actOnRowByUuid,
  searchAndAwaitResults,
  MANAGE_WITH_CONFIG,
  savedConfig,
  expectSyncEverything,
  SAVE_ANSWERED,
} from "./grid-helpers";

const SOURCE_CELLS = '.grid-box .slick-row [col-id="source_ref"]';

/// The distinct, non-empty names in the Source column, in set order: a
/// source's chip's name, without the problem counts after it, or the
/// cell's text where it holds no chip (Datalib's own rows).
async function distinctSourceCells(page: Page): Promise<string[]> {
  const seen = await page
    .locator(SOURCE_CELLS)
    .evaluateAll((cells) =>
      cells.map((c) => (c.querySelector(".chip-text") ?? c).textContent ?? ""),
    );
  return [...new Set(seen.map((t) => t.trim()).filter(Boolean))];
}

async function openGrid(page: Page) {
  await page.goto(GRID);
  await page.locator(".grid-box .slick-row").first().waitFor({ timeout: 10_000 });
}

/// Replace config.toml through the Manage screen's Advanced editor,
/// which PUTs through the same validating endpoint everything else uses.
async function writeConfig(page: Page, text: string): Promise<void> {
  await page.goto(MANAGE_WITH_CONFIG);
  await expectSyncEverything(page);
  await fillConfigEditor(page, text);
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByText("Saved the config.")).toBeVisible({ timeout: SAVE_ANSWERED });
}

// Captured before the test edits it and put back afterwards even when
// the test fails. Restoring inline at the end would mean one failing
// assertion here leaves a source in the config and takes every later
// spec down with it.
let original = "";

test.beforeEach(async ({ page, request }) => {
  await page.goto(MANAGE_WITH_CONFIG);
  await expectSyncEverything(page);
  original = await savedConfig(request);
});

test.afterEach(async ({ page }) => {
  if (original) await writeConfig(page, original);
});

test("the Source column shows the configured name, and source: filters by id", async ({
  page,
  request,
}) => {
  // Two config writes plus five searches, any of which may land after
  // an applet restart and pay a model load — see `SEARCH_TIMEOUT`.
  test.setTimeout(210_000);

  // --- With no name in the config, the column falls back to the id --
  // Read off one of the source's own rows, brought into view: the grid
  // paints only the rows in view, and which those are is the sort's
  // business, not this test's.
  const slackRow = (await (
    await request.get("/applet/unified_grid_and_search_index/search?q=source:slack&limit=1")
  ).json()) as { rows: { uuid: string }[] };
  expect(slackRow.rows.length, "the fixture has slack rows").toBe(1);
  await openGrid(page);
  const cellText = await actOnRowByUuid(
    page,
    slackRow.rows[0].uuid,
    (row) => row.locator('[col-id="source_ref"] .chip-text').innerText({ timeout: 3_000 }),
    "source_ref",
  );
  expect(cellText.trim()).toBe("slack");

  // --- `source:` narrows to one source --------------------------
  // Every visible cell must read `slack` — the filter is equality on
  // `source_id`, not a substring match on anything.
  await searchAndAwaitResults(page, "source:slack");
  await expect(page.locator(SOURCE_CELLS).first()).toBeVisible();
  await expect.poll(() => distinctSourceCells(page)).toEqual(["slack"]);

  // A stanza that exists in the fixture but isn't the one asked for
  // must be excluded, so the filter is provably doing work.
  await searchAndAwaitResults(page, "source:claude-api");
  await expect.poll(() => distinctSourceCells(page)).toEqual(["claude-api"]);

  // Datalib's own rows — every source's storage report — are filed
  // under `datalib` rather than the source they measure, which is why
  // neither search above turned one up. They have their own bucket,
  // and the column spells it out.
  await searchAndAwaitResults(page, "source:datalib");
  await expect.poll(() => distinctSourceCells(page)).toEqual(["Datalib"]);

  // --- A name in the config changes the column's text --------------
  // The fixture root already declares `slack` (see
  // `materialize_tng_root.sh`); this gives that entry a name.
  const slackGroup = '[[groups]]\nid = "slack"\n';
  expect(original).toContain(slackGroup);
  await writeConfig(page, original.replace(slackGroup, `${slackGroup}name = "Work Slack"\n`));

  await openGrid(page);
  await searchAndAwaitResults(page, "source:slack");
  await expect.poll(() => distinctSourceCells(page)).toEqual(["Work Slack"]);

  // The filter token still carries the id, not the name: the index has
  // never heard of names, and two sources may share one.
  await searchAndAwaitResults(page, 'source:"Work Slack"');
  await expect(page.locator(SOURCE_CELLS)).toHaveCount(0);
});
