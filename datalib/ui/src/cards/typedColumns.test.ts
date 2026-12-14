import { describe, expect, it } from "vitest";
import { copyText, membershipAt, membershipRank, typedColumns } from "./typedColumns";
import type { ColumnSpec, ColumnType, Identity, Membership } from "@/api";
import {
  SlickDataView,
  type Formatter,
  type Grouping,
  type SlickGroup,
} from "@slickgrid-universal/common";
import { countsByKey, type Getter } from "@/grid/serverGroups";
import { timeView } from "@/config/timeView";

describe("what a cell copies as", () => {
  /// A pasted bug report has to say when, not "7 days ago".
  it("copies a stamp as the stamp, not as drawn", () => {
    const at = "2026-09-30T12:00:00+00:00";
    expect(copyText("timestamp", at)).toBe(at);
    expect(copyText("datetime", at)).toBe(at);
  });

  it("copies a resolved value as its label", () => {
    expect(copyText("identity", { id: "g1", label: "Slack", icon: "slack" })).toBe("Slack");
    const doc = { id: "u1", label: "Standup notes", entity: "datalib:node/u1" };
    expect(copyText("identity", doc)).toBe("Standup notes");
  });

  it("copies chips and a series as the words they show", () => {
    const chips = [
      { kind: "info", text: "a", title: "" },
      { kind: "info", text: "b", title: "" },
    ] as const;
    expect(copyText("chips", chips)).toBe("a, b");
    expect(copyText("timeseries", { value: 3, unit: "items", samples: [], window_secs: 60 })).toBe(
      "3 items",
    );
  });

  it("copies a membership as in, out, or nothing when not known", () => {
    expect(copyText("membership", { applies: true, proposed: true })).toBe("in");
    expect(copyText("membership", { applies: false })).toBe("out");
    expect(copyText("membership", { applies: null })).toBe("");
  });

  it("copies nothing for an empty cell or a row of buttons", () => {
    expect(copyText("text", null)).toBe("");
    expect(copyText("actions", [{ id: "sync", label: "Sync", enabled: true }])).toBe("");
  });
});

/// An identity whose id names a person draws as a chip, from what the
/// grid has resolved; any other identity draws as icon and label.
describe("an identity cell that names a person", () => {
  const spec: ColumnSpec = {
    field: "author_ref",
    header: "Author",
    type: "identity",
    default_visible: true,
    editable: false,
  };
  const riker: Identity = { id: "mailto:riker@enterprise.org", label: "Will Riker", icon: "email" };
  const draw = (chips: Parameters<typeof typedColumns>[1]["chips"], v: Identity) => {
    const [col] = typedColumns<Record<string, unknown>>([spec], { chips });
    const out = (col.formatter as Formatter)(0, 0, v.label, col, { author_ref: v }, {} as never);
    return out as HTMLElement;
  };

  it("is a chip link with the handle, resolved to the contact when the grid knows one", () => {
    const unresolved = draw({ who: () => undefined }, riker);
    expect(unresolved.matches("a.chip.handle-chip.handle-unresolved[data-handle]")).toBe(true);
    expect(unresolved.dataset.handle).toBe("email:riker@enterprise.org");
    expect(unresolved.getAttribute("href")).toBe("mailto:riker@enterprise.org");
    expect(unresolved.textContent).toBe("Will Riker <riker@enterprise.org>");
    const mine = {
      source_id: "datalib_contacts",
      key: "c1",
      kind: "person" as const,
      names: ["William T. Riker"],
      handles: [],
      org: null,
      title: null,
      seen: null,
    };
    const resolved = draw({ who: () => ({ mine: [mine], sourceContacts: [] }) }, riker);
    expect(resolved.classList.contains("handle-resolved")).toBe(true);
    expect(resolved.textContent).toBe("WWilliam T. Riker");
    expect(resolved.querySelector(".handle-initial")?.textContent).toBe("W");
  });

  it("draws an identity that is not a person as icon and label", () => {
    const group: Identity = { id: "slack", label: "Slack", icon: "slack" };
    const cell = draw({ who: () => undefined }, group);
    expect(cell.classList.contains("tg-identity")).toBe(true);
    expect(cell.querySelector("a.chip")).toBeNull();
  });

  /** A page and a place above a row are both named by their node, and
   *  both draw as a document chip, whose double-click asks the index what
   *  the node is. */
  it("draws a node, a page or a place, as a document chip", () => {
    const id = "0b75b842-ba60-88dd-b090-baf44d88db59";
    const place: Identity = {
      id,
      label: "#bridge",
      icon: "slack",
      detail: "Slack Channel",
      entity: `datalib:node/${id}`,
    };
    const cell = draw(undefined, place);
    expect(cell.matches("a.chip.doc-chip")).toBe(true);
    expect(cell.dataset.doc).toBe(`datalib:node/${id}`);
    expect(cell.getAttribute("aria-label")).toBe("#bridge, Slack Channel");
  });
});

describe("a group row of an identity column", () => {
  const spec: ColumnSpec = {
    field: "source_ref",
    header: "Source",
    type: "identity",
    default_visible: true,
    editable: false,
  };
  const slack: Identity = {
    id: "slack",
    label: "Work Slack",
    icon: "slack",
    entity: "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76",
    group: "slack",
  };
  const title = (rows: Record<string, unknown>[] | undefined) => {
    const [col] = typedColumns<Record<string, unknown>>([spec], {
      groupable: true,
      chips: { who: () => undefined, entity: () => undefined },
    });
    const format = col.grouping!.formatter as (g: unknown) => unknown;
    return format({
      value: "Work Slack",
      count: 12,
      level: 0,
      groupingKey: "k",
      rows,
    }) as HTMLElement;
  };

  /** "Source: Work Slack (12)" was text: it names the source as its chip,
   *  read off the group's first row. */
  it("draws its value as the source's chip", () => {
    const el = title([{ source_ref: slack }]);
    expect(
      el.querySelector(
        'a.chip[data-entity="datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76"]',
      ),
    ).not.toBeNull();
    expect(el.textContent).toContain("Source: ");
    expect(el.querySelector(".tg-group-count")?.textContent).toBe(" (12)");
  });

  it("stays text while the group's rows are not loaded", () => {
    const el = title(undefined);
    expect(el.querySelector("a.chip")).toBeNull();
    expect(el.textContent).toBe("Source: Work Slack (12)");
  });
});

describe("a Name cell that is a chip", () => {
  const spec: ColumnSpec = {
    field: "name",
    header: "Name",
    type: "identity",
    default_visible: true,
    editable: false,
    badges: "problems",
  };
  /** A step's Name became its chip and its problem counts went with the
   *  plain label: the chip keeps them beside it. */
  it("keeps the problem counts beside the chip", () => {
    const [col] = typedColumns<Record<string, unknown>>([spec], {
      chips: { who: () => undefined, entity: () => undefined },
    });
    const name: Identity = {
      id: "slack/ingest",
      label: "Download",
      entity: "datalib:node/slack-ingest-00000000-0000-8f3d-98ae-02f20d38848c",
      step: "slack/ingest",
    };
    const problems = [{ kind: "error", text: "2" }];
    const cell = (col.formatter as Formatter)(
      0,
      0,
      "Download",
      col,
      { name, problems },
      {} as never,
    );
    const el = cell as HTMLElement;
    expect(
      el.querySelector(
        'a.chip[data-entity="datalib:node/slack-ingest-00000000-0000-8f3d-98ae-02f20d38848c"]',
      ),
    ).not.toBeNull();
    expect(el.querySelector('[data-field="problems"]')?.textContent).toContain("2");
  });
});

describe("a date cell", () => {
  const spec: ColumnSpec = {
    field: "created_at",
    header: "Created",
    type: "datetime",
    default_visible: true,
    editable: false,
  };
  const [col] = typedColumns<Record<string, unknown>>([spec], {});
  const draw = (value: string | null) =>
    (col.formatter as Formatter)(
      0,
      0,
      value,
      col,
      { created_at: value },
      {} as never,
    ) as HTMLElement;

  /** A Created cell was plain text in its own format while every date in
   *  a document was a chip; a grid redraw after the clock changes is what
   *  moves it, so drawing it again must read the new view. */
  it("is the date chip, drawn in the clock's zone and format", () => {
    const before = timeView.value;
    try {
      timeView.value = { zone: { kind: "named", name: "Asia/Tokyo" }, days: "iso", hours: "h23" };
      const cell = draw("2026-04-15T10:05:00+00:00").querySelector("time")!;
      expect(cell.matches("time.chip.date-chip")).toBe(true);
      expect(cell.getAttribute("datetime")).toBe("2026-04-15T10:05:00+00:00");
      expect(cell.textContent).toBe("2026-04-15 19:05");

      timeView.value = { ...timeView.value, zone: { kind: "named", name: "UTC" } };
      expect(draw("2026-04-15T10:05:00+00:00").textContent).toBe("2026-04-15 10:05");
    } finally {
      timeView.value = before;
    }
  });

  it("keeps a value the chip cannot read as text, and an empty one empty", () => {
    expect(draw("2026-04-15T10:05:00").matches("time")).toBe(false);
    expect(draw("not a date").textContent).toBe("not a date");
    expect(draw(null).textContent).toBe("—");
  });
});

/// A membership cell is in, not known or out, and a press hands the host
/// the row, the column and the answer — never the answer it already has,
/// unless that answer is only proposed: a press on it then confirms it.
describe("a membership cell", () => {
  const spec: ColumnSpec = {
    field: "label:spam",
    header: "Spam",
    type: "membership",
    default_visible: true,
    editable: false,
  };
  const grid = { getOptions: () => ({ datasetIdPropertyName: "key" }) } as never;
  const pressed: [string, string, boolean | null][] = [];
  const [col] = typedColumns<Record<string, unknown>>([spec], {
    onMembership: (row, field, applies) => pressed.push([String(row.key), field, applies]),
  });
  const draw = (key: string, m: Membership) =>
    (col.formatter as Formatter)(0, 0, m, col, { key, "label:spam": m }, grid) as HTMLElement;
  /** Press the switch at a third of it: 0 left, 1 middle, 2 right. */
  const press = (el: HTMLElement, third: 0 | 1 | 2) => {
    el.getBoundingClientRect = () => ({ left: 100, width: 30 }) as DOMRect;
    el.dispatchEvent(new MouseEvent("click", { clientX: 100 + third * 10 + 5, bubbles: true }));
  };

  it("reads a press by where it lands", () => {
    expect(membershipAt(2, 30)).toBe(false);
    expect(membershipAt(15, 30)).toBeNull();
    expect(membershipAt(28, 30)).toBe(true);
  });

  it("shows a settled answer filled, a proposed one outlined, and hands over a press", () => {
    const decided = draw("a", { applies: false });
    expect(decided.dataset.state).toBe("out");
    expect(decided.getAttribute("aria-checked")).toBe("false");
    expect(decided.classList.contains("proposed")).toBe(false);
    press(decided, 0);
    expect(pressed).toEqual([]);
    press(decided, 2);
    expect(pressed).toEqual([["a", "label:spam", true]]);

    const proposed = draw("b", { applies: true, proposed: true, title: "agent: one-way offers" });
    expect(proposed.classList.contains("proposed")).toBe(true);
    expect(proposed.title).toContain("agent: one-way offers (in, proposed)");
    press(proposed, 2);
    press(proposed, 1);
    expect(pressed.slice(1)).toEqual([
      ["b", "label:spam", true],
      ["b", "label:spam", null],
    ]);
    expect(draw("c", { applies: null }).getAttribute("aria-checked")).toBe("mixed");
  });

  it("sorts in, proposed in, not known, proposed out, out", () => {
    const order: Membership[] = [
      { applies: false },
      { applies: null },
      { applies: true, proposed: true },
      { applies: false, proposed: true },
      { applies: true },
    ];
    expect(order.map(membershipRank).sort()).toEqual([0, 1, 2, 3, 4]);
    expect(membershipRank({ applies: true })).toBeLessThan(membershipRank({ applies: false }));
  });

  it("only shows when the host takes no answers", () => {
    const [readOnly] = typedColumns<Record<string, unknown>>([spec], {});
    const el = (readOnly.formatter as Formatter)(
      0,
      0,
      { applies: true },
      readOnly,
      { key: "c" },
      grid,
    ) as HTMLElement;
    expect((el as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("a picture cell", () => {
  const spec: ColumnSpec = {
    field: "image",
    header: "Picture",
    type: "image",
    default_visible: false,
    editable: false,
  };
  const draw = (picture: ((name: string) => string | null) | undefined, value: string | null) => {
    const [col] = typedColumns<Record<string, unknown>>([spec], { picture });
    return (col.formatter as Formatter)(0, 0, value, col, { image: value }, {} as never);
  };

  /** The cell asks its host where a name's picture is served; it never
   *  builds an address from the name itself. */
  it("draws the picture its host says the name has", () => {
    const img = draw(
      (n) => (n === "datalib:photo/p1" ? "/applet/photos/photo/p1/image?size=thumb" : null),
      "datalib:photo/p1",
    ) as HTMLImageElement;
    expect(img.tagName).toBe("IMG");
    expect(img.getAttribute("src")).toBe("/applet/photos/photo/p1/image?size=thumb");
    expect(img.loading).toBe("lazy");
  });

  /** No applet serving photos, or a row with no picture: an empty cell,
   *  not a broken image. */
  it("is empty when nothing serves the name", () => {
    expect(draw(() => null, "datalib:photo/p1")).toBe("");
    expect(draw(undefined, "datalib:photo/p1")).toBe("");
    expect(draw(() => "/x", null)).toBe("");
  });

  it("copies as the name", () => {
    expect(copyText("image", "datalib:photo/p1")).toBe("datalib:photo/p1");
  });
});

/// Rows with these values in one column, and the groups the grid should
/// fold them into, by the words each group row shows.
const GROUPED: Record<ColumnType, { cells: unknown[]; groups: string[] }> = {
  text: { cells: ["Log", "Note", "Log"], groups: ["Log", "Note"] },
  count: { cells: [1, 2], groups: ["1", "2"] },
  number: { cells: [1.5, 2], groups: ["1.5", "2"] },
  bytes: { cells: [1024, 2048], groups: ["1024", "2048"] },
  timestamp: {
    cells: ["2026-01-01T00:00:00+00:00", "2026-02-01T00:00:00+00:00"],
    groups: ["2026-01-01T00:00:00+00:00", "2026-02-01T00:00:00+00:00"],
  },
  datetime: {
    cells: ["2026-01-01T00:00:00+00:00", "2026-02-01T00:00:00+00:00"],
    groups: ["2026-01-01T00:00:00+00:00", "2026-02-01T00:00:00+00:00"],
  },
  image: {
    cells: ["datalib:photo/p1", "datalib:photo/p2"],
    groups: ["datalib:photo/p1", "datalib:photo/p2"],
  },
  identity: {
    cells: [
      { id: "enterprise", label: "Enterprise" },
      { id: "defiant", label: "Defiant" },
      { id: "enterprise", label: "Enterprise" },
    ],
    groups: ["Defiant", "Enterprise"],
  },
  identities: {
    cells: [[{ id: "picard", label: "Picard" }], [{ id: "riker", label: "Riker" }]],
    groups: ["Picard", "Riker"],
  },
  // By the label: two rows synced at different times are both Synced.
  status: {
    cells: [
      { key: "ok", label: "Synced", at: "2026-01-01T00:00:00+00:00" },
      { key: "ok", label: "Synced", at: "2026-01-02T00:00:00+00:00" },
      { key: "failed", label: "Failed", at: "2026-01-03T00:00:00+00:00" },
    ],
    groups: ["Failed", "Synced"],
  },
  chips: {
    cells: [
      [{ kind: "error", text: "ERROR", title: "" }],
      [{ kind: "warning", text: "WARN", title: "" }],
      [{ kind: "error", text: "ERROR", title: "" }],
    ],
    groups: ["ERROR", "WARN"],
  },
  timeseries: {
    cells: [
      { value: 3, unit: "items", samples: [], window_secs: 60 },
      { value: 5, unit: "items", samples: [], window_secs: 60 },
    ],
    groups: ["3 items", "5 items"],
  },
  quantity: {
    cells: [
      { value: 3, unit: "count" },
      { value: null, unit: "count", note: "unknown" },
    ],
    groups: ["3", "unknown"],
  },
  membership: { cells: [{ applies: true }, { applies: false }], groups: ["in", "out"] },
  // A row of buttons says nothing to group by: one group, drawn as "—".
  actions: {
    cells: [
      [{ id: "sync", label: "Sync", enabled: true }],
      [{ id: "stop", label: "Stop", enabled: true }],
    ],
    groups: [""],
  },
};

/// The groups the grid's own data view makes of `cells` under the
/// column's grouping, as a grid with that column dropped on its
/// grouping bar does.
function groupsOf(
  type: ColumnType,
  cells: unknown[],
): { groups: SlickGroup[]; grouping: Grouping } {
  const spec: ColumnSpec = {
    field: "cell",
    header: "Cell",
    type,
    default_visible: true,
    editable: false,
  };
  const [col] = typedColumns<Record<string, unknown>>([spec], {
    groupable: true,
    chips: { who: () => undefined, entity: () => undefined },
  });
  const dataView = new SlickDataView({});
  dataView.setItems(cells.map((cell, i) => ({ id: `r${i}`, cell })));
  dataView.setGrouping(col.grouping!);
  return { groups: dataView.getGroups(), grouping: col.grouping! };
}

describe("a grid grouped by a column of any type", () => {
  /** Grouping the Problems grid by Severity made one group titled
   *  "Severity: [object Object]": a chips cell is an object, and the
   *  grid keys a group by its value as a string. Every type here groups
   *  by the words its cell shows. */
  for (const type of Object.keys(GROUPED) as ColumnType[]) {
    it(`groups a ${type} column by what its cells say`, () => {
      const { cells, groups: want } = GROUPED[type];
      const { groups, grouping } = groupsOf(type, cells);
      expect(groups.map((g) => String(g.value)).sort()).toEqual(want);
      for (const g of groups) {
        const title = (grouping.formatter as (g: unknown) => unknown)(g) as HTMLElement;
        expect(title.textContent).not.toContain("[object Object]");
        expect(title.textContent).toMatch(/^Cell: .+ \(\d+\)$/);
      }
    });
  }

  /** The Problems grid is grouped by the server, which sends each
   *  group's true count; the grid finds it under the key its data view
   *  gave the group. With every severity keyed "[object Object]" the
   *  counts of all of them landed on the one group (15805 of 404 shown). */
  it("finds each server group's count under the key the grid gives it", () => {
    const { cells } = GROUPED.chips;
    const { groups, grouping } = groupsOf("chips", cells);
    const counts = countsByKey(
      [
        { values: ["error"], count: 40, sample: { cell: cells[0] } },
        { values: ["warning"], count: 7, sample: { cell: cells[1] } },
      ],
      [grouping.getter as Getter<Record<string, unknown>>],
    );
    expect(Object.fromEntries(groups.map((g) => [g.value, counts.get(g.groupingKey)]))).toEqual({
      ERROR: 40,
      WARN: 7,
    });
  });
});
