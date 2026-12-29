// Tiny module-level toast store.

import { reactive } from "vue";
import { onSessionEnded, sessionEnded } from "./session";
import { track } from "./telemetry";

export type ToastLevel = "error" | "warn" | "info";

export type ToastAction = { label: string; run: () => void };

export type Toast = {
  id: number;
  level: ToastLevel;
  message: string;
  // ms after which the toast auto-dismisses. `null` = sticky (user
  // must click ×). Errors default to sticky so a one-shot blip isn't
  // missed; info/warn auto-dismiss.
  timeoutMs: number | null;
  // The server's "not now" (`isNotNow`): the upgrade has yet to rebuild
  // what was asked for.
  notNow: boolean;
  /// A button beside the message: Undo.
  action: ToastAction | null;
};

// Exported so <ToastStack/> can iterate. Don't mutate from outside —
// use `pushToast` / `dismissToast`.
export const toasts = reactive<Toast[]>([]);

// While an upgrade rebuilds a store, every read of it is refused, and
// each refusal would be a toast (AGENTS.md §"While an upgrade runs, the
// app may show less"). So while the line under the toolbar says the
// library is being updated, a refusal is only logged, the line having said
// it, and any other error is kept here, one per message, for that line to
// turn red and list.
export const heldErrors = reactive<string[]>([]);
const HELD_MAX = 50;
// `null` until the page knows whether this launch has an upgrade to run.
let holding: boolean | null = false;
const refusals = new Set<string>();

/// Errors raised while `on` go to `heldErrors`, and so do the error
/// toasts already showing; turning it off forgets them. A refusal raised
/// while it is `null` is toasted if it turns out no upgrade explains it.
export function holdErrors(on: boolean | null): void {
  const unexplained = holding === null && on === false ? [...refusals] : [];
  holding = on;
  if (on === null) return;
  if (!on) {
    heldErrors.splice(0);
    refusals.clear();
    for (const m of unexplained) pushToast(m, "error", null, true);
    return;
  }
  for (const t of toasts.filter((t) => t.level === "error")) {
    if (!t.notNow) hold(t.message);
    dismissToast(t.id);
  }
}

/// `false` when the message is held already.
function hold(message: string): boolean {
  if (heldErrors.includes(message)) return false;
  heldErrors.push(message);
  if (heldErrors.length > HELD_MAX) heldErrors.splice(0, heldErrors.length - HELD_MAX);
  return true;
}

let nextId = 1;
// De-dupe identical-message toasts within this window. The search box
// re-runs on every keystroke, so a persistent backend error would
// otherwise paint a fresh toast each character.
const DEDUPE_WINDOW_MS = 5_000;
const recent = new Map<string, number>();

/// A `notNow` toast is logged at `info`: the server is as it should be.
export function pushToast(
  message: string,
  level: ToastLevel = "error",
  timeoutMs: number | null = level === "error" ? null : 4_000,
  notNow = false,
  action: ToastAction | null = null,
): number | null {
  if (sessionEnded()) return null;
  const logged = notNow ? "info" : level;
  if (notNow && holding !== false) {
    if (!refusals.has(message))
      track("toast", undefined, { level: logged, msg: `held: ${message}` });
    refusals.add(message);
    return null;
  }
  if (holding && level === "error") {
    if (hold(message)) track("toast", undefined, { level: logged, msg: `held: ${message}` });
    return null;
  }
  const now = Date.now();
  const key = `${level}|${message}`;
  const last = recent.get(key);
  // Two changes may read the same, and each is its own to undo.
  if (!action && last !== undefined && now - last < DEDUPE_WINDOW_MS) return null;
  recent.set(key, now);
  // Only the latest offers its button: a stack of them asks which is which.
  if (action) for (const t of toasts.filter((t) => t.action)) dismissToast(t.id);

  const id = nextId++;
  toasts.push({ id, level, message, timeoutMs, notNow, action });
  // Gone from the screen in seconds; the log is where it can be read again.
  track("toast", undefined, { level: logged, msg: message });
  if (timeoutMs !== null) {
    window.setTimeout(() => dismissToast(id), timeoutMs);
  }
  return id;
}

export function dismissToast(id: number): void {
  const i = toasts.findIndex((t) => t.id === id);
  if (i >= 0) toasts.splice(i, 1);
}

// Once the server has refused this tab, every request fails the same way
// and each failure would be a toast of its own. One says why, in place of
// them all; the server will not take the page's events any more either.
onSessionEnded(() => {
  toasts.splice(0, toasts.length, {
    id: nextId++,
    level: "error",
    message:
      "Datalib was restarted, so this tab can no longer reach it. Open the address it printed when it started, or reopen the app.",
    timeoutMs: null,
    notNow: false,
    action: null,
  });
});
