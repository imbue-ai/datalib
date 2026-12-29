// What the status bar's lockdown switches say (`components/LockdownSwitches.vue`).
// The switches themselves are the desktop app's (`datalib/tauri/src/lockdown.rs`).
import type { LockdownState } from "@/desktop";

export function networkLabel(s: LockdownState): string {
  return s.network ? "Network locked" : "Network open";
}

export function writesLabel(s: LockdownState): string {
  return s.writes ? "Writes in library" : "Writes anywhere";
}

// Each switch is Datalib's, not this library's: it holds every library,
// and it is also on the libraries screen and in Settings.
const EVERY =
  "This switch is for all of Datalib, not this library alone: every library opens under it.";

export function networkTitle(s: LockdownState): string {
  return [
    s.network
      ? "Network locked: no library reaches anything but this Mac."
      : "Network open: libraries may reach the network.",
    EVERY,
    s.network
      ? "Click to unlock the network. This library restarts."
      : "Click to lock the network. This library restarts.",
  ].join("\n");
}

export function writesTitle(s: LockdownState): string {
  return [
    s.writes
      ? "Writes in library: no library writes outside its own folder, except to macOS's cache of compiled GPU code and the map tiles every library shares."
      : "Writes anywhere: libraries may write outside their folders.",
    EVERY,
    s.writes
      ? "Click to let libraries write elsewhere. This library restarts."
      : "Click to hold every library to its folder. This library restarts.",
  ].join("\n");
}

/** The refusals since the library opened, for the badge's tooltip. */
export function refusedTitle(s: LockdownState): string {
  const lines = s.latest.map((r) => `${r.program}: ${r.what}`);
  const more =
    s.refused > s.latest.length ? [`…and ${s.refused - s.latest.length} before these`] : [];
  return [
    `${s.refused} attempt${s.refused === 1 ? "" : "s"} refused since the library opened:`,
    ...lines,
    ...more,
  ].join("\n");
}
