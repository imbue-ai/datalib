import { describe, expect, it } from "vitest";
import type { Annotation, Label } from "./annotations";
import { annotateEntries, saidInShort, saidWhat, undoing, type Change } from "./annotateMany";

const A = { target: "datalib:node/7d000000-0000-4000-8000-000000000001", name: "Warp core log" };
const B = { target: "datalib:node/7d000000-0000-4000-8000-000000000002", name: null };

const label = (uuid: string, name: string, role: Label["role"] = null): Label => ({
  label_uuid: uuid,
  node: `datalib:node/${uuid}`,
  name,
  parent_uuid: null,
  role,
  path: [name],
  filed: 0,
  has_labels: false,
});
const BRIDGE = label("b1", "Bridge");
const MUTED = label("m1", "Muted problems", "muted");

const says = (over: Partial<Annotation>): Annotation => ({
  annotation_uuid: "x",
  name: "datalib:annotation/x",
  kind: "filing",
  target: A.target,
  shown_as: null,
  label_uuid: null,
  value: 1,
  text: null,
  decided_how: "manual",
  agent: null,
  reason: null,
  confidence: null,
  run: null,
  decided_at_utc: "",
  reviewed_at_utc: "",
  edited_at_utc: null,
  awaiting: false,
  ...over,
});
const inBridge = says({ label_uuid: "b1", label_path: ["Bridge"] });

function entries(said: Record<string, Annotation[]>) {
  const changes: Change[] = [];
  const menu = annotateEntries([A, B], (t) => said[t], [BRIDGE, MUTED], {
    change: (c) => changes.push(c),
    newLabel: () => {},
  });
  return { stars: menu[0]!.choices!, labels: menu[1]!.submenu!, changes };
}

describe("what a menu on several things says of them", () => {
  it("ticks a label they all have, and half-ticks one only some do", () => {
    expect(entries({}).labels[0]!.checked).toBe(false);
    expect(entries({ [A.target]: [inBridge] }).labels[0]!.checked).toBe("mixed");
    const all = entries({ [A.target]: [inBridge], [B.target]: [inBridge] });
    expect(all.labels[0]!.checked).toBe(true);
  });

  it("files the rest when only some are, and takes all out when all are", () => {
    const some = entries({ [A.target]: [inBridge] });
    some.labels[0]!.action!();
    expect(some.changes).toEqual([{ kind: "file", label: BRIDGE, applies: true }]);
    const all = entries({ [A.target]: [inBridge], [B.target]: [inBridge] });
    all.labels[0]!.action!();
    expect(all.changes).toEqual([{ kind: "file", label: BRIDGE, applies: null }]);
  });

  it("leaves out the labels the app made for itself", () => {
    expect(entries({}).labels.map((l) => l.name)).toEqual(["Bridge", "", "New label…"]);
  });

  it("shows stars only when they agree, and clears them on the same star again", () => {
    const four = says({ kind: "rating", value: 4 });
    const differ = entries({ [A.target]: [four] });
    expect(differ.stars.map((s) => s.glyph).join("")).toBe("☆☆☆☆☆👍👎");
    const agree = entries({ [A.target]: [four], [B.target]: [four] });
    expect(agree.stars.map((s) => s.glyph).join("")).toBe("★★★★☆👍👎");
    agree.stars[3]!.action();
    agree.stars[1]!.action();
    expect(agree.changes).toEqual([
      { kind: "rate", stars: null },
      { kind: "rate", stars: 2 },
    ]);
  });

  it("does not count an agent's suggestion nobody has answered", () => {
    const waiting = { ...inBridge, awaiting: true };
    expect(entries({ [A.target]: [waiting], [B.target]: [waiting] }).labels[0]!.checked).toBe(
      false,
    );
  });
});

describe("undoing a change to several things", () => {
  it("puts each back as it was, not all the same", () => {
    const out = { ...inBridge, value: 0 };
    const write = {
      change: { kind: "file", label: BRIDGE, applies: true } as const,
      subjects: [A, B],
    };
    expect(undoing(write, { [A.target]: [out] })).toEqual([
      { change: { ...write.change, applies: false }, subjects: [A] },
      { change: { ...write.change, applies: null }, subjects: [B] },
    ]);
  });

  it("writes once for things that were alike", () => {
    const back = undoing({ change: { kind: "rate", stars: 5 }, subjects: [A, B] }, {});
    expect(back).toEqual([{ change: { kind: "rate", stars: null }, subjects: [A, B] }]);
  });
});

describe("how it reads", () => {
  it("names the one thing, and counts several", () => {
    const file = { kind: "file", label: BRIDGE, applies: true } as const;
    expect(saidWhat({ change: file, subjects: [A] })).toBe("Filed “Warp core log” under ✊ Bridge");
    expect(saidWhat({ change: file, subjects: [A, B] })).toBe("Filed 2 things under ✊ Bridge");
  });

  it("is short beside a result, and nothing for nothing", () => {
    expect(saidInShort([inBridge, says({ kind: "rating", value: 3 })])).toBe("✊ Bridge · ★★★");
    expect(saidInShort([])).toBe("");
    expect(saidInShort(undefined)).toBe("");
  });
});
