// Where the click or key that asked for an open wants it: this tab, a new
// tab (⌘ or Ctrl, ⇧ to bring it to the front), or beside the view (⌥). A
// card asks for an open with no event in hand, so the host reads the last
// click instead: the window notes every click as it passes, and a link in
// a document's frame, which the window does not see, notes its own.
import type { How } from "@/views/browser";

/// How long after a click an open still counts as asked for by it.
const FRESH_MS = 1000;

let last: { how: How; at: number } | null = null;

export function howOf(ev: {
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  button?: number;
}): How {
  if (ev.metaKey || ev.ctrlKey || ev.button === 1) return ev.shiftKey ? "front" : "tab";
  if (ev.altKey) return "beside";
  return "here";
}

export function noteClick(ev: MouseEvent | KeyboardEvent, now = Date.now()): void {
  noteHow(howOf(ev), now);
}

/// For a key the window does not read as a click: ⌘Enter in the search box.
export function noteHow(how: How, now = Date.now()): void {
  last = { how, at: now };
}

/// How the last click asked for an open, once: "here" when none did lately.
export function takeHow(now = Date.now()): How {
  const was = last;
  last = null;
  return was && now - was.at <= FRESH_MS ? was.how : "here";
}
