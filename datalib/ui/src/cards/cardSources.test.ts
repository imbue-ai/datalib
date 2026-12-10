import { describe, expect, it } from "vitest";
import { sourceCardOpts, sourceSource, syncDashboardSource } from "./cardSources";

describe("sourceCardOpts", () => {
  it("reads what a source's card source asks for", () => {
    expect(sourceCardOpts(sourceSource({ group: "slack", step: "slack/ingest" }))).toEqual({
      group: "slack",
      step: "slack/ingest",
      tab: undefined,
    });
    expect(syncDashboardSource({ group: "slack" })).toBe(
      'sourceView({"group":"slack","tab":"sync"})',
    );
    // The older name opens its Sync tab.
    expect(sourceCardOpts('syncDashboardView({"group":"slack"})')).toEqual({
      group: "slack",
      step: undefined,
      tab: "sync",
    });
    expect(sourceCardOpts('searchView({"q":"warp"})')).toBeNull();
    expect(sourceCardOpts("garbage(")).toBeNull();
  });
});
