// What the status bar's lockdown switches say (`components/LockdownSwitches.vue`).
// The switches themselves are the desktop app's (`datalib/tauri/src/lockdown.rs`).
import type { LockdownState } from "@/desktop";

export function networkLabel(s: LockdownState): string {
  return s.network ? "Network locked" : "Network open";
}

export function writesLabel(s: LockdownState): string {
  return s.writes ? "Writes in library" : "Writes anywhere";
}

export function networkTitle(s: LockdownState): string {
  return s.network
    ? "The library reaches nothing but this machine. Click to let it reach the network again; it restarts."
    : "The library may reach the network. Click to lock it to this machine; it restarts.";
}

export function writesTitle(s: LockdownState): string {
  return s.writes
    ? "The library writes nowhere but its own folder. Click to let it write elsewhere again; it restarts."
    : "The library may write outside its folder. Click to hold it to its folder; it restarts.";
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
