import { describe, expect, it } from "vitest";
import { sourceCardOpts, sourceSource } from "./cardSources";

describe("sourceCardOpts", () => {
  it("reads what a source's card source asks for", () => {
    expect(sourceCardOpts(sourceSource({ group: "slack", step: "slack/ingest" }))).toEqual({
      group: "slack",
      step: "slack/ingest",
    });
    expect(sourceCardOpts('searchView({"q":"warp"})')).toBeNull();
    expect(sourceCardOpts("garbage(")).toBeNull();
  });
});
