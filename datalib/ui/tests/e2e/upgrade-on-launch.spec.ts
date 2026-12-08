// What a launch on an upgraded root shows (dag/README.md §"Upgrading a root"):
// the library, open throughout, and the upgrade pill saying how far it has
// got while every step's command runs with `--prepare` appended and while
// the steps it found in another shape re-run, which the server starts by
// itself; then the pill for a source the pass could not update. The server's side —
// which steps it runs `--prepare` on, the pass before any sync, the
// re-runs it opens — is the Rust tests'; here
// `/api/config`'s `upgrade` is set to each state in turn.

import { test, expect, type Page } from "@playwright/test";
import { EVERY_ROW } from "./grid-helpers";

type Upgrade = {
  upgrading: boolean;
  migrating: boolean;
  settled: boolean;
  steps: { step: string; state: string; error: string | null }[];
  rerender: string[];
  request: string | null;
};

// A card on screen (the pinned Manage, say) may still be reading the
// config when a test ends; its stubbed answer then has no test to go to.
test.afterEach(async ({ page }) => {
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

async function launchWith(page: Page, upgrade: Upgrade) {
  await page.route("**/api/config", async (route) => {
    if (route.request().method() !== "GET") return route.fallback();
    const real = await route.fetch();
    const json = { ...(await real.json()), upgrade };
    await route.fulfill({ response: real, json });
  });
  await page.goto("/");
}

const MIGRATING: Upgrade = {
  upgrading: true,
  migrating: true,
  settled: false,
  steps: [
    { step: "enterprise-mail/ingest", state: "done", error: null },
    { step: "enterprise-mail/render_markdown", state: "done", error: null },
    { step: "holodeck-slack/ingest", state: "done", error: null },
    { step: "holodeck-slack/render_markdown", state: "running", error: null },
    { step: "ten-forward/ingest", state: "waiting", error: null },
  ],
  rerender: [],
  request: null,
};

const RERUNNING: Upgrade = {
  upgrading: true,
  migrating: false,
  settled: true,
  steps: [{ step: "enterprise-mail/ingest", state: "done", error: null }],
  rerender: [
    "enterprise-mail/render_markdown",
    "ten-forward/render_markdown",
    "unified_grid_and_search_index/unified_grid_and_search_index",
  ],
  request: "up",
};

const searchbox = (page: Page) => page.getByRole("searchbox", { name: "Search your data" });

test("the pass leaves the library open, and the pill says how each source is going", async ({
  page,
}) => {
  await launchWith(page, MIGRATING);
  await expect(searchbox(page)).toBeVisible();
  // Every launch runs a pass; the warning waits for it to find a re-run.
  await expect(page.getByTestId("upgrade-strip")).toHaveCount(0);
  await page.getByRole("button", { name: "Updating data · 1 of 3" }).click();
  const menu = page.getByRole("dialog", { name: "Updating data · 1 of 3" });
  await expect(menu).toContainText("may be incomplete");
  // One row per source, however many steps it has; a source is done
  // when every step of it is.
  const rows = menu.locator(".pass-list li");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("enterprise-mail");
  await expect(rows.nth(0)).toContainText("Done");
  await expect(rows.nth(1)).toContainText("Updating");
  await expect(rows.nth(2)).toContainText("Waiting");
  // A running upgrade's pill offers nothing to dismiss.
  await expect(menu.getByRole("button", { name: "Dismiss" })).toHaveCount(0);
});

test("after the pass, the pill follows the re-runs the server started, asking nothing", async ({
  page,
}) => {
  let posted = 0;
  await page.route("**/api/requests", async (route) => {
    if (route.request().method() === "POST") posted += 1;
    await route.fallback();
  });
  // Without the Sources card's rows, the pill names each source of the
  // re-run; the rows' progress is `pass_pill.test.ts`'s.
  await page.route("**/api/manage/rows", (route) => route.abort());
  await launchWith(page, RERUNNING);
  await expect(searchbox(page)).toBeVisible();
  await expect(page.getByTestId("upgrade-strip")).toHaveText(
    /results in the app may be incomplete or broken/,
  );
  const label = "Updating · re-running 3 sources";
  await page.getByRole("button", { name: label }).click();
  const menu = page.getByRole("dialog", { name: label });
  await expect(menu.locator(".pass-list li")).toHaveText([
    /enterprise-mail.*Re-running/,
    /ten-forward.*Re-running/,
    /Search index.*Re-running/,
  ]);
  await expect(menu).toContainText("search may be incomplete");
  await expect(menu).toContainText("Nothing is downloaded");
  expect(posted).toBe(0);
});

test("a re-run left owed is offered again, with Sources", async ({ page }) => {
  await launchWith(page, { ...RERUNNING, request: null });
  await expect(page.getByTestId("upgrade-strip")).toBeVisible();
  await page.getByRole("button", { name: "3 sources to re-run" }).click();
  const menu = page.getByRole("dialog", { name: "3 sources to re-run" });
  await expect(menu.getByRole("button", { name: "Re-run now" })).toBeVisible();
  await expect(menu.getByRole("button", { name: "Open Sources" })).toBeVisible();
});

test("a step the pass could not ask turns the pill red, not a dialog, until dismissed", async ({
  page,
}) => {
  await launchWith(page, {
    upgrading: false,
    migrating: false,
    settled: true,
    steps: [
      { step: "enterprise-mail/ingest", state: "failed", error: "no datalib-step" },
      { step: "holodeck-slack/ingest", state: "done", error: null },
    ],
    rerender: [],
    request: null,
  });
  await expect(searchbox(page)).toBeVisible();
  await expect(page.getByTestId("upgrade-strip")).toHaveCount(0);

  const pill = page.getByRole("button", { name: "1 source could not be updated" });
  await pill.click();
  const menu = page.getByRole("dialog", { name: "1 source could not be updated" });
  await expect(menu).toContainText("1 of 2 sources are up to date");
  // Only what failed is listed, with its reason.
  await expect(menu.locator(".pass-list li")).toHaveCount(1);
  await expect(menu.locator(".pass-list li")).toContainText("enterprise-mail");
  await expect(menu.locator(".pass-list li")).toContainText("no datalib-step");
  await menu.getByRole("button", { name: "Dismiss" }).click();
  await expect(pill).toHaveCount(0);
});

/** An upgrade's rebuild refuses every read of the index, and each refused
 *  search was a sticky toast of its own, over a library the line under
 *  the toolbar already said was being updated. */
test("an error while the upgrade runs turns its line red, not a toast", async ({ page }) => {
  const refused =
    "structured search: unified_grid_and_search_index/db.sqlite is in another shape than this build reads";
  await page.route("**/applet/unified_grid_and_search_index/search?**", async (route) => {
    const real = await route.fetch();
    await route.fulfill({ response: real, json: { ...(await real.json()), errors: [refused] } });
  });
  await page.route("**/api/config", async (route) => {
    if (route.request().method() !== "GET") return route.fallback();
    const real = await route.fetch();
    await route.fulfill({ response: real, json: { ...(await real.json()), upgrade: RERUNNING } });
  });
  await page.goto(EVERY_ROW);

  const strip = page.getByTestId("upgrade-strip");
  const errors = strip.getByRole("button", { name: "1 error while it runs" });
  await expect(errors).toBeVisible();
  await expect(strip).toHaveClass(/datalib-upgrade-strip--errors/);
  await expect(page.locator(".datalib-toast")).toHaveCount(0);
  await errors.click();
  await expect(strip.getByRole("listitem")).toHaveText([refused]);
});
