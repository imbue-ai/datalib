import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { SlickDataView, SlickGrid, type Column } from "@slickgrid-universal/common";
import { keepKeyboard } from "./keepKeyboard";
import { redrawChanged } from "./redrawChanged";

type Line = { id: number; msg: string };

const columns: Column<Line>[] = [{ id: "msg", name: "Message", field: "msg", width: 100 }];

let host: HTMLElement;
let root: ShadowRoot;
let frame: HTMLElement;
let grid: SlickGrid;
let dataView: SlickDataView;
let keyed: Mock<() => void>;

/// A grid in a shadow root, where every card's grid is.
beforeEach(() => {
  host = document.body.appendChild(document.createElement("div"));
  root = host.attachShadow({ mode: "open" });
  frame = root.appendChild(document.createElement("div"));
  const box = frame.appendChild(document.createElement("div"));
  box.style.height = "200px";
  box.style.width = "200px";
  dataView = new SlickDataView();
  dataView.setItems([
    { id: 1, msg: "one" },
    { id: 2, msg: "two" },
  ]);
  grid = new SlickGrid(box, dataView, columns, { enableCellNavigation: true, shadowRoot: root });
  keepKeyboard(grid);
  keyed = vi.fn<() => void>();
  grid.onKeyDown.subscribe(() => keyed());
});

afterEach(() => {
  grid.destroy();
  host.remove();
});

const redraws: [string, () => void][] = [
  [
    "its row changes",
    () => redrawChanged(grid, dataView, () => dataView.updateItem(1, { id: 1, msg: "changed" })),
  ],
  ["every row is redrawn", () => grid.invalidate()],
];

describe("the keyboard when a grid's rows are redrawn", () => {
  /// The regression: rows arriving just after a click took the focused
  /// cell away, and the Enter that followed opened nothing.
  it.each(redraws)("stays with a grid that has it when %s", (_when, redraw) => {
    const cell = grid.getCellNode(0, 0)!;
    cell.focus();
    expect(root.activeElement).toBe(cell);

    redraw();
    expect(cell.isConnected).toBe(false);
    const at = root.activeElement ?? document.body;
    at.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    expect(keyed).toHaveBeenCalledTimes(1);
  });

  it.each(redraws)("is not taken from a box beside the grid when %s", (_when, redraw) => {
    grid.getCellNode(0, 0)!.click();
    const field = frame.appendChild(document.createElement("input"));
    field.focus();
    redraw();
    expect(root.activeElement).toBe(field);
  });
});
