// A pane's ☆ makes a link directly under Bookmarks, the person's part of
// the tree (datalib/backend/home/README.md), to what the pane shows, and ★
// removes it. The tree shows, renames, moves and removes them as it does
// every link there, so the browser keeps no list of its own.
import type { LibraryChild } from "@/api";
import { parseNode } from "@/uri";

/// The uuid of the link in `entries` to `target`, which ★ removes; null
/// when none names it.
export function bookmarkLink(entries: readonly LibraryChild[], target: string): string | null {
  const link = entries.find((c) => c.home && c.target === target);
  return link ? parseNode(link.name) : null;
}
