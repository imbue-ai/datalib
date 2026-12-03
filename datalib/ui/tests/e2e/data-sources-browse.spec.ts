// Browse, from a row on the Manage screen to the rows it stands for.
//
// The chain this covers is the point of the button, and no unit test can
// reach it: a group row knows its id and type, the button writes a card
// source naming both, the router carries that source in the URL, the
// card compiles it, and the grid comes back holding one source's rows
// with that type's columns. Every link is in a different file.

import { test, expect, type Page } from "@playwright/test";
import {
  fillConfigEditor,
  cardOf,
  expandGroup,
  type GridApi,
  MANAGE_WITH_CONFIG,
  pipelineRow,
  savedConfig,
  SEARCH_ROWS,
  searchAndAwaitResults,
  searchHeader,
  shownCards,
  TABLE_ROWS,
  expectSyncEverything,
  SAVE_ANSWERED,
} from "./grid-helpers";

const ROWS = TABLE_ROWS;
const SEARCH = '[data-testid="search-input"]';

/// The fixture root declares every rendered source (`slack`, `github`,
/// … — see `materialize_tng_root.sh`), so the positive cases browse
/// what is already there. The negative case is not in the fixture: a
/// `media` source with no `render_markdown` step, as a config written
/// before download-only providers got one still has. Its folder is the
/// scan tree the materializer puts in the root: a save checks the params
/// a sync would get, and an ingest has to say where it reads from.
const groups = (config: string) => `
[[groups]]
id = "media"
type = "media"

[[steps]]
id = "media/ingest"
command = "datalib-step run ingest media"

[steps.params.fswalk]
path = "${dataRoot(config)}/file_inventory_scan"
`;

function dataRoot(config: string): string {
  const root = /^data_root = "(.*)"$/m.exec(config)?.[1];
  if (!root) throw new Error(`no data_root in the saved config:\n${config}`);
  return root;
}

/// The painted values of one column of the search grid, retried until
/// the grid has them.
///
/// `allInnerTexts()` is a single sample. Waiting for the first row only
/// says the grid has started painting — cells fill a frame or more
/// later, so a read right after it can come back empty and the
/// assertion fails on a grid that is about to be right. Poll the
/// derived answer instead of the raw cells.
function columnValues(page: Page, colId: string) {
  return page.locator(`${SEARCH_ROWS} [col-id="${colId}"]`).allInnerTexts();
}

async function openManage(page: Page) {
  await page.goto(MANAGE_WITH_CONFIG);
  await expectSyncEverything(page);
  await page.locator(ROWS).first().waitFor({ timeout: 10_000 });
}

async function writeConfig(page: Page, text: string): Promise<void> {
  await openManage(page);
  await fillConfigEditor(page, text);
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByText("Saved the config.")).toBeVisible({ timeout: SAVE_ANSWERED });
}

/// The Browse button on a group's row. Group rows carry `group:<id>` as
/// their row key (`groupRow` in the helpers), which beats matching on the
/// Name cell — that cell also renders the directory name beside the
/// label.
const groupRowOf = (page: Page, groupId: string) =>
  page.locator(`${ROWS}[data-key="group:${groupId}"]`);
const browseButton = (page: Page, groupId: string) =>
  groupRowOf(page, groupId).getByRole("button", { name: /^Browse/ });

const viewTab = (page: Page, name: string) =>
  shownCards(page).getByRole("tab", { name, exact: true });

/// Click Browse, wait until the card is up, then show its table, whose
/// columns the tests below are about. A source's Browse opens on the
/// list; the index group's is the plain search, on the view picked last.
///
/// The search box belongs to the card and to nothing else, so it is
/// the honest signal that the navigation landed; the card's grid has
/// its own rows to wait on.
async function browse(page: Page, groupId: string, expectQuery: string) {
  await browseButton(page, groupId).click();
  await expect(page.locator(SEARCH)).toBeVisible({ timeout: 30_000 });
  await expect(page.locator(SEARCH)).toHaveAttribute("data-query", expectQuery);
  if (groupId !== "unified_grid_and_search_index") {
    await expect(viewTab(page, "List and preview")).toHaveAttribute("aria-selected", "true");
  }
  await viewTab(page, "Table").click();
  await page.locator(SEARCH_ROWS).first().waitFor({ timeout: 30_000 });
}

// Captured before this spec edits it and put back afterwards even on
// failure — leaving sources in the config would take later specs down.
let original = "";

test.beforeEach(async ({ page, request }) => {
  await openManage(page);
  original = await savedConfig(request);
  await writeConfig(page, `${original.replace(/\s*$/, "")}\n${groups(original)}`);
});

test.afterEach(async ({ page }) => {
  if (original) await writeConfig(page, original);
});

test("a source's row opens that source, with its type's columns", async ({ page }) => {
  test.setTimeout(120_000);
  await openManage(page);
  await browse(page, "slack", "source:slack is:document");

  // The browse is a card of its own, on that source's query.
  await expect(cardOf(page, "source:slack")).toBeVisible();

  // The card is named for what it holds, not for its query, and keeps
  // that name while the person searches inside it (checked below).
  const name = page.locator(".ct-main .ct-card-title").last();
  await expect(name).toHaveText(/ documents$/);

  // Every row came from this source, and every row is a document: one
  // per thread, not the messages inside them, and a card for each
  // person under the workspace's People. The first fact leaves one value
  // in its column — Source — and the adaptive rule drops a column with
  // one value, so it is not on screen; Kind is, with a thread's kind and
  // a card's (`Contact`). The storage rows sit in this source's directory
  // but are filed under datalib, so a browse of the source is the
  // source's data — see docs/dev/grid_rows.md. A thread in a channel
  // reads as its first line, with no #; a thread in a DM, named by its
  // people, and a person's card, as their chips.
  await expect
    .poll(async () => {
      const subjects = await page
        .locator(`${SEARCH_ROWS} [col-id="subject_ref"]`)
        .evaluateAll((cells) =>
          cells.map((c) =>
            c.querySelector('a.chip[data-handle^="slack:"]')
              ? "people"
              : (c as HTMLElement).innerText.trim() === ""
                ? "empty"
                : (c as HTMLElement).innerText.trim().startsWith("#")
                  ? "sigil"
                  : "named",
          ),
        );
      return (
        subjects.includes("named") &&
        subjects.includes("people") &&
        !subjects.includes("empty") &&
        !subjects.includes("sigil")
      );
    })
    .toBe(true);
  // The grid paints only the rows in view, and a card has no date, so
  // the cards may be below them: the column showing is what says there
  // are two kinds, and every row painted is one of them.
  await expect(searchHeader(page, "source_ref")).toHaveCount(0);
  await expect(searchHeader(page, "kind")).toBeVisible();
  await expect
    .poll(async () => {
      const kinds = await columnValues(page, "kind");
      return kinds.length > 0 && kinds.every((k) => ["Contact", "Slack Thread"].includes(k.trim()));
    })
    .toBe(true);

  // The messages are one chip-delete away: drop `is:document` and the
  // Kind column earns its place back, with the thread's rows under it.
  await searchAndAwaitResults(page, "source:slack");
  await expect
    .poll(async () => {
      const kinds = await columnValues(page, "kind");
      return kinds.length > 0 && kinds.every((k) => /^Slack /.test(k.trim()));
    })
    .toBe(true);
  await expect.poll(() => columnValues(page, "kind")).toContain("Slack Message");
  await expect(name).toHaveText(/ documents$/);

  // Slack's preset: the subject (a channel or DM) and an author, and no
  // Project or Channel — a chat is filed nowhere but its conversation,
  // and a column of empty cells is what a preset exists to prevent.
  await expect(searchHeader(page, "subject_ref")).toBeVisible();
  await expect(searchHeader(page, "channel")).toHaveCount(0);
  await expect(searchHeader(page, "author_ref")).toBeVisible();
  await expect(searchHeader(page, "project")).toHaveCount(0);
});

/// A Browse once opened on the table, where a click only selects a row,
/// so a person who clicked a result saw nothing happen.
test("a Browse opens on the list, and a click shows the document", async ({ page }) => {
  test.setTimeout(120_000);
  await openManage(page);
  await browseButton(page, "slack").click();
  await expect(page.locator(SEARCH)).toHaveAttribute("data-query", "source:slack is:document", {
    timeout: 30_000,
  });
  await expect(viewTab(page, "List and preview")).toHaveAttribute("aria-selected", "true");
  const first = shownCards(page)
    .getByRole("list", { name: "Results" })
    .locator(".sc-result")
    .first();
  await first.click();
  await expect(
    shownCards(page).getByRole("region", { name: "Preview" }).locator(".chat-preview").first(),
  ).toBeVisible({ timeout: 30_000 });
});

test("a different type gets a different column set", async ({ page }) => {
  test.setTimeout(120_000);
  await openManage(page);
  await browse(page, "github", "source:github is:document");

  // GitHub's preset is an author and the repo the row belongs to, and
  // no channel — the opposite pair to Slack's, from the same fixture.
  // Only `author` is asserted on screen: this library holds one
  // repository, so every row agrees on `project` and the adaptive rule
  // trims it. A preset is a ceiling, not a fixed set — and the two PRs
  // share an author too, so the column shows once the review comments
  // are back in the grid.
  await searchAndAwaitResults(page, "source:github");
  await expect(searchHeader(page, "author_ref")).toBeVisible();
  await expect(searchHeader(page, "channel")).toHaveCount(0);
});

test("the index group browses every source", async ({ page }) => {
  test.setTimeout(120_000);
  await openManage(page);
  // No source filter: the index group's browse is every source's
  // documents at once, the grid the app opens on.
  await browse(page, "unified_grid_and_search_index", "is:document");

  // The column that separates sources is the one that earns its place
  // here — the opposite of a per-source browse: the rows come from more
  // than one source, so the adaptive rule keeps it. Asked of the grid's
  // rows rather than the painted cells, which are only the few in view.
  // The query itself is already asserted by `browse` above.
  await expect
    .poll(async () => {
      const rows = await page.evaluate(() =>
        (window as unknown as { __fwGridApi: GridApi }).__fwGridApi.rows(),
      );
      return new Set(rows.map((r) => r.source_id)).size;
    })
    .toBeGreaterThan(1);
  await expect(searchHeader(page, "source_ref")).toBeVisible();
});

test("a step's row opens its source, as its group's row does", async ({ page }) => {
  test.setTimeout(120_000);
  await openManage(page);
  await expandGroup(page, "slack");
  const step = pipelineRow(page, "slack/render_markdown").getByRole("button", {
    name: /^Browse/,
  });
  await expect(step).toBeEnabled();
  await step.click();
  await expect(page.locator(SEARCH)).toBeVisible({ timeout: 30_000 });
  await expect(page.locator(SEARCH)).toHaveAttribute("data-query", "source:slack is:document");
  await expect(cardOf(page, "source:slack")).toBeVisible();
});

/// A source with no render step has no rows at all — not even the
/// storage rows, which render is what emits. The button says so rather
/// than opening an empty grid onto a source that looks broken.
test("a download-only source cannot be browsed", async ({ page }) => {
  await openManage(page);
  const media = browseButton(page, "media");
  await expect(media).toBeDisabled();
  await expect(media).toHaveAttribute("title", /no render step/);
  // Its step says the same thing, not something of its own.
  await expandGroup(page, "media");
  const step = pipelineRow(page, "media/ingest").getByRole("button", { name: /^Browse/ });
  await expect(step).toBeDisabled();
  await expect(step).toHaveAttribute("title", /no render step/);
});
