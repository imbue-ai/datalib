// Keeps the keyboard in a grid while its rows come and go.
//
// Since 11.2 SlickGrid puts the focus on a cell, and moves it off one it
// is about to remove. It looks for that cell in `document.activeElement`,
// which for a grid in a card's shadow root is the card, so it never finds
// it: a click left the focus on a cell of the row clicked before, and once
// that row scrolled away or was drawn again the arrows and Enter went
// nowhere. The grid also has an element of its own that takes keys and is
// never removed, so a focused cell hands the focus to that.
import type { SlickGrid } from "@slickgrid-universal/common";

/// The keys act on the grid's active cell, not on the focused element. An
/// editor, or a chip, inside a cell keeps the focus.
export function keepKeyboard(grid: SlickGrid) {
  grid.getContainerNode().addEventListener("focusin", (e) => {
    if ((e.target as Element).classList.contains("slick-cell")) grid.focus("internal");
  });
}
