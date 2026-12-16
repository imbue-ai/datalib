// The app as a browser, as a value: tabs, each a history of steps, and a
// step is the card the view shows beside the card the list column shows.
// A card opened from the list keeps the list. Every open is a new step,
// but a pick from the list or the tree after another pick from the same
// one, which replaces it, so arrowing down a list leaves one step. The decisions are pure functions here, tested in
// tests/browser.test.ts; BrowserView applies them.

import type { LibraryChild } from "@/api";
import { parseCardSource } from "@/cards/cardCall";
import { cardType } from "@/cards/cardId";
import { docOf, paneSource, treeNameOf } from "@/cards/library";
import { routeOfLink, type NameRoute } from "@/router/names";

/// A card in a tab: what it runs, the state it keeps, and what it last
/// called itself, so a tab not shown has a name.
export type Card = { id: string; source: string; state: string; title: string | null };

/// One step of a tab's history. `pickedBy` is the list or the tree the
/// step was picked from, by its card's id: picking again from it
/// replaces the step.
export type Step = { view: Card | null; list: Card | null; pickedBy: string | null };

export type Tab = {
  id: string;
  steps: Step[];
  at: number;
  /// A card shown beside the view, opened with ⌥.
  beside: Card | null;
  listShown: boolean;
};

export type Browser = {
  tabs: Tab[];
  active: string;
  /// The Library tree down the sidebar.
  tree: Card;
  sidebarShown: boolean;
  sidebarWidth: number;
  listWidth: number;
};

/// Where an open lands: this tab, a new tab behind or in front, or
/// beside the view.
export type How = "here" | "tab" | "front" | "beside";

/// Which part of a tab a card that asks for an open is in.
export type From = "list" | "view" | "beside" | "tree" | "elsewhere";

/// How many steps a tab keeps; Back goes no further.
export const MAX_STEPS = 50;

export const SIDEBAR_WIDTH = 280;
export const LIST_WIDTH = 380;

/// The cards that go in the list column: a list of things, each of which
/// opens beside it — a place's contents, a search, a log and its lines.
const LIST_CARDS = new Set(["nodeView", "searchView", "logView"]);

export function isListSource(source: string): boolean {
  return LIST_CARDS.has(cardType(source));
}

export function makeCard(id: string, source: string, state = ""): Card {
  return { id, source, state, title: null };
}

/// A tab whose one step shows `card` where it goes.
export function makeTab(id: string, card: Card): Tab {
  return { id, steps: [stepOf(card, null, null, null)], at: 0, beside: null, listShown: true };
}

/// A step showing `card` where it goes. A list opens with `lead` in the
/// view, the document a place is, when it is one.
function stepOf(card: Card, list: Card | null, pickedBy: string | null, lead: Card | null): Step {
  return isListSource(card.source)
    ? { view: lead, list: card, pickedBy }
    : { view: card, list, pickedBy };
}

export function makeBrowser(tab: Tab, tree: Card): Browser {
  return {
    tabs: [tab],
    active: tab.id,
    tree,
    sidebarShown: true,
    sidebarWidth: SIDEBAR_WIDTH,
    listWidth: LIST_WIDTH,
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

/// Which part of `tab` the card `cardId` is in.
export function partOf(tab: Tab, cardId: string): From {
  const s = step(tab);
  if (s.list?.id === cardId) return "list";
  if (s.view?.id === cardId) return "view";
  if (tab.beside?.id === cardId) return "beside";
  return "elsewhere";
}

/// The list or the tree an open from `from` is a pick from, by its card's
/// id; null for an open that is no pick. A place or a search opened from
/// the list is a step into it, not a pick.
function pickerOf(b: Browser, now: Step, from: From, card: Card): string | null {
  if (from === "tree") return b.tree.id;
  if (from === "list" && !isListSource(card.source)) return now.list?.id ?? null;
  return null;
}

/// The tab whose current step or pane beside shows `cardId`.
export function tabOf(b: Browser, cardId: string): Tab | undefined {
  return b.tabs.find((t) => partOf(t, cardId) !== "elsewhere");
}

function pushed(tab: Tab, next: Step): Tab {
  const steps = [...tab.steps.slice(0, tab.at + 1), next].slice(-MAX_STEPS);
  return { ...tab, steps, at: steps.length - 1 };
}

/// `card` opened from the `from` part of `tabId`, as `how` asks; `lead`
/// is what a list opens with in the view.
export function open(
  b: Browser,
  tabId: string,
  from: From,
  card: Card,
  how: How,
  freshTabId: () => string,
  lead: Card | null = null,
): Browser {
  const tab = b.tabs.find((t) => t.id === tabId) ?? activeTab(b);
  if (how === "tab" || how === "front") {
    const fresh = { ...makeTab(freshTabId(), card), steps: [stepOf(card, null, null, lead)] };
    const i = b.tabs.indexOf(tab);
    const tabs = [...b.tabs.slice(0, i + 1), fresh, ...b.tabs.slice(i + 1)];
    return { ...b, tabs, active: how === "front" ? fresh.id : b.active };
  }
  if (how === "beside" || from === "beside") {
    return withTab(b, tab.id, (t) => ({ ...t, beside: card }));
  }
  const now = step(tab);
  const picker = pickerOf(b, now, from, card);
  const next = stepOf(card, now.list, picker, lead);
  return withTab(b, tab.id, (t) => {
    if (picker === null || now.pickedBy !== picker) return { ...pushed(t, next), listShown: true };
    const steps = [...t.steps.slice(0, t.at), next];
    return { ...t, steps, at: steps.length - 1, listShown: true };
  });
}

/// Every step whose view is the card `viewId` with `list` beside it: the
/// place the view's card lives, found once it was opened; null for none.
export function setList(b: Browser, viewId: string, list: Card | null): Browser {
  return {
    ...b,
    tabs: b.tabs.map((t) => ({
      ...t,
      steps: t.steps.map((s) => (s.view?.id === viewId ? { ...s, list } : s)),
    })),
  };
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

export function closeBeside(b: Browser, tabId: string): Browser {
  return withTab(b, tabId, (t) => ({ ...t, beside: null }));
}

export function setListShown(b: Browser, tabId: string, shown: boolean): Browser {
  return withTab(b, tabId, (t) => ({ ...t, listShown: shown }));
}

/// Every card of `b` called `cardId`, changed by `f`. A list kept across
/// steps is one card in each of them.
export function updateCard(b: Browser, cardId: string, f: (c: Card) => Card): Browser {
  const on = (c: Card | null) => (c && c.id === cardId ? f(c) : c);
  return {
    ...b,
    tree: b.tree.id === cardId ? f(b.tree) : b.tree,
    tabs: b.tabs.map((t) => ({
      ...t,
      beside: on(t.beside),
      steps: t.steps.map((s) => ({ ...s, view: on(s.view), list: on(s.list) })),
    })),
  };
}

/// Every card `b` holds, in any step of any tab, by id.
export function cardsOf(b: Browser): Map<string, Card> {
  const out = new Map<string, Card>([[b.tree.id, b.tree]]);
  for (const t of b.tabs) {
    if (t.beside) out.set(t.beside.id, t.beside);
    for (const s of t.steps) {
      if (s.view) out.set(s.view.id, s.view);
      if (s.list) out.set(s.list.id, s.list);
    }
  }
  return out;
}

/// The card a tab is named for: its view's, else its list's.
export function shownCard(tab: Tab): Card {
  const s = step(tab);
  return (s.view ?? s.list) as Card;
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

function isStep(v: unknown): v is Step {
  const s = v as Step;
  return (
    !!s &&
    (s.view === null || isCard(s.view)) &&
    (s.list === null || isCard(s.list)) &&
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
    (t.beside === null || isCard(t.beside)) &&
    typeof t.listShown === "boolean"
  );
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
  const tabs = b.tabs.filter(isTab);
  const dropped = b.tabs.length - tabs.length;
  if (tabs.length === 0) return { browser: null, dropped };
  const width = (w: unknown, d: number) => (typeof w === "number" && w > 0 ? w : d);
  const browser = {
    tabs,
    active: tabs.some((t) => t.id === b.active) ? b.active : tabs[0].id,
    tree: isCard(b.tree) ? b.tree : tree,
    sidebarShown: b.sidebarShown !== false,
    sidebarWidth: width(b.sidebarWidth, SIDEBAR_WIDTH),
    listWidth: width(b.listWidth, LIST_WIDTH),
  };
  return { browser, dropped };
}

// ---- where a card lives ----

/// A node of the Library on the way down to what a tab shows, with the
/// group or step of the config it is, and the node as the tree read it,
/// which its chip is drawn from.
export type Crumb = {
  name: string;
  label: string;
  group?: string;
  step?: string;
  child?: LibraryChild;
};

/// The document a heading's crumb opens, at it; nothing for a crumb that
/// is a document itself, which shows what is under it.
function headingOf(c: Crumb): ReturnType<typeof docOf> {
  const at = docOf(c.name, c.child?.doc);
  return at.section === undefined ? {} : at;
}

/// What the pane shows for a crumb.
export function crumbPane(c: Crumb): string | null {
  return paneSource({
    node: c.name,
    name: c.label,
    ...(c.group !== undefined ? { group: c.group } : {}),
    ...(c.step !== undefined ? { step: c.step } : {}),
    ...headingOf(c),
  });
}

/// The list column's card for the place the tree says a card lives in:
/// what picking the place in the tree shows, when that is a list.
export function listOfPlace(place: Crumb | null): string | null {
  const source = place ? crumbPane(place) : null;
  return source && isListSource(source) ? source : null;
}

/// What a step's list becomes once the tree says where its view lives:
/// `place`, the list of that place or null for none, unless the list it
/// has already shows that place, when it stays (undefined).
export function listOnceFound(list: Card | null, place: string | null): string | null | undefined {
  if (list && place && treeNameOf(list.source) === treeNameOf(place)) return undefined;
  return place;
}

/// The breadcrumbs over what a tab shows: the nodes down to it, the last
/// marked `here`; and after them its title when the tree does not list
/// the card itself (a document, a search).
export function trailOf(
  crumbs: readonly Crumb[],
  shown: { source: string; title: string } | null,
): (Crumb & { here: boolean })[] {
  const out = crumbs.map((c) => ({ ...c, here: false }));
  const last = out.at(-1);
  if (shown && (!last || last.name !== treeNameOf(shown.source))) {
    out.push({ name: "", label: shown.title, here: true });
  } else if (last) {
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
