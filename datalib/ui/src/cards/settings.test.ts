import { describe, expect, it } from "vitest";
import { LIMIT_PRESETS, NO_LIMIT, limitChoices, limitOf, limitValue } from "./settings";

describe("limitChoices", () => {
  it("offers the presets when the limit is one of them, or none", () => {
    expect(limitChoices(500_000_000)).toEqual(LIMIT_PRESETS);
    expect(limitChoices(null)).toEqual(LIMIT_PRESETS);
  });

  /** A limit written by hand was shown as the first preset, which is not what holds. */
  it("adds a limit that is no preset, in its place by size", () => {
    const choices = limitChoices(300_000_000);
    expect(choices).toContain(300_000_000);
    expect(choices.indexOf(300_000_000)).toBe(choices.indexOf(250_000_000) + 1);
  });
});

describe("limitValue", () => {
  it("round-trips a limit and no limit through the picker's value", () => {
    expect(limitValue(null)).toBe(NO_LIMIT);
    expect(limitOf(limitValue(null))).toBeNull();
    expect(limitOf(limitValue(250_000_000))).toBe(250_000_000);
  });
});
