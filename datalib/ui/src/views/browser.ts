// The app as a browser, as a value: tabs, each a history of steps, and a
// step is a row of panes, each showing one card. A pane may feed another:
// what is opened from it goes there. Which pane feeds which is kept, never
// read off where they stand. The decisions are pure functions here, tested
// in tests/browser.test.ts; BrowserView applies them.

import type { LibraryChild } from "@/api";
import { parseCardSource } from "@/cards/cardCall";
import { cardType } from "@/cards/cardId";
import { paneSource } from "@/cards/library";
import { routeOfLink, type NameRoute } from "@/router/names";

/// A card in a tab: what it runs, the state it keeps, and what it last
/// called itself, so a tab not shown has a name.
export type Card = { id: string; source: string; state: string; title: string | null };

/// A place on screen for a card, which keeps its id and its size as the
/// cards in it come and go.
export type Pane = {
  id: string;
  card: Card;
  /// The pane what is opened here goes to; null for this one.
  feeds: string | null;
  /// Whether the card is what the pane that feeds this one sent, rather
  /// than something followed to from it since.
  sent: boolean;
  /// Its share of the row's width.
  grow: number;
};

/// One step of a tab's history: the panes, left to right, never none.
/// `pickedBy` is the pane or the tree the step was picked from: picking
/// again from it replaces the step, so arrowing down a list leaves one.
export type Step = { panes: Pane[]; pickedBy: string | null };

export type Tab = {
  id: string;
  steps: Step[];
  at: number;
  /// The pane in use: whose chain the sidebar replaces, and which names
  /// the tab. One that is gone stands for the last.
  focus: string;
};

export type Browser = {
  tabs: Tab[];
  active: string;
  /// The Library tree down the sidebar.
  tree: Card;
  sidebarShown: boolean;
  sidebarWidth: number;
};

/// Where an open lands: where it would on a plain click, a new tab behind
/// or in front, or a pane of its own beside the one it was asked from.
/// `self` is the pane that asked, whatever it feeds.
export type How = "here" | "tab" | "front" | "beside" | "self";

/// What asks for an open: a pane, the tree, or the chrome around them.
export type From = { pane: string } | "tree" | "elsewhere";

/// How many steps a tab keeps; Back goes no further.
export const MAX_STEPS = 50;

export const SIDEBAR_WIDTH = 280;

/// How much wider than the list that feeds it a pane opened beside is.
const FED_GROW = 1.8;

/// The cards that are a collection: what is opened beside one is fed by
/// it, so the next pick goes there too. Beside any other card it stands
/// on its own.
const COLLECTIONS = new Set([
  "nodeView",
  "searchView",
  "logView",
  "tableView",
  "contactsView",
  "annotationsView",
  "sourcesView",
  "placesView",
]);

export function isCollection(source: string): boolean {
  return COLLECTIONS.has(cardType(source));
}

export function makeCard(id: string, source: string, state = ""): Card {
  return { id, source, state, title: null };
}

export function makePane(id: string, card: Card, grow = 1): Pane {
  return { id, card, feeds: null, sent: false, grow };
}

/// A tab whose one step shows `card` alone. The pane takes the card's id,
/// which is as unique.
export function makeTab(id: string, card: Card): Tab {
  const pane = makePane(card.id, card);
  return { id, steps: [{ panes: [pane], pickedBy: null }], at: 0, focus: pane.id };
}

export function makeBrowser(tab: Tab, tree: Card): Browser {
  return {
    tabs: [tab],
    active: tab.id,
    tree,
    sidebarShown: true,
    sidebarWidth: SIDEBAR_WIDTH,
  };
}

export function step(tab: Tab): Step {
  return tab.steps[tab.at];
}

export function activeTab(b: Browser): Tab {
  return b.tabs.find((t) => t.id === b.active) ?? b.tabs[0];
}

function withTab(b: Browser, id: string, f: (t: Tab) => Tab): Browser {
  return { ...b, tabs: b.tabs.map((t) => (t.id === id ? f(t) : t)) };
}

export function focused(tab: Tab): Pane {
  const { panes } = step(tab);
  return panes.find((p) => p.id === tab.focus) ?? panes[panes.length - 1];
}

/// The pane of `tab` that shows `cardId` now.
export function paneOf(tab: Tab, cardId: string): Pane | undefined {
  return step(tab).panes.find((p) => p.card.id === cardId);
}

/// The tab that shows `cardId` now.
export function tabOf(b: Browser, cardId: string): Tab | undefined {
  return b.tabs.find((t) => paneOf(t, cardId));
}

/// The pane that feeds `id`.
export function feederOf(panes: readonly Pane[], id: string): Pane | undefined {
  return panes.find((p) => p.feeds === id);
}

/// `id`, the pane it feeds, the one that feeds, and so on.
function fedFrom(panes: readonly Pane[], id: string): string[] {
  const out: string[] = [];
  let next: string | null = id;
  while (next !== null && !out.includes(next)) {
    out.push(next);
    next = panes.find((p) => p.id === next)?.feeds ?? null;
  }
  return out;
}

/// The whole chain `id` is in, from the pane nothing feeds.
function chainOf(panes: readonly Pane[], id: string): string[] {
  let top = id;
  for (let up = feederOf(panes, top); up && up.id !== id; up = feederOf(panes, top)) top = up.id;
  return fedFrom(panes, top);
}

/// `card` in the pane `id`, and what that pane fed gone with what it
/// showed before.
function replaced(panes: readonly Pane[], id: string, card: Card, sent: boolean): Pane[] {
  const gone = new Set(fedFrom(panes, id).slice(1));
  return panes
    .filter((p) => !gone.has(p.id))
    .map((p) => (p.id === id ? { ...p, card, feeds: null, sent } : p));
}

function inserted(panes: readonly Pane[], after: string, pane: Pane): Pane[] {
  const i = panes.findIndex((p) => p.id === after);
  return [...panes.slice(0, i + 1), pane, ...panes.slice(i + 1)];
}

function pushed(tab: Tab, next: Step, own = false): Tab {
  const now = step(tab);
  const again = !own && next.pickedBy !== null && next.pickedBy === now.pickedBy;
  const steps = [...tab.steps.slice(0, again ? tab.at : tab.at + 1), next].slice(-MAX_STEPS);
  return { ...tab, steps, at: steps.length - 1 };
}

/// `card` opened from `from` in `tabId`, as `how` asks.
export function open(
  b: Browser,
  tabId: string,
  from: From,
  card: Card,
  how: How,
  freshTabId: () => string,
): Browser {
  const tab = b.tabs.find((t) => t.id === tabId) ?? activeTab(b);
  if (how === "tab" || how === "front") {
    const fresh = makeTab(freshTabId(), card);
    const i = b.tabs.indexOf(tab);
    const tabs = [...b.tabs.slice(0, i + 1), fresh, ...b.tabs.slice(i + 1)];
    return { ...b, tabs, active: how === "front" ? fresh.id : b.active };
  }
  return withTab(b, tab.id, (t) => opened(t, from, card, how));
}

function opened(tab: Tab, from: From, card: Card, how: "here" | "beside" | "self"): Tab {
  const { panes } = step(tab);
  const asker = typeof from === "object" ? panes.find((p) => p.id === from.pane) : undefined;
  if (how === "beside") return openedBeside(tab, asker, card);
  if (!asker) {
    const [top, ...rest] = chainOf(panes, focused(tab).id);
    const left = panes.filter((p) => !rest.includes(p.id));
    const next = {
      panes: replaced(left, top, card, false),
      pickedBy: from === "tree" ? "tree" : null,
    };
    return { ...pushed(tab, next), focus: top };
  }
  const to = how === "here" && asker.feeds !== null ? asker.feeds : asker.id;
  const sent = to !== asker.id;
  return pushed(tab, {
    panes: replaced(panes, to, card, sent),
    pickedBy: sent ? asker.id : null,
  });
}

/// `card`, another view of what the pane `id` shows, in its place. One that
/// is a collection too goes on feeding what the last one fed.
export function switchView(b: Browser, tabId: string, id: string, card: Card): Browser {
  return withTab(b, tabId, (t) => {
    const { panes } = step(t);
    const was = panes.find((p) => p.id === id);
    if (!was) return t;
    const next = isCollection(card.source)
      ? panes.map((p) => (p === was ? { ...p, card } : p))
      : replaced(panes, id, card, was.sent);
    return pushed(t, { panes: next, pickedBy: null });
  });
}

/// A pane of its own for `card`: right after a collection, which feeds it
/// from now on, and one it fed before stands alone; after the whole chain
/// of any other asker; last when the chrome asks, and then in use.
function openedBeside(tab: Tab, asker: Pane | undefined, card: Card): Tab {
  const { panes } = step(tab);
  if (!asker) {
    const pane = makePane(card.id, card);
    return { ...pushed(tab, { panes: [...panes, pane], pickedBy: null }), focus: pane.id };
  }
  if (!isCollection(asker.card.source)) {
    const after = fedFrom(panes, asker.id).at(-1)!;
    const pane = makePane(card.id, card, asker.grow);
    return pushed(tab, { panes: inserted(panes, after, pane), pickedBy: null });
  }
  const pane = { ...makePane(card.id, card, asker.grow * FED_GROW), sent: true };
  const fed = inserted(panes, asker.id, pane).map((p) =>
    p.id === asker.id ? { ...p, feeds: pane.id } : p,
  );
  // The next pick replaces this step, as a pick after a pick does.
  return pushed(tab, { panes: fed, pickedBy: asker.id }, true);
}

/// Without the pane `id`. What fed it and what it fed stay, on their own.
/// The last pane is the tab's to close.
export function closePane(b: Browser, tabId: string, id: string): Browser {
  return withTab(b, tabId, (t) => {
    const { panes } = step(t);
    if (panes.length < 2) return t;
    const left = panes
      .filter((p) => p.id !== id)
      .map((p) => (p.feeds === id ? { ...p, feeds: null } : p));
    return pushed(t, { panes: left, pickedBy: null });
  });
}

/// The pane `id` alone in the tab.
export function expandPane(b: Browser, tabId: string, id: string): Browser {
  return withTab(b, tabId, (t) => {
    const pane = step(t).panes.find((p) => p.id === id);
    if (!pane) return t;
    const alone = { ...pane, feeds: null, sent: false, grow: 1 };
    return { ...pushed(t, { panes: [alone], pickedBy: null }), focus: id };
  });
}

/// Whether the pane `id` feeds the one after it, turned the other way. No
/// step of its own: it moves nothing on screen.
export function toggleFeed(b: Browser, tabId: string, id: string): Browser {
  return withPanes(b, tabId, (panes) => {
    const next = panes[panes.findIndex((p) => p.id === id) + 1];
    return panes.map((p) =>
      p.id === id && next ? { ...p, feeds: p.feeds === next.id ? null : next.id } : p,
    );
  });
}

/// The share each of two panes side by side has of the row.
export function resizePanes(b: Browser, tabId: string, grow: ReadonlyMap<string, number>): Browser {
  return withPanes(b, tabId, (panes) =>
    panes.map((p) => ({ ...p, grow: grow.get(p.id) ?? p.grow })),
  );
}

function withPanes(b: Browser, tabId: string, f: (panes: Pane[]) => Pane[]): Browser {
  return withTab(b, tabId, (t) => ({
    ...t,
    steps: t.steps.map((s, i) => (i === t.at ? { ...s, panes: f(s.panes) } : s)),
  }));
}

export function focusPane(b: Browser, tabId: string, id: string): Browser {
  return withTab(b, tabId, (t) => (t.focus === id ? t : { ...t, focus: id }));
}

export function go(b: Browser, tabId: string, delta: -1 | 1): Browser {
  return withTab(b, tabId, (t) => ({
    ...t,
    at: Math.max(0, Math.min(t.steps.length - 1, t.at + delta)),
  }));
}

export function select(b: Browser, tabId: string): Browser {
  return b.tabs.some((t) => t.id === tabId) ? { ...b, active: tabId } : b;
}

/// Without `tabId`. The tab after it is shown, else the one before; the
/// last tab closed leaves `fresh` in its place.
export function closeTab(b: Browser, tabId: string, fresh: () => Tab): Browser {
  const i = b.tabs.findIndex((t) => t.id === tabId);
  if (i < 0) return b;
  const tabs = b.tabs.filter((t) => t.id !== tabId);
  if (tabs.length === 0) {
    const only = fresh();
    return { ...b, tabs: [only], active: only.id };
  }
  const active = b.active === tabId ? tabs[Math.min(i, tabs.length - 1)].id : b.active;
  return { ...b, tabs, active };
}

/// `tab` back where it was, at `index`, and shown.
export function reopenTab(b: Browser, tab: Tab, index: number): Browser {
  const i = Math.max(0, Math.min(index, b.tabs.length));
  return { ...b, tabs: [...b.tabs.slice(0, i), tab, ...b.tabs.slice(i)], active: tab.id };
}

/// Every card of `b` called `cardId`, changed by `f`. A card kept across
/// steps is one card in each of them.
export function updateCard(b: Browser, cardId: string, f: (c: Card) => Card): Browser {
  return {
    ...b,
    tree: b.tree.id === cardId ? f(b.tree) : b.tree,
    tabs: b.tabs.map((t) => ({
      ...t,
      steps: t.steps.map((s) => ({
        ...s,
        panes: s.panes.map((p) => (p.card.id === cardId ? { ...p, card: f(p.card) } : p)),
      })),
    })),
  };
}

/// Every card `b` holds, in any step of any tab, by id.
export function cardsOf(b: Browser): Map<string, Card> {
  const out = new Map<string, Card>([[b.tree.id, b.tree]]);
  for (const t of b.tabs)
    for (const s of t.steps) for (const p of s.panes) out.set(p.card.id, p.card);
  return out;
}

/// The card a tab is named for: what the chain in use comes to, so a list
/// names its tab only while nothing is open from it.
export function shownCard(tab: Tab): Card {
  const { panes } = step(tab);
  const last = fedFrom(panes, focused(tab).id).at(-1);
  return (panes.find((p) => p.id === last) ?? focused(tab)).card;
}

function isCard(v: unknown): v is Card {
  const c = v as Card;
  return (
    !!c &&
    typeof c.id === "string" &&
    typeof c.source === "string" &&
    typeof c.state === "string" &&
    (c.title === null || typeof c.title === "string")
  );
}

function isPane(v: unknown): v is Pane {
  const p = v as Pane;
  return (
    !!p &&
    typeof p.id === "string" &&
    isCard(p.card) &&
    (p.feeds === null || typeof p.feeds === "string") &&
    typeof p.sent === "boolean" &&
    typeof p.grow === "number" &&
    p.grow > 0
  );
}

function isStep(v: unknown): v is Step {
  const s = v as Step;
  return (
    !!s &&
    Array.isArray(s.panes) &&
    s.panes.length > 0 &&
    s.panes.every(isPane) &&
    (s.pickedBy === null || typeof s.pickedBy === "string")
  );
}

function isTab(v: unknown): v is Tab {
  const t = v as Tab;
  return (
    !!t &&
    typeof t.id === "string" &&
    Array.isArray(t.steps) &&
    t.steps.length > 0 &&
    t.steps.every(isStep) &&
    Number.isInteger(t.at) &&
    t.at >= 0 &&
    t.at < t.steps.length &&
    typeof t.focus === "string"
  );
}

/// A tab kept before tabs had panes, its list column feeding its view and
/// the card beside them on its own; anything else as it is.
function withPanesOf(v: unknown): unknown {
  const t = v as { steps?: unknown; beside?: unknown; listShown?: unknown };
  if (!t || !Array.isArray(t.steps) || !("listShown" in t)) return v;
  const beside = isCard(t.beside) ? [makePane(t.beside.id, t.beside)] : [];
  const steps = t.steps.flatMap((s: { view?: unknown; list?: unknown }) => {
    const view = isCard(s?.view) ? makePane(s.view.id, s.view, FED_GROW) : null;
    const list = isCard(s?.list) && (t.listShown || !view) ? makePane(s.list.id, s.list) : null;
    if (list && view) {
      const fed = [
        { ...list, feeds: view.id },
        { ...view, sent: true },
      ];
      return [{ panes: [...fed, ...beside], pickedBy: null }];
    }
    const only = view ?? list;
    return only ? [{ panes: [{ ...only, grow: 1 }, ...beside], pickedBy: null }] : [];
  });
  const { beside: _b, listShown: _l, ...rest } = t;
  const focus = steps.at(-1)?.panes[0].id ?? "";
  return { ...rest, steps, focus };
}

/// What a kept browser reads back as: its tabs in this shape, and how many
/// of them were not and were dropped, which the person is told. `browser`
/// is null when none was in this shape: a retired layout, or nothing.
export type Kept = { browser: Browser | null; dropped: number };

/// The tree is one card per window, so a kept one in another shape is
/// replaced by `tree` rather than costing the tabs.
export function parseBrowser(v: unknown, tree: Card): Kept {
  const b = v as Browser;
  if (!b || !Array.isArray(b.tabs)) return { browser: null, dropped: 0 };
  const tabs = (b.tabs as unknown[]).map(withPanesOf).filter(isTab);
  const dropped = b.tabs.length - tabs.length;
  if (tabs.length === 0) return { browser: null, dropped };
  const browser = {
    tabs,
    active: tabs.some((t) => t.id === b.active) ? b.active : tabs[0].id,
    tree: isCard(b.tree) ? b.tree : tree,
    sidebarShown: b.sidebarShown !== false,
    sidebarWidth:
      typeof b.sidebarWidth === "number" && b.sidebarWidth > 0 ? b.sidebarWidth : SIDEBAR_WIDTH,
  };
  return { browser, dropped };
}

// ---- where a card lives ----

/// A node of the Library on the way down to what a pane shows, with the
/// group or step of the config it is, and the node as the tree read it,
/// which its chip is drawn from.
export type Crumb = {
  name: string;
  label: string;
  group?: string;
  step?: string;
  child?: LibraryChild;
};

/// What the pane shows for a crumb.
export function crumbPane(c: Crumb): string | null {
  return paneSource({
    node: c.name,
    name: c.label,
    ...(c.group !== undefined ? { group: c.group } : {}),
    ...(c.step !== undefined ? { step: c.step } : {}),
    source: c.child?.source,
    hasChildren: c.child?.has_children,
    kind: c.child?.kind,
    doc: c.child?.doc,
  });
}

/// The breadcrumbs over what a pane shows: the nodes down to it, the last
/// marked `here`; and after them its title when the tree does not list
/// the card itself (a document, a search).
export function trailOf(
  crumbs: readonly Crumb[],
  shown: { name: string | null; title: string },
): (Crumb & { here: boolean })[] {
  const out = crumbs.map((c) => ({ ...c, here: false }));
  const last = out.at(-1);
  if (!last || last.name !== shown.name) {
    out.push({ name: "", label: shown.title, here: true });
  } else {
    last.here = true;
  }
  return out;
}

/// What an address typed over the view asks for: what a `datalib:` link
/// opens, or card source; or why it is neither.
export function readAddress(
  typed: string,
  library: string | null,
): NameRoute | { source: string } | { refused: string } | null {
  const text = typed.trim();
  if (!text) return null;
  if (text.startsWith("datalib:")) {
    return routeOfLink(text, library);
  }
  try {
    parseCardSource(text);
  } catch (e) {
    return { refused: (e as Error).message };
  }
  return { source: text };
}
