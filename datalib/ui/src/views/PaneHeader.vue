<script setup lang="ts">
// The bar over a pane: where its card lives in the Library, the ways to
// look at what it shows (ViewTabs.vue), ☆, and the pane's own controls. A click beside
// the path types an address for this pane.
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from "vue";
import CardControls from "@/components/CardControls.vue";
import ChipMenu from "@/cards/ChipMenu.ce.vue";
import { healthSnapshot } from "@/api";
import { treeChip, treeNameOf, treeNode, type TreeChip } from "@/cards/library";
import { about, AnnotationsError, file, NO_APP } from "@/cards/annotations";
import {
  chipElAt,
  chipMenuOf,
  chipOf,
  runChipAction,
  type Chip,
  type ChipEntryId,
} from "@/cards/chipActions";
import { onNodeChipsMoved, titleOfNode, treeChipCell } from "@/cards/nodeChip";
import { holdsPlace, placeQuery, placeTerm } from "@/cards/library";
import { nodeSource } from "@/cards/cardSources";
import { paneNode, type PaneNode } from "@/search/searchCards";
import { parseNode } from "@/uri";
import { kindOf, queryNow, searchOf, searchViews, viewIdOf, viewsOf } from "@/cards/nodeViews";
import { keepViewOrder, type ViewId } from "@/cards/viewOrder";
import ViewTabs from "@/views/ViewTabs.vue";
import { changed, subscribeLive } from "@/live";
import { cardOfName } from "@/router/cardOfName";
import { pushToast } from "@/toasts";
import type { CardCtx } from "@/cards/types";
import type { MenuItem } from "@/grid/menu";
import { crumbPane, readAddress, trailOf, type Crumb } from "@/views/browser";
import { isBookmarked } from "@/views/bookmarks";
import { hasIndex } from "@/indexApplet";
import { forgetNodes, NOWHERE, whereIs, type Where } from "@/views/whereIs";

const props = defineProps<{
  source: string;
  /// What the card keeps of itself, the query typed in it among it.
  state: string;
  title: string;
  ctx: CardCtx;
  /// The only pane of its tab, which is closed with the tab.
  alone: boolean;
  /// The pane the keyboard and the toolbar's search box act on.
  inUse: boolean;
  /// Showing what the list beside it sent, whose path says where this is.
  brief: boolean;
}>();
const emit = defineEmits<{
  /// Show `source` in this pane, or where the click asked.
  open: [source: string];
  /// Show the same thing as `source` does, kept as `state`.
  view: [source: string, state: string];
  expand: [];
  locate: [name: string];
}>();

// ---- where it is ----

/// Where the card of `of` is. While the pane's card is another, the crumbs
/// drawn are still these, so they do not blink, but nothing acts on them.
const found = shallowRef<{ of: string; where: Where }>({ of: "", where: NOWHERE });
const where = computed(() => found.value.where);
const settled = computed(() => found.value.of === props.source);
async function find(source: string) {
  let at = NOWHERE;
  try {
    at = await whereIs(source);
  } catch (e) {
    pushToast(`Could not read where this is in the Library: ${(e as Error).message}`);
  }
  if (source === props.source) found.value = { of: source, where: at };
}
watch(() => props.source, find, { immediate: true });
// A sync, a config change or a change to Bookmarks or the labels can
// rename or move the node, as the tree reads its open levels again on.
function findAgain() {
  forgetNodes();
  void find(props.source);
}
watch(hasIndex, findAgain);
onBeforeUnmount(
  subscribeLive({
    root: (e) => {
      if (e.kind === "index_changed" || e.kind === "config_changed" || changed(e, "curated")) {
        findAgain();
      }
    },
    resync: findAgain,
  }),
);

// ---- what the toolbar's box searches from here ----

const boxNode = computed<PaneNode | null>(() => {
  const node = props.inUse && settled.value ? where.value.name : null;
  if (!node || parseNode(node) === null) return null;
  const own = where.value.crumbs.find((c) => c.name === node);
  const place = { node, name: own?.label ?? props.title };
  return {
    query: placeTerm(place),
    holds: (q) => holdsPlace(q, place),
    within: (q) => nodeSource({ ...place, q }),
  };
});
watch(boxNode, (now, was) => {
  if (now) paneNode.value = now;
  else if (paneNode.value === was) paneNode.value = null;
});
onBeforeUnmount(() => {
  if (paneNode.value === boxNode.value) paneNode.value = null;
});

const nodesMoved = ref(0);
onBeforeUnmount(onNodeChipsMoved(() => nodesMoved.value++));
const trail = computed(() => {
  void nodesMoved.value;
  const named = where.value.crumbs.map((c) => ({ ...c, label: titleOfNode(c.name, c.label) }));
  const all = trailOf(named, { name: where.value.name, title: props.title });
  return props.brief ? all.slice(-1) : all;
});

function openCrumb(c: Crumb) {
  const source = crumbPane(c);
  if (source) emit("open", source);
  else emit("locate", c.name);
}

/// A crumb the tree draws as a chip is that chip. One the tree draws as
/// words (an area, an applet) stays a button.
function crumbChip(c: Crumb): TreeChip | null {
  return c.child ? treeChip(treeNode(c.child)) : null;
}

const drawn = new WeakMap<Element, string>();
function drawCrumb(el: Element | null, chip: TreeChip) {
  if (!el) return;
  const key = `${nodesMoved.value}:${JSON.stringify(chip)}`;
  if (drawn.get(el) === key) return;
  drawn.set(el, key);
  el.replaceChildren(treeChipCell(chip) ?? chip.kind);
}

// ---- its menus ----

type MenuAt = { entries: MenuItem[]; x: number; y: number; pick: (id: string) => void };
const menu = shallowRef<MenuAt | null>(null);

function pickMenu(id: string) {
  const pick = menu.value?.pick;
  menu.value = null;
  pick?.(id);
}

const chipHost = { openCard: (source: string) => emit("open", source) };
function openCrumbMenu(ev: MouseEvent) {
  const el = chipElAt(ev.target as Element);
  const chip: Chip | null = el ? chipOf(el) : null;
  if (!chip) return;
  const pick = (id: string) => void runChipAction(id as ChipEntryId, chip, chipHost);
  menu.value = { entries: chipMenuOf(chip), x: ev.clientX, y: ev.clientY, pick };
}

// ---- the ways to look at it ----

const viewNow = computed(() => viewIdOf(props.source));
const search = computed(() => searchOf(props.source));
const views = computed(() => {
  const q = queryNow(props.source, props.state);
  if (search.value) return searchViews(q ?? "", search.value);
  const viewed = settled.value ? where.value.viewed : null;
  if (!viewed) return [];
  return viewsOf(viewed, q ?? placeQuery({ node: viewed.node, name: viewed.name ?? "" }, null));
});

/// The list and the table are one search, so its sort, its columns and what
/// is picked in it go along from one to the other.
const ONE_SEARCH: readonly (ViewId | null)[] = ["list", "table"];
function pickView(id: ViewId) {
  const view = views.value.find((v) => v.id === id);
  if (!view || id === viewNow.value) return;
  const along = ONE_SEARCH.includes(id) && ONE_SEARCH.includes(viewNow.value);
  emit("view", view.source, along ? props.state : "");
}

async function orderViews(ids: ViewId[]) {
  const viewed = settled.value ? where.value.viewed : null;
  const of = search.value ? "search" : viewed && kindOf(viewed);
  if (!of) return;
  try {
    await keepViewOrder(of, ids);
  } catch (e) {
    pushToast(`Could not keep the order of the views: ${(e as Error).message}`);
  }
}

// ---- the address ----

const addressing = ref(false);
const address = ref("");
const addressEl = ref<HTMLInputElement | null>(null);

function editAddress() {
  address.value = treeNameOf(props.source) ?? props.source;
  addressing.value = true;
  void nextTick(() => {
    addressEl.value?.focus();
    addressEl.value?.select();
  });
}
defineExpose({ editAddress });

async function goTo(text: string) {
  addressing.value = false;
  const read = readAddress(text, healthSnapshot()?.library_id ?? null);
  if (!read) return;
  if ("refused" in read) return void pushToast(read.refused);
  const source = "source" in read ? read.source : await cardOfName(read.open);
  if (source) emit("open", source);
}

// ---- ☆: the node filed under the bookmarks label ----

const name = computed(() => (settled.value ? where.value.name : null));
/// Whether a name is filed under the bookmarks label, as last read.
const bookmarkRead = ref<{ name: string; kept: boolean } | null>(null);
/// Null until the read for what is shown now lands, so ☆ never acts on
/// what was shown before; and on a library that does not run the
/// Annotations app, which keeps the bookmarks.
const bookmark = computed(() =>
  bookmarkRead.value && bookmarkRead.value.name === name.value ? bookmarkRead.value : null,
);
/// The library runs no Annotations app, so there is nowhere to keep one.
const noBookmarks = ref(false);
const starTitle = computed(() => {
  if (noBookmarks.value) return NO_APP;
  return bookmark.value?.kept ? "Remove from Bookmarks" : "Add to Bookmarks";
});
let reads = 0;

async function readBookmark() {
  const run = ++reads;
  const of = name.value;
  if (!of) return;
  let kept: boolean;
  try {
    kept = isBookmarked((await about([of]))[of] ?? []);
  } catch (e) {
    if (!(e instanceof AnnotationsError && e.absent)) throw e;
    noBookmarks.value = true;
    return;
  }
  noBookmarks.value = false;
  if (run === reads) bookmarkRead.value = { name: of, kept };
}
watch(name, () => void readBookmark(), { immediate: true });
onBeforeUnmount(
  subscribeLive({
    root: (e) => {
      if (changed(e, "curated")) void readBookmark();
    },
    resync: () => void readBookmark(),
  }),
);

async function toggleBookmark() {
  const known = bookmark.value;
  if (!known) return;
  try {
    const called = trail.value.at(-1)?.label ?? props.title;
    await file([known.name], { role: "bookmarks" }, known.kept ? null : true, called);
  } catch (e) {
    pushToast(`Could not change your bookmarks: ${(e as Error).message}`);
  }
  await readBookmark();
}
</script>

<template>
  <header class="ph" :class="{ 'is-joined': !alone }">
    <form v-if="addressing" class="ph-address" @submit.prevent="goTo(address)">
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
      class="ph-crumbs"
      aria-label="Where this is"
      data-testid="crumbs"
      title="Click beside the path to type an address (⌘L)"
      @click.self="editAddress"
    >
      <li v-for="(c, i) in trail" :key="i" class="ph-crumb">
        <span
          v-if="crumbChip(c)"
          :ref="(el) => drawCrumb(el as Element | null, crumbChip(c)!)"
          class="ph-crumb-chip"
          :class="{ 'is-here': c.here }"
          @click.prevent.stop="c.here || openCrumb(c)"
          @contextmenu.prevent.stop="openCrumbMenu"
        />
        <button v-else-if="!c.here && c.name" @click="openCrumb(c)">{{ c.label }}</button>
        <span v-else class="is-here" :title="c.label">{{ c.label }}</span>
      </li>
    </ol>
    <ViewTabs
      v-if="views.length > 1"
      :views="views.map((v) => v.id)"
      :now="viewNow"
      @pick="pickView"
      @order="orderViews"
    />
    <button
      v-if="name"
      class="ph-icon"
      :disabled="!bookmark"
      :title="starTitle"
      :aria-label="starTitle"
      @click="toggleBookmark"
    >
      {{ bookmark?.kept ? "★" : "☆" }}
    </button>
    <button
      v-if="!alone"
      class="ph-icon"
      title="Show only this pane"
      aria-label="Show only this pane"
      @click="emit('expand')"
    >
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <path d="M14 4h6v6M20 4l-7 7M10 20H4v-6M4 20l7-7" />
      </svg>
    </button>
    <CardControls :key="ctx.cardId" :source="source" :ctx="ctx" :closable="!alone" />
    <ChipMenu
      v-if="menu"
      :entries="menu.entries"
      :x="menu.x"
      :y="menu.y"
      @pick="pickMenu"
      @close="menu = null"
    />
  </header>
</template>

<style scoped>
.ph {
  flex: 0 0 auto;
  container-type: inline-size;
  display: flex;
  align-items: center;
  gap: 4px;
  height: 34px;
  padding: 0 8px;
  border-bottom: 1px solid var(--datalib-border-soft);
}
/* Clear of the mark on the edge between two panes. */
.ph.is-joined {
  padding: 0 14px;
}
.ph-crumbs {
  flex: 1 1 auto;
  align-self: stretch;
  min-width: 0;
  display: flex;
  align-items: center;
  margin: 0;
  padding: 0;
  list-style: none;
  overflow: hidden;
  white-space: nowrap;
  cursor: text;
}
/* The places give way before the card's own name does. */
.ph-crumb {
  display: flex;
  flex: 0 4 auto;
  align-items: center;
  min-width: 1.5em;
}
.ph-crumb:last-child {
  flex-shrink: 1;
  min-width: 3em;
}
/* A card can be named by a whole message: that ends in "…" and leaves the
   places readable, and room beside the path to click for an address. */
.ph-crumb:last-child:not(:first-child) {
  max-width: 60%;
}
.ph-crumb + .ph-crumb::before {
  content: "›";
  flex: none;
  padding: 0 4px;
  color: var(--datalib-muted);
}
@container (max-width: 460px) {
  .ph-crumb:not(:nth-last-child(-n + 2)) {
    display: none;
  }
  .ph-crumb:nth-last-child(2)::before {
    content: none;
  }
}
@container (max-width: 300px) {
  .ph-crumb:not(:last-child) {
    display: none;
  }
  .ph-crumb:last-child::before {
    content: none;
  }
  .ph-crumb:last-child:not(:first-child) {
    max-width: none;
  }
}
.ph-crumb button,
.ph-crumb .is-here {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  padding: 2px 4px;
}
.ph-crumb button {
  border: none;
  background: none;
  border-radius: var(--datalib-radius);
  color: var(--datalib-muted);
  cursor: pointer;
  font: inherit;
}
.ph-crumb button:hover {
  background: var(--datalib-hover);
  color: var(--datalib-fg);
}
.ph-crumb .is-here {
  font-weight: 600;
}
.ph-crumb .ph-crumb-chip {
  display: inline-flex;
  min-width: 0;
  max-width: 100%;
  /* A squeezed chip's icons do not shrink: cut them off here rather than
     draw them over the next crumb. The padding keeps its hover outline. */
  overflow: hidden;
  padding: 1px;
  font-weight: normal;
  cursor: pointer;
}
.ph-crumb .ph-crumb-chip.is-here {
  cursor: default;
}
.ph-icon {
  flex: 0 0 auto;
  min-width: 24px;
  height: 24px;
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
.ph-icon:hover:not(:disabled) {
  background: var(--datalib-hover);
  color: var(--datalib-fg);
}
.ph-icon:disabled {
  opacity: 0.35;
}
.ph-icon svg {
  width: 14px;
  height: 14px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.8;
}
.ph-address {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
}
.ph-address input {
  flex: 1 1 auto;
  min-width: 0;
  font: inherit;
  font-family: var(--datalib-font-mono, ui-monospace, monospace);
  padding: 3px 6px;
  color: var(--datalib-fg);
  background: var(--datalib-surface);
  border: 1px solid var(--datalib-accent);
  border-radius: var(--datalib-radius);
}
</style>
