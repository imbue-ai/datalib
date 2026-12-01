// The card sources other cards open, as strings, with nothing else
// attached: a chip or a menu that only needs `logView(…)` to hand to
// `openCards` should not pull the card's components in with it.
import { parseCardSource } from "./cardCall";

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

/// Which half of a source's card shows: its documents, or its sync.
export type SourceTab = "documents" | "sync";

/// A source's card: `step` opens its Sync tab at that step's section;
/// without `tab` it opens on its documents, where it has any.
export type SourceViewOpts = {
  group: string;
  step?: string;
  tab?: SourceTab;
};

/// The source of a source's card, for whoever opens one.
export function sourceSource(opts: SourceViewOpts): string {
  return `sourceView(${JSON.stringify(opts)})`;
}

export type SyncDashboardOpts = {
  group: string;
  step?: string;
};

/// A source's card on its Sync tab: what "Show sync dashboard" opens.
/// `syncDashboardView(…)`, the card's older name, still opens it there,
/// so a saved layout or a link written before keeps working.
export function syncDashboardSource(opts: SyncDashboardOpts): string {
  return sourceSource({ ...opts, tab: "sync" });
}

/// What a source's card source asks for, under either name; null for
/// any other card.
export function sourceCardOpts(source: string): SourceViewOpts | null {
  try {
    const call = parseCardSource(source);
    const opts = call.args[0] as Partial<SourceViewOpts> | undefined;
    if (typeof opts?.group !== "string") return null;
    const step = typeof opts.step === "string" ? opts.step : undefined;
    if (call.name === "syncDashboardView") return { group: opts.group, step, tab: "sync" };
    if (call.name !== "sourceView") return null;
    const tab = opts.tab === "documents" || opts.tab === "sync" ? opts.tab : undefined;
    return { group: opts.group, step, tab };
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

/// What makes two card sources the same card, for an open that would add
/// a tab (`containerTree.ts::tabShowing`). A source's card is one per
/// window, wherever it was opened and under either name; its `step` and
/// `tab` only say where to look. Every other card is the same card only by the same source, and
/// only in a tab near its opener (docs/dev/cards.md § "An open that shows
/// a tab already there").
export function sameCard(source: string): { key: string; anywhere: boolean } {
  const card = sourceCardOpts(source);
  if (card) return { key: `source:${card.group}`, anywhere: true };
  // The whole Library is one card too; `reveal` only says what to show.
  if (wholeLibrary(source)) return { key: "library", anywhere: true };
  return { key: source, anywhere: false };
}

/// Whether `source` is the whole Library, not one rooted at a node.
function wholeLibrary(source: string): boolean {
  try {
    const call = parseCardSource(source);
    const opts = call.args[0] as Partial<LibraryOpts> | undefined;
    return call.name === "libraryTreeView" && opts?.root === undefined;
  } catch {
    return false;
  }
}

/// The node a whole-Library source asks to show, by its `datalib:` name.
export function libraryReveal(source: string): string | null {
  try {
    const call = parseCardSource(source);
    const opts = call.args[0] as Partial<LibraryOpts> | undefined;
    return call.name === "libraryTreeView" && typeof opts?.reveal === "string" ? opts.reveal : null;
  } catch {
    return null;
  }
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

/// The source of the contacts app's table, or of those of your contacts
/// that carry `label`.
export function contactsSource(label: string | null = null): string {
  return label === null ? "contactsView()" : `contactsView(${JSON.stringify({ label })})`;
}

/// The source of the Time series card.
export function timeSeriesSource(): string {
  return "timeSeriesView()";
}

/// What an applet row's Browse opens: the view of an applet whose rows
/// are its own (the server enables Browse on exactly those), else
/// nothing.
export function appletBrowseSource(appletId: string): string | null {
  if (appletId === "datalib_contacts") return contactsSource();
  if (appletId === "unified_time_series_index") return timeSeriesSource();
  return null;
}

/// The source of a search card on `q`.
export function searchSource(q: string): string {
  return `searchView(${JSON.stringify({ q })})`;
}

/// What a node card shows, by its `datalib:` name: a place
/// (`datalib:node/<uuid>`) or a source's top (`datalib:group/<id>`).
/// `name` titles it, and `doc` is the document the place is, when it is
/// one.
export type NodeViewOpts = { node: string; name?: string | null; doc?: string | null };

/// The source of a node card.
export function nodeSource(opts: NodeViewOpts): string {
  return `nodeView(${JSON.stringify(opts)})`;
}

/// The source of the Library card: the library as a tree, with the node
/// picked in it beside.
export function librarySource(opts?: LibraryOpts): string {
  return opts ? `libraryTreeView(${JSON.stringify(opts)})` : "libraryTreeView()";
}

/// A Library card rooted at one node: `root` is its `datalib:` name, a
/// source's (`datalib:group/<id>`) or a node's (`datalib:node/<uuid>`);
/// `name` is what the card is called. `reveal`, on the whole Library, is
/// a node to show where it lives (its canonical location), by its name.
export type LibraryOpts = { root?: string; name?: string; reveal?: string };

/// The whole Library, showing `name` where it lives.
export function revealSource(name: string): string {
  return librarySource({ reveal: name });
}

/// The source of a document's card, at `section` when it is one of its
/// messages.
export function documentSource(page: string, section: string | null = null): string {
  const args = section === null ? [page] : [page, section];
  return `documentView(${args.map((a) => JSON.stringify(a)).join(", ")})`;
}

/// The problems grid listing exactly the rows a Manage row's red and
/// yellow numbers count: `query` is the one the server sent with the row
/// (`problems_query`, `http/src/manage/problems.rs`), so the list is the
/// number. `problemsUrl` is the applet's `/problems`.
export function problemsSource(problemsUrl: string, query: string, name: string): string {
  return `gridView(${JSON.stringify({
    url: problemsUrl,
    q: query,
    name,
    placeholder: "search problems…  (try: severity:error, -stage:fetch, muted:yes)",
  })})`;
}
