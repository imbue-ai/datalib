<script setup lang="ts">
// `libraryTreeView()`: the library as VS Code's tree (`<vs-tree>`,
// third-party/vscode-tree) — Datalib's areas (Sources, Applets, Manage),
// each source's steps and then its places, and Home, the folders and
// links a person keeps (made, renamed, moved and removed here, by the menu
// and by dragging), a level at a time, each level
// one answer of the tree route (`…/library/children`) and each node drawn
// as its chip. It is the sidebar's: a node picked here opens its card in
// the tab (`paneSource`: a place's contents, a source's card, the Sources
// table). A chip's double-click and right-click are a chip's everywhere
// (docs/dev/chips.md § Clicks). What is open in the tree is the card's
// state. The rules are cards/library.ts.
import { onBeforeUnmount, onMounted, ref, useTemplateRef } from "vue";
import type { VsTree, VsTreeNode, VsTreeViewState } from "vs-tree";
import type { LibraryPath } from "@/api";
import { useApi } from "@/cards/cardApi";
import { confirmAction } from "@/desktop";
import { changed, oneAtATime, subscribeLive } from "@/live";
import { pushToast } from "@/toasts";
import { parseContact, parseHandle, parseNode } from "@/uri";
import { TOPIC_LIBRARY_REVEAL, type CardCtx, type LibraryRevealPayload } from "./types";
import ChipMenu from "./ChipMenu.ce.vue";
import chipCss from "./chip.css?inline";
import {
  CHIP_SELECTOR,
  chipElAt,
  chipMenuOf,
  chipOf,
  locatedName,
  runChipAction,
  type Chip,
  type ChipEntryId,
  type MenuItem,
} from "./chipActions";
import { entityFromUri } from "./chipLinks";
import { people } from "./contacts";
import { entities, entityCell } from "./entities";
import { nodeCell } from "./nodeChip";
import {
  FIRST_OPEN,
  HOME,
  TREE_PICKS,
  dropOn,
  treeActionOf,
  treeMenu,
  isHomeFolder,
  linkTargetOf,
  nameOf,
  homeUuid,
  isTreeName,
  nodeOpts,
  shownAt,
  paneSource,
  treeChip,
  treeNode,
  type Drop,
  type TreeAction,
  type Shown,
  type TreeChip,
  type TreeNode,
  ANNOTATIONS_NODE,
} from "./library";

const props = defineProps<{ ctx: CardCtx }>();
const api = useApi();

type State = { tree?: VsTreeViewState };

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
const failed = ref<string | null>(null);
// Until the tree has its first level: `<vs-tree>` draws nothing meanwhile.
const loading = ref(true);
let tree: VsTree | null = null;

// Every node the tree has loaded, by its id: `refresh` takes the node the
// tree holds, not one like it.
const loaded = new Map<string, TreeNode>();

async function levelUnder(parent: TreeNode | null): Promise<TreeNode[]> {
  const level = (await api.fetchLibraryChildren(parent ? parent.name : null)).map((c) =>
    treeNode(c, parent),
  );
  for (const n of level) loaded.set(n.id, n);
  return level;
}

const dataSource = {
  async getChildren(node: VsTreeNode | null): Promise<VsTreeNode[]> {
    if (node !== null) return levelUnder(node as TreeNode);
    try {
      const level = await levelUnder(null);
      failed.value = null;
      return level;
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
    props.ctx.host.setState(JSON.stringify({ tree: tree?.viewState }));
  });
}

// ---- opening what is picked ----

// A pick in the tree waiting for the selection to settle.
let selecting: ReturnType<typeof setTimeout> | undefined;

/// Opens what `opts` shows in the tab. A node that only holds others (a
/// folder of Home, an area) opens nothing: what it holds is under it here.
function openNode(opts: Shown) {
  clearTimeout(selecting);
  const source = paneSource(opts);
  if (source) props.ctx.host.open(source);
}

// ---- chips ----

/// A node's chip, drawn from what is known now: a group's or a step's from
/// what `entities` says of it, a place's from its own row.
function chipEl(c: TreeChip | null): HTMLElement | null {
  if (!c) return null;
  if (c.kind === "node") return nodeCell(c.id, c.name, c.nodeKind, c.doc, c.people);
  const view = entities.lookup(c.uri);
  if (c.kind === "group") return entityCell(c.uri, c.shown, view, c.mark);
  // Under its group, a step is called what the Sources table calls it,
  // not "<group> · <step>" as a chip on its own is.
  return entityCell(c.uri, view?.row?.name.label ?? c.shown, view, null, { keepShown: true });
}

const chipHost = { openCard: (source: string) => void props.ctx.host.open(source) };

type MenuAt = {
  chip: Chip | null;
  node: TreeNode | null;
  entries: MenuItem[];
  x: number;
  y: number;
};
const menuAt = ref<MenuAt | null>(null);

/// A chip's own menu, then what Home adds for the row's node.
function openMenu(el: HTMLElement | null, x: number, y: number, node: TreeNode | null = null) {
  const chip = el ? chipOf(el) : null;
  const home = node ? treeMenu(node) : [];
  if (!chip && home[0]) home[0] = { ...home[0], separator: false };
  const entries = [...(chip ? chipMenuOf(chip) : []), ...home];
  if (entries.length) menuAt.value = { chip, node, entries, x, y };
}

async function onMenuPick(id: string) {
  const menu = menuAt.value;
  menuAt.value = null;
  if (!menu) return;
  const action = treeActionOf(id);
  if (action && menu.node) return runAction(action, menu.node);
  // Here, a chip's "Show in canonical location" shows it in this tree.
  const located = id === "locate" && menu.chip ? locatedName(menu.chip.ref) : null;
  if (located) return locate(located);
  if (menu.chip) await runChipAction(id as ChipEntryId, menu.chip, chipHost);
}

// ---- where a thing lives ----

// Until the tree has drawn its first level.
let treeReady: Promise<void> = new Promise(() => {});

/// Opens the tree down `steps`, names from its top, and answers the last
/// node: null for no steps, undefined when one is not where it should be.
async function openDown(steps: string[], name: string): Promise<TreeNode | null | undefined> {
  // A row's id is the names from the tree's top down to it.
  let id: string | null = null;
  let last: TreeNode | null = null;
  for (const step of steps) {
    if (last) await tree?.expand(last);
    id = id === null ? step : `${id}>${step}`;
    last = loaded.get(id) ?? null;
    if (!last) {
      pushToast(`Could not open the tree down to ${name}: ${step} is not where it should be`);
      return undefined;
    }
  }
  return last;
}

/// Shows what `name` names where it lives (its canonical location, a link
/// followed to what it names): opens each node on its path from the top,
/// selects it, and opens it in the tab.
async function locate(name: string) {
  if (!isTreeName(name) || !tree) return;
  let where: LibraryPath;
  try {
    where = await api.fetchLibraryPath(name);
  } catch (e) {
    pushToast(`Could not find where ${name} lives: ${(e as Error).message}`);
    return;
  }
  await treeReady;
  // A refresh replaces the nodes the tree holds, and `expand` does nothing
  // with one it no longer holds, so the walk takes its turn among them.
  const opening = reading.then(() => openDown(where.path, name));
  reading = opening.then(
    () => undefined,
    () => undefined,
  );
  const last = await opening;
  if (!last || !tree) return;
  tree.select(last);
  openNode(shownAt(last, where.open));
}

const stopReveal = props.ctx.bus.subscribe(TOPIC_LIBRARY_REVEAL, (payload) => {
  void locate((payload as LibraryRevealPayload).name);
});

// ---- Home ----

/// Reads Home again, and every open level under it, then opens `folder`
/// if it holds anything. While Home is empty it does not open, so the top
/// is read again instead. One read at a time: a change here and the live
/// frame it causes each ask for one, and the tree takes one update of a
/// level at a time.
let reading: Promise<void> = Promise.resolve();

/// The row the tree holds for `name`, the first if it shows it twice.
function loadedNamed(name: string): TreeNode | undefined {
  for (const n of loaded.values()) if (n.name === name) return n;
  return undefined;
}
function refreshHome(folder: TreeNode | null = null): Promise<void> {
  reading = reading.then(async () => {
    const home = loadedNamed(HOME);
    if (home?.hasChildren) await tree?.refresh(home);
    else await tree?.refresh();
    const open = folder && loaded.get(folder.id);
    if (open?.hasChildren) await tree?.expand(open);
    // The labels a person makes are curated too, in the Annotations app.
    const labels = loadedNamed(ANNOTATIONS_NODE);
    if (labels) await tree?.refresh(labels);
  });
  return reading.catch((e) => console.warn("could not read Home again", e));
}

/// One change to Home, then Home read again, with the folder it changed
/// open; a refusal says why.
async function changeHome(what: string, run: () => Promise<unknown>, folder: TreeNode | null) {
  try {
    await run();
  } catch (e) {
    pushToast(`Could not ${what}: ${(e as Error).message}`);
  }
  await refreshHome(folder);
}

const folderOf = (folder: TreeNode) => (folder.name === HOME ? null : homeUuid(folder));

async function runAction(action: TreeAction, node: TreeNode) {
  switch (action) {
    case "new-folder": {
      const name = await askName("New folder", "");
      if (name) {
        await changeHome("make the folder", () => api.makeHomeFolder(folderOf(node), name), node);
      }
      return;
    }
    case "rename": {
      const name = await askName("Rename", node.label);
      if (name && name !== node.label) {
        const uuid = homeUuid(node);
        if (uuid) await changeHome("rename it", () => api.renameHomeEntry(uuid, name), null);
      }
      return;
    }
    case "remove": {
      const holds = node.target === undefined && node.hasChildren;
      const asked = `Remove the folder “${node.label}” and everything in it? What its links name stays where it is.`;
      if (holds && !(await confirmAction(asked))) return;
      const uuid = homeUuid(node);
      if (!uuid) return;
      await changeHome("remove it", () => api.removeHomeEntry(uuid), null);
      return;
    }
    case "add-to-home": {
      const target = nameOf(node);
      if (target) {
        const home = loadedNamed(HOME) ?? null;
        await changeHome("add the link", () => api.makeHomeLink(null, target, node.label), home);
      }
      return;
    }
  }
}

async function applyDrops(folder: TreeNode, drops: Drop[]) {
  const what = drops.every((d) => d.op === "move") ? "move it" : "add the link";
  const run = async () => {
    for (const d of drops) {
      if (d.op === "move") await api.moveHomeEntry(d.uuid, d.parent);
      else await api.makeHomeLink(d.parent, d.target, d.name);
    }
  };
  await changeHome(what, run, folder);
}

/// What a name dropped from elsewhere is called now: a group's or a
/// step's name in the config, a node's in the index; the name itself
/// when nothing says.
async function calledNow(target: string): Promise<string> {
  if (entityFromUri(target)) {
    await entities.ask(new Set([target]));
    return entities.lookup(target)?.label || target;
  }
  const handle = parseHandle(target);
  if (handle !== null) return handle.slice(handle.indexOf(":") + 1);
  if (parseContact(target) !== null) {
    try {
      return (await api.fetchLibraryNode(target)).label;
    } catch {
      return target;
    }
  }
  const uuid = parseNode(target);
  if (!uuid) return target;
  try {
    const n = await api.fetchNode(uuid);
    return n.name || n.kind;
  } catch {
    return target;
  }
}

/// Dragging a row, or a chip from elsewhere, onto Home or a folder of it:
/// its own folders and links move in, anything else gets a link.
const dragAndDrop = {
  uri: (n: VsTreeNode) => nameOf(n as TreeNode),
  over(target: VsTreeNode | null, nodes: VsTreeNode[] | null, event: DragEvent) {
    if (!target || !isHomeFolder(target as TreeNode)) return null;
    if (nodes === null) return event.dataTransfer?.types.includes("text/uri-list") ? "copy" : null;
    const drops = dropOn(target as TreeNode, nodes as TreeNode[]);
    if (!drops) return null;
    return drops.every((d) => d.op === "move") ? "move" : "copy";
  },
  drop(target: VsTreeNode | null, nodes: VsTreeNode[] | null, event: DragEvent) {
    if (!target) return;
    const folder = target as TreeNode;
    if (nodes !== null) {
      const drops = dropOn(folder, nodes as TreeNode[]);
      if (drops) void applyDrops(folder, drops);
      return;
    }
    const linked = linkTargetOf(event.dataTransfer?.getData("text/uri-list") ?? "");
    if (!linked) {
      pushToast(
        "Only a source, a step, a place, a document, a contact or a handle can be linked in Home.",
      );
      return;
    }
    void (async () => {
      const name = await calledNow(linked);
      const link = () => api.makeHomeLink(folderOf(folder), linked, name);
      await changeHome("add the link", link, folder);
    })();
  },
} as const;

// ---- asking for a name ----

const asking = ref<{ title: string; resolve: (name: string | null) => void } | null>(null);
const askedName = ref("");

function askName(title: string, initial: string): Promise<string | null> {
  asking.value?.resolve(null);
  askedName.value = initial;
  return new Promise((resolve) => {
    asking.value = { title, resolve };
  });
}

function answer(name: string | null) {
  asking.value?.resolve(name === null ? null : name.trim() || null);
  asking.value = null;
}

const vFocusSelect = {
  mounted(el: HTMLInputElement) {
    el.focus();
    el.select();
  },
};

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
  else openNode(nodeOpts(node));
}

const stopEntities = entities.subscribe(() => tree?.redraw());
// A conversation's chip is titled by its people, as the contacts app
// calls them now.
const stopPeople = people.subscribe(() => tree?.redraw());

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
      "<b>Home</b> is yours: right-click it for a new folder, and drag anything " +
      "with a name — a source, a step, a place, a chip from a document — onto " +
      "it or a folder in it to keep a link there. Dragging your own folders " +
      "and links moves them; removing one never touches what a link names. " +
      "<b>Manage</b> holds the Sources table, the comparisons, the indexes, " +
      "the applets, the packages and config.toml.</p>" +
      "<p>Pick something to open it in the tab: a place lists what is " +
      "directly in it, newest first, and the search box at the top then " +
      "searches it and everything under it. Under <b>Data</b> a source lists " +
      "its documents the same way; under <b>Manage › Sources</b> it shows how " +
      "it syncs, and a step its part of that. A right-click shows what else " +
      "you can do with it.</p>" +
      "<p>☆ over a tab adds a link to what it shows to <b>Home › Favorites</b>, " +
      "where you can rename, move or remove it like any other link.</p>",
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
  el.renderLabel = (node, label) => label.append(...rowLabel(node as TreeNode));
  el.dragAndDrop = dragAndDrop;
  // Arrowing through the tree shows each place it stops on, once it stops.
  // A select with no event is the tree's own (a restored state, a refresh,
  // `locate`): it opens nothing, and leaves a person's pick still waiting.
  el.addEventListener("select", (e) => {
    const { nodes, event } = (e as CustomEvent<{ nodes: TreeNode[]; event?: Event }>).detail;
    if (!event) return;
    const [node] = nodes;
    clearTimeout(selecting);
    if (!node) return;
    selecting = setTimeout(() => pick("select", node, null), 120);
  });
  el.addEventListener("open", (e) => {
    const { node, event } = (e as CustomEvent<{ node: TreeNode; event?: MouseEvent }>).detail;
    if (!event) return pick("enter", node, null);
    const onChip = chipElAt(event.composedPath()[0]);
    pick(onChip ? "doubleClickOnChip" : "doubleClickElsewhere", node, onChip ?? chipAt(event));
  });
  el.addEventListener("menu", (e) => {
    const { node, x, y, event } = (
      e as CustomEvent<{ node: TreeNode; x: number; y: number; event?: Event }>
    ).detail;
    openMenu(chipAt(event), x, y, node);
  });
  el.addEventListener("click", holdLink);
  treeReady = new Promise((resolve) =>
    el.addEventListener("ready", () => resolve(), { once: true }),
  );
  el.dataSource = dataSource;
  treeHost.value?.appendChild(el);
  tree = el;
});

/// Reads every open level again. A source's places are rows of the grid
/// index, which fills while the tree is open, and its steps come from the
/// config.
function refreshOpen(): Promise<void> {
  reading = reading.then(() => tree?.refresh());
  return reading.catch((e) => console.warn("could not read the tree again", e));
}
const refreshOnFrame = oneAtATime(refreshOpen);

// Another window's change to Home or to the labels, or an agent's, reads
// it again here.
let stopLive: (() => void) | null = null;
onMounted(() => {
  stopLive = subscribeLive(
    {
      root: (e) => {
        if (e.kind === "index_changed" || e.kind === "config_changed") refreshOnFrame();
        else if (changed(e, "curated")) void refreshHome();
      },
      resync: refreshOnFrame,
    },
    { onScreen: treeHost.value ?? undefined },
  );
});

onBeforeUnmount(() => {
  clearTimeout(selecting);
  stopReveal();
  stopEntities();
  stopPeople();
  stopLive?.();
  asking.value?.resolve(null);
});

/// What a row draws: its chip, a link's with a mark saying it is one; a
/// link to what is gone as its last name, greyed; the rest as text.
function rowLabel(node: TreeNode): (Node | string)[] {
  const c = chipEl(treeChip(node));
  const mark = (text: string, cls: string, title: string) => {
    const span = document.createElement("span");
    span.className = cls;
    span.textContent = text;
    span.title = title;
    return span;
  };
  if (node.gone) {
    return [mark(node.label, "lib-gone", `Gone: this library no longer has ${node.target}`)];
  }
  if (!c) return [node.label];
  if (node.target === undefined) return [c];
  return [c, mark("↪", "lib-link", "A link: what it names lives elsewhere")];
}

// A chip in a row is never wider than the row's label leaves it.
const TREE_CHIP_CSS = `.label { display: flex; align-items: center; gap: 4px; min-width: 0; }
.label > .chip { max-width: 100%; }
.lib-gone { opacity: .5; font-style: italic; }
.lib-link { opacity: .6; font-size: 11px; }`;
</script>

<template>
  <div class="lib">
    <div class="lib-tree">
      <p v-if="failed" class="lib-note lib-failed">{{ failed }}</p>
      <p v-else-if="loading" class="lib-note" data-testid="library-loading">Loading…</p>
      <div ref="treeHost" class="lib-tree-host" data-testid="library-tree" />
    </div>
    <div v-if="asking" class="lib-ask-backdrop" @click.self="answer(null)">
      <form class="lib-ask" @submit.prevent="answer(askedName)">
        <label class="lib-ask-title" for="lib-ask-input">{{ asking.title }}</label>
        <input
          id="lib-ask-input"
          v-model="askedName"
          v-focus-select
          @keydown.esc.prevent="answer(null)"
        />
        <div class="lib-ask-buttons">
          <button type="button" @click="answer(null)">Cancel</button>
          <button type="submit" class="lib-ask-ok" :disabled="!askedName.trim()">OK</button>
        </div>
      </form>
    </div>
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
  flex: 1 1 auto;
  min-width: 0;
  position: relative;
  overflow: hidden;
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
  --vs-tree-drop-bg: color-mix(in srgb, var(--datalib-accent) 10%, var(--datalib-bg));
  --vs-tree-selected-bg: color-mix(in srgb, var(--datalib-accent) 22%, var(--datalib-bg));
  --vs-tree-selected-fg: var(--datalib-fg);
  --vs-tree-inactive-selected-bg: var(--datalib-selected);
  --vs-tree-guide: var(--datalib-border);
  --vs-tree-guide-faint: var(--datalib-border-soft);
  --vs-tree-font: var(--datalib-font-size) / 1.4 var(--datalib-font);
}
.lib-note {
  margin: 0;
  padding: 10px var(--datalib-pad);
  color: var(--datalib-muted);
}
.lib-ask-backdrop {
  position: fixed;
  inset: 0;
  z-index: 30;
  display: flex;
  align-items: flex-start;
  justify-content: center;
  padding-top: 15vh;
  background: color-mix(in srgb, var(--datalib-fg) 18%, transparent);
}
.lib-ask {
  width: min(360px, calc(100vw - 32px));
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 14px;
  background: var(--datalib-bg);
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  box-shadow: 0 8px 24px color-mix(in srgb, var(--datalib-fg) 20%, transparent);
}
.lib-ask-title {
  font-weight: 600;
}
.lib-ask input {
  font: inherit;
  padding: 4px 6px;
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
}
.lib-ask-buttons {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
.lib-ask-buttons button {
  font: inherit;
  padding: 3px 12px;
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  cursor: pointer;
}
.lib-ask-buttons .lib-ask-ok {
  color: var(--datalib-bg);
  background: var(--datalib-accent);
  border-color: var(--datalib-accent);
}
.lib-ask-buttons button:disabled {
  opacity: 0.5;
  cursor: default;
}
.lib-failed {
  color: var(--datalib-error-fg);
  background: var(--datalib-error-bg);
}
</style>
