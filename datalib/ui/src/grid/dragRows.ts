// Dragging a grid's selected rows out of it, onto a label or a folder of
// the sidebar. Only a press on a row already selected drags them; a chip
// in any other row drags alone, as the link it is.
import { startDrag } from "@/cards/nodeDrag";
import type { Subject } from "@/cards/annotateMany";

const TYPED_IN = "input, textarea, select, [contenteditable]";

/// Returns the way to stop.
export function dragSelectedRows(box: HTMLElement, subjects: () => Subject[]): () => void {
  let armed: HTMLElement | null = null;
  const disarm = () => {
    armed?.removeAttribute("draggable");
    armed = null;
  };
  const down = (e: PointerEvent) => {
    disarm();
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const at = e.target as Element;
    const row = at.closest<HTMLElement>(".slick-row");
    if (!row?.querySelector(".slick-cell.selected") || at.closest(TYPED_IN)) return;
    armed = row;
    row.setAttribute("draggable", "true");
  };
  // SlickGrid prevents the default of every press on a cell, and the
  // browser then starts no drag.
  const keepFromGrid = (e: MouseEvent) => {
    if (armed) e.stopPropagation();
  };
  const start = (e: DragEvent) => {
    if (armed?.contains(e.target as Node)) startDrag(e, subjects());
  };
  box.addEventListener("pointerdown", down, true);
  box.addEventListener("mousedown", keepFromGrid, true);
  box.addEventListener("pointerup", disarm, true);
  box.addEventListener("dragstart", start);
  box.addEventListener("dragend", disarm);
  return () => {
    box.removeEventListener("pointerdown", down, true);
    box.removeEventListener("mousedown", keepFromGrid, true);
    box.removeEventListener("pointerup", disarm, true);
    box.removeEventListener("dragstart", start);
    box.removeEventListener("dragend", disarm);
  };
}
