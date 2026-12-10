// Favorites are links in Home, in a folder of Home called "Favorites"
// (datalib/backend/home/README.md): the bar's ☆ makes one to what the tab
// shows and ★ removes it. The tree shows, renames, moves and removes them as
// it does every link of Home, so the browser keeps no list of its own.
import type { LibraryChild } from "@/api";
import { parseNode } from "@/uri";

export const FAVORITES_FOLDER = "Favorites";

/// The uuid of Home's Favorites folder among Home's own entries: the first
/// folder of that name. Null before the first ☆ makes it.
export function favoritesFolder(home: readonly LibraryChild[]): string | null {
  const folder = home.find((c) => c.home && c.target === undefined && c.label === FAVORITES_FOLDER);
  return folder ? parseNode(folder.name) : null;
}

/// The uuid of the link in `entries` to `target`, which ★ removes; null
/// when none names it.
export function favoriteLink(entries: readonly LibraryChild[], target: string): string | null {
  const link = entries.find((c) => c.home && c.target === target);
  return link ? parseNode(link.name) : null;
}
