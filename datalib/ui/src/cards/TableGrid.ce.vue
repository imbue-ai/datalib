<script setup lang="ts" generic="T extends Record<string, unknown>">
// A grid over `typedColumns`, for the hosts that want a table and
// nothing more: rows plus the specs their producer declared in, cells
// drawn by type out. Tree data, in-place edit, a right-click menu,
// rows dragged into a new order, and the clock that keeps "5 minutes
// ago" honest. A card that drives a grid itself — its own selection,
// column state, sort — calls `typedColumns` directly instead of
// mounting this.
//
// The grid is `@slickgrid-universal/vanilla-bundle`, built into this
// component's own element: a card is a custom element, and the bundle
// is the one layer that takes an element rather than looking a
// selector up on `document`, which cannot see into a shadow root.
import { onBeforeUnmount, onMounted, ref, watch } from "vue";
import { timeView } from "@/config/timeView";
import { SlickVanillaGridBundle } from "@slickgrid-universal/vanilla-bundle";
import type {
  Column,
  GridOption,
  MultiColumnSort,
  OnBeforeEditCellEventArgs,
  OnCellChangeEventArgs,
  OnDblClickEventArgs,
  SingleColumnSort,
  SlickEventData,
  TreeToggleStateChange,
} from "@slickgrid-universal/common";
import type { ColumnSpec } from "@/api";
import { carryLayout, KEEP_COLUMN_WIDTHS, PIN_FROM_HEADER } from "@/grid/columnLayout";
import { followFrame, isDarkTheme } from "@/grid/gridFrame";
import { clockFaces, movedCells, type ClockFaces } from "@/grid/clockFaces";
import { keepActiveOnRecord } from "@/grid/activeCell";
import { menuOnCells, noMenu, type MenuCell, type MenuMake } from "@/grid/menu";
import { dragSelectedRows } from "@/grid/dragRows";
import type { Subject } from "./annotateMany";
import ChipMenu from "./ChipMenu.ce.vue";
import { keepKeyboard } from "@/grid/keepKeyboard";
import { stampRowKeys } from "@/grid/rowKeys";
import { treeColumnField, typedColumns, type SlickColumnOptions } from "./typedColumns";
import type { TableGridApi } from "./tableGridApi";
import { fieldsOfType } from "./cellRenderers";
import { chipElAt, chipOf, openChip } from "./chipActions";
import { TEXT_ONLY_GRID } from "@/grid/textOnly";

const props = withDefaults(
  defineProps<{
    columns: ColumnSpec[];
    rows: T[];
    /// The field holding each row's stable id.
    rowKey?: string;
    /// The rows form a tree, each carrying a `path: string[]`.
    tree?: boolean;
    /// Which tree rows start open; default all closed.
    openByDefault?: (row: T) => boolean;
    /// What each action id does when its button is pressed. An id with
    /// no handler here draws no button.
    actions?: Record<string, (row: T) => void>;
    /// What pressing a `membership` toggle does: the row, the column and
    /// the answer, in, out or (`null`) not known. Absent, toggles only show.
    membership?: (row: T, field: string, applies: boolean | null) => void;
    /// The right-click menu for a row: the row under the click, the
    /// rows the click aims at (the selection when the row is in it),
    /// and the column it landed on.
    menu?: (anchor: T, targets: T[], column: string) => MenuMake;
    /// What a row is by name, for a table whose selected rows can be
    /// dragged onto a label.
    subject?: (row: T) => Subject;
    selectable?: boolean;
    /// Whether rows outside the viewport are left unrendered. Off, every
    /// row is in the DOM whether or not it is scrolled into view — right
    /// for a table of tens of rows, wrong for one of thousands.
    virtualizeRows?: boolean;
    /// Per-field refinements a type cannot know — a width, a formatter
    /// — merged over the typed definition.
    columnOverrides?: Record<string, Partial<Column<T>>>;
    /// How many leading columns start pinned at the left edge; a person
    /// pins or unpins any from its header menu.
    pinnedColumns?: number;
    /// An identity naming a person is drawn as a chip (docs/dev/chips.md
    /// § "In a grid"); the host redraws its column when an answer moves.
    chips?: SlickColumnOptions<T>["chips"];
    /// Pixels per row. Read once, when the grid is built.
    rowHeight?: number;
    /// Which rows carry a grip to drag them by. A row moves among its
    /// siblings only, and the host is told where (`move`); the grid
    /// keeps its order until new rows arrive. Read once.
    movable?: (row: T) => boolean;
    /// Which rows an `editable` column edits. Absent, every row's does.
    canEdit?: (row: T, field: string) => boolean;
  }>(),
  {
    rowKey: "key",
    tree: false,
    selectable: false,
    virtualizeRows: true,
    pinnedColumns: 0,
    rowHeight: 34,
  },
);

const emit = defineEmits<{
  ready: [api: TableGridApi<T>];
  cellDoubleClick: [row: T, field: string];
  /// A chip in a cell was double-clicked: the card it opens.
  openCard: [source: string];
  /// An in-place edit of an `editable` cell was committed. The card
  /// decides what it means; the value never lands in the row.
  edit: [row: T, field: string, value: string];
  /// A tree row was opened or closed.
  rowGroupOpened: [row: T, expanded: boolean];
  /// A movable row was dropped above `before`, a sibling of it, or
  /// below the last of them when `before` is null.
  move: [row: T, before: T | null];
}>();

/// The row's key.
const keyOf = (row: T): string => String(row[props.rowKey]);

const rootEl = ref<HTMLDivElement | null>(null);
const boxEl = ref<HTMLDivElement | null>(null);
type Grid = SlickVanillaGridBundle<T> & {
  dataView: NonNullable<SlickVanillaGridBundle<T>["dataView"]>;
  slickGrid: NonNullable<SlickVanillaGridBundle<T>["slickGrid"]>;
};
let bundle: Grid | null = null;

// The clock's zone or format changed: every date on screen, drawn again.
watch(timeView, () => bundle?.slickGrid.invalidate());

/// The tree's parent link, the grid's name for it, and whether each
/// row is folded. The grid mutates the rows it is given (it hangs its
/// own bookkeeping on them), so it is handed copies.
const PARENT = "treeParentKey";
const COLLAPSED = "__collapsed";
/// The order the rows came in, as a hidden column: what the grid shows
/// until a header is clicked, and what a third click on that header
/// returns to. A tree needs telling — the grid sorts one by its first
/// column unless told which column.
const ORDER = "hostOrder";
/// The grip column, and the handle drawn in it.
const GRIP = "tgGrip";
const GRIP_HANDLE = "tg-grip";
/// The depth the grid writes on each tree row.
const LEVEL = "__treeLevel";
const collapsedByKey = new Map<string, boolean>();

function annotate(rows: T[]): T[] {
  if (!props.tree) return rows.map((r, i) => ({ ...r, [ORDER]: i }));
  const keyByPath = new Map<string, string>();
  for (const r of rows) keyByPath.set((r.path as string[]).join("\n"), keyOf(r));
  return rows.map((r, i) => {
    const path = r.path as string[];
    const parent = path.length > 1 ? (keyByPath.get(path.slice(0, -1).join("\n")) ?? null) : null;
    const key = keyOf(r);
    const collapsed = collapsedByKey.get(key) ?? !(props.openByDefault?.(r) ?? false);
    return { ...r, [PARENT]: parent, [COLLAPSED]: collapsed, [ORDER]: i };
  });
}

/// What each row last painted as, by key, so a new set of rows only
/// repaints the rows that changed: the grid rebuilds a row's cells on
/// an update, and the action buttons live in those cells.
const painted = new Map<string, string>();
/// The keys of the rows last handed over, in the host's order. Not the
/// grid's own order, which a sort changes: compared against that, every
/// update after a header click would read as a new set of rows and
/// reset the sort.
let handed: string[] = [];

function syncRows(rows: T[]) {
  if (!bundle) return;
  const { dataView } = bundle;
  const keys = rows.map(keyOf);
  const sameShape = keys.length === handed.length && keys.every((k, i) => k === handed[i]);
  handed = keys;
  if (!sameShape) {
    painted.clear();
    for (const r of rows) painted.set(keyOf(r), JSON.stringify(r));
    const b = bundle;
    keepActiveOnRecord(b.slickGrid, dataView, () => {
      b.dataset = annotate(rows);
    });
    return;
  }
  // A row whose cell is being edited is left as it is: the grid drops
  // the editor when it rebuilds that row. The change stays unpainted,
  // so the next sync after the edit closes applies it.
  const busy = editingCell()?.row ?? null;
  dataView.beginUpdate();
  for (const r of rows) {
    const key = keyOf(r);
    const json = JSON.stringify(r);
    if (painted.get(key) === json) continue;
    if (busy != null && dataView.getRowById(key) === busy) continue;
    painted.set(key, json);
    // The grid's own bookkeeping on the row — its level, its parent,
    // whether it is folded — is kept: the new row is merged over it.
    dataView.updateItem(key, { ...dataView.getItemById(key), ...r });
  }
  dataView.endUpdate();
}

/// The cell with an open editor, if any.
function editingCell(): { row: number; cell: number } | null {
  const grid = bundle?.slickGrid;
  if (!grid?.getCellEditor()) return null;
  return grid.getActiveCell() ?? null;
}

/// Redraw single cells in place, leaving the rest of each row alone: a
/// row rebuilt under the pointer loses the button it was about to
/// press. A cell being edited is skipped, because redrawing it resets
/// what the person typed.
function repaintCells(cells: { key: string; field: string }[]) {
  if (!bundle) return;
  const { slickGrid: grid, dataView } = bundle;
  const busy = editingCell();
  for (const { key, field } of cells) {
    const row = dataView.getRowById(key);
    const cell = grid.getColumnIndex(field);
    if (row == null || cell == null || cell < 0) continue;
    if (busy?.row === row && busy.cell === cell) continue;
    grid.updateCell(row, cell);
  }
}

/// Redraw the named columns in every row.
function refreshCells(fields: string[]) {
  repaintCells(props.rows.flatMap((r) => fields.map((field) => ({ key: keyOf(r), field }))));
}

function selectedRows(): T[] {
  if (!bundle) return [];
  const { slickGrid, dataView } = bundle;
  return slickGrid
    .getSelectedRows()
    .sort((a, b) => a - b)
    .map((i) => dataView.getItem(i) as T | undefined)
    .filter((r): r is T => r != null);
}

function startEditing(row: T, field: string) {
  if (!bundle) return;
  const { slickGrid, dataView } = bundle;
  const idx = dataView.getRowById(keyOf(row));
  const cell = slickGrid.getColumnIndex(field);
  if (idx == null || cell == null) return;
  slickGrid.gotoCell(idx, cell, true);
}

const api: TableGridApi<T> = { startEditing, selectedRows, refreshCells };
defineExpose({ api: () => api });

function buildColumns(): Column<T>[] {
  const typed = typedColumns<T>(props.columns, {
    tree: props.tree,
    actions: props.actions,
    onMembership: props.membership,
    overrides: props.columnOverrides,
    chips: props.chips,
  }).map((c, i) => (i < props.pinnedColumns ? pinned(c) : c));
  const grip = props.movable ? [gripColumn()] : [];
  return [
    // The grip, when there is one, is pinned with them.
    ...(props.pinnedColumns > 0 ? grip.map(pinned) : grip),
    ...typed,
    {
      id: ORDER,
      field: ORDER as Column<T>["field"],
      name: "",
      hidden: true,
      type: "number",
      // The grid refuses to sort by a column that is not sortable.
      sortable: true,
      excludeFromColumnPicker: true,
    },
  ];
}

/// Held at the left edge until unpinned, and always shown: the columns
/// a person finds a row by.
function pinned(c: Column<T>): Column<T> {
  return { ...c, pinned: "left", excludeFromColumnPicker: true, reorderable: false };
}

/// The handle a movable row is dragged by. The drag is ours
/// (`onGripDown`), not the grid's row-move plugin: that one follows the
/// pointer from `document.body`, where an event from inside a card's
/// shadow root names the card as its target, so it never finds the row.
function gripColumn(): Column<T> {
  return {
    id: GRIP,
    field: GRIP as Column<T>["field"],
    name: "",
    width: 22,
    minWidth: 22,
    maxWidth: 22,
    resizable: false,
    sortable: false,
    reorderable: false,
    excludeFromColumnPicker: true,
    excludeFromHeaderMenu: true,
    formatter: (_r, _c, _v, _col, row) => {
      if (!canMove(row as T)) return "";
      const grip = document.createElement("div");
      // The theme's own grip icon.
      grip.className = `${GRIP_HANDLE} sgi slick-row-move-column`;
      grip.title = "Drag to reorder";
      return { addClasses: "cell-reorder", html: grip };
    },
  };
}

/// A row moves only while the grid shows the host's order: under a
/// sort, where it lands says nothing about where it goes.
function canMove(row: T | undefined): boolean {
  if (!row || !props.movable?.(row)) return false;
  // No grid yet is the first paint, which is in the host's order.
  const sorts = bundle?.slickGrid.getSortColumns() ?? [];
  return sorts.every((s) => s.columnId === ORDER);
}

/// Where a drag that would put the row at `insertBefore` (a visible
/// row's index) lands: above a movable sibling, below the last one's
/// subtree (`null`), or nowhere — between another row's children, or
/// back where it was.
function dropTarget(rowIndex: number, insertBefore: number): { before: T | null } | undefined {
  if (!bundle) return undefined;
  const { dataView } = bundle;
  const item = (i: number) => dataView.getItem(i) as T | undefined;
  const moved = item(rowIndex);
  if (!moved || !canMove(moved)) return undefined;
  const parent = moved[PARENT] ?? null;
  const siblings: number[] = [];
  for (let i = 0; i < dataView.getLength(); i++) {
    const r = item(i);
    if (r && (r[PARENT] ?? null) === parent && props.movable?.(r)) siblings.push(i);
  }
  const last = siblings[siblings.length - 1];
  let end = last + 1;
  const depth = Number(item(last)?.[LEVEL] ?? 0);
  while (end < dataView.getLength() && Number(item(end)?.[LEVEL] ?? 0) > depth) end++;
  const at = siblings.indexOf(insertBefore);
  const before = at >= 0 ? siblings[at] : insertBefore === end ? null : undefined;
  if (before === undefined) return undefined;
  const from = siblings.indexOf(rowIndex);
  const next = from + 1 < siblings.length ? siblings[from + 1] : null;
  if (before === rowIndex || before === next) return undefined;
  return { before: before === null ? null : item(before)! };
}

/// A drag in progress: the row by key (a refresh may move it), the line
/// that shows where it lands, and where that is.
let drag: {
  key: string;
  guide: HTMLDivElement;
  target: { before: T | null } | undefined;
} | null = null;

/// A press on a grip starts a drag. Default prevented, so the grid's
/// own mouse handling — text selection, its drag — never sees it.
function onGripDown(e: PointerEvent) {
  if (e.button !== 0 || !bundle || !rootEl.value) return;
  if (!(e.target instanceof Element) || !e.target.closest(`.${GRIP_HANDLE}`)) return;
  const cell = bundle.slickGrid.getCellFromEvent(e);
  const row = cell ? (bundle.dataView.getItem(cell.row) as T | undefined) : undefined;
  if (!row || !canMove(row)) return;
  e.preventDefault();
  const guide = document.createElement("div");
  guide.className = "tg-move-guide";
  rootEl.value.appendChild(guide);
  drag = { key: keyOf(row), guide, target: undefined };
  window.addEventListener("pointermove", onGripMove);
  window.addEventListener("pointerup", onGripUp);
  window.addEventListener("pointercancel", endDrag);
  window.addEventListener("keydown", onDragKey);
}

/// Only the pointer's height is read, never the event's target, which
/// outside the shadow root is the card rather than the row under it.
function onGripMove(e: PointerEvent) {
  if (!drag || !bundle || !rootEl.value) return;
  e.preventDefault();
  const { slickGrid: grid, dataView } = bundle;
  const canvas = grid.getCanvasNode().getBoundingClientRect();
  const height = grid.getOptions().rowHeight ?? props.rowHeight;
  const insertBefore = Math.max(
    0,
    Math.min(Math.round((e.clientY - canvas.top) / height), dataView.getLength()),
  );
  const from = dataView.getRowById(drag.key);
  drag.target = from == null ? undefined : dropTarget(from, insertBefore);
  const root = rootEl.value.getBoundingClientRect();
  drag.guide.style.top = `${canvas.top - root.top + insertBefore * height - 1}px`;
  drag.guide.style.display = drag.target ? "block" : "none";
}

/// The grid's order is left alone: the host writes the move down, and
/// the rows it hands back are the new order.
function onGripUp() {
  const target = drag?.target;
  const moved = drag ? (bundle?.dataView.getItemById(drag.key) as T | undefined) : undefined;
  endDrag();
  if (target && moved) emit("move", moved, target.before);
}

function onDragKey(e: KeyboardEvent) {
  if (e.key === "Escape") endDrag();
}

function endDrag() {
  drag?.guide.remove();
  drag = null;
  window.removeEventListener("pointermove", onGripMove);
  window.removeEventListener("pointerup", onGripUp);
  window.removeEventListener("pointercancel", endDrag);
  window.removeEventListener("keydown", onDragKey);
}

/// The menu's entries for a right-click: the row under it, and the
/// selection when the row is part of it.
function entriesFor(cell: MenuCell): MenuMake {
  const anchor = bundle?.dataView.getItem(cell.row) as T | undefined;
  if (!anchor || !props.menu) return [];
  const selected = selectedRows();
  const targets = selected.some((r) => keyOf(r) === keyOf(anchor)) ? selected : [anchor];
  return props.menu(anchor, targets, String(cell.column?.id ?? ""));
}
const menuOpen = noMenu();
let stopDrag: (() => void) | null = null;
onBeforeUnmount(() => stopDrag?.());
function pickEntry(id: string) {
  const menu = menuOpen.value;
  menuOpen.value = null;
  menu?.run(id);
}

function options(): GridOption {
  const treeField = treeColumnField(props.columns);
  return {
    datasetIdPropertyName: props.rowKey,
    ...TEXT_ONLY_GRID,
    enableEmptyDataWarningMessage: false,
    darkMode: isDarkTheme(),
    ...KEEP_COLUMN_WIDTHS,
    ...PIN_FROM_HEADER,
    ...followFrame(boxEl.value!, 120),
    rowHeight: props.rowHeight,
    enableTextSelectionOnCells: true,
    enableCellNavigation: true,
    enableSelection: props.selectable,
    multiSelect: props.selectable,
    selectionOptions: { selectActiveRow: props.selectable },
    // An `editable` cell opens on double-click or Enter; the value it
    // takes is handed to the host and put back (see `onCellChange`).
    editable: true,
    autoEdit: false,
    enableSorting: true,
    multiColumnSort: false,
    // Ascending, descending, then back to the host's order (`onSort`).
    tristateMultiColumnSort: true,
    enableColumnReorder: true,
    // The menu pins a column and nothing else: a click on the header
    // sorts, and a right-click shows or hides columns. Pinning a whole
    // run at once is left out, as it would unpin the grip.
    headerMenu: {
      hideCommands: [
        "sort-commands",
        "column-resize-by-content",
        "clear-filter",
        "clear-sort",
        "hide-column",
        "pin-columns-left",
        "pin-columns-right",
        "unpin-columns",
      ],
    },
    enableGridMenu: false,
    // Right-click a header to show or hide a column; a producer may
    // declare some hidden until asked for.
    enableColumnPicker: true,
    columnPicker: { hideForceFitButton: true, hideSyncResizeButton: true },
    // Folding a tree row goes through the grid's filters, so filtering
    // is on; nothing here is filterable, and the filter row stays hidden.
    enableFiltering: true,
    showHeaderRow: false,
    // A cell's value by its field, which for an identity is a path into
    // the object (`name.label`).
    dataItemColumnValueExtractor: (item, col) => {
      const field = String(col.field ?? "");
      if (!field.includes(".")) return item[field];
      return field
        .split(".")
        .reduce<unknown>((v, k) => (v as Record<string, unknown> | undefined)?.[k], item);
    },
    ...(props.tree
      ? {
          enableTreeData: true,
          treeDataOptions: {
            columnId: treeField,
            parentPropName: PARENT,
            collapsedPropName: COLLAPSED,
            initialSort: { columnId: ORDER, direction: "ASC" },
          },
        }
      : {}),
    enableContextMenu: false,
  };
}

/// The value a cell held before an edit, put back once the host has
/// heard the new one: the value never lands in the row.
let editing: { item: T; field: string; before: unknown } | null = null;

function onBeforeEditCell(_e: SlickEventData, args: OnBeforeEditCellEventArgs) {
  const field = String(args.column?.field ?? "");
  // The grid reads `false` back as "this cell does not open".
  if (props.canEdit && !props.canEdit(args.item as T, String(args.column?.id ?? field))) {
    return false;
  }
  editing = { item: args.item as T, field, before: readPath(args.item, field) };
  return true;
}

function onCellChange(_e: SlickEventData, args: OnCellChangeEventArgs) {
  if (!bundle || !editing) return;
  const { item, field, before } = editing;
  editing = null;
  // The grid commits onto whatever row now sits where the edit began.
  // Every refresh closes the editor first, so a different row here is a
  // path that does not, and the edit is dropped rather than misapplied.
  if (args.item !== item) {
    console.warn("TableGrid: an edit's row moved under it; the edit was dropped", { field });
    bundle.slickGrid.invalidateRow(args.row);
    bundle.slickGrid.render();
    return;
  }
  const next = String(readPath(item, field) ?? "").trim();
  writePath(item, field, before);
  bundle.slickGrid.updateRow(args.row);
  if (next !== String(before ?? "")) emit("edit", item, field.split(".")[0], next);
}

function readPath(item: unknown, field: string): unknown {
  return field
    .split(".")
    .reduce<unknown>((v, k) => (v as Record<string, unknown> | undefined)?.[k], item);
}

/// A field names the row's own data. One that walks into what every
/// object inherits would let an edit change them all.
const INHERITED = new Set(["__proto__", "constructor", "prototype"]);

function writePath(item: unknown, field: string, value: unknown) {
  const parts = field.split(".");
  if (parts.some((p) => INHERITED.has(p))) return;
  const last = parts.pop()!;
  const target = parts.reduce<unknown>(
    (v, k) => (v as Record<string, unknown> | undefined)?.[k],
    item,
  );
  if (target && typeof target === "object") (target as Record<string, unknown>)[last] = value;
}

/// A chip is a link whose href names something in this app, never to be
/// followed. In the desktop app, following one dropped every request in
/// flight: the loads of the card a double-click on the chip had opened.
/// Prevented once the click reaches the box, after the grid has selected
/// the row: a click the grid sees already prevented selects nothing.
function followNoChipLink(e: MouseEvent) {
  if (chipElAt(e.target)) e.preventDefault();
}

/// A part of a cell that names a field of its own (`data-field`, as the
/// badges after a name do) answers a double-click as that field, and
/// the cell's in-place edit does not open.
function onDblClick(e: SlickEventData, args: OnDblClickEventArgs) {
  if (!bundle) return;
  const row = bundle.dataView.getItem(args.row) as T | undefined;
  const column = bundle.slickGrid.getColumns()[args.cell];
  if (!row || !column) return;
  const target = e.getNativeEvent<MouseEvent>()?.target;
  // A chip opens what it names, as it does everywhere, and the cell's
  // in-place edit does not open under it.
  const chipEl = chipElAt(target);
  const chip = chipEl ? chipOf(chipEl, target) : null;
  if (chip && openChip(chip, null, (source) => emit("openCard", source))) {
    e.preventDefault();
    return;
  }
  const part = target instanceof Element ? target.closest<HTMLElement>("[data-field]") : null;
  if (part?.dataset.field) {
    e.preventDefault();
    emit("cellDoubleClick", row, part.dataset.field);
    return;
  }
  emit("cellDoubleClick", row, String(column.id));
}

/// A cleared sort leaves the rows in the order it last put them; put
/// back the order they came in.
function onSort(_e: SlickEventData, args: SingleColumnSort | MultiColumnSort) {
  if (!bundle || args.multiColumnSort || args.sortCol) return;
  bundle.sortService.updateSorting([{ columnId: ORDER, direction: "ASC" }]);
}

function onTreeToggled(change: TreeToggleStateChange) {
  if (!bundle) return;
  const key = String(change.fromItemId ?? "");
  const toggled = change.toggledItems?.find((t) => String(t.itemId) === key);
  if (!key || !toggled) return;
  collapsedByKey.set(key, toggled.isCollapsed);
  const row = bundle.dataView.getItemById(key) as T | undefined;
  if (row) emit("rowGroupOpened", row, !toggled.isCollapsed);
}

/// Built once the box is on the page, the producer has declared its
/// columns and, for a tree, the first rows are in — whichever comes
/// last. A grid built with no columns stays a 2px strip, and a tree
/// built with no rows is refused outright.
/// The column specs the grid was last given, as JSON.
let declared = "";

function createGrid() {
  if (bundle || !boxEl.value || props.columns.length === 0) return;
  if (props.tree && props.rows.length === 0) return;
  declared = JSON.stringify(props.columns);
  const opts = options();
  const root = boxEl.value.getRootNode();
  if (root instanceof ShadowRoot) opts.shadowRoot = root;
  const b = new SlickVanillaGridBundle<T>(
    boxEl.value,
    buildColumns(),
    opts,
    annotate(props.rows),
  ) as Grid;
  bundle = b;
  // The grid, reachable from its element for anyone debugging in the
  // inspector.
  (boxEl.value as HTMLDivElement & { __grid?: unknown; __api?: unknown }).__grid = b;
  (boxEl.value as HTMLDivElement & { __api?: unknown }).__api = api;
  if (!props.virtualizeRows) {
    // The grid renders the rows in view plus a viewport's worth beyond,
    // whatever its buffer options say; a table asked to show every row
    // gets the whole range.
    const grid = b.slickGrid;
    const ranged = grid.getRenderedRange.bind(grid);
    grid.getRenderedRange = (top?: number, left?: number) => {
      const range = ranged(top, left);
      range.top = 0;
      range.bottom = Math.max(range.bottom, grid.getDataLength() - 1);
      return range;
    };
  }
  for (const r of props.rows) painted.set(keyOf(r), JSON.stringify(r));
  handed = props.rows.map(keyOf);
  keepKeyboard(b.slickGrid);
  stampRowKeys(b.slickGrid, b.dataView, (item) => keyOf(item as T));
  b.slickGrid.onBeforeEditCell.subscribe(onBeforeEditCell);
  b.slickGrid.onCellChange.subscribe(onCellChange);
  b.slickGrid.onDblClick.subscribe(onDblClick);
  b.slickGrid.onSort.subscribe(onSort);
  if (props.menu) menuOnCells(b.slickGrid, menuOpen, entriesFor);
  const { subject } = props;
  if (subject) stopDrag = dragSelectedRows(boxEl.value!, () => selectedRows().map(subject));
  b.instances?.eventPubSubService?.subscribe<TreeToggleStateChange>(
    "onTreeItemToggled",
    onTreeToggled,
  );
  emit("ready", api);
}

// A "5 minutes ago" cell goes stale with no new data, so it needs a
// clock rather than an event. It ticks every second and repaints only
// the cells that would draw differently.
let faces: ClockFaces = new Map();
let clock: ReturnType<typeof setInterval> | null = null;
function tickClock() {
  const timestamps = fieldsOfType(props.columns, "timestamp");
  const statuses = fieldsOfType(props.columns, "status");
  if (timestamps.length + statuses.length === 0) return;
  const next = clockFaces(props.rows, keyOf, { timestamps, statuses }, Date.now());
  const moved = movedCells(faces, next);
  faces = next;
  repaintCells(moved);
}

let themeWatch: MutationObserver | null = null;
onMounted(() => {
  createGrid();
  clock = setInterval(tickClock, 1000);
  themeWatch = new MutationObserver(() => bundle?.setDarkMode(isDarkTheme()));
  themeWatch.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme"],
  });
});
onBeforeUnmount(() => {
  endDrag();
  if (clock) clearInterval(clock);
  themeWatch?.disconnect();
  bundle?.dispose();
  bundle = null;
});

watch(
  () => props.rows,
  (rows) => {
    if (bundle) syncRows(rows);
    else createGrid();
  },
);
watch(
  () => props.columns,
  (columns) => {
    // A host may hand over an equal array on every poll. Only a real
    // change reaches the grid, and it keeps the widths and order a
    // person set.
    const next = JSON.stringify(columns);
    if (next === declared) return;
    declared = next;
    if (bundle) bundle.columns = carryLayout(buildColumns(), bundle.slickGrid.getColumns());
    else createGrid();
  },
);
</script>

<template>
  <div ref="rootEl" class="tg-root" @pointerdown="onGripDown">
    <div ref="boxEl" class="tg-grid" @click="followNoChipLink" />
    <ChipMenu
      v-if="menuOpen"
      :entries="menuOpen.items"
      :x="menuOpen.x"
      :y="menuOpen.y"
      @pick="pickEntry"
      @close="menuOpen = null"
    />
  </div>
</template>
