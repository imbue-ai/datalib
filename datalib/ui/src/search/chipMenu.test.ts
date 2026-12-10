import { describe, expect, it, vi } from "vitest";
import type { ManageRow } from "@/api";
import { chipMenu, NOBODY } from "@/cards/contacts";
import { entities, entityMenu, type EntityView } from "@/cards/entities";
import { fieldChipMenu, toggleNegate } from "./chipMenu";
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
    expect(fieldChipMenu("Work Slack", false, slack).map((e) => e.id)).toEqual([
      "edit-text",
      "toggle-negate",
      "open",
      "copy-id",
      "copy-name",
      "copy-both",
      "browse",
    ]);
    const [, negate, firstOfChip] = fieldChipMenu("Work Slack", true, slack);
    expect(negate.label).toBe("Include Work Slack instead");
    expect(firstOfChip.separator).toBe(true);
    const riker = chipMenu("email:riker@enterprise.org", "Will Riker", NOBODY, false);
    expect(fieldChipMenu("Will Riker", false, riker).map((e) => e.id)).toEqual([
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
});
