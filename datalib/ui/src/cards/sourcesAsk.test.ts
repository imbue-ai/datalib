// A chip's Edit settings, Rename and Remove are handed to the Sources
// card in this page's memory, and Compare runs where it is asked.

import { describe, expect, it, vi } from "vitest";
import { ref } from "vue";
import type { ManageRow } from "@/api";
import type { Api } from "./cardApi";
import { rowActions, type ActionRow } from "./rowActions";
import { SOURCES_CARD, askSources, takeSourcesAsk } from "./sourcesAsk";

const SLACK = {
  id: "slack",
  kind: "group",
  name: { id: "slack", label: "Work Slack" },
  type: { id: "slack", label: "Slack" },
  group: null,
  function: null,
  actions: [],
  stop_request_ids: [],
  turned_off_by: null,
  status_from: "slack/ingest",
  reveal_blocked: null,
  reveal_path: "/root/slack",
  raw_store_path: null,
  params: {},
  browseSource: null,
  rawStore: null,
} as unknown as ActionRow;

function actionsOn(rows: ActionRow[]) {
  const openCards = vi.fn((..._sources: string[]) => [] as string[]);
  const actions = rowActions({
    api: {} as Api,
    host: { openCards },
    rows: () => rows,
    run: () => null,
    say: () => {},
    clear: () => {},
    busy: ref(false),
    reload: async () => {},
  });
  return { actions, openCards };
}

describe("a chip's hand-off to the Sources card", () => {
  it("opens the Sources card and leaves it the entry, for one card to take once", async () => {
    for (const action of ["edit", "rename", "remove"] as const) {
      const { actions, openCards } = actionsOn([SLACK]);
      expect(await actions.runMenuAction(action, [SLACK])).toBe(true);
      expect(openCards.mock.calls).toEqual([[SOURCES_CARD]]);
      expect(takeSourcesAsk()).toMatchObject({ action, kind: "group", id: "slack" });
      expect(takeSourcesAsk()).toBeNull();
    }
  });

  /** An entry no card took when it was asked is not sprung on a later
   *  open of the Sources card. */
  it("drops an entry no card took in time", () => {
    askSources({ action: "remove", kind: "group", id: "slack" }, 1_000);
    expect(takeSourcesAsk(1_000 + 10_001)).toBeNull();
    askSources({ action: "remove", kind: "group", id: "slack" }, 1_000);
    expect(takeSourcesAsk(1_000 + 9_000)).toMatchObject({ id: "slack" });
  });

  it("runs Compare where it is asked, opening the history ready to compare", async () => {
    const { actions, openCards } = actionsOn([SLACK]);
    expect(await actions.runMenuAction("compare", [SLACK as ManageRow as ActionRow])).toBe(true);
    expect(openCards).toHaveBeenCalledTimes(1);
    expect(openCards.mock.calls[0][0]).toContain("compare");
    expect(takeSourcesAsk()).toBeNull();
  });
});
