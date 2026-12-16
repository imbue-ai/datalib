<script setup lang="ts">
// The app as a browser (views/browser.ts holds the rules). Tabs run along
// the top, each a history of steps that Back and Forward walk. The sidebar
// down the left holds a few fixed entries above the Library tree, where
// Home's Favorites folder keeps what ☆ in the bar adds (views/favorites.ts). In a tab, the
// list column (a place's contents, or a search) sits beside the view (the
// card picked in the list or followed to), and a pane beside the view
// holds a card opened with ⌥. Over the view, the breadcrumbs say where it
// lives in the Library; a click beside them types an address. What is
// open is kept in the library (`/api/ui/state/browser`), so it survives a
// restart.
import {
  computed,
  nextTick,
  onBeforeUnmount,
  onMounted,
  ref,
  shallowRef,
  watch,
  watchEffect,
} from "vue";
import { useRoute, useRouter } from "vue-router";
import ShadowCard from "@/components/ShadowCard.vue";
import CardIcon from "@/components/CardIcon.vue";
import CardControls from "@/components/CardControls.vue";
import {
  fetchLibraryChildren,
  fetchLibraryNode,
  fetchLibraryPath,
  fetchUiState,
  healthSnapshot,
  makeHomeFolder,
  makeHomeLink,
  putUiState,
  removeHomeEntry,
} from "@/api";
import { createBus } from "@/cards/bus";
import { parseCardSource } from "@/cards/cardCall";
import { chainHref } from "@/cards/chainHref";
import { newCardId } from "@/cards/cardId";
import { setCardHelp } from "@/cards/help";
import { contactsSource, librarySource } from "@/cards/cardSources";
import { HOME, knowTreeName, leadOf, treeNameOf, withinOf } from "@/cards/library";
import { entries } from "@/cards/entities";
import { onNodeChipsMoved, titleOfNode, treeChipCell } from "@/cards/nodeChip";
import { treeChip, treeNode, type TreeChip } from "@/cards/library";
import ChipMenu from "@/cards/ChipMenu.ce.vue";
import {
  chipElAt,
  chipMenuOf,
  chipOf,
  runChipAction,
  type Chip,
  type ChipEntryId,
} from "@/cards/chipActions";
import type { MenuItem } from "@/grid/menu";
import { adoptStyles } from "@/cards/documentStyles";
import "@/cards/chip.css";
import { changed, subscribeLive } from "@/live";
import { writeNode } from "@/uri";
import { favoriteLink, favoritesFolder, FAVORITES_FOLDER } from "@/views/favorites";
import { noteClick, takeHow } from "@/cards/openHow";
import { asksToUndo, undoLast } from "@/undo";
import { cardMeta } from "@/cards/catalog";
import { displayTitle } from "@/cards/title";
import { TOPIC_LIBRARY_REVEAL, type CardCtx, type HostCommands } from "@/cards/types";
import { cardOfName } from "@/router/cardOfName";
import { decodeColumns } from "@/router/columns";
import { registerSurface, SEARCH_CARD, SOURCES_CARD } from "@/surface";
import { pushToast } from "@/toasts";
import { isMainWindow } from "@/views/mainWindow";
import {
  activeTab,
  cardsOf,
  closeBeside,
  closeTab,
  go,
  isListSource,
  makeBrowser,
  makeCard,
  makeTab,
  open,
  listOfPlace,
  listOnceFound,
  parseBrowser,
  readAddress,
  partOf,
  reopenTab,
  select,
  setList,
  setListShown,
  shownCard,
  step,
  tabOf,
  updateCard,
  trailOf,
  type Browser,
  crumbPane,
  type Crumb,
  type Card,
  type From,
  type How,
  type Tab,
} from "@/views/browser";

// The crumbs draw chips and their menu outside every card.
adoptStyles(ChipMenu);

const route = useRoute();
const router = useRouter();
const bus = createBus();

const STATE_NAME = "browser";
// A browser with this set neither reads nor writes the library's copy.
// The e2e suite sets it, so specs running side by side against one
// library do not trade tabs.
const UNSAVED_KEY = "datalib-layout-unsaved";
// Where a window that does not keep the library's copy keeps its own, so
// a reload finds its tabs: this window's session storage.
const SESSION_KEY = "datalib-browser";
// How long the browser sits unchanged before it is written: a resize drag
// or a burst of card state is one write, not dozens.
const SAVE_DELAY_MS = 400;
const DASHBOARD = "dashboardView()";

/// The sidebar's fixed entries, above the tree.
const ENTRIES: { source: string; name: string }[] = [
  { source: DASHBOARD, name: "Dashboard" },
  { source: SEARCH_CARD, name: "Search" },
  { source: SOURCES_CARD, name: "Manage" },
  { source: contactsSource(), name: "Contacts" },
];

function freshTab(source = DASHBOARD): Tab {
  return makeTab(newCardId(), makeCard(newCardId(), source));
}

const b = shallowRef<Browser>(makeBrowser(freshTab(), makeCard(newCardId(), librarySource())));
const ready = ref(false);
// Whether this window reads and writes the library's copy; the others
// keep theirs in their session storage.
let keeps = false;

function set(next: Browser) {
  b.value = next;
}

const tab = computed(() => activeTab(b.value));
const now = computed(() => step(tab.value));
const cards = computed(() => cardsOf(b.value));

// ---- keeping it ----

let saveTimer: ReturnType<typeof setTimeout> | null = null;
let saveFailed = false;

async function save(keepalive = false) {
  saveTimer = null;
  if (!ready.value) return;
  // Another window, or a spec beside others on one library, would trade
  // tabs with the main window through the library; it keeps its own in the
  // page's session storage instead, so a reload still finds them.
  if (!keeps) {
    try {
      sessionStorage.setItem(SESSION_KEY, JSON.stringify(b.value));
      saveFailed = false;
    } catch (e) {
      console.warn("could not keep the tabs", e);
      if (!saveFailed) pushToast("This window cannot keep its tabs; a reload closes them.");
      saveFailed = true;
    }
    return;
  }
  try {
    await putUiState(STATE_NAME, b.value, { keepalive });
    saveFailed = false;
  } catch (e) {
    console.warn("could not keep the tabs", e);
    // Once per run of failures, not once per change.
    if (!saveFailed) pushToast("Could not save the open tabs to the library.");
    saveFailed = true;
  }
}
watch(b, () => {
  if (!ready.value) return;
  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => void save(), SAVE_DELAY_MS);
});
function flush() {
  if (!saveTimer) return;
  clearTimeout(saveTimer);
  void save(true);
}

function storedItem(storage: () => Storage, key: string): string | null {
  try {
    return storage().getItem(key);
  } catch {
    return null;
  }
}

async function readKept(): Promise<unknown> {
  if (!keeps) {
    const text = storedItem(() => sessionStorage, SESSION_KEY);
    try {
      return text === null ? null : (JSON.parse(text) as unknown);
    } catch {
      // Not JSON: `start` says the tabs could not be read.
      return text;
    }
  }
  try {
    return await fetchUiState(STATE_NAME);
  } catch (e) {
    console.warn("could not read the kept tabs", e);
    pushToast("Could not read the open tabs from the library; starting afresh.");
    return null;
  }
}

/// The cards a URL names (a link a person followed, `hrefFor`) in a tab
/// of their own, in front: the first where it goes, the next beside it,
/// as the columns of an older link stood side by side. The address then
/// goes back to "/", since the browser, not the URL, is what is kept.
function openRoute() {
  const specs = decodeColumns(route.path);
  if (specs.length === 0) return;
  specs.forEach((s, i) =>
    openIn(tab.value.id, "elsewhere", s.code, i === 0 ? "front" : "beside", s.state),
  );
  void router.replace("/");
}
watch(
  () => route.path,
  () => {
    if (ready.value) openRoute();
  },
);

let unmounted = false;
async function start() {
  keeps = (await isMainWindow()) && storedItem(() => localStorage, UNSAVED_KEY) !== "1";
  const read = await readKept();
  if (unmounted) return;
  const kept = parseBrowser(read, b.value.tree);
  if (kept.browser) set(kept.browser);
  if (kept.dropped > 0) {
    pushToast(
      `${kept.dropped} of the open tabs could not be read and ${kept.dropped === 1 ? "was" : "were"} closed.`,
    );
  } else if (read !== null && !kept.browser) {
    pushToast("The open tabs could not be read; starting afresh.");
  }
  ready.value = true;
  openRoute();
  // Only now: a search asked for while the app loaded goes in front of the
  // kept tabs and the URL's cards, not under them.
  registerSurface({ showCard, locate });
}
void start();

// ---- the cards ----

const ctxCache = new Map<string, CardCtx>();
watch(cards, (live) => {
  for (const id of [...ctxCache.keys()]) if (!live.has(id)) ctxCache.delete(id);
});

function ctxFor(card: Card): CardCtx {
  let ctx = ctxCache.get(card.id);
  if (ctx) return ctx;
  const cardId = card.id;
  const host: HostCommands = {
    open: (source) => openFrom(cardId, source),
    hrefFor: (source) => chainHref([source]),
    setSource: (source) => set(updateCard(b.value, cardId, (c) => ({ ...c, source, state: "" }))),
    close: () => closeCard(cardId),
    setState: (state) => {
      if (cards.value.get(cardId)?.state !== state) {
        set(updateCard(b.value, cardId, (c) => ({ ...c, state })));
      }
    },
  };
  ctx = {
    cardId,
    get cardType() {
      return cardTypeOf(cards.value.get(cardId)?.source ?? "");
    },
    get initialState() {
      return cards.value.get(cardId)?.state ?? "";
    },
    // A card resets its title to null each time it runs, then names
    // itself; keeping the last real name means a tab not shown has one.
    setTitle: (title) => {
      if (title !== null && cards.value.get(cardId)?.title !== title) {
        set(updateCard(b.value, cardId, (c) => ({ ...c, title })));
      }
    },
    setHelp: (html) => setCardHelp(cardId, html),
    bus,
    host,
  };
  ctxCache.set(cardId, ctx);
  return ctx;
}

function cardTypeOf(source: string): string {
  try {
    return parseCardSource(source).name;
  } catch {
    return "";
  }
}

/// A card not drawn yet (one opened behind) has only its kind's name.
function titleOf(card: Card): string {
  return card.title || cardMeta(card.source)?.title || displayTitle(card.source, null);
}

/// A card asking for `source`, from wherever it is.
function openFrom(cardId: string, source: string) {
  const how = takeHow();
  const inTree = cardId === b.value.tree.id;
  const at = inTree ? tab.value : (tabOf(b.value, cardId) ?? tab.value);
  openIn(at.id, inTree ? "tree" : partOf(at, cardId), source, how);
}

function openIn(tabId: string, from: From, source: string, how: How, state = "") {
  const card = makeCard(newCardId(), source, state);
  const lead = leadOf(source);
  set(open(b.value, tabId, from, card, how, newCardId, lead ? makeCard(newCardId(), lead) : null));
  if (how === "beside" || from === "beside" || from === "list" || isListSource(source)) return;
  void findPlace(card);
}

function closeCard(cardId: string) {
  const at = tabOf(b.value, cardId);
  if (!at) return;
  if (partOf(at, cardId) === "beside") set(closeBeside(b.value, at.id));
  else closeTabNow(at.id);
}

// ---- where a card lives ----

type Where = { crumbs: Crumb[]; place: Crumb | null };

const crumbOf = new Map<string, Promise<Crumb>>();
function crumbNamed(name: string): Promise<Crumb> {
  let crumb = crumbOf.get(name);
  if (!crumb) {
    crumb = fetchLibraryNode(name).then(
      (n) => ({
        name,
        label: n.label,
        ...(n.group ? { group: n.group } : {}),
        ...(n.step ? { step: n.step } : {}),
        child: n,
      }),
      () => ({ name, label: name }),
    );
    crumbOf.set(name, crumb);
  }
  return crumb;
}

/// Where the tree says `name` lives: the nodes from the top down to it,
/// and the place that holds it, whose contents the list column shows.
async function whereIs(name: string): Promise<Where | null> {
  let at;
  try {
    at = await fetchLibraryPath(name);
  } catch {
    return null;
  }
  const crumbs = await Promise.all(at.path.map(crumbNamed));
  // A thing the tree does not list (a document) is at the last node of
  // its path; one it lists is that last node, held by the one before.
  const place = (at.open === undefined ? crumbs.at(-2) : crumbs.at(-1)) ?? null;
  return { crumbs, place };
}

/// Puts the place `view` lives in beside it, once the tree says where.
async function findPlace(view: Card) {
  await knowTreeName(view.source);
  const name = treeNameOf(view.source);
  if (!name) return;
  const where = await whereIs(name);
  if (!where) return;
  const shown = b.value.tabs.flatMap((t) => t.steps).find((s) => s.view?.id === view.id);
  const list = listOnceFound(shown?.list ?? null, listOfPlace(where.place));
  if (list === undefined) return;
  set(setList(b.value, view.id, list ? makeCard(newCardId(), list) : null));
}

const crumbs = ref<Crumb[]>([]);
let crumbsFor = 0;
watch(
  () => (now.value.view ?? now.value.list)?.source ?? null,
  async (source) => {
    const run = ++crumbsFor;
    if (source) await knowTreeName(source);
    // A search held to a place is under it, as a document is.
    const name = source ? (treeNameOf(source) ?? withinOf(source)) : null;
    const where = name ? await whereIs(name) : null;
    if (run === crumbsFor) crumbs.value = where?.crumbs ?? [];
  },
  { immediate: true },
);

/// The crumbs, and last the view itself when the tree does not list it;
/// a node's crumb called what it is called now, a conversation by its
/// people.
const nodesMoved = ref(0);
onBeforeUnmount(onNodeChipsMoved(() => nodesMoved.value++));
const trail = computed(() => {
  void nodesMoved.value;
  const shown = now.value.view ?? now.value.list;
  const named = crumbs.value.map((c) => ({ ...c, label: titleOfNode(c.name, c.label) }));
  return trailOf(named, shown ? { source: shown.source, title: titleOf(shown) } : null);
});

function openCrumb(c: Crumb) {
  const source = crumbPane(c);
  if (source) openIn(tab.value.id, "elsewhere", source, takeHow());
  else locate(c.name);
}

/// A crumb the tree draws as a chip is that chip (`treeChipCell`): a
/// double-click opens it here, a right-click its menu. One the tree draws
/// as words (an area, an applet, a folder of Home) stays a button.
function crumbChip(c: Crumb): TreeChip | null {
  return c.child ? treeChip(treeNode(c.child)) : null;
}

const drawnCrumb = new WeakMap<Element, string>();
function drawCrumb(el: Element | null, chip: TreeChip) {
  if (!el) return;
  const key = `${nodesMoved.value}:${JSON.stringify(chip)}`;
  if (drawnCrumb.get(el) === key) return;
  drawnCrumb.set(el, key);
  el.replaceChildren(treeChipCell(chip) ?? chip.kind);
}

const crumbHost = {
  openCard: (source: string) => openIn(tab.value.id, "elsewhere", source, takeHow()),
};
const crumbMenu = ref<{ chip: Chip; entries: MenuItem[]; x: number; y: number } | null>(null);
function openCrumbMenu(ev: MouseEvent) {
  const el = chipElAt(ev.target as Element);
  const chip = el ? chipOf(el) : null;
  if (!chip) return;
  crumbMenu.value = { chip, entries: chipMenuOf(chip), x: ev.clientX, y: ev.clientY };
}
async function pickCrumbMenu(id: string) {
  const menu = crumbMenu.value;
  crumbMenu.value = null;
  if (menu) await runChipAction(id as ChipEntryId, menu.chip, crumbHost);
}

// ---- the address ----

const addressing = ref(false);
const address = ref("");
const addressEl = ref<HTMLInputElement | null>(null);

function editAddress() {
  const shown = now.value.view ?? now.value.list;
  address.value = shown ? (treeNameOf(shown.source) ?? shown.source) : "";
  addressing.value = true;
  void nextTick(() => {
    addressEl.value?.focus();
    addressEl.value?.select();
  });
}

async function goTo(text: string) {
  addressing.value = false;
  const asked = readAddress(text, healthSnapshot()?.library_id ?? null);
  if (!asked) return;
  if ("refused" in asked) {
    pushToast(asked.refused);
    return;
  }
  const source = "source" in asked ? asked.source : await cardOfName(asked.open);
  if (source) openIn(tab.value.id, "elsewhere", source, "here");
}

// ---- tabs ----

const closed: { tab: Tab; index: number }[] = [];

function closeTabNow(tabId: string) {
  const index = b.value.tabs.findIndex((t) => t.id === tabId);
  if (index < 0) return;
  closed.push({ tab: b.value.tabs[index], index });
  if (closed.length > 20) closed.shift();
  set(closeTab(b.value, tabId, () => freshTab()));
}

function reopenClosed() {
  const last = closed.pop();
  if (last) set(reopenTab(b.value, last.tab, last.index));
}

function newTab() {
  const fresh = freshTab("galleryView()");
  const i = b.value.tabs.indexOf(tab.value);
  const tabs = [...b.value.tabs.slice(0, i + 1), fresh, ...b.value.tabs.slice(i + 1)];
  set({ ...b.value, tabs, active: fresh.id });
}

function onTabAux(ev: MouseEvent, tabId: string) {
  if (ev.button === 1) closeTabNow(tabId);
}

// ---- the sidebar and the columns ----

function toggleSidebar() {
  set({ ...b.value, sidebarShown: !b.value.sidebarShown });
}

function toggleList() {
  set(setListShown(b.value, tab.value.id, !tab.value.listShown));
}

function openEntry(source: string) {
  openIn(tab.value.id, "elsewhere", source, takeHow());
}

function locate(name: string) {
  if (!b.value.sidebarShown) set({ ...b.value, sidebarShown: true });
  bus.publish(TOPIC_LIBRARY_REVEAL, { name });
}

/// Drag the edge after the sidebar or the list column to resize it.
function startResize(which: "sidebarWidth" | "listWidth", ev: PointerEvent) {
  const el = ev.currentTarget as HTMLElement;
  el.setPointerCapture(ev.pointerId);
  const from = ev.clientX;
  const was = b.value[which];
  const move = (e: PointerEvent) => {
    const width = Math.max(160, Math.min(window.innerWidth * 0.6, was + e.clientX - from));
    set({ ...b.value, [which]: Math.round(width) });
  };
  const up = () => {
    el.removeEventListener("pointermove", move);
    el.removeEventListener("pointerup", up);
  };
  el.addEventListener("pointermove", move);
  el.addEventListener("pointerup", up);
}

// ---- keys, and how a click asks to open ----

function onKey(e: KeyboardEvent) {
  if (e.key === "Enter") noteClick(e);
  if (asksToUndo(e) && undoLast()) return e.preventDefault();
  if (!(e.metaKey || e.ctrlKey) || e.altKey) return;
  const key = e.key.toLowerCase();
  const act = (f: () => void) => {
    e.preventDefault();
    f();
  };
  if (key === "t" && e.shiftKey) return act(reopenClosed);
  if (e.shiftKey) return;
  if (key === "t") return act(newTab);
  if (key === "w") return act(() => closeTabNow(tab.value.id));
  if (key === "[") return act(() => set(go(b.value, tab.value.id, -1)));
  if (key === "]") return act(() => set(go(b.value, tab.value.id, 1)));
  if (key === "l") return act(editAddress);
  if (key === "b") return act(toggleSidebar);
  const n = Number(key);
  if (n >= 1 && n <= 9) {
    const to = n === 9 ? b.value.tabs.at(-1) : b.value.tabs[n - 1];
    if (to) act(() => set(select(b.value, to.id)));
  }
}

function onClick(e: MouseEvent) {
  noteClick(e);
}

onMounted(() => {
  window.addEventListener("keydown", onKey, true);
  window.addEventListener("click", onClick, true);
  window.addEventListener("auxclick", onClick, true);
  window.addEventListener("dblclick", onClick, true);
  window.addEventListener("pagehide", flush);
});
function showCard(source: string) {
  const shown = b.value.tabs.find((t) => shownCard(t).source === source);
  if (!shown) return openIn(tab.value.id, "elsewhere", source, "front");
  if (shown.id === tab.value.id) return openIn(shown.id, "elsewhere", source, "here");
  set(select(b.value, shown.id));
}

onBeforeUnmount(() => {
  unmounted = true;
  window.removeEventListener("keydown", onKey, true);
  window.removeEventListener("click", onClick, true);
  window.removeEventListener("auxclick", onClick, true);
  window.removeEventListener("dblclick", onClick, true);
  window.removeEventListener("pagehide", flush);
  registerSurface(null);
  flush();
});

// The window's title names the tab shown, as a web browser's does.
watchEffect(() => {
  document.title = `${titleOf(shownCard(tab.value))} · Datalib`;
});

const canBack = computed(() => tab.value.at > 0);
const canForward = computed(() => tab.value.at < tab.value.steps.length - 1);
// ---- favorites: links in Home's Favorites folder ----

/// The `datalib:` name of what the tab shows, which ☆ links to; null for
/// a card with no place in the Library (a search, the logs).
const entriesAnswered = ref(0);
onBeforeUnmount(entries.subscribe(() => entriesAnswered.value++));
const shownName = computed(() => {
  void entriesAnswered.value;
  const shown = now.value.view ?? now.value.list;
  return shown ? treeNameOf(shown.source) : null;
});
/// The link in Favorites to a name, which ★ removes, as last read.
const favoriteRead = ref<{ name: string; link: string | null } | null>(null);
/// What was read for what is shown now; null until that read lands, so ☆
/// never acts on the link of what was shown before.
const favorite = computed(() =>
  favoriteRead.value && favoriteRead.value.name === shownName.value ? favoriteRead.value : null,
);
let reads = 0;

async function readFavorite() {
  const run = ++reads;
  const name = shownName.value;
  if (!name) return;
  const folder = favoritesFolder(await fetchLibraryChildren(HOME));
  const link = folder ? favoriteLink(await fetchLibraryChildren(writeNode(folder)), name) : null;
  if (run === reads) favoriteRead.value = { name, link };
}
watch(shownName, () => void readFavorite(), { immediate: true });
const stopLive = subscribeLive({
  root: (e) => {
    if (changed(e, "curated")) void readFavorite();
  },
  resync: () => void readFavorite(),
});
onBeforeUnmount(stopLive);

async function toggleFavorite() {
  const known = favorite.value;
  const shown = now.value.view ?? now.value.list;
  if (!known || !shown) return;
  const name = known.name;
  try {
    if (known.link) {
      await removeHomeEntry(known.link);
    } else {
      const folder =
        favoritesFolder(await fetchLibraryChildren(HOME)) ??
        (await makeHomeFolder(null, FAVORITES_FOLDER));
      await makeHomeLink(folder, name, titleOf(shown));
    }
  } catch (e) {
    pushToast(`Could not change your favorites: ${(e as Error).message}`);
  }
  await readFavorite();
}
</script>

<template>
  <div v-if="ready" class="br" :data-testid="'browser'">
    <nav class="br-tabs" role="tablist" aria-label="Tabs">
      <button
        class="br-icon"
        :aria-pressed="b.sidebarShown"
        title="Show or hide the sidebar (⌘B)"
        data-testid="sidebar-toggle"
        @click="toggleSidebar"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 4h18v16H3zM9 4v16" /></svg>
      </button>
      <div
        v-for="t in b.tabs"
        :key="t.id"
        class="br-tab"
        :class="{ 'is-on': t.id === b.active }"
        role="tab"
        :aria-selected="t.id === b.active"
        :data-tab-id="t.id"
        @click="set(select(b, t.id))"
        @auxclick="onTabAux($event, t.id)"
      >
        <CardIcon :source="shownCard(t).source" />
        <span class="br-tab-title">{{ titleOf(shownCard(t)) }}</span>
        <button
          class="br-tab-close"
          title="Close tab (⌘W)"
          aria-label="Close tab"
          @click.stop="closeTabNow(t.id)"
        >
          ×
        </button>
      </div>
      <button class="br-icon br-new" title="New tab (⌘T)" aria-label="New tab" @click="newTab">
        +
      </button>
    </nav>

    <div class="br-body">
      <aside v-show="b.sidebarShown" class="br-sidebar" :style="{ width: `${b.sidebarWidth}px` }">
        <ul class="br-entries">
          <li v-for="f in ENTRIES" :key="f.source">
            <button class="br-entry" @click="openEntry(f.source)">
              <CardIcon :source="f.source" />
              <span>{{ f.name }}</span>
            </button>
          </li>
        </ul>
        <div class="br-tree">
          <ShadowCard :source="b.tree.source" :ctx="ctxFor(b.tree)" />
        </div>
      </aside>
      <div
        v-show="b.sidebarShown"
        class="br-resize"
        role="separator"
        aria-label="Resize the sidebar"
        @pointerdown.prevent="startResize('sidebarWidth', $event)"
      />

      <div class="br-page">
        <header class="br-bar">
          <button
            class="br-icon"
            :disabled="!canBack"
            title="Back (⌘[)"
            aria-label="Back"
            @click="set(go(b, tab.id, -1))"
          >
            ‹
          </button>
          <button
            class="br-icon"
            :disabled="!canForward"
            title="Forward (⌘])"
            aria-label="Forward"
            @click="set(go(b, tab.id, 1))"
          >
            ›
          </button>
          <button
            v-if="now.list"
            class="br-icon"
            :aria-pressed="tab.listShown"
            title="Show or hide the list"
            @click="toggleList"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M3 4h18v16H3zM10 4v16M5 8h3M5 12h3M5 16h3" />
            </svg>
          </button>
          <form v-if="addressing" class="br-address" @submit.prevent="goTo(address)">
            <input
              ref="addressEl"
              v-model="address"
              aria-label="Address"
              data-testid="address"
              spellcheck="false"
              @keydown.esc.prevent="addressing = false"
              @blur="addressing = false"
            />
          </form>
          <ol
            v-else
            class="br-crumbs"
            aria-label="Where this is"
            data-testid="crumbs"
            title="Click beside the path to type an address (⌘L)"
            @click.self="editAddress"
          >
            <li v-for="(c, i) in trail" :key="i" class="br-crumb">
              <span
                v-if="crumbChip(c)"
                :ref="(el) => drawCrumb(el as Element | null, crumbChip(c)!)"
                class="br-crumb-chip"
                :class="{ 'is-here': c.here }"
                @click.prevent.stop
                @dblclick.prevent.stop="openCrumb(c)"
                @contextmenu.prevent.stop="openCrumbMenu"
              />
              <button v-else-if="!c.here && c.name" @click="openCrumb(c)">{{ c.label }}</button>
              <span v-else class="is-here">{{ c.label }}</span>
            </li>
          </ol>
          <button
            v-if="shownName"
            class="br-icon"
            :disabled="!favorite"
            :title="favorite?.link ? 'Remove from Home › Favorites' : 'Add to Home › Favorites'"
            :aria-label="favorite?.link ? 'Remove from favorites' : 'Add to favorites'"
            @click="toggleFavorite"
          >
            {{ favorite?.link ? "★" : "☆" }}
          </button>
          <CardControls
            v-if="now.view ?? now.list"
            :source="(now.view ?? now.list)!.source"
            :ctx="ctxFor((now.view ?? now.list)!)"
          />
        </header>
        <div class="br-page-row">
          <template v-if="tab.listShown && now.list">
            <section
              class="br-list"
              aria-label="List"
              :style="{ width: now.view ? `${b.listWidth}px` : undefined }"
              :class="{ 'is-alone': !now.view }"
            >
              <ShadowCard :key="now.list.id" :source="now.list.source" :ctx="ctxFor(now.list)" />
            </section>
            <div
              v-if="now.view"
              class="br-resize"
              role="separator"
              aria-label="Resize the list"
              @pointerdown.prevent="startResize('listWidth', $event)"
            />
          </template>

          <main v-if="now.view || tab.beside || !(tab.listShown && now.list)" class="br-main">
            <div class="br-view-row">
              <section v-if="now.view || !tab.beside" class="br-view" aria-label="View">
                <ShadowCard
                  v-if="now.view"
                  :key="now.view.id"
                  :source="now.view.source"
                  :ctx="ctxFor(now.view)"
                />
              </section>
              <section v-if="tab.beside" class="br-beside" aria-label="Beside">
                <header class="br-bar">
                  <span class="br-beside-title">{{ titleOf(tab.beside) }}</span>
                  <CardControls :source="tab.beside.source" :ctx="ctxFor(tab.beside)" closable />
                </header>
                <div class="br-view">
                  <ShadowCard
                    :key="tab.beside.id"
                    :source="tab.beside.source"
                    :ctx="ctxFor(tab.beside)"
                  />
                </div>
              </section>
            </div>
          </main>
        </div>
      </div>
    </div>
    <ChipMenu
      v-if="crumbMenu"
      :entries="crumbMenu.entries"
      :x="crumbMenu.x"
      :y="crumbMenu.y"
      @pick="pickCrumbMenu"
      @close="crumbMenu = null"
    />
  </div>
</template>

<style scoped>
.br {
  flex: 1 1 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--datalib-bg);
  color: var(--datalib-fg);
}
.br-tabs {
  flex: 0 0 auto;
  display: flex;
  align-items: stretch;
  gap: 2px;
  padding: 4px 6px 0;
  overflow-x: auto;
  background: var(--datalib-sidebar);
  border-bottom: 1px solid var(--datalib-border);
}
.br-tab {
  flex: 0 1 200px;
  min-width: 80px;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 6px 4px 10px;
  border: 1px solid transparent;
  border-bottom: none;
  border-radius: var(--datalib-radius) var(--datalib-radius) 0 0;
  cursor: pointer;
  color: var(--datalib-muted);
}
.br-tab:hover {
  background: var(--datalib-hover);
}
.br-tab.is-on {
  background: var(--datalib-bg);
  border-color: var(--datalib-border);
  color: var(--datalib-fg);
  margin-bottom: -1px;
}
.br-tab-title {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}
.br-tab-close {
  flex: 0 0 auto;
  border: none;
  background: none;
  color: var(--datalib-muted);
  cursor: pointer;
  font: inherit;
  padding: 0 4px;
  border-radius: var(--datalib-radius);
  visibility: hidden;
}
.br-tab:hover .br-tab-close,
.br-tab.is-on .br-tab-close {
  visibility: visible;
}
.br-tab-close:hover {
  background: var(--datalib-hover);
  color: var(--datalib-fg);
}
.br-icon {
  flex: 0 0 auto;
  min-width: 26px;
  height: 26px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  border-radius: var(--datalib-radius);
  background: none;
  color: var(--datalib-muted);
  cursor: pointer;
  font: inherit;
  font-size: 16px;
}
.br-icon svg {
  width: 16px;
  height: 16px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.6;
}
.br-icon:hover:not(:disabled) {
  background: var(--datalib-hover);
  color: var(--datalib-fg);
}
.br-icon:disabled {
  opacity: 0.35;
  cursor: default;
}
.br-icon[aria-pressed="true"] {
  color: var(--datalib-accent);
}
.br-body {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
}
.br-sidebar {
  flex: 0 0 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
  background: var(--datalib-sidebar);
}
.br-entries {
  flex: 0 0 auto;
  margin: 0;
  padding: 6px;
  list-style: none;
  border-bottom: 1px solid var(--datalib-border-soft);
}
.br-entry {
  width: 100%;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 6px;
  border: none;
  border-radius: var(--datalib-radius);
  background: none;
  color: var(--datalib-fg);
  cursor: pointer;
  font: inherit;
  text-align: left;
}
.br-entry:hover {
  background: var(--datalib-hover);
}
.br-entry span {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}
.br-tree {
  position: relative;
  flex: 1 1 auto;
  min-height: 0;
}
.br-resize {
  flex: 0 0 5px;
  margin: 0 -2px;
  z-index: 1;
  cursor: col-resize;
  border-left: 1px solid var(--datalib-border-soft);
}
.br-resize:hover {
  border-left-color: var(--datalib-accent);
}
.br-page {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.br-page-row {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
}
.br-list {
  position: relative;
  flex: 0 0 auto;
  min-width: 0;
}
.br-list.is-alone {
  flex: 1 1 auto;
}
.br-main {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.br-bar {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  gap: 4px;
  min-height: 32px;
  padding: 2px 8px;
  border-bottom: 1px solid var(--datalib-border-soft);
}
.br-crumbs {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  align-items: center;
  margin: 0;
  padding: 0 4px;
  list-style: none;
  overflow: hidden;
  white-space: nowrap;
  cursor: text;
  align-self: stretch;
}
/* The places give way before the view's own name does. */
.br-crumb {
  display: flex;
  flex: 0 4 auto;
  align-items: center;
  min-width: 1.5em;
}
.br-crumb:last-child {
  flex-shrink: 1;
  min-width: 3em;
}
.br-crumb + .br-crumb::before {
  content: "›";
  flex: none;
  padding: 0 6px;
  color: var(--datalib-muted);
}
.br-crumb button,
.br-crumb .is-here {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
}
.br-crumb button {
  border: none;
  background: none;
  padding: 2px 4px;
  border-radius: var(--datalib-radius);
  color: var(--datalib-muted);
  cursor: pointer;
  font: inherit;
}
.br-crumb button:hover {
  background: var(--datalib-hover);
  color: var(--datalib-fg);
}
.br-crumb .is-here {
  padding: 2px 4px;
  font-weight: 600;
}
.br-crumb .br-crumb-chip {
  display: inline-flex;
  min-width: 0;
  max-width: 100%;
  padding: 0;
  font-weight: normal;
  cursor: default;
}
.br-address {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
}
.br-address input {
  flex: 1 1 auto;
  font: inherit;
  font-family: var(--datalib-font-mono, ui-monospace, monospace);
  padding: 3px 6px;
  color: var(--datalib-fg);
  background: var(--datalib-surface);
  border: 1px solid var(--datalib-accent);
  border-radius: var(--datalib-radius);
}
.br-view-row {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
}
.br-view {
  position: relative;
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
}
/* Each card fills the box it is drawn in. */
.br-tree > :deep(.shadow-card-host),
.br-list > :deep(.shadow-card-host),
.br-view > :deep(.shadow-card-host) {
  position: absolute;
  inset: 0;
}
.br-beside {
  flex: 1 1 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  border-left: 1px solid var(--datalib-border);
}
.br-beside-title {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  font-weight: 600;
}
</style>
