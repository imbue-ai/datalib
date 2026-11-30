<script setup lang="ts">
// `libraryTreeView()`: the library as VS Code's tree (`<vs-tree>`,
// third-party/vscode-tree) — Datalib's areas (Sources, Applets, Manage),
// each source's steps and then its places, a level at a time, each level
// one answer of the tree route (`…/library/children`) and each node drawn
// as its chip — and, beside it, the card of the node picked there
// (`paneSource`: a place's node card, a source's card, the Sources
// table), drawn in a shadow root of its own the way the Search card draws
// its preview. A chip's double-click and right-click are a chip's
// everywhere (docs/dev/chips.md § Clicks). What is open in the tree, and
// the node shown, are the card's state. The rules are cards/library.ts.
import { onBeforeUnmount, onMounted, ref, useTemplateRef, watchEffect } from "vue";
import type { VsTree, VsTreeNode, VsTreeViewState } from "vs-tree";
import { useApi } from "@/cards/cardApi";
import type { CardCtx, CardRender, Teardown } from "./types";
import type { NodeViewOpts } from "./cardSources";
import { compileCardSource } from "./cardSource";
import { cardType } from "./cardId";
import ChipMenu from "./ChipMenu.ce.vue";
import chipCss from "./chip.css?inline";
import {
  CHIP_SELECTOR,
  chipElAt,
  chipMenuOf,
  chipOf,
  runChipAction,
  type Chip,
  type ChipEntry,
  type ChipEntryId,
} from "./chipActions";
import { entities, entityCell } from "./entities";
import { nodeCell } from "./nodeChip";
import {
  FIRST_OPEN,
  TREE_PICKS,
  nodeOpts,
  paneSource,
  treeChip,
  treeNode,
  type TreeChip,
  type TreeNode,
} from "./library";

const props = defineProps<{ ctx: CardCtx }>();
const api = useApi();

type State = { tree?: VsTreeViewState; node?: NodeViewOpts | null };

function readState(): State {
  try {
    const s = JSON.parse(props.ctx.initialState || "{}");
    return typeof s === "object" && s !== null ? s : {};
  } catch {
    return {};
  }
}
const state: State = readState();

const treeHost = useTemplateRef<HTMLDivElement>("treeHost");
const paneEl = useTemplateRef<HTMLDivElement>("paneEl");
const shown = ref<NodeViewOpts | null>(null);
const paneTitle = ref("");
const failed = ref<string | null>(null);
// Until the tree has its first level: `<vs-tree>` draws nothing meanwhile.
const loading = ref(true);
let tree: VsTree | null = null;

const dataSource = {
  async getChildren(node: VsTreeNode | null): Promise<VsTreeNode[]> {
    if (node !== null) return (await api.fetchLibraryChildren(node.id)).map(treeNode);
    try {
      return (await api.fetchLibraryChildren(null)).map(treeNode);
    } catch (e) {
      failed.value = `The library could not be read: ${(e as Error).message}`;
      return [];
    } finally {
      loading.value = false;
    }
  },
};

let saving = false;
function save() {
  if (saving) return;
  saving = true;
  requestAnimationFrame(() => {
    saving = false;
    props.ctx.host.setState(JSON.stringify({ tree: tree?.viewState, node: shown.value }));
  });
}

// ---- the node beside the tree ----
let paneRoot: ShadowRoot | null = null;
let teardown: Teardown | null = null;
// The card the shown node is drawn as; null for one that only holds others.
const shownSource = ref<string | null>(null);
// Compiling a card is async: a later pick wins over an earlier one.
let showing = 0;

// A pick in the tree waiting for the selection to settle. Whatever the pane
// shows meanwhile, from the pane itself, cancels it.
let selecting: ReturnType<typeof setTimeout> | undefined;

async function show(opts: NodeViewOpts | null) {
  clearTimeout(selecting);
  const run = ++showing;
  teardown?.();
  teardown = null;
  shown.value = opts;
  paneTitle.value = opts?.name ?? "";
  save();
  const source = opts ? paneSource(opts) : null;
  shownSource.value = source;
  if (!paneEl.value) return;
  paneRoot ??= paneEl.value.attachShadow({ mode: "open" });
  paneRoot.replaceChildren();
  if (!source) return;
  let render: CardRender;
  try {
    render = (await compileCardSource(source)).render;
  } catch (e) {
    if (run === showing) paneFailed(`This could not be shown: ${(e as Error).message}`);
    return;
  }
  if (run !== showing || !paneRoot) return;
  teardown = render(paneRoot, {
    cardId: `${props.ctx.cardId}:node`,
    cardType: cardType(source),
    initialState: "",
    setTitle: (t) => {
      if (t) paneTitle.value = t;
    },
    setHelp: () => {},
    bus: props.ctx.bus,
    host: {
      ...props.ctx.host,
      setState: () => {},
      setSource: () => {},
      close: () => void show(null),
    },
  });
}

function paneFailed(why: string) {
  const p = document.createElement("p");
  p.textContent = why;
  p.style.cssText = "margin: 0; padding: 10px; color: var(--datalib-error-fg);";
  paneRoot?.replaceChildren(p);
}

function openShownAsCard() {
  if (shownSource.value) props.ctx.host.openCards(shownSource.value);
}

// ---- chips ----

/// A node's chip, drawn from what is known now: a group's or a step's from
/// what `entities` says of it, a place's from its own row.
function chipEl(c: TreeChip | null): HTMLElement | null {
  if (!c) return null;
  if (c.kind === "node") return nodeCell(c.id, c.name, c.nodeKind, c.doc);
  const view = entities.lookup(c.uri);
  if (c.kind === "group") return entityCell(c.uri, c.shown, view, c.mark);
  // Under its group, a step is called what the Sources table calls it,
  // not "<group> · <step>" as a chip on its own is.
  return entityCell(c.uri, view?.row?.name.label ?? c.shown, view, null, { keepShown: true });
}

const chipHost = { openCard: (source: string) => void props.ctx.host.openCards(source) };

type MenuAt = { chip: Chip; entries: ChipEntry[]; x: number; y: number };
const menuAt = ref<MenuAt | null>(null);

function openMenu(el: HTMLElement | null, x: number, y: number) {
  const chip = el ? chipOf(el) : null;
  if (chip) menuAt.value = { chip, entries: chipMenuOf(chip), x, y };
}

async function onMenuPick(id: string) {
  const menu = menuAt.value;
  menuAt.value = null;
  if (menu) await runChipAction(id as ChipEntryId, menu.chip, chipHost);
}

/// The chip a press landed on, else the chip of the row it landed in.
function chipAt(ev: Event | undefined): HTMLElement | null {
  const path = ev?.composedPath() ?? [];
  const on = chipElAt(path[0]);
  if (on) return on;
  const row = path.find((t) => t instanceof HTMLElement && t.classList.contains("monaco-list-row"));
  return (row as HTMLElement | undefined)?.querySelector<HTMLElement>(CHIP_SELECTOR) ?? null;
}

/// What picking a node does, as `TREE_PICKS` says.
function pick(how: keyof typeof TREE_PICKS, node: TreeNode, chip: HTMLElement | null) {
  const c = chip ? chipOf(chip) : null;
  if (TREE_PICKS[how] === "card" && c) void runChipAction("open", c, chipHost);
  else void show(nodeOpts(node));
}

// The shown node's chip, in the pane's bar.
const titleEl = useTemplateRef<HTMLElement>("titleEl");
const entitiesMoved = ref(0);
const stopEntities = entities.subscribe(() => {
  entitiesMoved.value++;
  tree?.redraw();
});
watchEffect(() => {
  void entitiesMoved.value;
  const el = titleEl.value;
  const opts = shown.value;
  if (!el || !opts) return;
  const node: TreeNode = {
    id: opts.node,
    label: paneTitle.value || opts.name || "",
    hasChildren: false,
    ...(opts.doc ? { doc: opts.doc } : {}),
  };
  const c = chipEl(treeChip(node));
  el.replaceChildren(c ?? node.label);
});

function onTitleDblClick(ev: MouseEvent) {
  const el = chipElAt(ev.target);
  const c = el ? chipOf(el) : null;
  if (c) void runChipAction("open", c, chipHost);
}

function onTitleMenu(ev: MouseEvent) {
  const el = chipElAt(ev.target);
  if (!el) return;
  ev.preventDefault();
  openMenu(el, ev.clientX, ev.clientY);
}

/// A chip is a link only to be copied: a click on one selects its row.
function holdLink(ev: Event) {
  if (chipElAt(ev.composedPath()[0])) ev.preventDefault();
}

onMounted(async () => {
  props.ctx.setTitle("Library");
  props.ctx.setHelp(
    "<p>Your library as a tree. <b>Sources</b> holds each source: its steps, " +
      "then the places in it — accounts, labels, workspaces, channels, " +
      "folders, chats — a level at a time. <b>Applets</b> holds your contacts " +
      "and the labels you gave them, and the other applets you open. " +
      "<b>Manage</b> holds the Sources table, the comparisons, the indexes, " +
      "the applets, the packages and config.toml.</p>" +
      "<p>Pick something to see it beside the tree: a place lists what is " +
      "directly in it, newest first, and the box above searches within it; a " +
      "source shows its card, and a step its part of the card's Sync tab. " +
      "A double-click on a name opens its card, and a right-click shows what " +
      "else you can do with it. ↗ opens what is shown as a card of its own.</p>" +
      "<p>The tree keeps what you opened, and what you showed, when you come back.</p>",
  );
  try {
    await import("vs-tree");
  } catch (e) {
    failed.value = `The tree could not load: ${(e as Error).message}`;
    loading.value = false;
    return;
  }
  const el = document.createElement("vs-tree") as VsTree;
  el.setAttribute("aria-label", "Library");
  el.viewState = state.tree ?? FIRST_OPEN;
  el.addEventListener("viewstatechange", save);
  el.extraCss = chipCss + TREE_CHIP_CSS;
  el.renderLabel = (node, label) => {
    const c = chipEl(treeChip(node as TreeNode));
    label.append(c ?? node.label);
  };
  // Arrowing through the tree shows each place it stops on, once it stops.
  el.addEventListener("select", (e) => {
    const [node] = (e as CustomEvent<{ nodes: TreeNode[] }>).detail.nodes;
    clearTimeout(selecting);
    if (!node || node.id === shown.value?.node) return;
    selecting = setTimeout(() => pick("select", node, null), 120);
  });
  el.addEventListener("open", (e) => {
    const { node, event } = (e as CustomEvent<{ node: TreeNode; event?: MouseEvent }>).detail;
    if (!event) return pick("enter", node, null);
    const onChip = chipElAt(event.composedPath()[0]);
    pick(onChip ? "doubleClickOnChip" : "doubleClickElsewhere", node, onChip ?? chipAt(event));
  });
  el.addEventListener("menu", (e) => {
    const { x, y, event } = (e as CustomEvent<{ x: number; y: number; event?: Event }>).detail;
    openMenu(chipAt(event), x, y);
  });
  el.addEventListener("click", holdLink);
  el.dataSource = dataSource;
  treeHost.value?.appendChild(el);
  tree = el;
  if (state.node) void show(state.node);
});

onBeforeUnmount(() => {
  teardown?.();
  stopEntities();
});

// A chip in a row is never wider than the row's label leaves it.
const TREE_CHIP_CSS = `.label { display: flex; min-width: 0; } .label > .chip { max-width: 100%; }`;
</script>

<template>
  <div class="lib">
    <div class="lib-tree">
      <p v-if="failed" class="lib-note lib-failed">{{ failed }}</p>
      <p v-else-if="loading" class="lib-note" data-testid="library-loading">Loading…</p>
      <div ref="treeHost" class="lib-tree-host" data-testid="library-tree" />
    </div>
    <section class="lib-pane" :class="{ 'is-empty': !shown }">
      <header v-if="shown" class="lib-pane-bar">
        <strong
          ref="titleEl"
          class="lib-pane-title"
          @click="holdLink"
          @dblclick="onTitleDblClick"
          @contextmenu="onTitleMenu"
        />
        <button
          v-if="shownSource"
          class="lib-pane-open"
          title="Open as a card of its own"
          @click="openShownAsCard"
        >
          ↗
        </button>
      </header>
      <p v-else class="lib-note">Pick something in the tree to see it here.</p>
      <p v-if="shown && !shownSource" class="lib-note">What it holds is under it in the tree.</p>
      <div ref="paneEl" class="lib-pane-body" data-testid="library-node" />
    </section>
    <ChipMenu
      v-if="menuAt"
      :entries="menuAt.entries"
      :x="menuAt.x"
      :y="menuAt.y"
      @pick="onMenuPick"
      @close="menuAt = null"
    />
  </div>
</template>

<style scoped>
.lib {
  height: 100%;
  display: flex;
  font-size: var(--datalib-font-size);
  color: var(--datalib-fg);
  background: var(--datalib-bg);
}
.lib-tree {
  flex: 0 0 auto;
  width: 280px;
  min-width: 160px;
  max-width: 60%;
  position: relative;
  resize: horizontal;
  overflow: hidden;
  border-right: 1px solid var(--datalib-border-soft);
}
.lib-tree-host {
  position: absolute;
  inset: 0;
}
.lib-tree-host :deep(vs-tree) {
  position: absolute;
  inset: 0;
  --vs-tree-fg: var(--datalib-fg);
  --vs-tree-bg: var(--datalib-bg);
  --vs-tree-hover: var(--datalib-hover);
  --vs-tree-focus: var(--datalib-accent);
  --vs-tree-focus-bg: color-mix(in srgb, var(--datalib-accent) 10%, var(--datalib-bg));
  --vs-tree-selected-bg: color-mix(in srgb, var(--datalib-accent) 22%, var(--datalib-bg));
  --vs-tree-selected-fg: var(--datalib-fg);
  --vs-tree-inactive-selected-bg: var(--datalib-selected);
  --vs-tree-guide: var(--datalib-border);
  --vs-tree-guide-faint: var(--datalib-border-soft);
  --vs-tree-font: var(--datalib-font-size) / 1.4 var(--datalib-font);
}
.lib-pane {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.lib-pane-bar {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px var(--datalib-pad);
  border-bottom: 1px solid var(--datalib-border-soft);
}
.lib-pane-title {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.lib-pane-open {
  flex: 0 0 auto;
  font: inherit;
  color: var(--datalib-muted);
  background: none;
  border: 1px solid var(--datalib-border-soft);
  border-radius: var(--datalib-radius);
  cursor: pointer;
}
.lib-pane-open:hover {
  color: var(--datalib-fg);
  background: var(--datalib-hover);
}
.lib-pane-body {
  position: relative;
  flex: 1 1 auto;
  min-height: 0;
}
.lib-pane.is-empty .lib-pane-body {
  display: none;
}
.lib-note {
  margin: 0;
  padding: 10px var(--datalib-pad);
  color: var(--datalib-muted);
}
.lib-failed {
  color: var(--datalib-error-fg);
  background: var(--datalib-error-bg);
}
</style>
