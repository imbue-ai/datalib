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

  it("puts a view a later build added after the one it follows in the built-in order", () => {
    kept.state = { source: ["sync", "table", "list", "series"] };
    return loadViewOrder().then(() => {
      expect(viewOrder("source")).toEqual(["sync", "table", "map", "list", "series"]);
    });
  });

  /** A person who had put a document's list before its page opened a
   *  recording as its list, once there was a view made for it. */
  it("puts one that is first in the built-in order first", () => {
    kept.state = { document: ["list", "page", "table", "map", "series"] };
    return loadViewOrder().then(() => {
      expect(viewOrder("document").slice(0, 3)).toEqual(["track", "list", "page"]);
    });
  });

  it("leaves out a kept view the kind of thing does not have", () => {
    kept.state = { place: ["sync", "table", "list", "map", "series"] };
    return loadViewOrder().then(() => {
      expect(viewOrder("place")).toEqual(["table", "list", "map", "series"]);
    });
  });

  it("writes the whole of what is kept, and uses it at once", async () => {
    await keepViewOrder("document", ["list", "page", "table", "map", "series"]);
    const all = ["track", "list", "page", "table", "map", "series"];
    expect(viewOrder("document")).toEqual(all);
    expect(kept.put).toEqual([{ document: all }]);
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
