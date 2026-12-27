// What a broken `config.toml` does to the app — and, just as much,
// what it must *not* do.
//
// Both are driven by writing the file directly rather than through
// `PUT /api/config`, and that is deliberate on two counts. The PUT
// refuses a bad config on purpose, so it cannot reach either state.
// And a hand-edit — an agent, `$EDITOR`, a `git checkout` — is exactly
// how a running install gets here, which is the case the gate has to
// survive: it must appear *and disappear* while the app is open, with
// no reload. `watch.rs` reports the write as `config_changed`; `App.vue`
// re-checks on it.
import { test, expect, type Page } from "@playwright/test";
import {
  MENU_DISABLED,
  cardOf,
  expectSyncEverything,
  nameCell,
  rowMenuEntry,
  SAVE_ANSWERED,
} from "./grid-helpers";
import { readFileSync, writeFileSync } from "node:fs";

// Declared locally rather than pulling in @types/node — same reason as
// api-token.spec.ts: tsconfig's `types` is deliberately narrow.
declare const process: { env: Record<string, string | undefined> };

/// This spec's own data root. It is in `CONFIG_MUTATING`, so
/// `playwright.config.ts` materialized a root for it and pointed this
/// project's `baseURL` at the backend on it — which is what lets the
/// spec write the file underneath a running server without any other
/// spec noticing.
function dataRoot(): string {
  const sandboxes = JSON.parse(process.env.DATALIB_TEST_E2E_SANDBOXES ?? "[]") as {
    spec: string;
    root: string;
  }[];
  const mine = sandboxes.find((s) => s.spec === "config-error");
  if (!mine) throw new Error("config-error is not in CONFIG_MUTATING");
  return mine.root;
}

const configPath = () => `${dataRoot()}/config.toml`;
const readConfig = () => readFileSync(configPath(), "utf8");
const writeConfig = (text: string) => writeFileSync(configPath(), text);

const toolbar = (page: Page) => page.getByRole("searchbox", { name: "Search your data" });
const gate = (page: Page) => page.locator(".cfg-error");

let original = "";

test.beforeEach(() => {
  original = readConfig();
});

// Restored on failure too — this spec breaks the file on purpose, and a
// root left broken would fail every later test in this project with the
// blocking screen instead of the real reason.
test.afterEach(async ({ page }) => {
  if (original) writeConfig(original);
  await page.goto("/data_sources");
  await expect(gate(page)).toHaveCount(0);
});

test("a broken entry costs that entry, and nothing else", async ({ page, request }) => {
  // A step the loader must reject, appended to a config that is
  // otherwise entirely fine. `title` is the exact key from 00633dd5.
  writeConfig(
    `${original}\n[[steps]]\nid = "broken/ingest"\n` + `command = "fetch-pdf"\ntitle = "nope"\n`,
  );

  // The server still reads a usable config: it is a config (`parsed_ok`),
  // the app can serve its views (`app_ready`), and it says precisely
  // what it dropped.
  const cfg = await (await request.get("/api/config")).json();
  expect(cfg.parsed_ok).toBe(true);
  expect(cfg.app_ready).toBe(true);
  expect(cfg.diagnostics).toHaveLength(1);
  expect(cfg.diagnostics[0].severity).toBe("rejected");
  expect(cfg.diagnostics[0].entry.id).toBe("broken/ingest");
  expect(cfg.diagnostics[0].message).toContain("title");

  // The applet the whole app runs on is untouched: one broken entry costs
  // that entry, not the app. The assertion that matters most.
  const search = await request.get("/applet/unified_grid_and_search_index/search?q=&limit=1");
  expect(search.status()).toBe(200);

  await page.goto("/data_sources");
  await expectSyncEverything(page);
  // No gate, and the app is fully navigable.
  await expect(gate(page)).toHaveCount(0);
  await expect(toolbar(page)).toBeVisible();

  // The dropped entry is on its own row, saying why — not missing, and
  // not wearing a status from some earlier run.
  const row = page.locator('.tg-grid .slick-row[data-key="broken/ingest"]');
  await expect(row).toBeVisible();
  await expect(row.locator('[col-id="status"] .tg-status')).toHaveAttribute(
    "title",
    /Not loaded.*title/,
  );
  // And the banner above the table says how many, so a dropped row
  // cannot be scrolled past unnoticed.
  await expect(page.getByText("entry isn’t in the pipeline")).toBeVisible();
});

test("a config warning drops nothing, and the System row counts it", async ({ page }) => {
  // A group with nothing under it loads, with a warning. No entry's row
  // is dropped, so the System row's count is the only place the warning
  // shows.
  writeConfig(`${original}\n[[groups]]\nid = "lonely"\n`);

  await page.goto("/data_sources");
  await expectSyncEverything(page);
  await expect(gate(page)).toHaveCount(0);
  const warning = nameCell(page, "system").locator(".tg-chip-warning");
  await expect(warning).toHaveText("1");
  await expect(warning).toHaveAttribute("title", /"lonely" has no steps/);
  await expect(page.getByText("entry isn’t in the pipeline")).toHaveCount(0);

  // Its words are in the config, so that is what a double-click opens.
  await expect(cardOf(page, "configView(")).toHaveCount(0);
  await warning.dblclick();
  await expect(cardOf(page, "configView(")).toHaveCount(1);
});

test("a step naming a group the config lacks says so on its Edit button", async ({ page }) => {
  // Only reachable by writing the file: the PUT refuses a config that
  // drops an entry. The step's id names a group, so it must not be told
  // it is "outside a group" — the declared groups are what it is missing
  // from, and that is what the disabled button has to say.
  writeConfig(`${original}\n[[steps]]\nid = "ghost/ingest"\ncommand = "datalib-step run ingest"\n`);

  await page.goto("/data_sources");
  await expectSyncEverything(page);
  await expect(gate(page)).toHaveCount(0);
  const edit = await rowMenuEntry(
    page,
    page.locator('.tg-grid .slick-row[data-key="ghost/ingest"]'),
    "Edit settings…",
  ).open();
  await expect(edit).toHaveClass(MENU_DISABLED);
  await expect(edit).toHaveAttribute("title", /names a group the config doesn't declare/);
});

test("a file that is not a config blocks the app, and unblocks it live", async ({
  page,
  request,
}) => {
  await page.goto("/data_sources");
  await expectSyncEverything(page);
  await expect(toolbar(page)).toBeVisible();
  await expect(gate(page)).toHaveCount(0);
  // The Manage table's element, marked: the cards wait behind the gate
  // rather than being thrown away, so the same one comes back.
  const table = page.locator(".tg-grid").first();
  await expect(table).toBeVisible();
  await table.evaluate((el) => el.setAttribute("data-probe", ""));

  // Break it under the running app, the way an editor or an agent
  // would. No reload below this line: the gate has to arrive on the
  // `config_changed` the write produces.
  writeConfig("[[steps]]\nid = = \n");

  await expect(gate(page)).toBeVisible();
  await expect(page.getByRole("heading", { name: "This config file can’t be read" })).toBeVisible();
  // The tabs go with it: none of them can do anything now.
  await expect(toolbar(page)).toHaveCount(0);
  // And the screen names the problem and where it is, rather than
  // leaving the user to find it.
  await expect(page.locator(".diags")).toContainText("line 2");

  const cfg = await (await request.get("/api/config")).json();
  expect(cfg.parsed_ok).toBe(false);
  expect(cfg.app_ready).toBe(false);
  expect(cfg.diagnostics[0].severity).toBe("fatal");

  // Fix it in the screen's own editor. This is the whole reason the
  // editor is on the blocking screen: the Manage tab that would
  // otherwise hold it is behind the gate.
  await page.locator("#cfg-editor").fill(original);
  await page.getByRole("button", { name: "Save config" }).click();

  // The gate lifts by itself — no reload — on the save's own refetch,
  // which does not wait for the file watcher to report the write. This
  // direction is the one that is easy to get wrong: the cards behind the
  // gate have to come back as they were.
  await expect(gate(page)).toHaveCount(0, { timeout: SAVE_ANSWERED });
  await expect(toolbar(page)).toBeVisible();
  await expect(
    page.locator(".tg-grid[data-probe]"),
    "the cards were rebuilt behind the gate, losing their state",
  ).toBeVisible();
});

test("a config with no index applet still shows its sources and their syncs", async ({
  page,
  request,
}) => {
  await page.goto("/data_sources");
  await expectSyncEverything(page);
  await expect(toolbar(page)).toBeVisible();
  await expect(page.getByTestId("sidebar-toggle")).toBeVisible();

  // What `datalib-step examples <type> --append --ingest-only` leaves: a
  // config nothing is wrong with, which runs no index.
  const withoutApplet = original.replace(/\n\[\[applets\]\][\s\S]*$/, "\n");
  expect(withoutApplet).not.toContain("[[applets]]");
  writeConfig(withoutApplet);

  // Live: what the applet serves goes, and says why, and the rest stays.
  const strip = page.getByTestId("no-index-strip");
  await expect(strip).toBeVisible();
  await expect(gate(page)).toHaveCount(0);
  await expect(toolbar(page)).toHaveCount(0);
  await expect(page.getByTestId("sidebar-toggle")).toHaveCount(0);

  const cfg = await (await request.get("/api/config")).json();
  expect(cfg.parsed_ok).toBe(true);
  expect(cfg.diagnostics).toEqual([]);
  expect(cfg.app_ready).toBe(true);
  expect(cfg.has_index).toBe(false);

  // Opened on such a config, the app asks the missing applet for nothing,
  // so no error is raised over what the config simply does not have. The
  // search box is up before the config is read, and may ask for its keys.
  const asked: string[] = [];
  page.on("request", (r) => {
    const { pathname } = new URL(r.url());
    if (!pathname.startsWith("/applet/unified_grid_and_search_index/")) return;
    if (!pathname.endsWith("/search/keys")) asked.push(pathname);
  });
  await page.goto("/dashboardView():");
  await expect(strip).toBeVisible();
  await expect(page.locator(".dashboard-head")).toBeVisible();
  await expect(page.locator('section[aria-label="Sources"] .grid-row').first()).toBeVisible();
  await expect(page.locator('section[aria-label="Latest activity"]')).toHaveCount(0);

  // The strip's way to how each sync went: the sources, each with its
  // status and its Sync, and a Browse that says why it is off.
  await strip.getByRole("button", { name: "Sources" }).click();
  await expectSyncEverything(page);
  const row = page.locator('.tg-grid .slick-row[data-key^="group:"]').first();
  await expect(row.locator('[col-id="status"] .tg-status')).toBeVisible();
  await strip.getByRole("button", { name: "Log" }).click();
  await expect(cardOf(page, "logView(")).toHaveCount(1);
  expect(asked).toEqual([]);
  await expect(page.locator(".datalib-toast")).toHaveCount(0);

  // And back, with no reload, once the config runs it again.
  writeConfig(original);
  await expect(strip).toHaveCount(0);
  await expect(toolbar(page)).toBeVisible();
  await expect(page.getByTestId("sidebar-toggle")).toBeVisible();
});
