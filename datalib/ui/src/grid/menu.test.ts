import { describe, expect, it } from "vitest";
import {
  groupEntries,
  noMenu,
  openedMenu,
  showMenu,
  stepInMenu,
  submenuPlacement,
  typedInMenu,
  type MenuEntry,
} from "./menu";

const at = { x: 1, y: 2 };

describe("a menu's entries", () => {
  /// The regression: an entry was looked up again at the click, by the
  /// row's index and the entry's slot. A row claimed by a sync between
  /// the opening and the click turned "Sync now" into "Stop the sync".
  it("are the ones the menu opened with, whatever changed before the click", () => {
    const ran: string[] = [];
    let claimed = false;
    const entries = (): MenuEntry[] => [
      claimed
        ? { name: "Stop the sync", action: () => ran.push("stop") }
        : { name: "Sync now", action: () => ran.push("sync") },
    ];
    const menu = openedMenu(entries(), at);
    claimed = true;
    menu.run(menu.items[0]!.id);
    expect(ran).toEqual(["sync"]);
  });

  it("do nothing when the entry was disabled", () => {
    const ran: string[] = [];
    const menu = openedMenu(
      [{ name: "Sync now", disabled: "already syncing", action: () => ran.push("sync") }],
      at,
    );
    menu.run(menu.items[0]!.id);
    expect(ran).toEqual([]);
    expect(menu.items[0]!.disabled).toBe("already syncing");
  });

  it("draw a line only between entries, however many separators lie there", () => {
    const line: MenuEntry = { name: "", separator: true };
    const { items } = openedMenu([line, { name: "a" }, line, line, { name: "b" }, line], at);
    expect(items.map((i) => [i.label, i.separator ?? false])).toEqual([
      ["a", false],
      ["b", true],
    ]);
  });

  it("run from a submenu and from a row of choices, each its own", () => {
    const ran: string[] = [];
    const star = (n: number) => ({
      glyph: "☆",
      label: `${n}`,
      on: false,
      action: () => ran.push(`star ${n}`),
    });
    const { items, run } = openedMenu(
      [
        { name: "Stars", choices: [star(1), star(2)] },
        {
          name: "Label",
          submenu: [{ name: "Bridge", checked: "mixed", action: () => ran.push("Bridge") }],
        },
      ],
      at,
    );
    run(items[0]!.choices![1]!.id);
    run(items[1]!.submenu![0]!.id);
    run(items[1]!.id);
    expect(ran).toEqual(["star 2", "Bridge"]);
    expect(items[1]!.submenu![0]!.checked).toBe("mixed");
  });

  it("offer grouping's commands only while something is grouped", () => {
    const on = { collapse: () => {}, expand: () => {}, clear: () => {} };
    expect(groupEntries(false, on)).toEqual([]);
    expect(groupEntries(true, on).map((e) => e.name)).toContain("Clear grouping");
  });
});

describe("a menu that has to ask", () => {
  it("opens on what is known, and is drawn again once the rest is", async () => {
    const open = noMenu();
    let ticked = false;
    let answer!: () => void;
    const until = new Promise<void>((r) => (answer = r));
    showMenu(open, { entries: () => [{ name: "Bridge", checked: ticked }], until }, at);
    expect(open.value!.items[0]!.checked).toBe(false);
    ticked = true;
    answer();
    await until;
    expect(open.value!.items[0]!.checked).toBe(true);
  });

  it("stays closed when it was closed meanwhile", async () => {
    const open = noMenu();
    const until = Promise.resolve();
    showMenu(open, { entries: () => [{ name: "Bridge" }], until }, at);
    open.value = null;
    await until;
    expect(open.value).toBeNull();
  });
});

describe("the keys in a menu", () => {
  it("walk it round, and go to either end", () => {
    expect(stepInMenu("ArrowDown", -1, 3)).toBe(0);
    expect(stepInMenu("ArrowDown", 2, 3)).toBe(0);
    expect(stepInMenu("ArrowUp", -1, 3)).toBe(2);
    expect(stepInMenu("ArrowUp", 0, 3)).toBe(2);
    expect(stepInMenu("End", 0, 3)).toBe(2);
    expect(stepInMenu("a", 0, 3)).toBeNull();
    expect(stepInMenu("ArrowDown", -1, 0)).toBeNull();
  });

  it("jump to the entry typed, the next one for the same letter again", () => {
    const labels = ["Open", "Copy UUID", "Copy link"];
    expect(typedInMenu("c", labels, 0)).toBe(1);
    expect(typedInMenu("c", labels, 1)).toBe(2);
    expect(typedInMenu("c", labels, 2)).toBe(1);
    expect(typedInMenu("copy l", labels, 1)).toBe(2);
    expect(typedInMenu("z", labels, 0)).toBeNull();
  });
});

describe("a submenu's place", () => {
  const view = { width: 1000, height: 500 };
  const size = { width: 200, height: 100 };
  it("is at its entry's right, else its left, inside the window", () => {
    expect(submenuPlacement({ left: 100, right: 300, top: 50 }, size, view)).toEqual({
      left: 300,
      top: 50,
    });
    expect(submenuPlacement({ left: 700, right: 900, top: 50 }, size, view).left).toBe(500);
    expect(submenuPlacement({ left: 100, right: 300, top: 480 }, size, view).top).toBe(392);
  });
});
