// The order a person keeps the views of each kind of thing in, one order
// for the whole library (`/api/ui/state/view-order`). The first is what
// opening the thing shows.
import { ref } from "vue";
import { fetchUiState, putUiState } from "@/api";

export type ViewId = "overview" | "track" | "page" | "list" | "table" | "map" | "sync" | "series";

/// Each view's name, on its tab and after the node's on the tab of the
/// window, and its glyph, a stroked path on a 24px grid.
export const VIEW_LOOKS: Record<ViewId, { label: string; icon: string }> = {
  overview: { label: "Dashboard", icon: "M4 4h7v9H4zM13 4h7v5h-7zM13 11h7v9h-7zM4 15h7v5H4z" },
  track: {
    label: "Track",
    icon: "M5 21a2 2 0 1 0 0-4 2 2 0 0 0 0 4zM19 7a2 2 0 1 0 0-4 2 2 0 0 0 0 4zM7 19h9a3.5 3.5 0 0 0 0-7H8a3.5 3.5 0 0 1 0-7h9",
  },
  page: { label: "Page", icon: "M6 3h9l4 4v14H6zM9 11h7M9 15h7" },
  list: { label: "List", icon: "M3 4h18v16H3zM10 4v16M5 8h3M5 12h3M5 16h3" },
  table: { label: "Table", icon: "M3 4h18v16H3zM3 10h18M3 15h18M9 4v16M15 4v16" },
  map: {
    label: "Map",
    icon: "M12 21s-6-5.6-6-11a6 6 0 0 1 12 0c0 5.4-6 11-6 11zM12 7.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5z",
  },
  sync: {
    label: "Sync",
    icon: "M20 11a8 8 0 0 0-14.5-4M5 3v4h4M4 13a8 8 0 0 0 14.5 4M19 21v-4h-4",
  },
  series: { label: "Time series", icon: "M3 20h18M4 15l5-5 4 3 7-8" },
};

/// What has an order of its own: Data, a source's data, a document that
/// holds others, any other place of the tree, and a search of no one place.
const BUILT_IN = {
  data: ["overview", "list", "table", "map", "series"],
  source: ["list", "table", "map", "series", "sync"],
  document: ["track", "page", "list", "table", "map", "series"],
  place: ["list", "table", "map", "series"],
  search: ["list", "table", "map"],
} satisfies Record<string, ViewId[]>;

export type Viewed = keyof typeof BUILT_IN;

const STATE_NAME = "view-order";
const kept = ref<Partial<Record<Viewed, ViewId[]>>>({});

/// The kept order, with each view it does not name, one a later build added,
/// after the one it follows in the built-in order.
export function viewOrder(of: Viewed): ViewId[] {
  const all: ViewId[] = BUILT_IN[of];
  const order = (kept.value[of] ?? []).filter((v) => all.includes(v));
  if (order.length === 0) return all;
  all.forEach((v, i) => {
    if (!order.includes(v)) order.splice(i === 0 ? 0 : order.indexOf(all[i - 1]) + 1, 0, v);
  });
  return order;
}

export function readViewOrder(v: unknown): Partial<Record<Viewed, ViewId[]>> {
  const out: Partial<Record<Viewed, ViewId[]>> = {};
  for (const of of Object.keys(BUILT_IN) as Viewed[]) {
    const ids = (v as Record<string, unknown> | null)?.[of];
    if (Array.isArray(ids)) out[of] = [...new Set(ids)] as ViewId[];
  }
  return out;
}

export async function loadViewOrder(): Promise<void> {
  kept.value = readViewOrder(await fetchUiState(STATE_NAME));
}

/// Keeps `shown`, the views one node has, in that order. A node may lack
/// some of its kind's views, and those keep their places among the rest.
export async function keepViewOrder(of: Viewed, shown: ViewId[]): Promise<void> {
  const next = [...shown];
  const ids = viewOrder(of).map((v) => (shown.includes(v) ? next.shift()! : v));
  kept.value = { ...kept.value, [of]: ids };
  await putUiState(STATE_NAME, kept.value);
}
