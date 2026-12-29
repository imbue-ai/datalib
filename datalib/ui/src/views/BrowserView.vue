<script setup lang="ts">
// The app as a browser (views/browser.ts holds the rules). Tabs run along
// the top, each a history of steps that Back and Forward walk. The sidebar
// down the left holds the Library tree, where
// Bookmarks keeps what ☆ adds (views/bookmarks.ts). A tab is
// a row of panes, each a card under a header of its own (PaneHeader.vue);
// the mark between two says whether the left one feeds the right one. What
// is open is kept in the library (`/api/ui/state/browser`), so it survives
// a restart.
import {
  computed,
  onBeforeUnmount,
  onMounted,
  reactive,
  ref,
  shallowRef,
  watch,
  watchEffect,
} from "vue";
import { useRoute, useRouter } from "vue-router";
import ShadowCard from "@/components/ShadowCard.vue";
import CardIcon from "@/components/CardIcon.vue";
import PaneHeader from "@/views/PaneHeader.vue";
import { whereIs } from "@/views/whereIs";
import { onNodeChipsMoved, titleOfNode } from "@/cards/nodeChip";
import { fetchUiState, putUiState } from "@/api";
import { createBus } from "@/cards/bus";
import { parseCardSource } from "@/cards/cardCall";
import { chainHref } from "@/cards/chainHref";
import { newCardId } from "@/cards/cardId";
import { setCardHelp } from "@/cards/help";
import { librarySource } from "@/cards/cardSources";
import { hasWords } from "@/cards/library";
import { DASHBOARD, queryNow, viewIdOf, viewsOf } from "@/cards/nodeViews";
import ChipMenu from "@/cards/ChipMenu.ce.vue";
import { adoptStyles } from "@/cards/documentStyles";
import "@/cards/chip.css";
import { noteClick, takeHow } from "@/cards/openHow";
import { asksToUndo, undoLast } from "@/undo";
import { cardMeta } from "@/cards/catalog";
import { loadViewOrder, VIEW_LOOKS } from "@/cards/viewOrder";
import { loadSeriesNodes } from "@/cards/seriesNodes";
import { displayTitle } from "@/cards/title";
import { TOPIC_LIBRARY_REVEAL, type CardCtx, type HostCommands } from "@/cards/types";
import { decodeColumns } from "@/router/columns";
import { registerSurface } from "@/surface";
import { pushToast } from "@/toasts";
import { hasIndex } from "@/indexApplet";
import { isMainWindow } from "@/views/mainWindow";
import {
  activeTab,
  cardsOf,
  closePane,
  closeTab,
  expandPane,
  focused,
  focusPane,
  go,
  isCollection,
  makeBrowser,
  makeCard,
  makeTab,
  open,
  paneOf,
  parseBrowser,
  reopenTab,
  resizePanes,
  select,
  shownCard,
  step,
  switchView,
  tabOf,
  toggleFeed,
  updateCard,
  type Browser,
  type Card,
  type From,
  type How,
  type Pane,
  type Tab,
} from "@/views/browser";

// The panes' headers draw chips and their menu outside every card.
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
const panes = computed(() => step(tab.value).panes);
const inUse = computed(() => focused(tab.value).id);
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
  // Not waited for: until it answers, no node has a Time series view.
  loadSeriesNodes().catch((e: unknown) => {
    console.warn("could not read which nodes have time series", e);
  });
  const [read] = await Promise.all([
    readKept(),
    loadViewOrder().catch((e: unknown) => {
      console.warn("could not read the order of the views", e);
      pushToast("Could not read the order you keep views in; using the usual one.");
    }),
  ]);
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
// By card id (`HostCommands.keepSelection`).
const selections = new Map<string, ReadonlySet<string>>();
watch(cards, (live) => {
  for (const id of [...ctxCache.keys()]) if (!live.has(id)) ctxCache.delete(id);
  for (const id of [...selections.keys()]) if (!live.has(id)) selections.delete(id);
});

function ctxFor(card: Card): CardCtx {
  let ctx = ctxCache.get(card.id);
  if (ctx) return ctx;
  const cardId = card.id;
  const host: HostCommands = {
    open: (source) => openFrom(cardId, source),
    feeds: () => {
      const at = tabOf(b.value, cardId);
      return at !== undefined && paneOf(at, cardId)?.feeds != null;
    },
    keepSelection: (ids) => void selections.set(cardId, ids),
    selectionKept: () => selections.get(cardId) ?? null,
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

/// What the node a card is about is called, and which of its views the
/// card is when it has several, by the card's source: for the cards that
/// are a view of a node the tree lists.
type NodeTitle = { name: string; label: string; view: string | null };
const nodeTitles = reactive(new Map<string, NodeTitle>());
const namesMoved = ref(0);
onBeforeUnmount(onNodeChipsMoved(() => namesMoved.value++));
const nodeAsked = new Set<string>();
watch(
  [cards, hasIndex],
  ([live, asks]) => {
    if (!asks) return;
    for (const { source } of live.values()) {
      if (nodeAsked.has(source)) continue;
      nodeAsked.add(source);
      whereIs(source).then(
        ({ name, crumbs, viewed }) => {
          const last = crumbs.at(-1);
          if (!name || last?.name !== name) return;
          const view = viewed && viewsOf(viewed).length > 1 ? viewIdOf(source) : null;
          nodeTitles.set(source, { name, label: last.label, view: view && VIEW_LOOKS[view].label });
        },
        // The card titles the tab itself until the next card asks again.
        () => nodeAsked.delete(source),
      );
    }
  },
  { immediate: true },
);

/// Any other card names itself, and one not drawn yet (opened behind) has only
/// its kind's name.
function titleOf(card: Card): string {
  const node = nodeTitles.get(card.source);
  // A node searched for words is titled by its card, which says what for.
  if (node && !hasWords(queryNow(card.source, card.state) ?? null)) {
    void namesMoved.value;
    const called = titleOfNode(node.name, node.label);
    return node.view ? `${called} · ${node.view}` : called;
  }
  return card.title || cardMeta(card.source)?.title || displayTitle(card.source, null);
}

/// A card asking for `source`, from wherever it is.
function openFrom(cardId: string, source: string) {
  const how = takeHow();
  if (cardId === b.value.tree.id) return openIn(tab.value.id, "tree", source, how);
  const at = tabOf(b.value, cardId);
  const pane = at && paneOf(at, cardId);
  openIn(at?.id ?? tab.value.id, pane ? { pane: pane.id } : "elsewhere", source, how);
}

function openIn(tabId: string, from: From, source: string, how: How, state = "") {
  set(open(b.value, tabId, from, makeCard(newCardId(), source, state), how, newCardId));
}

/// What a pane's header asks for goes in that pane, whatever it feeds.
function openFromHeader(pane: Pane, source: string) {
  const how = takeHow();
  openIn(tab.value.id, { pane: pane.id }, source, how === "here" ? "self" : how);
}

/// Another view of what `pane` shows goes in its place, or where the click
/// asked, on its own there.
function viewFromHeader(pane: Pane, source: string, state: string) {
  const how = takeHow();
  if (how !== "here") return openIn(tab.value.id, "elsewhere", source, how, state);
  const card = makeCard(newCardId(), source, state);
  const selected = selections.get(pane.card.id);
  if (selected) selections.set(card.id, selected);
  set(switchView(b.value, tab.value.id, pane.id, card));
}

function closeCard(cardId: string) {
  const at = tabOf(b.value, cardId);
  const pane = at && paneOf(at, cardId);
  if (!at || !pane) return;
  if (step(at).panes.length > 1) set(closePane(b.value, at.id, pane.id));
  else closeTabNow(at.id);
}

// ---- the panes ----

const headers = new Map<string, InstanceType<typeof PaneHeader>>();
function keepHeader(id: string, header: unknown) {
  if (header) headers.set(id, header as InstanceType<typeof PaneHeader>);
  else headers.delete(id);
}

function usePane(id: string) {
  if (inUse.value !== id) set(focusPane(b.value, tab.value.id, id));
}

/// A click in a document's frame never reaches the window; the frame
/// taking the keyboard does.
function onBlur() {
  const id = document.activeElement?.closest<HTMLElement>("[data-pane-id]")?.dataset.paneId;
  if (id) usePane(id);
}

type Link = "fed" | "can" | "no";
/// Between the pane `i` and the next: whether it feeds it, could, or has
/// nothing to feed it with.
function linkAfter(i: number): Link {
  const [left, right] = [panes.value[i], panes.value[i + 1]];
  if (left.feeds === right.id) return "fed";
  return isCollection(left.card.source) ? "can" : "no";
}

const LINK_TITLES: Record<Link, string> = {
  fed: "What you pick on the left opens on the right. Click to unlink.",
  can: "Click to open on the right what you pick on the left.",
  no: "",
};

const MIN_PANE = 220;

/// Drag the edge after the pane `i`: it and the next trade width, and the
/// others keep theirs.
function startPaneResize(i: number, ev: PointerEvent) {
  const [left, right] = [panes.value[i], panes.value[i + 1]];
  const width = (id: string) =>
    document.querySelector(`[data-pane-id="${CSS.escape(id)}"]`)!.getBoundingClientRect().width;
  const was = width(left.id);
  const both = was + width(right.id);
  const grow = left.grow + right.grow;
  const tabId = tab.value.id;
  onDrag(ev, (dx) => {
    const px = Math.max(MIN_PANE, Math.min(both - MIN_PANE, was + dx));
    const share = (grow * px) / both;
    set(
      resizePanes(
        b.value,
        tabId,
        new Map([
          [left.id, share],
          [right.id, grow - share],
        ]),
      ),
    );
  });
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

// ---- the sidebar ----

function toggleSidebar() {
  set({ ...b.value, sidebarShown: !b.value.sidebarShown });
}

function locate(name: string) {
  if (!hasIndex.value) {
    pushToast("There is no Library tree to show that in: this library is not indexed.", "info");
    return;
  }
  if (!b.value.sidebarShown) set({ ...b.value, sidebarShown: true });
  bus.publish(TOPIC_LIBRARY_REVEAL, { name });
}

function startSidebarResize(ev: PointerEvent) {
  const was = b.value.sidebarWidth;
  onDrag(ev, (dx) => {
    const width = Math.max(160, Math.min(window.innerWidth * 0.6, was + dx));
    set({ ...b.value, sidebarWidth: Math.round(width) });
  });
}

/// Calls `moved` with how far the pointer has gone, until it lets go.
function onDrag(ev: PointerEvent, moved: (dx: number) => void) {
  const el = ev.currentTarget as HTMLElement;
  el.setPointerCapture(ev.pointerId);
  const from = ev.clientX;
  const move = (e: PointerEvent) => moved(e.clientX - from);
  const up = () => {
    el.removeEventListener("pointermove", move);
    el.removeEventListener("pointerup", up);
    el.removeEventListener("pointercancel", up);
  };
  el.addEventListener("pointermove", move);
  el.addEventListener("pointerup", up);
  el.addEventListener("pointercancel", up);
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
  if (key === "l") return act(() => headers.get(inUse.value)?.editAddress());
  if (key === "b" && hasIndex.value) return act(toggleSidebar);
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
  window.addEventListener("blur", onBlur);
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
  window.removeEventListener("blur", onBlur);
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
</script>

<template>
  <div v-if="ready" class="br" :data-testid="'browser'">
    <nav class="br-tabs" role="tablist" aria-label="Tabs">
      <button
        v-if="hasIndex"
        class="br-icon"
        :aria-pressed="b.sidebarShown"
        title="Show or hide the sidebar (⌘B)"
        data-testid="sidebar-toggle"
        @click="toggleSidebar"
      >
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 4h18v16H3zM9 4v16" /></svg>
      </button>
      <span class="br-history">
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
      </span>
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
      <!-- The Library tree is the index's to answer: no index, no sidebar. -->
      <aside
        v-if="hasIndex"
        v-show="b.sidebarShown"
        class="br-sidebar"
        :style="{ width: `${b.sidebarWidth}px` }"
      >
        <div class="br-tree">
          <ShadowCard :source="b.tree.source" :ctx="ctxFor(b.tree)" />
        </div>
      </aside>
      <div
        v-if="hasIndex"
        v-show="b.sidebarShown"
        class="br-resize"
        role="separator"
        aria-label="Resize the sidebar"
        @pointerdown.prevent="startSidebarResize($event)"
      />

      <main class="br-panes">
        <template v-for="(p, i) in panes" :key="p.id">
          <section
            class="br-pane"
            :class="{ 'is-in-use': panes.length > 1 && p.id === inUse }"
            :style="{ flexGrow: p.grow }"
            :aria-label="titleOf(p.card)"
            :data-pane-id="p.id"
            data-testid="pane"
            @pointerdown.capture="usePane(p.id)"
            @focusin="usePane(p.id)"
          >
            <PaneHeader
              :ref="(el) => keepHeader(p.id, el)"
              :source="p.card.source"
              :state="p.card.state"
              :title="titleOf(p.card)"
              :ctx="ctxFor(p.card)"
              :alone="panes.length === 1"
              :in-use="p.id === inUse"
              :brief="p.sent && panes.some((o) => o.feeds === p.id)"
              @open="openFromHeader(p, $event)"
              @view="(source, state) => viewFromHeader(p, source, state)"
              @expand="set(expandPane(b, tab.id, p.id))"
              @locate="locate"
            />
            <div class="br-card">
              <ShadowCard :key="p.card.id" :source="p.card.source" :ctx="ctxFor(p.card)" />
            </div>
          </section>
          <div v-if="i < panes.length - 1" class="br-between" :data-link="linkAfter(i)">
            <div
              class="br-resize"
              role="separator"
              aria-label="Resize the panes"
              @pointerdown.prevent="startPaneResize(i, $event)"
            />
            <button
              v-if="linkAfter(i) !== 'no'"
              class="br-link"
              :aria-pressed="linkAfter(i) === 'fed'"
              :title="LINK_TITLES[linkAfter(i)]"
              aria-label="What is picked on the left opens on the right"
              @click="set(toggleFeed(b, tab.id, p.id))"
            >
              <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 12h15M13 6l6 6-6 6" /></svg>
            </button>
          </div>
        </template>
      </main>
    </div>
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
  background: var(--datalib-bg);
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
.br-history {
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  margin-right: 4px;
}
.br-panes {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  overflow-x: auto;
}
.br-pane {
  flex: 1 1 0;
  min-width: 220px;
  display: flex;
  flex-direction: column;
  box-shadow: inset 0 2px 0 transparent;
}
.br-pane.is-in-use {
  box-shadow: inset 0 2px 0 var(--datalib-accent);
}
/* Each card fills the box it is drawn in. */
.br-card {
  position: relative;
  flex: 1 1 auto;
  min-height: 0;
}
.br-tree > :deep(.shadow-card-host),
.br-card > :deep(.shadow-card-host) {
  position: absolute;
  inset: 0;
}
.br-between {
  position: relative;
  flex: 0 0 auto;
  display: flex;
  z-index: 2;
}
.br-between .br-resize {
  border-left-color: var(--datalib-border);
}
/* On the edge, level with the headers it joins. */
.br-link {
  position: absolute;
  z-index: 2;
  top: 7px;
  left: 50%;
  transform: translateX(-50%);
  width: 20px;
  height: 20px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  border: 1px solid var(--datalib-border);
  border-radius: 50%;
  background: var(--datalib-bg);
  color: var(--datalib-faint);
  cursor: pointer;
}
.br-link[aria-pressed="true"] {
  border-color: var(--datalib-accent);
  color: var(--datalib-accent);
}
.br-link[aria-pressed="false"] {
  border-style: dashed;
  opacity: 0.6;
}
.br-link:hover {
  opacity: 1;
  background: var(--datalib-hover);
}
.br-link svg {
  width: 12px;
  height: 12px;
  fill: none;
  stroke: currentColor;
  stroke-width: 2.2;
}
</style>
