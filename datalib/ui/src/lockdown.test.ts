import { describe, expect, it } from "vitest";
import { networkLabel, networkTitle, refusedTitle, writesLabel, writesTitle } from "./lockdown";

const state = (over = {}) => ({ network: true, writes: false, refused: 0, latest: [], ...over });

describe("lockdown labels", () => {
  it("names each lock as it stands", () => {
    expect(networkLabel(state())).toBe("Network locked");
    expect(writesLabel(state())).toBe("Writes anywhere");
    expect(writesLabel(state({ writes: true }))).toBe("Writes in library");
  });

  it("says each switch is for all of Datalib", () => {
    for (const title of [networkTitle(state()), writesTitle(state())]) {
      expect(title).toContain("for all of Datalib, not this library alone");
    }
  });

  it("lists the latest refusals and counts the rest", () => {
    const title = refusedTitle(
      state({
        refused: 3,
        latest: [
          { program: "curl", what: "network-outbound 1.2.3.4:443" },
          { program: "datalib_step", what: "file-write-create /Users/p/x" },
        ],
      }),
    );
    expect(title.split("\n")).toEqual([
      "3 attempts refused since the library opened:",
      "curl: network-outbound 1.2.3.4:443",
      "datalib_step: file-write-create /Users/p/x",
      "…and 1 before these",
    ]);
  });
});
