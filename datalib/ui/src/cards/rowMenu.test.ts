import { describe, expect, it, vi } from "vitest";
import type { SearchRow } from "@/api";
import { rowMenu, type RowMenuHost, type RowMenuScope } from "./rowMenu";

const row = (uuid: string, over: Partial<SearchRow> = {}) =>
  ({ uuid, document_uuid: uuid, ...over }) as SearchRow;

function host(over: Partial<RowMenuHost> = {}): RowMenuHost {
  return {
    open: vi.fn(),
    openBeside: vi.fn(),
    openInTabs: vi.fn(),
    annotate: [{ name: "Label ✊" }],
    mute: vi.fn(),
    chip: vi.fn(),
    contacts: [],
    addContacts: vi.fn(),
    narrow: vi.fn(),
    copy: vi.fn(),
    openSource: vi.fn(),
    revealLabel: "Show in Finder",
    reveal: vi.fn(),
    groups: { collapse: vi.fn(), expand: vi.fn(), clear: vi.fn() },
    ...over,
  };
}

function scope(targets: SearchRow[], over: Partial<RowMenuScope> = {}): RowMenuScope {
  return {
    anchor: targets[0]!,
    targets,
    copy: null,
    filter: [],
    notion: [],
    chip: null,
    files: [],
    grouped: false,
    ...over,
  };
}

const names = (m: RowMenuScope, h = host()) =>
  rowMenu(m, h)
    .filter((e) => !e.separator)
    .map((e) => e.name);

describe("rowMenu", () => {
  it("offers one row what can be done to it, and nothing that would do nothing", () => {
    expect(names(scope([row("log")]))).toEqual([
      "Open document",
      "Open beside",
      "Open in a new tab",
      "Label ✊",
      "Copy UUID",
    ]);
  });

  it("counts the rows each entry acts on, and hands it those", () => {
    const rows = [
      row("a", { muted: "no", source_url: "https://enterprise.org/1", upstream_id: "1" }),
      row("b", { muted: "yes", source_url: "file:///etc/passwd" }),
      row("c", { muted: "no", source_url: "https://enterprise.org/3" }),
    ];
    const h = host({ contacts: [rows[0]!, rows[2]!] });
    const m = scope(rows, { files: ["/bridge.pdf"] });
    expect(names(m, h)).toEqual([
      "Open document",
      "Open beside",
      "Open 3 in new tabs",
      "Label ✊",
      "Mute (2)",
      "Unmute",
      "Add to contacts (2)",
      "Copy UUIDs",
      "Copy upstream IDs",
      "Open source (2)",
      "Show in Finder",
    ]);
    const pick = (name: string) => rowMenu(m, h).find((e) => e.name === name)!.action!();
    pick("Mute (2)");
    expect(h.mute).toHaveBeenCalledWith([rows[0], rows[2]], true);
    pick("Open source (2)");
    expect(h.openSource).toHaveBeenCalledWith([rows[0]!.source_url, rows[2]!.source_url]);
    pick("Copy UUIDs");
    expect(h.copy).toHaveBeenCalledWith("a,b,c");
  });

  it("opens twenty tabs at most", () => {
    const entry = (n: number) =>
      rowMenu(scope(Array.from({ length: n }, (_, i) => row(`${i}`))), host())[2]!;
    expect(entry(20).disabled).toBeNull();
    expect(entry(21).disabled).toContain("20");
  });

  it("offers the grouping commands only while rows are grouped", () => {
    const flat = names(scope([row("a")])).length;
    expect(names(scope([row("a")], { grouped: true })).length).toBe(flat + 3);
  });
});
