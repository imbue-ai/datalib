import { afterEach, describe, expect, it, vi } from "vitest";

const listed = vi.hoisted(() => ({
  rows: [] as { source_id: string; about_uuid: string | null }[],
}));
vi.mock("./timeSeriesApi", () => ({ fetchTimeSeries: () => Promise.resolve(listed.rows) }));

import { isAtOrUnder, loadSeriesNodes, nodeHasSeries, sourceHasSeries } from "./seriesNodes";

afterEach(() => vi.unstubAllGlobals());

describe("which nodes have time series", () => {
  it("is a source by its id, and a node one is about or above one", async () => {
    listed.rows = [
      { source_id: "garmin", about_uuid: null },
      { source_id: "yolink", about_uuid: "sensor" },
    ];
    const asked: unknown[] = [];
    vi.stubGlobal("fetch", (url: string, init: RequestInit) => {
      asked.push([url, JSON.parse(init.body as string)]);
      return Promise.resolve(
        new Response(JSON.stringify({ above: { sensor: ["sensors-page", "yolink-data"] } })),
      );
    });
    await loadSeriesNodes();
    expect(asked).toEqual([
      ["/applet/unified_grid_and_search_index/library/above", { uuids: ["sensor"] }],
    ]);
    expect(sourceHasSeries("garmin")).toBe(true);
    expect(sourceHasSeries("slack")).toBe(false);
    expect(nodeHasSeries("sensor")).toBe(true);
    expect(nodeHasSeries("sensors-page")).toBe(true);
    expect(nodeHasSeries("bridge")).toBe(false);
    expect(isAtOrUnder("sensor", "yolink-data")).toBe(true);
    expect(isAtOrUnder("sensor", "sensor")).toBe(true);
    expect(isAtOrUnder("sensor", "bridge")).toBe(false);
  });

  it("asks the tree nothing when no time series is about a node", async () => {
    listed.rows = [{ source_id: "garmin", about_uuid: null }];
    const fetched = vi.fn();
    vi.stubGlobal("fetch", fetched);
    await loadSeriesNodes();
    expect(fetched).not.toHaveBeenCalled();
    expect(nodeHasSeries("sensor")).toBe(false);
  });
});
