# Cards — source-defined cards and the browser that hosts them

The Datalib UI is a browser of cards: each card is defined by its
source, a call like `documentView("…")` that the address bar shows
for a card with no `datalib:` name. The host parses that source and
calls what it names to produce the card's content.
`datalib/ui/src/cards/types.ts` is the canonical home of every
shape described here; this doc is the narrative version.

The **browser** arranges cards on screen
(`datalib/ui/src/views/BrowserView.vue`; § "The browser" below). Most
of this doc is the contract between a card and that host: what a card
gets, what it can ask for, and what it must not assume.

## Card source

A card's source is **one call** of a view or component the app already
has, with values:

```js
searchView()
documentView("e28ed67d-507b-5319-8732-00e249b6ebf6")
documentView("e28ed67d-…", "11ec65e9-…")   // doc + section to highlight
gridView({ q: "picard", columns: ["kind", "title"] })
comp.user.tetris()
```

That is the whole language (`datalib/ui/src/cards/cardCall.ts`):

```
source := id "(" [ arg ("," arg)* [","] ] ")"
id     := name ("." name)*
arg    := a JSON5 value
```

The arguments are [JSON5](https://json5.org/): JSON plus unquoted keys,
single quotes and trailing commas. Code that builds a source writes
strict JSON (`formatCardCall`), which is valid JSON5.

`compileCardSource` (`datalib/ui/src/cards/cardSource.ts`) parses the
call, looks the name up, and calls it with the values. A name is one of
two things, found by exact lookup of an own property, never by walking
objects (so `constructor` or `__proto__` name nothing):

- a builtin factory in `ViewLibs` (`datalib/ui/src/cards/libs/index.ts`);
- a custom component, `comp.<namespace>.<name>`.

**Card source is data, never code.** The same grammar holds wherever
source comes from: the URL, a saved layout, the box in a card's header.
There is no evaluator in the page, and the app page's CSP has no
`'unsafe-eval'`, so a string that reaches one by mistake still cannot
run. Source that does not parse opens a card saying so, with its text.
To run your own code in a card, write a component
(`datalib/backend/http/src/agent_cards_guide.md`).

**Opening a card never writes.** A card's arguments come from whoever
wrote the source, which may be a link in an email or a page on another
site (any site may navigate the browser to a card URL). So a view or
component may read and show what its arguments name, but must not save,
sync, delete or start work because of them; that waits for the person
to act inside the card. Text from an argument that goes into HTML (help,
a title drawn as markup) is escaped (`escapeHtml` in
`datalib/ui/src/cards/help.ts`). An argument that becomes part of a
request path is checked to be what the view takes (a number, a
component's name, an applet's id), so it cannot reach another route
with `..`. The cards a URL opens get a tab of their own, which the
person can close; a link can open a card, never change one already
open.

`comp` is namespaced because the components come from a store that is
too: `system/frontend/user/` holds what a person or an agent wrote, and
one directory per applet holds what that applet wrote (see
`docs/dev/applets.md`). A component name is a member of its namespace,
never a global — which is what lets two applet instances both offer
`channels`, and what lets a user component be called `gridView` without
shadowing the builtin.

## CardRender: the rendering contract

```ts
type CardRender = (root: ShadowRoot, ctx: CardCtx) => Teardown;
type Teardown = () => void;
```

Whatever the layout, the host mounts each card inside its own **shadow
root** (via `datalib/ui/src/components/ShadowCard.vue`) and calls
the render function with it. The card owns that DOM completely — the
host renders nothing inside. The returned teardown runs when the card
closes or its source is re-run after an edit.

Shadow DOM is the isolation boundary: document-head styles do not
reach inside, so a card must inject any CSS it needs into `root`
itself. CSS custom properties (the app's `--datalib-*` theme variables) do
inherit across the boundary and are the supported way to pick up
theming. They live in `datalib/ui/src/theme.css`: the colours for
light and dark, the system font, and every size — row height, control
height, padding, font sizes. The spacing ones — row and control
heights, padding, gaps — are drawn from one number,
`--datalib-density`, which the status bar's **density** sets on `<html>`
(`datalib/ui/src/density.ts`; the scale is `densityScale.ts`: 0 to 1 in
eighths). Text keeps one size; the browser's zoom (⌘+ / ⌘−,
turned on in the desktop app too) makes everything larger. A card that
sizes itself with `var(--datalib-row-h)`, `var(--datalib-pad)` and the
rest follows the density without knowing it exists. `--datalib-bg` is a
card's own background; `--datalib-ground` is the grey the cards sit
on.

The prebuilt cards are Vue components, adapted to this contract by
`vueCard` (`datalib/ui/src/cards/vueCard.ts`): it injects the
component's compiled styles into the shadow root, mounts a dedicated
Vue app with the ctx as a prop, and returns `app.unmount` as the
teardown. Card components use the `*.ce.vue` suffix so
`@vitejs/plugin-vue` compiles them in custom-element mode, which
attaches their `<style>` blocks as `component.styles` (strings)
instead of injecting them into the document head. Child components of
a card must also be `.ce.vue` and listed in the adapter's
`styleSources` so their CSS lands in the root too (see
`datalib/ui/src/cards/libs/documentView.ts` for the pattern).

## Titles and icons

Every card kind describes itself with the same three fields: a
**title** and **description** for the gallery, and an **icon** drawn
beside the card's name — on a tab, in the sidebar, in the
gallery. A builtin declares them in `datalib/ui/src/cards/catalog.ts`
(`BUILTIN_META`, keyed by `ViewLibs`, so a new builtin without an entry
does not type-check); a custom component declares them in its
`<name>.json` (see [`applets.md`](applets.md)). `cardMeta(source)`
answers for either, and `components/CardIcon.vue` draws what it names,
so nothing that draws a card knows which kind it is. An icon is a
glyph name from `cards/icons.ts`, a source's mark in `src/assets/`, or
a `data:image/…` URL; anything else draws the generic component glyph.

A card kind can also say it is a **developer tool** (`devTool` in
`BUILTIN_META`, `"dev_tool": true` in a `<name>.json`): a tool for
working on the library or on Datalib itself — its logs, its config, its
pipeline, its components — or a section of the Dashboard, which is
rarely wanted alone, rather than a view of the data. The gallery lists
every entry that says so, builtin or custom alike, after the rest in a
"Developer tools" section with a heading and a shaded ground of its
own, with the "build a component with an agent" entry last in it.
Nothing else reads the field: a developer tool opens and is kept like
any card.

The bar over the view carries the card's controls
(`components/CardControls.vue`): its help (?), and the 🤖 agent
hand-off button, only on cards backed by a user-defined component. It
walks the person through handing the component to a coding agent
(`datalib/ui/src/handoff.ts` and `components/AgentHandoffModal.vue`).

A new tab (＋, ⌘T) opens on `galleryView()` — the **new-card gallery**
(`datalib/ui/src/cards/libs/galleryView.ts`). It lists, each with a
short description:

1. the builtins `cards/catalog.ts` offers;
2. every titled component in the frontend store, each expanding to its
   qualified name called with its stored `component_args` — so one
   component appears once per namespace with its own arguments
   (`comp.slack_work.channels("slack_work")`,
   `comp.slack_personal.channels(…)`) — and each with a small mark
   after its title saying it is a custom component;
3. a "build a component with an agent" entry that mints a fresh
   component seeded with `agentSeedView` (the in-card hand-off
   instructions) and repoints the card at it.

A builtin in the gallery takes no arguments, so one that needs them
offers a parameter-less stand-in: `documentView`'s is
`documentPickerView()`. Picking an entry opens it (`host.open`), as a
link does, so Back returns to the gallery. Card source can also be
typed into the address bar (§ "The browser"). An agent can rename a
component (`POST /api/lib/{name}/rename`); the store leaves a tombstone
and `ShadowCard` rewrites any card still referencing the old name.

A card sets its title with `ctx.setTitle`, usually first thing in its
render — and again whenever a better title emerges, so titles are
live, not fixed at factory-call time:

```ts
export function galleryView(): CardRender {
  return (root, ctx) => {
    ctx.setTitle("New card");
    // …
  };
}
```

The grid card retitles itself (`Search: <q>`) as the user searches, unless
its source gives it a name (`searchView({ name: "Slack documents" })`,
which is what Browse opens); the document card starts as "Document" and
switches to the document's actual name once its fetch lands. This works
the same for builtin factories and user-defined aliases. The host resets
the title on every (re)compile, so a card that never calls `setTitle` —
and the blank / error states — gets a best-effort fallback
(`displayTitle`, `datalib/ui/src/cards/title.ts`): the bare factory/alias
name for `name(...)`-shaped source, `new card` for a blank card, or a
generic label for anything else.

## CardCtx: what a card receives

```ts
type CardCtx = {
  cardId: string;        // a UUIDv7 minted when the card opens (cards/cardId.ts)
  cardType: string;      // what its source calls: `gridView`, `comp.user.tetris`
  initialState: string;  // persisted state from the host ("" when absent)
  setTitle(title: string | null): void;  // its tab's title (see above)
  setHelp(html: string | null): void;    // the bar's "?" (see below)
  bus: Bus;              // ambient cross-card events
  host: HostCommands;    // structural + persistence commands
};
```

A card's requests say which card made them: a component inside a card
takes the api from `useApi()` (`cards/cardApi.ts`), a plain-DOM card
from `cardApi(ctx)`, and every request they make carries
`X-Datalib-Card` and `X-Datalib-Card-Type`, which the server's request
log records. The scope ends at the first `await`, so a function in
`api.ts` calls `fetch` before awaiting anything
(`tests/card_api.test.ts` checks).

### Help

Every card should offer help: what it shows and how to work it, as HTML,
through `ctx.setHelp` — usually right after `setTitle`. The bar over the
view grows a "?" that opens it in a popup over the page
(`CardControls.vue`; the text is kept per card id in `cards/help.ts`). The
host clears the offer when the card is torn down, as it does the title.

### HostCommands

Each card gets its own instance, pre-bound to that card:

```ts
type HostCommands = {
  open(source: string): void;
  hrefFor(source: string): string;   // the URL open(source) would land on
  setSource(source: string): void;
  close(): void;
  setState(state: string): void;
};
```

- `open(source)` shows the card `source` "from" this one. The card
  supplies only the new card's **source** — e.g. the grid card composes
  `documentView("<md>", "<row>")` when a row is clicked — and makes
  **no assumption about placement**: where the new card lands is the
  host's business (§ "The browser"). Structural operations always go
  through host commands, never the bus.
- `hrefFor(source)` is the URL `open(source)` would land on, so a card
  can draw a **real link**: a plain click goes through `open`, and the
  context menu and a drag are the browser's — a copied link, a
  bookmark. The document card's edge list is the pattern
  (`onEdgeLinkClick`; `isBrowserClick` in `cards/chatLink.ts` says which
  clicks to leave alone: a button other than the first). A click with a
  modifier is the app's: the host reads it when the card calls `open`
  (§ "Where an open lands").
- `setSource(source)` replaces this card's own source and clears its
  state; the agent hand-off uses it.
- `close()` closes this card: the pane beside the view, or the tab it is
  in.
- `setState(state)` replaces this card's persisted state string (see
  below).

### State strings

A card may persist state so it survives a re-run and a reload. The
string is **opaque to the host**: the card passes whatever it likes to
`setState`, the host keeps it with the card in the tabs it saves, and
the card reads it back as `ctx.initialState`. Setting `""` clears it.
Saved tabs can be lost or unreadable, so a card must treat
`initialState` as a best-effort restore, never a guarantee.

The grid card is the reference user
(`datalib/ui/src/cards/GridCard.ce.vue`): it keeps
`URLSearchParams` of `q` (search query), `sel` (selected row uuid) and
`cols` (the grid's layout — column order, visibility and widths, the
sort, the grouping — as base64url-encoded JSON), writing only on
user-driven changes so a pristine grid keeps clean state.

### Bus

```ts
type Bus = {
  publish(topic: string, payload: unknown, opts?: { from?: string }): void;
  subscribe(topic: string, handler: BusHandler): Teardown;  // returns unsubscribe
};
```

The bus is for **ambient cross-card events** — things any number of
cards may care about, where the publisher doesn't know (or pick) the
receiver. It carries no structural operations. The topics:

- `edge.hover` (`TOPIC_EDGE_HOVER`): a document card publishes the
  destination of the edge under the cursor
  (`{ documentUuid, sectionUuid } | null`), and every document card
  subscribes, matching `documentUuid` against its own doc to put a
  transient highlight on the target span.
- `config.written` (`TOPIC_CONFIG_WRITTEN`): a card just wrote
  `config.toml`; `configView` reloads.
- `log.query`: a log line card's *keep* / *exclude* buttons send a
  token to the log card's query bar.
- `library.reveal` (`TOPIC_LIBRARY_REVEAL`): the host asks the Library
  tree down the sidebar to show `{ name }` where it lives and open it,
  for *Show in canonical location* (`surface.ts::locate`).

Payloads cross card boundaries as `unknown`; subscribers validate the
shape before acting. Unsubscribe in the card's teardown.

## The browser

`BrowserView.vue` hosts every card; the rules are pure functions in
`views/browser.ts`, tested in `tests/browser.test.ts`. It looks and
works like a web browser:

- **Tabs** run along the top. ＋ or ⌘T opens a tab on the new-card
  gallery; × or ⌘W closes one, and a middle click on it does too;
  ⇧⌘T reopens the last one closed; ⌘1 … ⌘9 show a tab. Closing the last
  tab leaves a tab on the Dashboard.
- **The sidebar** down the left holds four fixed entries, the Dashboard
  (`dashboardView()`), Search (`searchView()`), Manage (`sourcesView()`)
  and Contacts (`contactsView()`), above the **Library tree**
  (`libraryTreeView()`). ⌘B or the button left of the tabs hides and
  shows it, and its edge drags to resize it.
- **Favorites are links in Home**, in a folder of Home called
  *Favorites* (`views/favorites.ts`). ☆ in the bar, shown when what the
  tab shows has a place in the Library (`treeNameOf`), adds a link to it
  there, making the folder the first time; ★ removes the link. The tree
  shows, renames, moves and removes them as it does any link of Home,
  and the bar reads the folder again on a `curated` live frame, so a
  change in the tree turns ★ back to ☆. A search has no place, so it is
  no favorite.
- **A tab** shows two cards side by side: the **list column**, a list of
  things, each of which opens beside it (a place and what is under it,
  `nodeView`; a search, `searchView`; a table of rows, `gridView`; a log,
  `logView`), and the **view**, any other card. Its edge drags to resize
  the list, and the list button in the bar hides it. A card opened with ⌥
  goes in a **pane beside the view**, with its own ✕; what it opens stays
  there.
- **The bar over the view** has Back and Forward (⌘[ and ⌘]), the
  **breadcrumbs**, ☆, and the card's controls. The breadcrumbs are
  where the view lives in the Library: the nodes `GET /library/path`
  answers for the view's `datalib:` name (`library.ts::treeNameOf`),
  then the view itself. Each is drawn as the Library tree draws it
  (`nodeChip.ts::treeChipCell`): a group, a step or a place is its chip,
  which a double-click goes to and a right-click gives its menu
  (`docs/dev/chips.md` § "A node"); an area, an applet or a folder of
  *Home* is a word a click goes to. A click beside them, or ⌘L,
  turns them into an **address bar**: it shows the view's `datalib:`
  name, or its card source when it has none, and Enter opens a
  `datalib:` name the way its link does (`router/cardOfName.ts`), or
  any other text as card source.

**A tab is a history of steps.** Each step is the list and the view it
showed. Back and Forward walk them, a tab keeps its last 50, and an open
after a Back drops the steps ahead, as a browser does.

**Where an open lands.** A card asks with `host.open(source)` and says
nothing of where; the host decides from which part of the tab asked and
how the click that asked was made:

- A **list card** (a place, a search, a table, a log) goes in the list column, with
  nothing in the view; a place that is a document opens with that
  document in the view (`nodeView`'s `doc`, `library.ts::leadOf`).
- **Any other card** goes in the view. Picked from the list, it keeps
  the list. Opened from anywhere else (a link in the view, a crumb, a
  sidebar entry, the tree), it keeps the list until the tree says where
  the card lives, and then the list column shows that place
  (`BrowserView.vue::findPlace`), or nothing for a card with no place.
- **A pick replaces a pick.** An open from the list or the tree is a
  new step, unless the step showing was itself picked from the same
  list or the tree; then it replaces it. So arrowing down a list of
  fifty results leaves one step, and Back leaves the list.
- **A modifier asks for elsewhere** (`cards/openHow.ts`): ⌘ (Ctrl
  elsewhere) for a new tab behind this one, ⌘⇧ for one in front, ⌥ for
  the pane beside the view. A card calls `open` with no event in hand,
  so the host notes every click, double-click and Enter as it passes
  the window, and `open` reads the last if it came within a second. A
  link in a document's frame, which the window does not see, notes its
  own (`chatLink.ts::linkFromClick`).

The chrome asks the browser for a card through `surface.ts`
(`showCard`): the Logs button, a sync pill, a chip in the toolbar. It
shows the tab whose view is exactly that card, else opens one in front.
*Show in canonical location*, on a chip's menu anywhere, asks it to
show the thing in the Library tree (`surface.ts::locate`), which opens
it in this tab.

**Keeping it.** The main window — the first open (`mainWindow.ts`) —
keeps its tabs and widths in the library through
`/api/ui/state/browser` (`docs/dev/app_stores.md`), not the browser:
the desktop app's server takes a new port, and so a new origin, each
launch. Any other window keeps its own in its session storage, so a
reload finds its tabs. A browser with `datalib-layout-unsaved` set in
localStorage does the same in its main window; the e2e suite sets it,
so specs sharing one library do not trade tabs. Only the cards the
current steps show are mounted; a card read again later starts from
its state string.

**The URL.** A path naming cards (`/code:size:state/…`,
`router/columns.ts`, where `code` is card source as in § "Card source",
so the URL is data like any other source) is a link: the cards it names
open in a tab of their own, in front, the first where it goes and the
next beside it, and the address goes back to `/`,
since what is open is kept in the library. `hrefFor` writes one such
path. A `/name/<kind>/<id>` address, a `datalib:` name's fixed address,
opens the card the name opens the same way (`router/names.ts`,
`datalib/backend/uri/README.md` § "The fixed address"). A `/chat/<uuid>`
address, which a document had before it had a name and a person may
have bookmarked, opens that document alone (`router/index.ts`). The
web browser's own Back and Forward do not step through a tab's history.

In the desktop app, Close Window is ⇧⌘W, so ⌘W reaches the page and
closes the tab (`app_menu` in `datalib/tauri/src/main.rs`).

## How a card and its browser interact

Everything a card needs from its surroundings is the `CardCtx`; it
never reaches for the browser directly. The division of labour:

- **The card** owns its shadow root, renders into it, persists its own
  opaque state, and asks for new cards / closure through host commands.
- **The browser** owns placement and chrome: the tabs, the bar over
  the view, the columns and their widths. It decides where `open`
  lands and what `close` closes.

**A card, not a modal**, for anything a person reads, keeps open or
clicks through from — a log, a commit history, a table. It opens in the
tab like anything else and is kept with it. A modal dialog is for a
question that has to be answered before anything else happens: a
confirm, a short form that is submitted or cancelled (the source
wizard).

## Prebuilt views

The factories in `ViewLibs` are the names card source can call besides
components. `cards/types.ts` has each one's arguments, and what a card
does is in its own help; what follows is where each lives and what to
know before changing it.

**The Dashboard**

- `dashboardView()` — what a new window opens on: five sections one above
  the other (`cards/libs/dashboardSections.ts`), each also a card of its
  own: `syncStatusView()`, `needsYouView()`, `libraryView()`,
  `sourcesOverviewView()` and `latestActivityView()`. Each is a component
  (`cards/Dashboard*.ce.vue`) drawing from `cards/useDashboard.ts`, which
  reads only `GET /api/manage/rows` and the search; their decisions are
  `cards/dashboard.ts`.

**Looking through the library**

- `searchView({ q, columns, name, view })` — one card
  (`cards/GridCard.ce.vue`) with two views of one query: **List**
  (`cards/SearchList.ce.vue`) and **Table**, the grid below.
  - A new search opens on the view picked last (`cards/searchViewPref.ts`);
    `view` insists on one, which a Browse does because it names columns. A
    view stays mounted once shown, so switching keeps each one's selection
    and scroll; a hidden view asks nothing and catches up when shown.
  - **It has no box of its own.** The toolbar's
    (`components/CommandBox.vue`) is the box of the search card last used
    among those on screen (`search/searchCards.ts`). What is typed there
    is a draft until Enter runs it; ⌘Enter opens it in a new tab. The box
    shows its card's query, but never over text someone typed that they
    are still in the box with, or that a card arriving would replace: the
    box is up before any card has mounted (`draftAfterMove`).
  - **The query string is the card's only record of a search**
    (`cards/search.ts`). The advanced panel (`components/SearchPanel.vue`)
    and the source chips read it and write it back, so what was clicked is
    what could have been typed.
  - The card keeps one order, its `sort` state, which the **Sort** control
    and the table's headers both write and both views read
    (`grid/searchSort.ts`).
  - Both views load a page at a time (`grid/pagedWindow.ts`). When the
    index moves, the list reads again as many results as it holds, so a
    sync costs nobody their place.
  - In an order newest first by a date the table opens at now: the first
    page says how many results are still to come (`now_at`, a calendar's
    meetings ahead), and the grid scrolls past them (`grid/nowRow.ts`).
    Any other order has no now: going oldest first, it is at the far end
    of every row, which the grid would have to load to reach.
  - A line above the results says what part of the search could not answer
    (`grid/searchCoverage.ts`, from `query_echo`).
- `gridView({ url, q, columns, name, placeholder })` — the same grid over
  another table that pages, sorts and groups the way the search does, such
  as the search applet's `/problems`, with a box beside it. The box, the
  toolbar's and the run log's are one field (`search/SearchField.vue`, on
  CodeMirror 6). Since a link can write card source, `url` must be one of
  the tables `cards/tableUrls.ts` names in full (`GRID_TABLES`); any other
  is refused before anything is fetched. Each answer says which field
  names a row, which document a row opens and whether the search index
  ranks its free text (`RowsSpec`).
- `nodeView({ node, name, doc, q })` — one node of the Library tree
  (`libs/nodeView.ts`): a Search card, in the list column, whose query
  starts with the node's term, `under:<uuid>`, the node and everything
  under it. `doc` is the document the node opens as, when it is one; it is
  read until another is picked. `q` is the query it opens on: a pick in
  the tree carries over the words in the toolbar's box
  (`library.ts::placeQuery`). It runs only a query that still searches its
  place (`library.ts::holdsPlace`); any other opens as a search of its
  own. The card refuses any other shape of `node` or `doc`, since `node`
  goes into a search and `doc` names a document to read (`nodeCardProps`).
- `libraryTreeView()` — the Library tree down the sidebar, one per window
  (`cards/LibraryCard.ce.vue`, its rules in `cards/library.ts`).
  - The tree is `<vs-tree>`, VS Code's own tree as a custom element
    (`third-party/vscode-tree/README.md`), which Bazel copies beside the
    UI's sources as `vendor/vs-tree.js` and Vite loads as its own chunk.
  - What a level holds and its order are the route's that answers it
    ([`docs/user/applets.md`](../user/applets.md#the-library-tree)); the
    card only draws them. Each node is asked for by its `datalib:` name,
    and its id in the tree is the names from the top down to it, as a
    file's path is, so a node shown twice (under a link of *Home*, say) is
    two rows (`library.ts::treeNode`).
  - Picking a node opens its card (`library.ts::paneSource`): a place or a
    source's data its `nodeView`, a group or a step its `sourceView`, a
    link what it names. A node that only holds others shows nothing. What
    each way of picking does is one table, `TREE_PICKS`.
  - Its menu and its drops change *Home* only (`library.ts::treeMenu`,
    `dropOn`): they move its own folders and links, and add a link to
    anything else.
  - *Show in canonical location*, on a chip's menu, publishes
    `library.reveal`: the tree opens each node on the path
    `GET /library/path` answers, selects the last, and opens in the tab
    the `open` it answers when the thing is no row of the tree.
  - It reads *Home* again on a `curated` live frame, and every open level
    on `index_changed` and `config_changed`, one read at a time and
    keeping what is open.
- `documentView(documentUuid, sectionUuid)` — one document, scrolled to
  `sectionUuid` (`cards/DocCard.ce.vue`).
  - It reads a long document a page at a time, around `sectionUuid`
    (`cards/pieceWindow.ts`).
  - A different selection is a different card: the grid opens a fresh card
    rather than changing an existing one.
  - **The body is drawn in a frame whose policy runs no script**
    (`cards/docFrame.ts`). Its links, clicks and selection reach the card
    as events. A click no listener of the app's takes does nothing: no
    link follows itself, whatever shape it has
    (`chatLink.ts::finishFrameClick`).
  - Above it is a title bar that does not scroll
    (`cards/DocTitleBar.ce.vue`), whose menu is `cards/documentMenu.ts`.
  - Edges to other documents: [`edges.md`](edges.md).
  - A photo or video has no body of its own: the card draws the component
    of the applet that serves `photo` in its place, in a shadow root under
    the same title bar (`cards/photos.ts`).
- `documentPickerView()` — the gallery's stand-in for `documentView`:
  lists every document and replaces itself with the one picked.
- `umapView({ q, by })` — the embedding map (`cards/UmapCard.ce.vue`, its
  rules in `cards/embeddingMap.ts`), over the applet's `/embedding_map`.
- `placesView({ q, at, name })` — the places map
  (`cards/PlacesCard.ce.vue`, its rules in `cards/placesMap.ts`): where a
  search's results are, counted in H3 hexagons, drawn by MapLibre GL JS
  from the applet's tiles (`datalib/backend/h3_tiles/README.md`) over
  Natural Earth's outlines and, while the library's switch is on,
  OpenStreetMap's tiles (`/api/map_tiles`). MapLibre is loaded only when a
  map opens. `at` centres it on one point, marked.
- `settingsView()` — the library's own settings, *Manage › Settings* in
  the Library tree (`cards/SettingsCard.ce.vue`): the places map's
  OpenStreetMap switch, the size the server keeps its tiles to, and
  emptying what it keeps (`http/src/map_tiles/`).
- `timeSeriesView()` — time series, picked from a list and drawn on one
  chart (`cards/TimeSeriesCard.ce.vue`, its rules in
  `cards/timeSeries.ts` and `cards/timeWindow.ts`), over the
  `unified_time_series_index` applet ([`time_series.md`](time_series.md)).
  Past one point a pixel it draws each bucket's mean with a band from its
  minimum to its maximum, and a zoom asks the applet again. With *Align
  starts* each line is drawn against the time since its own first point,
  and is asked for its own stretch (`fetchAlignedPoints`). The picks and
  the window are its state (two dates kept in UTC, so another zone on the
  clock reads the same instants); the zoom is not.

**People**

- `personView(subject, { seenIn })` and `contactsView()`
  (`cards/PersonCard.ce.vue`, `cards/ContactsCard.ce.vue`):
  [`contacts.md`](contacts.md) §"In the UI".
- `annotationsView({ label, target, name })` — the Annotations app
  (`cards/AnnotationsCard.ce.vue`): its labels and what agents suggested;
  what is filed under one label; or everything said about one thing.

**Syncing**

- `sourcesView({ add, packages })` — the Manage screen
  (`cards/SourcesCard.ce.vue`, its logic in `cards/sourcesCardModel.ts`):
  what `config.toml` declares as a tree, over `GET /api/manage/rows`,
  drawn by `TableGrid`. What a row's actions do is `cards/rowActions.ts`,
  shared with the Dashboard and a chip's menu; the card keeps only what
  needs the config's text: edit, rename, remove, compare. The
  `/data_sources` route is this card alone (`MANAGE_STACK` in
  `router/index.ts`). What the screen makes of a config is
  [`config_model.md`](config_model.md) §"What the Manage screen and the
  wizard make of it".
- `sourceView({ group, step })` — one source's sync
  (`cards/SourceCard.ce.vue`), what a source's chip opens: the group's row,
  then each step's with small charts over one run (`cards/TimeChart.ce.vue`;
  which charts, and their arithmetic, are `cards/dashboardCharts.ts`), then
  the run's log. The series are `GET /api/manage/groups/{id}/dashboard`.
  What the source *holds* is not here: the tree keeps the two apart,
  *Data › slack* and *Manage › Sources › slack*.
- `logView({ run, step, launch, q, jumpToEnd })` — the run log
  (`components/RunLogPanel.ce.vue` in `cards/LogCard.ce.vue`): one
  process's lines, or a whole run's, over `/api/log`.
- `logLineView(seq)` — one log line in full (`cards/LogLineCard.ce.vue`),
  opened by selecting it. Its *keep* / *exclude* buttons narrow the log
  beside it through the bus (`log.query`).
- `historyView({ trees, title, source, compare })` — the commit history of
  every doltlite store under some trees (`cards/HistoryCard.ce.vue`, over
  `/api/pipeline/history`). With `source`, two commits of that source's
  download store can be compared, which adds a diff group to the config
  (the pairing rules are `config/compareCommits.ts`). Its counts are over
  the tables that hold records, not Datalib's own
  (`datalib_history::holds_records`).
- `sourceDagView()` — the sources' step graph, live while a sync runs.
- `configView()` — `config.toml` itself, saved through the backend's
  loader. Reloads on the root's `config_changed` frame and, a beat sooner,
  on the `config.written` bus topic.

**The rest**

- `tableView({ url })` — the typed table viewer over one of the app's
  tables that answer `{columns, rows}` (plus `tree: true` when each row
  carries a `path`): `TYPED_TABLES` in `cards/tableUrls.ts`, refused
  otherwise, as for `gridView`. See "Typed tables" below.
- `galleryView()` — the new-card gallery (§ "Titles and icons").
- `aliasView()` — every custom component in the frontend store, by
  qualified name; a click opens it with its stored arguments.
- `agentSeedView(name)` — the hand-off instructions the gallery's agent
  entry seeds a new component with; the agent's first save replaces them.
- `dactalView({ load, q })` — DACTAL's query language and table UI over a
  working set of search results: [`dactal.md`](dactal.md).
- `perseusView()` — a control panel over the Perseus editions: pick
  versions and a locator, and it opens one reader card per version.

Adding a view is a factory in `datalib/ui/src/cards/libs/index.ts`, its
type in `ViewLibs` and its entry in `cards/catalog.ts`. The factory
captures its arguments and returns a `CardRender`; keep the heavy lifting
in a `.ce.vue` component behind `vueCard`.

## Charts

Every chart in the UI is drawn by [uPlot](https://github.com/leeoniya/uPlot)
on one setup, in `datalib/ui/src/cards/plot/`: the sync dashboard's
small charts (`TimeChart.ce.vue`), and the time-series chart
(`TimeSeriesChart.vue`) in the Time series card and inside documents.
A new chart starts there.

- **`usePlot(box, spec)`** (`usePlot.ts`) is a plot's whole life in a
  Vue component. It builds the plot on mount and again whenever
  `spec.shape()` changes, and otherwise hands it `spec.data()` as new
  data; sizes it to its box (a fixed `height`, or the box's); rebuilds
  it in the new colours when the colour scheme changes; and destroys
  it with the component. `syncKey` shares a crosshair, and a zoom, with
  every plot of that key. `zoom` turns on dragging along x to zoom and a
  double-click to go back to `zoom.base()`, and tells `zoom.changed`
  about each. `shown` says which series are drawn, and the box says
  which are as `data-shown` ("1" or "0" a series), which is what an e2e
  spec reads off a canvas.
- **`PlotLegend.vue`** is the legend: every line with its colour and,
  optionally, a value and a note. A click turns a line on or off; a
  double-click shows it alone, and another shows them all again (the
  rules are `plot.ts::toggled` and `isolated`). Its `after` slot holds
  anything per line, such as the Time series card's ×.
- **`plot.ts`** holds the rest: `seriesColor(i)`, the categorical
  palette as the theme's `--viz-series-1`…`6` tokens (in `theme.css`);
  `themeOf(el)`, which reads the colours a canvas needs off those
  tokens, since a canvas cannot take `var()`; `axis()`, the app's axis
  look; and `withAlpha()` for a fill.
- **`t0Axis.ts`** is a time axis while T0 is set (`docs/dev/chips.md`
  §"A date"): ticks on whole steps counted from T0 (`t0Ticks`), each
  labelled by its distance from it in the units the step needs, the
  zero ones left out (`t0TickTexts`): `T0`, `+30m`, `+1d 12h`, `-2y`,
  `+1y 25d`. A chart's time axis uses it in place of its own ticks, and
  has the time view in its `shape`, so setting or clearing T0 rebuilds
  it.
- **`PLOT_CSS`** (`plotCss.ts`) is uPlot's own stylesheet and `plot.css`
  (the crosshair, the zoom's selection, the legend). Neither a card's
  shadow root nor a document's frame sees the page's styles, so every
  card that draws a chart lists it in its `styleSources`, and
  `docFrame.ts` puts it in the frame's stylesheet.

A plot in a document's frame needs one thing more. uPlot listens on the
window and document it was loaded in — the app's — for the end of a
drag and for scrolling, while a chart in a frame gets the frame's.
`usePlot` passes a drag's mouseup and the frame's scroll on to uPlot
(`inFrame`), so zoom and the hover readout work there as they do in a
card.

Two drawings are not uPlot and are not meant to be: a grid cell's
sparkline (`cellRenderers.ts::sparkTrack`, over `config/sparkline.ts`),
a 120×18 glyph with no axes or interaction, drawn as SVG so a grid
repaint costs no canvas; and the embedding map (`UmapCard.ce.vue`), a
two-dimensional map with its own spatial index, pan and zoom.

## Typed tables

A table's producer declares its columns and the viewer draws each cell
by the column's *type* rather than by the field's name. The vocabulary
is `datalib_columns` (`datalib/backend/columns/src/lib.rs`), mirrored
by hand in `datalib/ui/src/api.ts` — change both halves together —
and the one renderer for all of it is `cards/typedColumns.ts`: a pure
function from the declared specs to column definitions, with the cell
renderers every grid shares. Two kinds of host use it.
`cards/TableGrid.ce.vue` is a grid over it for a card that wants a
table and nothing more (`tableView`, the sources card); a card that
drives a grid itself — its own selection, column state in the URL,
adaptive visibility (`GridCard`) — takes its definitions and keeps its
own grid. The split is deliberate: a component that owned the grid
*and* re-exposed its options for the second kind of host would be a
wrapper around a wrapper, with every re-exposed option a place for the
two to disagree.

### The grid, and how to swap it

Every grid is SlickGrid, through `@slickgrid-universal/vanilla-bundle`
(MIT) — the bundle rather than the `slickgrid-vue` wrapper because a
card is a custom element, and the wrapper looks its container up on
`document`, which cannot see into a shadow root; the run log panel
could use the wrapper (it is teleported to `body`) and uses the bundle
anyway, so there is one grid API in the tree. Not AG Grid: the
features the grids use (row grouping, tree data, the context menu) are
in its Enterprise modules, which need a licence, and this repo is
public.

The choice is meant to stay reversible, so the grid is kept behind a
few seams; these are the files that would change if it were swapped,
and the only ones that should know the grid's DOM or options:

- `cards/typedColumns.ts` — `ColumnSpec` → column definitions.
  `cards/cellRenderers.ts` beneath it is plain DOM and would not change.
- `cards/TableGrid.ce.vue`, `cards/GridCard.ce.vue` (its grid half),
  `components/RunLogPanel.ce.vue`, `components/ProbeItemPicker.vue` — the
  four places a grid is built.
- `grid/menu.ts` and `grid/rowKeys.ts` — the row menu and the `data-key`
  a row carries; `grid/query.ts` knows no grid at all.
- `grid/copyRows.ts` — ⌘C (Ctrl+C) on a grid copies its selected rows
  as TSV, a header line first, in the columns shown; a text selection
  inside one selected row copies as the browser would. Each grid says
  what a cell copies as (`copyText` in `cards/typedColumns.ts` by type).
- `grid/selection.ts` — what the search grid's selection keeps across
  a re-sort, another search or a refresh: the records selected that the
  answer still holds, found again wherever they land, those not loaded
  yet included. A record a search leaves out is dropped for good, so a
  wider search does not bring it back; for records past the loaded rows
  the grid asks the search (`among`, a JSON array of ids, answered with
  those it holds). A plain click or arrow replaces the selection; ⌘,
  Ctrl or Shift adds. `GridCard` turns the grid's own keeping
  (`syncGridSelection`) off for this, since that one keeps a row a
  search hid even after a plain click.
- `grid/gridFrame.ts` — how a grid sits in its card: the resize options
  that make it follow the card's frame, and the theme test.
- `grid/textOnly.ts` — `TEXT_ONLY_GRID`, which every grid spreads: what
  a grid draws from a string is text (row values are strangers'), its
  sanitizer lets no markup through, and it warns rather than `alert()`s.
  `//:lint_repo` refuses a grid without it.
- `grid/columnLayout.ts` — how every grid treats its columns: never
  fitted to the viewport, so a width a person drags stays, and carried
  across a rebuild. Each of the four spreads its `KEEP_COLUMN_WIDTHS`.
- `cards/tableGrid.css` — every `.slick-*` rule; the theme itself comes
  in through `main.ts` and each card's `styleSources`.
- `tests/e2e/grid-helpers.ts` — every selector the specs use to reach a
  grid (`SEARCH_ROWS`, `TABLE_ROWS`, `menuEntry`, `SELECTED_ROWS`, the
  `window.__fwGridApi` hook). A spec that reaches past these is the
  thing to fix, not the grid.

Nothing persisted depends on the grid: the URL's `cols` is the card's
own layout shape and decodes to nothing when it cannot be read.

| type | the cell's value | drawn as |
|---|---|---|
| `text` | a string | as is |
| `count` | an integer | grouped digits |
| `number` | a float | a few decimals, right-aligned |
| `bytes` | an integer | a base-10 size, exact figure on hover |
| `timestamp` | an ISO stamp about *now* (when something last ran) | "7 days ago", exact stamp on hover; sorts on the instant |
| `datetime` | an ISO stamp that is the record's (when a message was sent) | a date chip in the clock's zone and format; sorts on the instant |
| `quantity` | `{value, unit, note, detail}` | one figure by its unit (`count` grouped, `seconds` as "25 min"), or `note` in its place — a word, muted — when there is none; the reasoning on hover |
| `timeseries` | `{value, unit, samples, detail, window_secs}` | the value and its change over the window, over a sparkline scaled to its own range; each value names its own window, so minutes of bytes and days of items share a table |
| `identity` | `{id, label, icon, detail, entity, group, step}` | icon + label, id on hover; the icon is a *token* (`slack`, `step:ingest`) the viewer maps to an asset. An id that is a person's handle as a URI (`mailto:…`), or an `entity` naming a node (`datalib:node/<uuid>`: a document, a row in one, a place, or a group or a step, which `group` or `step` then names by its config id), draws as a chip instead, see below |
| `status` | `{key, label, at, last_success_at, detail}` | a glyph for the key (a spinner while running), when it got there, the reason on hover |
| `identities` | `[identity, …]` | each drawn as `identity` draws one, side by side: their labels cut in the middle so each gets an even share of the cell (a short one leaves its room to the long ones), and those that would fall below a few characters folded into a "+N" whose tooltip names them (`chipFit.ts`). One plain identity alone reads as `identity` does |
| `chips` | `[{kind, text, title}]` | a row of chips |
| `actions` | `[{id, label, enabled, hint, disabled_reason, danger, on}]` | buttons, or a switch when `on` is set; the card supplies the handler for each id, and an id with no handler draws nothing |
| `membership` | `{applies, proposed, title}`: `applies` is `true`, `false` or `null` | whether the row is in the set the column names, as one three-position switch — knob left for out, centred for not known, right for in — filled when not `proposed`, only outlined when `proposed` (an agent's answer no person has reviewed); `title` on hover. A press on a third of it hands the host (`TableGrid`'s `membership`) the row, the field and that answer; a press where the knob already is does nothing, unless the answer is only proposed, which it confirms. Without a host handler it only shows. Sorts in, proposed in, not known, proposed out, out |

Beside its type a column can say how it is laid out: `width`, the
pixels it starts at where its type's usual width is wrong for what it
holds (the problems grid's one-chip Severity, its Detail); and
`hide_when_uniform`, which has `GridCard` hide it while every row it
holds has the same value in it and show it again when they differ — the
problems grid's Source, which a source's own problems would repeat on
every line. It compares the value the column's search names (the id),
not its label.

The producer resolves, the viewer presents: an `identity` arrives with
its label already looked up, because only the producer can, and the
viewer decides what the icon token looks like. An action is an *id*,
never a URL — a URL arriving as data would be a capability.

One layer is joined in the viewer, deliberately: what a chip names. An
identity cell that is a chip — a person's Author cell, a group's Source
cell — arrives with what the producer knows, and the viewer asks a
resolver what it names now ([`chips.md`](chips.md) §"Resolving" says
why; §"In a grid" how, and what a chip does on click).

`GET /api/manage/rows` and the `unified_grid_and_search_index` applet's
`/search` are the two producers. The applet reads a Source cell's name
from `config.toml` as it answers, which is what keeps renaming a source
free of a re-index. The cell styles live in `cards/tableGrid.css` rather
than a component's `<style>`: a `.ce.vue`'s styles attach to the component
for the card adapter to drop into a shadow root, so every card that draws
typed cells passes the file as a style source.
