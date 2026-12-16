// What a person just did, and how to take it back: the toast that says it
// carries an Undo button, and ⌘Z (Ctrl+Z) undoes the last. Kept for this
// page only. Whoever makes a change offers its undoing; nothing here knows
// what a change was.
import { dismissToast, pushToast } from "./toasts";

type Done = { undo: () => Promise<void>; toast: number | null };
const done: Done[] = [];
const KEPT = 20;
const SHOWN_MS = 8_000;

export function offerUndo(message: string, undo: () => Promise<void>): void {
  const entry: Done = { undo, toast: null };
  entry.toast = pushToast(message, "info", SHOWN_MS, false, {
    label: "Undo",
    run: () => void undoThis(entry),
  });
  done.push(entry);
  if (done.length > KEPT) done.shift();
}

async function undoThis(entry: Done): Promise<void> {
  const at = done.indexOf(entry);
  if (at < 0) return;
  done.splice(at, 1);
  if (entry.toast !== null) dismissToast(entry.toast);
  try {
    await entry.undo();
    pushToast("Undone", "info");
  } catch (e) {
    pushToast(`Could not undo it: ${(e as Error).message}`);
  }
}

/// Undoes the last thing done; false when there is none.
export function undoLast(): boolean {
  const last = done[done.length - 1];
  if (!last) return false;
  void undoThis(last);
  return true;
}

/// Whether a key asks to undo, and not in a box being typed in, whose own
/// undo it is.
export function asksToUndo(e: KeyboardEvent): boolean {
  if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== "z") {
    return false;
  }
  const el = e.composedPath()[0];
  return !(
    el instanceof HTMLElement &&
    (el.isContentEditable || el.matches("input, textarea, select"))
  );
}
