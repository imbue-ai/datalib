import { beforeEach, describe, expect, it, vi } from "vitest";

const kept = vi.hoisted(() => ({ state: null as unknown, put: [] as unknown[] }));
vi.mock("@/api", () => ({
  fetchUiState: () => Promise.resolve(kept.state),
  putUiState: (_name: string, v: unknown) => {
    kept.put.push(v);
    return Promise.resolve();
  },
}));

import { keepViewOrder, loadViewOrder, readViewOrder, viewOrder } from "./viewOrder";

beforeEach(async () => {
  kept.state = null;
  kept.put = [];
  await loadViewOrder();
});

describe("the order views are kept in", () => {
  it("is the built-in one until a person keeps another", () => {
    expect(viewOrder("source")).toEqual(["list", "table", "map", "series", "sync"]);
    expect(viewOrder("data")[0]).toBe("overview");
  });

  it("puts the kept views first, then any the kept order does not name", () => {
    kept.state = { source: ["sync", "map"] };
    return loadViewOrder().then(() => {
      expect(viewOrder("source")).toEqual(["sync", "map", "list", "table", "series"]);
    });
  });

  it("leaves out a kept view the kind of thing does not have", () => {
    kept.state = { place: ["sync", "table"] };
    return loadViewOrder().then(() => {
      expect(viewOrder("place")).toEqual(["table", "list", "map", "series"]);
    });
  });

  it("writes the whole of what is kept, and uses it at once", async () => {
    await keepViewOrder("document", ["list", "page", "table", "map", "series"]);
    expect(viewOrder("document")[0]).toBe("list");
    expect(kept.put).toEqual([{ document: ["list", "page", "table", "map", "series"] }]);
  });
});

describe("a reorder on a node that lacks some of its kind's views", () => {
  it("keeps the places of the views it did not show", async () => {
    await keepViewOrder("place", ["series", "list", "table", "map"]);
    // A place with no time series: Map dragged before List.
    await keepViewOrder("place", ["map", "list", "table"]);
    expect(viewOrder("place")).toEqual(["series", "map", "list", "table"]);
  });
});

describe("readViewOrder", () => {
  it("reads each kind's list once, and nothing that is no list", () => {
    expect(
      readViewOrder({ source: ["sync", "sync", "list"], place: "table", other: ["x"] }),
    ).toEqual({ source: ["sync", "list"] });
    expect(readViewOrder(null)).toEqual({});
  });
});
