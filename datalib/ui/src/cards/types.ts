// Shapes for cards and the host that lays them out.
//
// A card is defined by its source — a call like `searchView()` or
// `documentView("abcd…")` — that the host compiles with the view
// factories in scope (see cardSource.ts). The call must produce a
// CardRender: a function that takes a ShadowRoot and a CardCtx and
// returns a Teardown. The host (views/BrowserView.vue) mounts each card
// inside its own Shadow DOM and runs the render function there.

export type Teardown = () => void;

export type BusMeta = { from?: string };
export type BusHandler = (payload: unknown, meta: BusMeta) => void;

export type Bus = {
  publish(topic: string, payload: unknown, opts?: { from?: string }): void;
  subscribe(topic: string, handler: BusHandler): Teardown;
};

import type { QuotedAt } from "@/api";

// Commands a card can issue against the host. Each card gets its own
// instance, pre-bound to that card. Where an opened card goes is the
// host's call (docs/dev/cards.md § "The browser").
export type HostCommands = {
  // Show the card `source`. Where is the host's: the pane this card's pane
  // feeds, or else this card's own; a new tab or a pane beside this one
  // when the click that asked held ⌘ or ⌥ (openHow.ts).
  open(source: string): void;
  // Whether a plain open goes to another pane, so this card stays. A list
  // opens what the arrows stop on only then.
  feeds(): boolean;
  // The records selected in this card, told to the host on every change,
  // and those selected in the card this one took the place of as another
  // view of the same node. A selection can be every result of a search,
  // which is too much for the card's state.
  keepSelection(ids: ReadonlySet<string>): void;
  selectionKept(): ReadonlySet<string> | null;
  // The URL `open(source)` lands on, so a card can draw a real link
  // (chainHref.ts): a plain click goes through open, and the context
  // menu and a drag are the browser's — a copied link, a bookmark.
  hrefFor(source: string): string;
  // Replace THIS card's own source (and clear its state, since the old
  // state no longer applies to new code). Used by the agent hand-off to
  // repoint a card at a freshly minted component alias, and by the
  // new-card gallery once a card is picked.
  setSource(source: string): void;
  // Close this card's pane, or the tab when it is the only one.
  close(): void;
  // Replace this card's persisted state string. The string is opaque
  // to the host, which keeps it with the card in the tabs it saves to
  // the library; the card decides the format. Setting "" clears it.
  setState(state: string): void;
};

export type CardCtx = {
  // A UUIDv7 minted when the card opened (cardId.ts), kept for the
  // card's life and across reloads of its window.
  cardId: string;
  // What the card's current source calls (cardId.ts cardType); follows
  // host.setSource.
  readonly cardType: string;
  // The card's persisted state string, as read from the URL at load
  // (or "" when absent). Opaque to the host; same string the card
  // last passed to host.setState.
  initialState: string;
  // Replace the card's human-readable title, shown on its tab and at the
  // end of the breadcrumbs. This is the ONLY title channel: a card typically calls it first thing
  // in its render (computing the title from its arguments — e.g.
  // `searchView({ q: "kraken" })` titles itself "Search: kraken") and
  // again whenever a better title emerges — the grid retitles as the
  // user searches, the document view switches from "Document" to the
  // document's actual name once fetched. The host resets the title on
  // every (re)compile, so a card that never calls it gets the
  // source-derived fallback (title.ts displayTitle). null also means
  // "back to the fallback".
  setTitle(title: string | null): void;
  // Offer help: what this card shows and how to work it, as HTML. The
  // chrome grows a "?" that opens it. Every card should say something
  // here — a card with no help is a card that assumes its reader
  // already knows it. null takes the offer back; the host clears it
  // when the card is torn down.
  setHelp(html: string | null): void;
  bus: Bus;
  host: HostCommands;
};

export type CardRender = (root: ShadowRoot, ctx: CardCtx) => Teardown;

// Bus topic: config.toml was just written by a card on this page (the
// wizard, a rename, a delete). A card showing the file reloads on it
// rather than waiting for the data root's own change frame, which
// arrives a beat later. Payload null.
export const TOPIC_CONFIG_WRITTEN = "config.written";

// Bus topic: the destination of the edge currently under the cursor.
// Published by the document view when the pointer enters an
// edge-source span (or a doc-level outgoing-edge link); published
// with a null payload when the pointer leaves. Subscribing document
// views match `documentUuid` against their own doc and put a
// transient highlight on the `sectionUuid` span.
export const TOPIC_EDGE_HOVER = "edge.hover";

// Bus topic: show the node named `name` where it lives in the Library
// tree down the sidebar, opening the levels above it ("Show in canonical
// location"). Payload `LibraryRevealPayload`.
export const TOPIC_LIBRARY_REVEAL = "library.reveal";

export type LibraryRevealPayload = { name: string };

export type EdgeHoverPayload = {
  documentUuid: string;
  // Anchor inside the destination doc; null when the edge points at
  // the whole document (no span highlights in that case).
  sectionUuid: string | null;
} | null;

// A view factory takes view-specific arguments and returns a
// CardRender. These are the names in scope when card source is
// evaluated; `searchView()` in a card's source calls ViewLibs.searchView.
export type ViewLibs = {
  // The Dashboard, and each of its sections as a card of its own
  // (libs/dashboardSections.ts).
  dashboardView: () => CardRender;
  syncStatusView: () => CardRender;
  needsYouView: () => CardRender;
  libraryView: () => CardRender;
  sourcesOverviewView: () => CardRender;
  latestActivityView: () => CardRender;
  // The Search card: results as a list, the picked one read in place.
  searchView: (opts?: {
    q?: string;
    columns?: string[];
    name?: string;
    view?: "list" | "table";
  }) => CardRender;
  documentView: (
    documentUuid?: string | null,
    sectionUuid?: string | null,
    quotedAt?: QuotedAt | null,
  ) => CardRender;
  // Parameter-less gallery stand-in for documentView: lists every
  // rendered document (the unified_grid_and_search_index applet's /docs) and, on
  // pick, replaces this card
  // with `documentView("<uuid>")` via host.setSource.
  documentPickerView: () => CardRender;
  // The new-card gallery: parameter-less components with short
  // descriptions (builtins first, then described aliases, then the
  // create-with-an-agent entry); picking one opens it.
  galleryView: () => CardRender;
  // The in-card hand-off instructions a freshly minted, agent-bound
  // component is seeded with: `() => agentSeedView("<name>")` (see
  // handoff.ts). The agent's first save of the alias replaces it.
  agentSeedView: (name: string) => CardRender;
  // Live listing of the user-defined component library (/api/lib).
  aliasView: () => CardRender;
  // DACTAL explorer (https://dactal.org): query datalib_nodes with DACTAL's
  // query language + table UI, mounted in an iframe (public/dactal/).
  // `load` is a Datalib search that seeds the working set; `q` is the
  // initial DACTAL query.
  dactalView: (opts?: { load?: string; q?: string }) => CardRender;
  // Scaife-like control panel over the Perseus corpus: togglable
  // versions (editions in various languages) + a book→chapter→section
  // locator tree. Clicking a locator opens one reader panel per enabled
  // version via host.open. See cards/libs/perseusView.ts.
  perseusView: () => CardRender;
  // Visualize the sync pipeline's step DAG, with live run states.
  sourceDagView: () => CardRender;
  // The typed table viewer over one of the app's tables that declare
  // their columns (`{columns, rows}`; cards/tableUrls.ts lists them),
  // e.g. `tableView({ url: "/api/manage/rows" })`.
  // See cards/TableGrid.ce.vue for the column-type vocabulary.
  tableView: (opts: { url: string }) => CardRender;
  // The Manage screen as a card: every source and step config.toml
  // declares, with status, actions and the panels they open.
  sourcesView: (opts?: { add?: boolean }) => CardRender;
  // The packages the config lists: add, update, remove. See
  // cards/PackagesCard.ce.vue.
  packagesView: () => CardRender;
  // config.toml itself, edited directly.
  configView: () => CardRender;
  // The library's own settings: the places map's OpenStreetMap tiles.
  // See cards/SettingsCard.ce.vue.
  settingsView: () => CardRender;
  // The run log: one process's lines — a step's newest attempt, the
  // runner, a launch of the server — or a whole run's, with pickers
  // to move between them. Double-clicking a line opens `logLineView`
  // beside it. See cards/LogCard.ce.vue.
  logView: (opts?: {
    run?: string | null;
    step?: string | null;
    launch?: string | null;
    q?: string;
    jumpToEnd?: boolean;
  }) => CardRender;
  // One log line in full — its message, fields, source and process —
  // by its store sequence number. See cards/LogLineCard.ce.vue.
  logLineView: (seq: number) => CardRender;
  // The commit history of the doltlite stores under some trees, as a
  // tree of store, commit and table; on a source, where two of its
  // versions are compared. See cards/HistoryCard.ce.vue.
  historyView: (opts: {
    trees: string[];
    title: string;
    source?: string | null;
    compare?: boolean;
  }) => CardRender;
  // Every embedded document as a point, placed by the `embedding_map`
  // step so like sits near like; filter with the grid's grammar, colour
  // by a field, hover to preview, click to open. See cards/UmapCard.ce.vue.
  umapView: (opts?: { q?: string; by?: string }) => CardRender;
  // A search's located rows counted in H3 cells on a map; click a cell to
  // see the cards of what is in it, double-click to search it. See
  // cards/PlacesCard.ce.vue.
  placesView: (opts?: {
    q?: string;
    node?: string;
    at?: { lat: number; lng: number };
    name?: string;
  }) => CardRender;
  // A recording's tracks and waypoints on a map, with the time to select,
  // open on `part` when it is a track, a segment or a waypoint of it. See
  // cards/TrackCard.ce.vue.
  trackView: (document: string, part?: string | null) => CardRender;
  // One source: its row's status and actions, then how it syncs (each
  // step's section, charts over the run, the group's log); a step opens
  // at its section. What it holds is its place, a `nodeView`. See
  // cards/SourceCard.ce.vue.
  sourceView: (opts: { group: string; step?: string }) => CardRender;
  // A person: your contact when the handle is linked to one, and each
  // source's record of them, the one the chip was seen in first.
  // Opened by double-clicking a person chip. See cards/PersonCard.ce.vue.
  personView: (handle: string, opts?: { seenIn?: string | null }) => CardRender;
  // Every contact in the contacts app, read straight from it; Browse on
  // the app's row opens it. See cards/ContactsCard.ce.vue.
  contactsView: () => CardRender;
  // The Annotations app: its labels, what agents suggested and the
  // newest annotations; with `{label}`, what is filed under one label;
  // with `{target, name}`, everything said about one thing. Browse on the
  // app's row and a chip's Annotate… open it. See
  // cards/AnnotationsCard.ce.vue.
  annotationsView: (opts?: { label?: string; target?: string; name?: string }) => CardRender;
  // Every time series in the time-series index, or with `node` those of
  // one source or about one node, picked from a list and drawn on one
  // chart, one axis per unit. Browse on the time-series
  // applet's row opens it. See cards/TimeSeriesCard.ce.vue.
  timeSeriesView: (opts?: { node: string; name?: string; source?: string }) => CardRender;
  // The library as a tree, its sources and their places, down the
  // sidebar. See cards/LibraryCard.ce.vue.
  libraryTreeView: () => CardRender;
  // One node of that tree: the search held to it. See libs/nodeView.ts.
  nodeView: (opts?: {
    node?: string;
    name?: string | null;
    q?: string;
    view?: "list" | "table";
  }) => CardRender;
};
