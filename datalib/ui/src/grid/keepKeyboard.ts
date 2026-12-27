// Keeps the keyboard in a grid while its rows come and go.
//
// Since 11.2 SlickGrid puts the focus on a cell, and moves it off one it
// is about to remove. It looks for that cell in `document.activeElement`,
// which for a grid in a card's shadow root is the card, so it never finds
// it: a click left the focus on a cell of the row clicked before, and once
// that row scrolled away or was drawn again the arrows and Enter went
// nowhere. The grid also has an element of its own that takes keys and is
// never removed. The focus goes there, and the keys still act on the
// grid's active cell.
//
// Not on `focusin`: a press on a cell focuses it too, and moving the focus
// during a press stops the drag it may be starting (`dragRows.ts`).
import type { SlickGrid } from "@slickgrid-universal/common";

export function keepKeyboard(grid: SlickGrid) {
  const box = grid.getContainerNode();
  const focused = (): Element | null => {
    const at = (box.getRootNode() as Document | ShadowRoot).activeElement;
    return at && box.contains(at) ? at : null;
  };
  grid.onActiveCellChanged.subscribe(() => {
    if (focused()?.classList.contains("slick-cell")) grid.focus("internal");
  });
  grid.onBeforeRemoveCachedRow.subscribe((_e, { row }) => {
    const on = focused()?.closest<HTMLElement>(".slick-row");
    if (on && Number(on.dataset.row) === row) grid.focus("internal");
  });
}
