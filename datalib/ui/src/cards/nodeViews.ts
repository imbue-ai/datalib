// The ways a thing can be looked at, in the order the person keeps them
// (viewOrder.ts): the first is what opening it shows, and the tabs in a
// pane's header are all of them.
import type { LibraryChild } from "@/api";
import { LIBRARY_AREAS } from "@/generated/libraryAreas";
import { parseNode } from "@/uri";
import { parseCardSource } from "./cardCall";
import {
  documentSource,
  nodeSource,
  placesSource,
  sourceSource,
  timeSeriesSource,
  trackSource,
} from "./cardSources";
import { nodeHasSeries, sourceHasSeries } from "./seriesNodes";
import { viewOrder, type Viewed, type ViewId } from "./viewOrder";

export type NodeView = { id: ViewId; source: string };

/// A node as its views need it: the document it is, the source whose data
/// it is, and whether anything is under it.
export type ViewedNode = {
  node: string;
  name: string | null;
  /// What it is ("Slack Channel").
  kind?: string | null;
  doc?: string | null;
  source?: string;
  hasChildren?: boolean;
};

/// Data, the area every source's data is under, whose overview is the
/// dashboard.
export const DATA = LIBRARY_AREAS.sources;
export const DASHBOARD = "dashboardView()";

/// The kinds of node that are, or are in, a recording of where someone
/// went, which the track view shows (`gpx_render/src/kinds.rs`).
const TRACK_KINDS: ReadonlySet<string> = new Set([
  "GPX File",
  "GPX Route",
  "GPX Segment",
  "GPX Track",
  "GPX Waypoint",
]);

export function hasTrack(kind: string | null | undefined): boolean {
  return TRACK_KINDS.has(kind ?? "");
}

export function kindOf(n: ViewedNode): Viewed {
  if (n.node === DATA) return "data";
  if (n.doc) return "document";
  return n.source !== undefined ? "source" : "place";
}

/// The views of `n`, those of what it holds searching for `q`.
export function viewsOf(n: ViewedNode, q?: string): NodeView[] {
  const { node, name } = n;
  const list = { node, name, ...(n.doc ? { doc: n.doc } : {}), q };
  const part = parseNode(node) === n.doc ? null : parseNode(node);
  const sources: Partial<Record<ViewId, string>> = {
    ...(node === DATA ? { overview: DASHBOARD, series: timeSeriesSource() } : {}),
    ...(hasSeries(n)
      ? {
          series: timeSeriesSource({
            node,
            ...(name ? { name } : {}),
            ...(n.source !== undefined ? { source: n.source } : {}),
          }),
        }
      : {}),
    ...(n.doc && hasTrack(n.kind) ? { track: trackSource(n.doc, part) } : {}),
    ...(n.doc ? { page: documentSource(n.doc, part) } : {}),
    ...(!n.doc || n.hasChildren
      ? {
          list: nodeSource(list),
          table: nodeSource({ ...list, view: "table" }),
          map: placesSource({ node, ...(name ? { name } : {}), q }),
        }
      : {}),
    ...(n.source !== undefined ? { sync: sourceSource({ group: n.source }) } : {}),
  };
  return inOrder(kindOf(n), sources);
}

/// The views that show a document at one thing in it.
const AT_A_PART: readonly ViewId[] = ["track", "page"];

/// What opening the node shows: the first of its views, and for something in
/// a document the first that shows it there.
export function openingView(n: ViewedNode, views: NodeView[] = viewsOf(n)): NodeView {
  const inside = n.doc && parseNode(n.node) !== n.doc;
  const at = inside ? views.find((v) => AT_A_PART.includes(v.id)) : undefined;
  return at ?? views[0];
}

function hasSeries(n: ViewedNode): boolean {
  if (n.source !== undefined) return sourceHasSeries(n.source);
  const uuid = parseNode(n.node);
  return uuid !== null && nodeHasSeries(uuid);
}

/// The views of a search of no one place. `search` is what its card was
/// opened with, whose name and columns the list and the table keep.
export function searchViews(q: string, search: Record<string, unknown> = {}): NodeView[] {
  const { view: _, ...opts } = search;
  return inOrder("search", {
    list: `searchView(${JSON.stringify({ ...opts, q })})`,
    table: `searchView(${JSON.stringify({ ...opts, q, view: "table" })})`,
    map: placesSource({ q }),
  });
}

function inOrder(of: Viewed, sources: Partial<Record<ViewId, string>>): NodeView[] {
  return viewOrder(of).flatMap((id) => {
    const source = sources[id];
    return source === undefined ? [] : [{ id, source }];
  });
}

const OTHER_AREAS: ReadonlySet<string> = new Set(
  Object.values(LIBRARY_AREAS).filter((name) => name !== DATA),
);

/// The node as its views need it, or null for one with the one card it
/// opens as: a contact, a label, an applet, a step, an area but Data.
export function viewedOf(n: LibraryChild): ViewedNode | null {
  if (parseNode(n.name) === null || n.group || n.step || n.annotation_label) return null;
  if (OTHER_AREAS.has(n.name)) return null;
  return {
    node: n.name,
    name: n.label,
    kind: n.kind,
    doc: n.doc,
    source: n.source,
    hasChildren: n.has_children,
  };
}

function callOf(source: string): { name: string; opts: Record<string, unknown> } | null {
  try {
    const call = parseCardSource(source);
    const first = call.args[0];
    const opts = typeof first === "object" && first !== null ? first : {};
    return { name: call.name, opts: opts as Record<string, unknown> };
  } catch {
    return null;
  }
}

/// Which view the card `source` is; null for a card that is none.
export function viewIdOf(source: string): ViewId | null {
  const call = callOf(source);
  switch (call?.name) {
    case "nodeView":
    case "searchView":
      return call.opts.view === "table" ? "table" : "list";
    case "placesView":
      return "map";
    case "dashboardView":
      return "overview";
    case "documentView":
      return "page";
    case "trackView":
      return "track";
    case "sourceView":
      return "sync";
    case "timeSeriesView":
      return "series";
    default:
      return null;
  }
}

/// What the card of a search of no one place was opened with; null for any
/// other card, a map opened on one spot among them.
export function searchOf(source: string): Record<string, unknown> | null {
  const call = callOf(source);
  if (call?.name === "searchView") return call.opts;
  return call?.name === "placesView" && !call.opts.node && !call.opts.at ? {} : null;
}

/// The query a search's card is on now: what was typed in it since it
/// opened, which its state keeps, else the one it opened with.
export function queryNow(source: string, state: string): string | undefined {
  const opened = callOf(source)?.opts.q;
  return new URLSearchParams(state).get("q") ?? (typeof opened === "string" ? opened : undefined);
}

/// The group a source's card shows, when it shows the whole source rather
/// than a step of it.
export function wholeSource(source: string): string | null {
  const call = callOf(source);
  const whole = call?.name === "sourceView" && call.opts.step === undefined;
  return whole && typeof call.opts.group === "string" ? call.opts.group : null;
}
