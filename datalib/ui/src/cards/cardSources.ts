// The card sources other cards open, as strings, with nothing else
// attached: a chip or a menu that only needs `logView(…)` to hand to
// `open` should not pull the card's components in with it.
import type { QuotedAt } from "@/api";
import { annotationsSource } from "./annotations";
import { parseCardSource } from "./cardCall";
import { viewOrder, type ViewId } from "./viewOrder";

export type LogViewOpts = {
  run?: string | null;
  step?: string | null;
  launch?: string | null;
  q?: string;
  jumpToEnd?: boolean;
};

/// The source of a log card, for whoever opens one.
export function logSource(opts: LogViewOpts): string {
  return `logView(${JSON.stringify(opts)})`;
}

/// A source's card: how it syncs, `step` scrolled to that step's section.
/// What it holds is its data's place under Data, a `nodeView` with `source`.
export type SourceViewOpts = {
  group: string;
  step?: string;
};

/// The source of a source's card, for whoever opens one.
export function sourceSource(opts: SourceViewOpts): string {
  return `sourceView(${JSON.stringify(opts)})`;
}

/// What a source's card source asks for; null for any other card.
export function sourceCardOpts(source: string): SourceViewOpts | null {
  try {
    const call = parseCardSource(source);
    const opts = call.args[0] as Partial<SourceViewOpts> | undefined;
    if (typeof opts?.group !== "string") return null;
    const step = typeof opts.step === "string" ? opts.step : undefined;
    return call.name === "sourceView" ? { group: opts.group, step } : null;
  } catch {
    // A source that does not parse is no source's card.
    return null;
  }
}

export type HistoryViewOpts = {
  /// Group or step ids; every store under each is listed.
  trees: string[];
  /// What the history is of, for the card's title.
  title: string;
  /// The source whose download's commits can be compared, when the
  /// history is a comparable source's.
  source?: string | null;
  /// Open with a comparison of the newest two commits set up.
  compare?: boolean;
};

/// The source of a history card, for whoever opens one.
export function historySource(opts: HistoryViewOpts): string {
  return `historyView(${JSON.stringify(opts)})`;
}

export type PersonViewOpts = {
  /** The source the chip was seen in: its record of the person leads. */
  seenIn?: string | null;
};

/// The source of a person's page, for a chip that opens one. `subject` is a
/// handle, or one of the two below.
export function personSource(subject: string, opts: PersonViewOpts = {}): string {
  return `personView(${JSON.stringify(subject)}, ${JSON.stringify(opts)})`;
}

/// One of your contacts, as `personSource`'s subject.
export function contactSubject(contactId: string): string {
  return `contact:${contactId}`;
}

/// Whoever a contact's page is about, for a card with no handle.
export function pageSubject(page: string): string {
  return `page:${page}`;
}

/// The source of the contacts app's table.
export function contactsSource(): string {
  return "contactsView()";
}

/// The source of the Time series card.
export function timeSeriesSource(of?: TimeSeriesViewOpts): string {
  return of ? `timeSeriesView(${JSON.stringify(of)})` : "timeSeriesView()";
}

/// The node whose time series the card lists: with `source`, every one of
/// that source, else those about the node or a node under it.
export type TimeSeriesViewOpts = { node: string; name?: string; source?: string };

/// What an applet row's Browse opens: the view of an applet whose rows
/// are its own (the server enables Browse on exactly those), else
/// nothing.
export function appletBrowseSource(appletId: string): string | null {
  if (appletId === "datalib_contacts") return contactsSource();
  if (appletId === "datalib_annotations") return annotationsSource();
  if (appletId === "unified_time_series_index") return timeSeriesSource();
  return null;
}

/// The source of a search on `q`, in the view searches open in unless
/// `view` names one.
export function searchSource(q: string, view: ViewId = viewOrder("search")[0]): string {
  if (view === "map") return placesSource({ q });
  return `searchView(${JSON.stringify(view === "table" ? { q, view } : { q })})`;
}

/// What a node card shows, by its `datalib:` name (`datalib:node/<uuid>`):
/// a place, a source's data among them. `name` titles it.
export type NodeViewOpts = {
  node: string;
  name?: string | null;
  /// The search it opens on; its place's documents when none is given.
  q?: string | null;
  view?: "list" | "table";
};

/// The source of a node card.
export function nodeSource(opts: NodeViewOpts): string {
  return `nodeView(${JSON.stringify(opts)})`;
}

/// What the places map shows: the located rows of `q`, of one `node` of
/// the Library when it names one, and for a place a chip names, the map
/// centred `at` it with a pin. `name` is what either is called.
export type PlacesViewOpts = {
  q?: string;
  node?: string;
  at?: { lat: number; lng: number };
  name?: string;
};

/// The source of a places map.
export function placesSource(opts: PlacesViewOpts): string {
  return `placesView(${JSON.stringify(opts)})`;
}

/// The source of a recording on the map, open on `part` when it is
/// something in it.
export function trackSource(document: string, part: string | null = null): string {
  const args = part === null ? [document] : [document, part];
  return `trackView(${args.map((a) => JSON.stringify(a)).join(", ")})`;
}

/// The source of the Library tree, down the sidebar.
export function librarySource(): string {
  return "libraryTreeView()";
}

/// The source of a document's card, at `section` when it is one of its
/// messages, and at the words quoted from it when `quoted` is given.
export function documentSource(
  page: string,
  section: string | null = null,
  quoted: QuotedAt | null = null,
): string {
  const at = section === null ? [page] : [page, section];
  const args = quoted === null ? at : [page, section, quoted];
  return `documentView(${args.map((a) => JSON.stringify(a)).join(", ")})`;
}
