import { describe, expect, it } from "vitest";
import {
  arriving,
  countsByKey,
  groupItems,
  groupKey,
  groupsWithinReach,
  MORE,
  placeholderOf,
  unread,
  type GroupWindow,
  type ServerGroup,
} from "./serverGroups";
import { firstWindow, PAGE } from "./pagedWindow";

type Row = { uuid: string; kind: string; author: string | null; source: { label: string } };

const row = (uuid: string, kind: string, author: string | null, label = "Bridge"): Row => ({
  uuid,
  kind,
  author,
  source: { label },
});
const group = (values: (string | null)[], count: number, sample: Row): ServerGroup<Row> => ({
  values,
  count,
  sample,
});

describe("groupItems", () => {
  const logs = group(["Log"], 3, row("log-3", "Log", "picard"));
  const notes = group(["Note"], 1, row("note-1", "Note", null));

  /// A group nobody has opened shows a placeholder, and only that: its
  /// rows are read once it is on screen.
  it("stands a placeholder in for every unread group", () => {
    const windows = new Map([
      [groupKey(logs.values), unread(logs, "c1")],
      [groupKey(notes.values), unread(notes, "c1")],
    ]);
    const items = groupItems([logs, notes], windows, "uuid");
    expect(items.map((r) => r.uuid)).toEqual(['more:["Log"]', 'more:["Note"]']);
    // The placeholder carries the group's own values, so the grid files
    // it under the right group.
    expect(items[0]).toMatchObject({ kind: "Log", [MORE]: '["Log"]' });
  });

  /// Rows read so far come first, and the placeholder stays at the end
  /// until the group has been read to its end.
  it("puts the rows read ahead of the placeholder, and drops it at the end", () => {
    const partly: GroupWindow<Row> = firstWindow({
      rows: [row("log-3", "Log", "picard")],
      next: 1,
      total: 3,
      at: "c1",
    });
    const done: GroupWindow<Row> = firstWindow({
      rows: [row("note-1", "Note", null)],
      next: null,
      total: 1,
      at: "c1",
    });
    const windows = new Map([
      [groupKey(logs.values), partly],
      [groupKey(notes.values), done],
    ]);
    expect(groupItems([logs, notes], windows, "uuid").map((r) => r.uuid)).toEqual([
      "log-3",
      'more:["Log"]',
      "note-1",
    ]);
  });

  it("gives each placeholder an id of its own", () => {
    expect(placeholderOf(logs, "uuid").uuid).not.toBe(logs.sample.uuid);
  });

  /// A table whose rows are named by another field gets its placeholder
  /// named there, or the grid would take it for the sample row itself.
  it("names the placeholder in the table's own row key", () => {
    const problem = { problem_uuid: "p-1", severity: "error" };
    const g = { values: ["error"], count: 2, sample: problem };
    const more = placeholderOf(g, "problem_uuid");
    expect(more.problem_uuid).toBe('more:["error"]');
    expect(more.severity).toBe("error");
  });
});

describe("arriving", () => {
  const some = (total: number | null, held: number): GroupWindow<Row> =>
    firstWindow({ rows: Array(held).fill(row("r", "Log", null)), next: held, total, at: "c1" });
  it("is what is left of the group, up to a page", () => {
    expect(arriving(some(3, 0))).toBe(3);
    expect(arriving(some(10_000, 0))).toBe(PAGE);
    expect(arriving(some(PAGE + 5, PAGE))).toBe(5);
    expect(arriving(some(null, 0))).toBe(PAGE);
  });
});

describe("groupsWithinReach", () => {
  /// The rows of a grouped grid none of whose groups are read: a group row,
  /// then its placeholder, for each of `counts`.
  const unreadGroups = (counts: number[]) => ({
    rowCount: counts.length * 2,
    moreAt: (r: number) =>
      r % 2 === 1 ? { key: `g${(r - 1) / 2}`, rows: counts[(r - 1) / 2]! } : null,
  });
  const reach = (counts: number[], drawn: { top: number; bottom: number }, margin: number) => {
    const { rowCount, moreAt } = unreadGroups(counts);
    return groupsWithinReach(drawn, rowCount, margin, moreAt);
  };

  /// Forty placeholders fit on a screen that one group's rows fill.
  it("asks for one group when its rows will fill the screen", () => {
    expect(reach(Array(40).fill(200), { top: 0, bottom: 29 }, 50)).toEqual(["g0"]);
  });

  /// Eighty rows of room, eleven to a group: the eighth ends past it.
  it("asks for as many small groups as will fit", () => {
    const asked = reach(Array(40).fill(10), { top: 0, bottom: 29 }, 50);
    expect(asked).toEqual(["g0", "g1", "g2", "g3", "g4", "g5", "g6", "g7"]);
  });

  /// Scrolled down, the rows above are neared from the screen upwards.
  it("reaches above the screen by the margin alone", () => {
    expect(reach([10, 10, 10, 200, 10], { top: 6, bottom: 7 }, 12)).toEqual(["g3", "g2", "g1"]);
  });

  it("asks for every group when they all fit", () => {
    expect(reach([1, 1, 1], { top: 0, bottom: 5 }, 50)).toEqual(["g0", "g1", "g2"]);
  });
});

describe("countsByKey", () => {
  /// The grid draws a group per value its getters read, and nests them
  /// under their parents' keys: the counts are there at every level.
  it("counts every group at every level under the grid's own key", () => {
    const counts = countsByKey(
      [
        group(["Log", "picard"], 2, row("a", "Log", "picard")),
        group(["Log", "riker"], 1, row("b", "Log", "riker")),
        group(["Note", null], 4, row("c", "Note", null)),
      ],
      ["kind", "author"],
    );
    expect(Object.fromEntries(counts)).toEqual({
      Log: 3,
      "Log:|:picard": 2,
      "Log:|:riker": 1,
      Note: 4,
      "Note:|:null": 4,
    });
  });

  /// An identity column groups by its label: two sources the server
  /// counts apart, under one name, are one group on screen.
  it("adds up groups that read the same", () => {
    const label = (r: Row) => r.source.label;
    const counts = countsByKey(
      [
        group(["bridge-a"], 2, row("a", "Log", null, "Bridge")),
        group(["bridge-b"], 5, row("b", "Log", null, "Bridge")),
      ],
      [label],
    );
    expect(counts.get("Bridge")).toBe(7);
  });
});
