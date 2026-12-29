// A pane's ☆ files what the pane shows under the label the Annotations app
// keeps for bookmarks (`role: "bookmarks"`, datalib/backend/annotations/README.md),
// and ★ takes that filing away. The label lists them as it lists anything
// filed, so the browser keeps no list of its own.
import type { Annotation } from "@/cards/annotations";

/// Whether what was said about a thing files it under the bookmarks label.
export function isBookmarked(said: readonly Annotation[]): boolean {
  return said.some(
    (a) => a.kind === "filing" && a.value === 1 && !a.awaiting && a.label_role === "bookmarks",
  );
}
