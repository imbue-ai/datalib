import { describe, expect, it } from "vitest";
import { problemLabel, severityWord, shownProblems } from "./problems";

describe("severityWord", () => {
  /** The banner said "WARNING" while the problems table said "WARN". */
  it("writes a severity as the problems table does", () => {
    expect(["error", "warning", "info"].map(severityWord)).toEqual(["ERROR", "WARN", "INFO"]);
    expect(severityWord("catastrophic")).toBe("catastrophic");
  });
});

describe("problemLabel", () => {
  /** A setting `conv_uuids` left with nothing to do read as its raw reason word. */
  it("says an ignored setting does nothing", () => {
    expect(problemLabel({ field: "since", reason: "ignored", rule: null })).toBe(
      "`since` is set, but another setting takes its place, so it does nothing",
    );
  });
});

describe("shownProblems", () => {
  /** Eighteen "not in the export" lines pushed a group chat's body off the pane. */
  it("folds away all but the first few lines, errors first", () => {
    const warnings = Array.from({ length: 18 }, (_, i) => i);
    expect(shownProblems([], warnings, false)).toEqual({
      errors: [],
      problems: [0, 1, 2],
      hidden: 15,
    });
    expect(shownProblems(["e"], warnings, false)).toEqual({
      errors: ["e"],
      problems: [0, 1],
      hidden: 16,
    });
    expect(shownProblems(["e"], warnings, true)).toEqual({
      errors: ["e"],
      problems: warnings,
      hidden: 0,
    });
    expect(shownProblems([], [0, 1, 2], false).hidden).toBe(0);
  });
});
