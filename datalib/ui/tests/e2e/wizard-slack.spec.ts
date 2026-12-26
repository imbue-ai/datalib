// Slack: the channel picker and, once DMs are on, the DM picker each
// load their own list — through the same probe and the same grid the
// email and Claude forms use.
import { test, expect, type Page } from "@playwright/test";
import { openAdvanced, reviewToml, row, wizardOf } from "./wizard-helpers";
import {
  fillConfigEditor,
  gotoManageWithConfig,
  groupRow,
  pickRowMenu,
  savedConfig,
  expectSyncEverything,
  SAVE_ANSWERED,
} from "./grid-helpers";
import { probeAsk, probeDone, reportFor, type ProbeAsk } from "./probe-stub";

const wizard = wizardOf;
/// The box a list is typed into, under the answer that shows it.
const typed = (page: Page, heading: string) =>
  row(page, heading).locator(".wiz-listfield > .wiz-input");
const picker = (page: Page, heading: string) => row(page, heading).locator(".pick-grid");
const rows = (page: Page, heading: string) => picker(page, heading).locator(".slick-row");
/// Choosing an answer that shows a list loads it from the workspace.
const answer = (page: Page, name: string) => wizard(page).getByRole("radio", { name }).check();
const tick = (page: Page, heading: string, id: string) =>
  picker(page, heading)
    .locator(`.slick-row[data-key="${id}"] .slick-cell-checkboxsel label`)
    .first()
    .click();

const CHANNELS = "Which channels?";
const DMS = "Direct messages?";

const SLACK_SERVICE = {
  service: "slack",
  auth_options: ["browser", "set"],
  accounts: [{ account: "", credential_type: "token", credential_status: "valid" }],
  error: null,
};

/// What `datalib-step probe slack` prints for a small workspace: every
/// channel the account can see, tagged where it matters, and one row
/// per DM, titled the way the sync will title it.
const SLACK_PROBE = {
  mode: "api",
  account: {
    id: "U_PICARD",
    address: null,
    display_name: "picard in Enterprise",
    message_estimate: null,
  },
  items: [
    {
      path: "bridge",
      kind: "channel",
      title: null,
      role: null,
      messages: null,
      members: 12,
      updated_at: null,
    },
    {
      path: "engineering",
      kind: "channel",
      title: null,
      role: "private",
      messages: null,
      members: 4,
      updated_at: null,
    },
    {
      path: "ten-forward",
      kind: "channel",
      title: null,
      role: "not a member",
      messages: null,
      members: 40,
      updated_at: null,
    },
    {
      path: "D_RIKER",
      kind: "conversation",
      title: "@William Riker",
      role: null,
      messages: null,
      members: null,
      updated_at: null,
    },
    {
      path: "G_AWAYTEAM",
      kind: "conversation",
      title: "@William Riker, Worf",
      role: "group",
      messages: null,
      members: 2,
      updated_at: null,
    },
  ],
  notes: [],
};

let lastProbeRequest: ProbeAsk = {};

const SLACK_LISTS = { channels: ["channel"], conversations: ["conversation"] };

async function stubBackend(page: Page) {
  await page.route("**/api/latchkey/slack", (route) => route.fulfill({ json: SLACK_SERVICE }));
  await page.route("**/api/probe", (route) => {
    lastProbeRequest = probeAsk(route);
    return route.fulfill(probeDone(reportFor(SLACK_PROBE, lastProbeRequest, SLACK_LISTS)));
  });
}

async function openManager(page: Page) {
  await gotoManageWithConfig(page);
  await expectSyncEverything(page);
}

async function pickSlack(page: Page) {
  await page.getByRole("button", { name: "Add source" }).click();
  await page.locator(".wiz-filter").fill("slack");
  await wizard(page)
    .locator(".wiz-tile", { hasText: "Copy channels and DMs from one Slack workspace." })
    .click();
}

let original = "";

test.beforeEach(async ({ page, request }) => {
  lastProbeRequest = {};
  await stubBackend(page);
  await openManager(page);
  original = await savedConfig(request);
});

test.afterEach(async ({ page }) => {
  if (!original) return;
  await openManager(page);
  await fillConfigEditor(page, original);
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByText("Saved the config.")).toBeVisible({ timeout: SAVE_ANSWERED });
});

test("choosing channels loads the picker, and ticking rows writes `channels`", async ({ page }) => {
  await pickSlack(page);

  // Nothing to pick from until the answer asks for a list.
  await expect(picker(page, CHANNELS)).toHaveCount(0);
  await answer(page, "Only the channels I choose");

  // A Slack account has no address, so the line names the handle and
  // the workspace, and counts what came back in the field's own noun.
  await expect(wizard(page).locator(".wiz-load-done")).toContainText(
    "3 channels from picard in Enterprise.",
  );
  // The probe asks for the channels alone, and authenticates with what
  // Save would write: the `api` table that selects the live method,
  // with the form's defaults.
  expect(lastProbeRequest.type).toBe("slack");
  expect(lastProbeRequest.list).toBe("channels");
  expect(lastProbeRequest.params).toMatchObject({ api: { media: true, dms: false } });

  // Channels read with their `#`, and a tag says why one might not be
  // what you expect; membership doesn't gate the list, since naming a
  // channel copies it either way.
  await expect(rows(page, CHANNELS)).toHaveText([
    /#bridge.*12/,
    /#engineering.*private.*4/,
    /#ten-forward.*not a member.*40/,
  ]);
  // The DM picker belongs to an answer nobody has chosen yet.
  await expect(picker(page, DMS)).toHaveCount(0);

  await tick(page, CHANNELS, "engineering");
  await tick(page, CHANNELS, "bridge");
  const toml = await reviewToml(page);
  // The bare name, never the `#` the grid shows.
  await expect(toml).toContainText('channels = ["engineering", "bridge"]');
});

test("choosing some DMs turns DMs on and loads a list of its own", async ({ page }) => {
  await pickSlack(page);
  await answer(page, "Only the channels I choose");
  await expect(wizard(page).locator(".wiz-load-done")).toContainText("3 channels");

  // The channels' list holds no DMs: the DM picker asks for its own,
  // so a workspace's directory is read only by someone who wants DMs.
  await expect(picker(page, DMS)).toHaveCount(0);
  await answer(page, "Only the conversations I choose");
  // Titled after who is on the far end, a group DM tagged and counted.
  await expect(rows(page, DMS)).toHaveText([/@William Riker/, /@William Riker, Worf.*group.*2/]);
  expect(lastProbeRequest.list).toBe("conversations");

  await tick(page, DMS, "G_AWAYTEAM");
  const toml = await reviewToml(page);
  // Slack's own id for the conversation, which is what the downloader
  // walks — never the title, which is derived and can change.
  await expect(toml).toContainText('dm_conversations = ["G_AWAYTEAM"]');
  await expect(toml).toContainText("dms = true");
});

/// An answer is the whole of what it says: going back to "all" or
/// "none" must not leave the list behind in the config.
test("changing the answer empties the list the old answer showed", async ({ page }) => {
  await pickSlack(page);
  await answer(page, "Only the conversations I choose");
  await tick(page, DMS, "D_RIKER");
  const toml = await reviewToml(page);
  await expect(toml).toContainText('dm_conversations = ["D_RIKER"]');

  await answer(page, "All my direct messages");
  await expect(toml).toContainText("dms = true");
  await expect(toml).not.toContainText("dm_conversations");

  await answer(page, "Leave them out");
  await expect(toml).toContainText("dms = false");
});

test("a typed name is checked the way the downloader reads it", async ({ page }) => {
  await pickSlack(page);
  await answer(page, "Only the channels I choose");
  // `#bridge` is fine (the downloader strips the `#`); `bridg` is not
  // a channel.
  await typed(page, CHANNELS).fill("#bridge, bridg");
  await answer(page, "Only the conversations I choose");
  // The link `Copy link` hands out resolves to its id; a person's
  // handle is not a conversation and would copy nothing.
  await typed(page, DMS).fill("https://enterprise.slack.com/archives/D_RIKER, @riker");

  await expect(wizard(page).getByText(/Not on this account: bridg\./)).toBeVisible();
  await expect(wizard(page).getByText(/Not on this account: @riker\./)).toBeVisible();
});

/// A list box re-rendered from its parsed array on every keystroke,
/// which swallowed a trailing comma the moment it was typed; `fill`
/// sets the whole value at once and never saw it.
test("a list field can be typed key by key, commas included", async ({ page }) => {
  await pickSlack(page);
  await answer(page, "Only the channels I choose");
  const box = typed(page, CHANNELS);
  await box.pressSequentially("bridge, engineering");
  await expect(box).toHaveValue("bridge, engineering");
  const toml = await reviewToml(page);
  await expect(toml).toContainText('channels = ["bridge", "engineering"]');
});

/// "Only the channels I choose" with none chosen would quietly mean
/// every channel, so Add waits for one.
test("an answer that shows a list is not done until something is in it", async ({ page }) => {
  await pickSlack(page);
  const add = wizard(page).getByRole("button", { name: "Add source" });
  await expect(add).toBeEnabled();
  await answer(page, "Only the channels I choose");
  await expect(add).toBeDisabled();
  await expect(wizard(page).locator(".wiz-foot-note")).toContainText("Still needed: Channels");
  await typed(page, CHANNELS).fill("bridge");
  await expect(add).toBeEnabled();
});

/// Every text box was `width: 100%` plus its padding, so the form
/// scrolled sideways by that padding.
test("the form never scrolls sideways", async ({ page }) => {
  await pickSlack(page);
  const body = wizard(page).locator(".wiz-body");
  await expect(row(page, CHANNELS)).toBeVisible();
  const overflow = await body.evaluate((el) => el.scrollWidth - el.clientWidth);
  expect(overflow).toBe(0);
});

// The attachment cap is a number beside a unit, and the config gets
// the same two words — the form the backend parses.
test("the attachment cap is edited in units and written the same way", async ({ page }) => {
  await pickSlack(page);
  const cap = row(page, "Files people shared").locator(".wiz-bytes");
  const amount = cap.locator("input");
  const unit = cap.locator("select");
  // The 5_000_000 default opens as the whole number it is.
  await expect(amount).toHaveValue("5");
  await expect(unit).toHaveValue("MB");

  const toml = await reviewToml(page);
  await expect(toml).toContainText('blob_size_limit_bytes = "5 MB"');

  // Changing the unit keeps the number, like a phone's data-limit dialog.
  await unit.selectOption("GB");
  await expect(amount).toHaveValue("5");
  await expect(toml).toContainText('blob_size_limit_bytes = "5 GB"');

  await amount.fill("250");
  await unit.selectOption("KB");
  await expect(toml).toContainText('blob_size_limit_bytes = "250 KB"');

  // Clearing the number drops the cap entirely: no limit, not zero.
  await amount.fill("");
  await expect(toml).not.toContainText("blob_size_limit_bytes");
});

/// Slack's messages hold ids, so the form asks what name search finds
/// people by. The setting is the whole library's: a source added to a
/// config that does not say writes the default, and an edit writes only
/// an answer that changed.
test("adding Slack says whose names search looks up, and an edit keeps it", async ({
  page,
  request,
}) => {
  expect(original).not.toContain("resolve_names");
  await pickSlack(page);
  await row(page, "Name").locator(".wiz-input").fill("Away Slack");
  await openAdvanced(page);
  const names = wizard(page).getByRole("radiogroup", { name: "Names in search" });
  const byContact = names.getByRole("radio", { name: "The name you gave them" });
  await expect(byContact).toBeChecked();
  await wizard(page).getByRole("button", { name: "Add source" }).click();
  await expect(page.getByText("Added Away Slack.")).toBeVisible({ timeout: SAVE_ANSWERED });
  const added = await savedConfig(request);
  expect(added.match(/^resolve_names = .*$/gm)).toEqual(['resolve_names = "contact_or_source"']);

  const reopen = async () => {
    await pickRowMenu(page, groupRow(page, "away-slack"), "Edit settings…", wizard(page));
    await openAdvanced(page);
  };
  const save = async () => {
    await wizard(page).getByRole("button", { name: "Save changes" }).click();
    await expect(wizard(page)).toHaveCount(0, { timeout: SAVE_ANSWERED });
  };
  await reopen();
  await expect(byContact).toBeChecked();
  await save();
  expect(await savedConfig(request)).toBe(added);

  await reopen();
  await names.getByRole("radio", { name: /^None/ }).check();
  await save();
  expect(await savedConfig(request)).toBe(
    added.replace('resolve_names = "contact_or_source"', 'resolve_names = "off"'),
  );
});
