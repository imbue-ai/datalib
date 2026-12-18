// The right-click menu's entries, and how a grid opens one. Every menu
// in the app is drawn by `cards/ChipMenu.ce.vue`; this is what goes in it.
//
// A grid's entries are worked out once, as the menu opens, from the row
// under the click. A live refresh moves rows while a menu is open: worked
// out again at the click, an entry would act on whatever row now sits
// there, or be a different entry altogether.
import { shallowRef, type ShallowRef } from "vue";
import type { Column, SlickGrid } from "@slickgrid-universal/common";

/// One of several small buttons an entry draws in a row: a star, a thumb.
export type MenuChoice = {
  id: string;
  /// What a screen reader and a hover call it.
  label: string;
  glyph: string;
  on: boolean;
};

/// An entry as the menu draws it. A pick is reported by `id`.
export type MenuItem = {
  id: string;
  label: string;
  /// A line above it.
  separator?: boolean;
  /// Why it cannot be taken now, shown on hover; null when it can.
  disabled?: string | null;
  /// It stops, empties or removes something.
  danger?: boolean;
  /// Ticked, not ticked, or ticked for only some of what it is about;
  /// absent for an entry that is no tick box.
  checked?: boolean | "mixed";
  submenu?: MenuItem[];
  /// Drawn in place of the label, in one row.
  choices?: MenuChoice[];
};

/// An entry that carries what it does, as the grids write theirs.
export type MenuEntry = {
  name: string;
  disabled?: string | null;
  danger?: boolean;
  /// A line between groups of entries, nothing else.
  separator?: boolean;
  checked?: boolean | "mixed";
  submenu?: MenuEntry[];
  choices?: (Omit<MenuChoice, "id"> & { action: () => void })[];
  action?: () => void;
};

export type MenuAt = { x: number; y: number };
export type OpenMenu = MenuAt & { items: MenuItem[]; run: (id: string) => void };

/// `entries` as the menu draws them, with `run` doing what a pick says.
/// A separator with nothing above or below it draws no line.
export function openedMenu(entries: readonly MenuEntry[], at: MenuAt): OpenMenu {
  const actions = new Map<string, () => void>();
  const itemsOf = (list: readonly MenuEntry[], path: string): MenuItem[] => {
    const out: MenuItem[] = [];
    let line = false;
    list.forEach((e, i) => {
      if (e.separator) {
        line = out.length > 0;
        return;
      }
      const id = `${path}${i}`;
      if (e.action && !e.disabled) actions.set(id, e.action);
      out.push({
        id,
        label: e.name,
        ...(line ? { separator: true } : {}),
        ...(e.disabled ? { disabled: e.disabled } : {}),
        ...(e.danger ? { danger: true } : {}),
        ...(e.checked !== undefined ? { checked: e.checked } : {}),
        ...(e.submenu ? { submenu: itemsOf(e.submenu, `${id}.`) } : {}),
        ...(e.choices
          ? {
              choices: e.choices.map(({ action, ...c }, n) => {
                actions.set(`${id}.${n}`, action);
                return { ...c, id: `${id}.${n}` };
              }),
            }
          : {}),
      });
      line = false;
    });
    return out;
  };
  return { ...at, items: itemsOf(entries, ""), run: (id) => actions.get(id)?.() };
}

/// The cell a right-click landed on.
export type MenuCell = {
  row: number;
  column: Column | undefined;
  /// The cell's element, and what in it was pressed.
  el: HTMLElement | null;
  target: EventTarget | null;
};

/// A menu's entries, or the way to make them when some of what they show
/// has yet to be asked: the menu opens on what is known and is drawn again
/// once `until` resolves. `entries` must answer for the rows the menu
/// opened on, and offer the same entries both times.
export type MenuMake = MenuEntry[] | { entries: () => MenuEntry[]; until: Promise<unknown> };

/// Opens a menu in `open`, the ref the card draws (`ChipMenu`).
export function showMenu(open: ShallowRef<OpenMenu | null>, make: MenuMake, at: MenuAt): void {
  const draw = Array.isArray(make) ? () => make : make.entries;
  const menu = openedMenu(draw(), at);
  open.value = menu.items.length ? menu : null;
  if (Array.isArray(make)) return;
  void make.until.then(() => {
    if (open.value === menu) open.value = openedMenu(draw(), at);
  });
}

/// Opens `entries` for a right-click on one of the grid's cells, in place
/// of the browser's menu.
export function menuOnCells(
  grid: SlickGrid,
  open: ShallowRef<OpenMenu | null>,
  entries: (cell: MenuCell) => MenuMake,
): void {
  grid.onContextMenu.subscribe((e) => {
    const ev = e.getNativeEvent<MouseEvent>();
    const cell = ev && grid.getCellFromEvent(ev);
    if (!ev || !cell) return;
    ev.preventDefault();
    const make = entries({
      row: cell.row,
      column: grid.getColumns()[cell.cell],
      el: grid.getCellNode(cell.row, cell.cell) ?? null,
      target: ev.target,
    });
    showMenu(open, make, { x: ev.clientX, y: ev.clientY });
  });
}

export const noMenu = (): ShallowRef<OpenMenu | null> => shallowRef(null);

/// What a grid grouped by its columns offers on any of its rows.
export function groupEntries(grouped: boolean, on: GroupActions): MenuEntry[] {
  if (!grouped) return [];
  return [
    { name: "", separator: true },
    { name: "Collapse all groups", action: on.collapse },
    { name: "Expand all groups", action: on.expand },
    { name: "Clear grouping", action: on.clear },
  ];
}
export type GroupActions = { collapse: () => void; expand: () => void; clear: () => void };

type Size = { width: number; height: number };
const MARGIN = 8;

/// Where a menu of `size` opens for a press at `at`: there, or moved left
/// and up just enough to stay on screen.
export function menuPlacement(
  at: MenuAt,
  size: Size,
  viewport: Size,
): { left: number; top: number } {
  return {
    left: Math.max(0, Math.min(at.x, viewport.width - size.width - MARGIN)),
    top: Math.max(0, Math.min(at.y, viewport.height - size.height - MARGIN)),
  };
}

/// Where a submenu of `size` opens for the entry `box`: at its right,
/// else at its left, level with it unless it would run off the bottom.
export function submenuPlacement(
  box: { left: number; right: number; top: number },
  size: Size,
  viewport: Size,
): { left: number; top: number } {
  const fitsRight = box.right + size.width + MARGIN <= viewport.width;
  const x = fitsRight ? box.right : Math.max(0, box.left - size.width);
  return menuPlacement({ x, y: box.top }, size, viewport);
}

/// What a key does in an open menu. `rows` is how many of the open
/// panel's rows a person can land on, `at` the one they are on (-1 for
/// none).
export function stepInMenu(key: string, at: number, rows: number): number | null {
  if (rows === 0) return null;
  switch (key) {
    case "ArrowDown":
      return (at + 1) % rows;
    case "ArrowUp":
      return at <= 0 ? rows - 1 : at - 1;
    case "Home":
      return 0;
    case "End":
      return rows - 1;
    default:
      return null;
  }
}

/// The entry typing `typed` lands on: the first after `at` whose name
/// starts with it, going round; null for none.
export function typedInMenu(typed: string, labels: readonly string[], at: number): number | null {
  const want = typed.toLowerCase();
  // One letter again moves on to the next; more letters may stay put.
  const from = typed.length === 1 ? at + 1 : Math.max(at, 0);
  for (let n = 0; n < labels.length; n++) {
    const i = (from + n) % labels.length;
    if (labels[i]!.toLowerCase().startsWith(want)) return i;
  }
  return null;
}
