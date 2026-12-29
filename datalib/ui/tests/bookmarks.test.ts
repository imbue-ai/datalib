import { describe, expect, it } from "vitest";
import type { Annotation } from "@/cards/annotations";
import { isBookmarked } from "@/views/bookmarks";

const filing = (over: Partial<Annotation>): Annotation => ({
  annotation_uuid: "a",
  name: "datalib:annotation/a",
  kind: "filing",
  target: "datalib:node/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10",
  shown_as: "bridge",
  label_uuid: "l",
  label_role: "bookmarks",
  value: 1,
  text: null,
  decided_how: "manual",
  agent: null,
  reason: null,
  confidence: null,
  run: null,
  decided_at_utc: "2026-01-01T00:00:00+00:00",
  reviewed_at_utc: "2026-01-01T00:00:00+00:00",
  edited_at_utc: null,
  awaiting: false,
  ...over,
});

describe("★ on a pane", () => {
  it("is a settled filing under the label with the role bookmarks", () => {
    expect(isBookmarked([filing({})])).toBe(true);
    expect(isBookmarked([])).toBe(false);
    expect(isBookmarked([filing({ label_role: undefined })])).toBe(false);
    expect(isBookmarked([filing({ label_role: "real" })])).toBe(false);
    expect(isBookmarked([filing({ value: 0 })])).toBe(false);
    expect(isBookmarked([filing({ awaiting: true })])).toBe(false);
  });
});
