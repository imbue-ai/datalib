// What a click and the keys select in a list that is not a grid, as Mail
// and the Finder have it: a click one row, ⌘/Ctrl-click one more or one
// less, Shift-click and Shift+arrows a run of them, ⌘A every row held.
// The grid's own selection model does the same for the tables
// (`rowIdioms.ts`), and the two are one selection in the Search card.
import { stepThroughList, stepThroughSelection } from "./rowIdioms";

export type ListPicks = {
  ids: ReadonlySet<string>;
  /// The row the keyboard is on, and the one Enter opens.
  current: string | null;
  /// Where a run picked with Shift starts.
  anchor: string | null;
};

type Mods = Pick<KeyboardEvent, "shiftKey" | "ctrlKey" | "metaKey">;
type Keys = Mods & Pick<KeyboardEvent, "key" | "altKey">;

export const onlyPick = (id: string): ListPicks => ({
  ids: new Set([id]),
  current: id,
  anchor: id,
});

/// The rows from `a` to `b`, both included; `b` alone when the list no
/// longer holds `a`.
function run(order: readonly string[], a: string | null, b: string): string[] {
  const to = order.indexOf(b);
  const from = a === null ? to : order.indexOf(a);
  if (from < 0) return [b];
  return order.slice(Math.min(from, to), Math.max(from, to) + 1);
}

export function clickInList(
  was: ListPicks,
  order: readonly string[],
  id: string,
  mods: Mods,
): ListPicks {
  const adds = mods.metaKey || mods.ctrlKey;
  if (mods.shiftKey) {
    const anchor = was.anchor !== null && order.includes(was.anchor) ? was.anchor : was.current;
    const between = run(order, anchor, id);
    return {
      ids: new Set([...(adds ? was.ids : []), ...between]),
      current: id,
      anchor: anchor ?? id,
    };
  }
  if (!adds) return onlyPick(id);
  const ids = new Set(was.ids);
  if (!ids.delete(id)) {
    ids.add(id);
    return { ids, current: id, anchor: id };
  }
  const left = order.filter((o) => ids.has(o));
  const current = was.current !== null && ids.has(was.current) ? was.current : (left[0] ?? null);
  return { ids, current, anchor: id };
}

/// What a key picks, or null for one that picks nothing.
export function keyInList(was: ListPicks, order: readonly string[], key: Keys): ListPicks | null {
  const mod = key.metaKey || key.ctrlKey;
  if (mod && !key.altKey && !key.shiftKey && key.key.toLowerCase() === "a") {
    return order.length
      ? { ids: new Set(order), current: was.current ?? order[0]!, anchor: was.anchor }
      : null;
  }
  const at = was.current === null ? -1 : order.indexOf(was.current);
  if (key.shiftKey) {
    const to = stepThroughList({ ...plain(key), shiftKey: false }, at, order.length);
    return to === null ? null : clickInList(was, order, order[to]!, SHIFT);
  }
  const picked = order.flatMap((id, i) => (was.ids.has(id) ? [i] : []));
  const among = stepThroughSelection(plain(key), at < 0 ? null : at, picked);
  if (among !== null) return { ...was, current: order[among]! };
  const to = stepThroughList(plain(key), at, order.length);
  return to === null ? null : onlyPick(order[to]!);
}

const SHIFT: Mods = { shiftKey: true, ctrlKey: false, metaKey: false };
// An event's own fields are getters, which a spread leaves behind.
const plain = (k: Keys): Keys => ({
  key: k.key,
  altKey: k.altKey,
  shiftKey: k.shiftKey,
  ctrlKey: k.ctrlKey,
  metaKey: k.metaKey,
});
