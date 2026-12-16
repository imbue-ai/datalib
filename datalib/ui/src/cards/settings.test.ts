import { describe, expect, it } from "vitest";
import { LIMIT_PRESETS, limitChoices } from "./settings";

describe("limitChoices", () => {
  it("offers the presets when the limit is one of them", () => {
    expect(limitChoices(500_000_000)).toEqual(LIMIT_PRESETS);
  });

  /** A limit written by hand was shown as the first preset, which is not what holds. */
  it("adds a limit that is no preset, in its place by size", () => {
    const choices = limitChoices(300_000_000);
    expect(choices).toContain(300_000_000);
    expect(choices.indexOf(300_000_000)).toBe(choices.indexOf(250_000_000) + 1);
  });
});
