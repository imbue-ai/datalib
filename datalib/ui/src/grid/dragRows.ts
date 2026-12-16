// Dragging a grid's selected rows out of it, onto a label or a folder of
// the sidebar. Only a press on a row already selected drags: on any other,
// a drag across a cell still selects its text.
import { chipElAt } from "@/cards/chipActions";
import { startDrag } from "@/cards/nodeDrag";
import type { Subject } from "@/cards/annotateMany";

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
    // A chip drags as the link it is.
    if (chipElAt(e.target)) return;
    const row = (e.target as Element | null)?.closest<HTMLElement>(".slick-row");
    if (!row?.querySelector(".slick-cell.selected")) return;
    armed = row;
    row.setAttribute("draggable", "true");
  };
  const start = (e: DragEvent) => {
    if (armed && e.target === armed) startDrag(e, subjects());
  };
  box.addEventListener("pointerdown", down, true);
  box.addEventListener("pointerup", disarm, true);
  box.addEventListener("dragstart", start);
  box.addEventListener("dragend", disarm);
  return () => {
    box.removeEventListener("pointerdown", down, true);
    box.removeEventListener("pointerup", disarm, true);
    box.removeEventListener("dragstart", start);
    box.removeEventListener("dragend", disarm);
  };
}
