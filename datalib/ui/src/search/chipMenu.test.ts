import { describe, expect, it, vi } from "vitest";
import type { ManageRow } from "@/api";
import { chipMenu, NOBODY } from "@/cards/contacts";
import { entities, entityMenu, type EntityView } from "@/cards/entities";
import { fieldChipMenu, toggleNegate, toggleUnder } from "./chipMenu";
import { words } from "./queryText";

/** The group `slack`'s node, as the server names it. */
const SLACK = "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76";
vi.spyOn(entities, "get").mockImplementation((uri) =>
  uri === SLACK
    ? ({ row: { kind: "group", id: "slack", node: SLACK } as ManageRow } as EntityView)
    : undefined,
);

describe("a chip's menu in the search field", () => {
  it("leads with the field's own entries, then the chip's", () => {
    const slack = entityMenu(SLACK, "Work Slack");
    expect(
      fieldChipMenu("Work Slack", { key: "source", negate: false }, slack).map((e) => e.id),
    ).toEqual([
      "edit-text",
      "toggle-negate",
      "open",
      "copy-id",
      "copy-name",
      "copy-both",
      "browse",
    ]);
    const [, negate, firstOfChip] = fieldChipMenu(
      "Work Slack",
      { key: "source", negate: true },
      slack,
    );
    expect(negate.label).toBe("Include Work Slack instead");
    expect(firstOfChip.separator).toBe(true);
    const riker = chipMenu("email:riker@enterprise.org", "Will Riker", NOBODY, false);
    expect(
      fieldChipMenu("Will Riker", { key: "from", negate: false }, riker).map((e) => e.id),
    ).toEqual([
      "edit-text",
      "toggle-negate",
      "open",
      "compose",
      "copy-id",
      "copy-name",
      "copy-both",
      "search",
    ]);
  });

  it("excludes with a leading dash, and includes by taking it off", () => {
    const q = "is:document source:slack -step:slack/ingest";
    const [, plain, negated] = words(q);
    expect(toggleNegate(plain)).toEqual({ from: 12, to: 12, insert: "-" });
    expect(toggleNegate(negated)).toEqual({ from: 25, to: 26, insert: "" });
  });

  /** A pick in the Library searches everything under the place; the
   *  place's own list, what is directly in it, is one menu entry away. */
  it("turns a place's term between everything under it and only what is in it", () => {
    const labels = (key: string) =>
      fieldChipMenu("Off duty", { key, negate: false }, []).map((e) => e.label);
    expect(labels("under")).toContain("Only what is directly in Off duty");
    expect(labels("at")).toContain("Everything under Off duty");
    expect(labels("from")).not.toContain("Everything under Off duty");
    const q = "under:abc -at:def warp";
    const [under, at] = words(q);
    expect(toggleUnder(under)).toEqual({ from: 0, to: 5, insert: "at" });
    expect(toggleUnder(at)).toEqual({ from: 11, to: 13, insert: "under" });
  });
});
