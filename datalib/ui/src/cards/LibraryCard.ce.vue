<script setup lang="ts">
// `libraryTreeView()`: the library as VS Code's tree (`<vs-tree>`,
// third-party/vscode-tree): Data and each source's places, Contacts,
// Annotations and a person's labels, Bookmarks, the folders and links a
// person keeps (made, renamed, moved and removed here, by the menu and by
// dragging), and Manage, a level at a time, each level
// one answer of the tree route (`…/library/children`) and each node drawn
// as its chip. It is the sidebar's: a node picked here opens its card in
// the tab (`paneSource`: a search of a place and everything under it, a
// source's card, the Sources table). A chip's double-click and right-click are a chip's everywhere
// (docs/dev/chips.md § Clicks). What is open in the tree is the card's
// state. The rules are cards/library.ts.
import { onBeforeUnmount, onMounted, ref, useTemplateRef } from "vue";
import type { VsTree, VsTreeNode, VsTreeViewState } from "vs-tree";
import type { LibraryPath } from "@/api";
import { useApi } from "@/cards/cardApi";
import { confirmAction } from "@/desktop";
import { changed, oneAtATime, subscribeLive } from "@/live";
import { pushToast } from "@/toasts";
import { boxDraft } from "@/search/searchCards";
import { parseApplet, parseContact, parseHandle, parseNode } from "@/uri";
import { TOPIC_LIBRARY_REVEAL, type CardCtx, type LibraryRevealPayload } from "./types";
import ChipMenu from "./ChipMenu.ce.vue";
import NameDialog from "./NameDialog.ce.vue";
import { CARD_GLYPHS } from "./icons";
import { useNameDialog } from "./nameDialog";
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
} from "./chipActions";
import type { MenuItem } from "@/grid/menu";
import { fileUnder } from "./annotating";
import { makeLabel, moveLabel, removeLabel, renameLabel } from "./annotations";
import { carriesNames, droppedNames } from "./nodeDrag";
import { people } from "./contacts";
import { entities, entryOf } from "./entities";
import { treeChipCell } from "./nodeChip";
import {
  FIRST_OPEN,
  HOME,
  dropNames,
  dropOn,
  takesNames,
  treeActionOf,
  treeMenu,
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
  type TreeNode,
  ANNOTATIONS_NODE,
} from "./library";

const props = defineProps<{ ctx: CardCtx }>();
const api = useApi();
const { asking, askName } = useNameDialog();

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

/// Opens what `opts` shows in the tab, a place searched for the words in the
/// toolbar's box, run or not (`placeQuery`). A node that only holds others (a folder of
/// Home, an area) opens nothing: what it holds is under it here.
function openNode(opts: Shown) {
  clearTimeout(selecting);
  const source = paneSource(opts, boxDraft.value);
  if (source) props.ctx.host.open(source);
}

// ---- chips ----

/// A node's chip, drawn from what is known now: a group's or a step's from
/// what `entities` says of it, a place's from its own row.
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
    const at = loaded.get(id) ?? null;
    // An applet whose card is a tab of the node above it has no row.
    if (!at && last && parseApplet(step) !== null) return last;
    last = at;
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
      const name = await askName("New folder");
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
    case "new-label": {
      const name = await askName("New label");
      const parent = node.annotationLabel ?? null;
      if (name) await changeHome("make the label", () => makeLabel(name, parent), node);
      return;
    }
    case "rename-label": {
      const was = node.label;
      const name = await askName("Rename the label", was);
      const uuid = node.annotationLabel;
      if (uuid && name && name !== was) {
        await changeHome("rename the label", () => renameLabel(uuid, name), null);
      }
      return;
    }
    case "remove-label": {
      const uuid = node.annotationLabel;
      const asked = `Remove the label “${node.label}”? What is filed under it stays in your library.`;
      if (!uuid || !(await confirmAction(asked))) return;
      await changeHome("remove the label", () => removeLabel(uuid), null);
      return;
    }
  }
}

const onlyMoves = (drops: Drop[]) => drops.every((d) => d.op === "move" || d.op === "nest");

async function applyDrops(target: TreeNode, drops: Drop[]) {
  const files = drops.flatMap((d) => (d.op === "file" ? [d] : []));
  if (files.length) {
    // Says what it did itself, and can be undone.
    return fileUnder(
      files[0]!.label,
      files.map((d) => ({ target: d.target, name: d.name })),
    );
  }
  const run = async () => {
    for (const d of drops) {
      if (d.op === "move") await api.moveHomeEntry(d.uuid, d.parent);
      else if (d.op === "nest") await moveLabel(d.label, d.parent);
      else if (d.op === "link") await api.makeHomeLink(d.parent, d.target, d.name);
    }
  };
  const what = onlyMoves(drops) ? "move it" : drops.length === 1 ? "add the link" : "add the links";
  await changeHome(what, run, target);
}

/// What a name dropped from elsewhere is called now: a group's or a
/// step's name in the config, a node's in the index; the name itself
/// when nothing says.
async function calledNow(target: string): Promise<string> {
  if (parseNode(target) !== null) {
    await entities.ask([target]);
    if (entryOf(target)) return entities.lookup(target)?.label || target;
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

/// Dragging a row of the tree, or rows and chips from elsewhere: onto Home
/// or a folder of it, its own folders and links move in and anything else
/// gets a link; onto a label, a label goes inside it and anything else is
/// filed under it.
const dragAndDrop = {
  uri: (n: VsTreeNode) => nameOf(n as TreeNode),
  over(target: VsTreeNode | null, nodes: VsTreeNode[] | null, event: DragEvent) {
    if (!target) return null;
    const onto = target as TreeNode;
    if (nodes === null) {
      return takesNames(onto) && carriesNames(event.dataTransfer) ? "copy" : null;
    }
    const drops = dropOn(onto, nodes as TreeNode[]);
    return drops && (onlyMoves(drops) ? "move" : "copy");
  },
  drop(target: VsTreeNode | null, nodes: VsTreeNode[] | null, event: DragEvent) {
    if (!target) return;
    const onto = target as TreeNode;
    if (nodes !== null) {
      const drops = dropOn(onto, nodes as TreeNode[]);
      if (drops) void applyDrops(onto, drops);
      return;
    }
    const names = droppedNames(event.dataTransfer);
    if (names.length === 0) {
      pushToast(
        "Only a source, a step, a place, a document, a contact or a handle can be dropped here.",
      );
      return;
    }
    void (async () => {
      const named = await Promise.all(
        names.map(async (n) => ({ ...n, name: n.name ?? (await calledNow(n.target)) })),
      );
      const drops = dropNames(onto, named);
      if (drops) await applyDrops(onto, drops);
    })();
  },
} as const;

/// The chip a press landed on, else the chip of the row it landed in.
function chipAt(ev: Event | undefined): HTMLElement | null {
  const path = ev?.composedPath() ?? [];
  const on = chipElAt(path[0]);
  if (on) return on;
  const row = path.find((t) => t instanceof HTMLElement && t.classList.contains("monaco-list-row"));
  return (row as HTMLElement | undefined)?.querySelector<HTMLElement>(CHIP_SELECTOR) ?? null;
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
    "<p>Your library as a tree. <b>Data</b> holds each source and the " +
      "places in it — accounts, labels, workspaces, channels, folders, " +
      "chats, pages and the headings in them — a level at a time. " +
      "<b>Contacts</b> is the people you keep. " +
      "<b>Bookmarks</b> is yours: right-click it for a new folder, and drag anything " +
      "with a name — a source, a step, a place, a chip from a document — onto " +
      "it or a folder in it to keep a link there. Dragging your own folders " +
      "and links moves them; removing one never touches what a link names. " +
      "Your <b>labels</b> are under <b>Annotations</b>: drag results, " +
      "chips or places onto a label to file them under it, several at once too, " +
      "and right-click one to rename it or make another inside it. " +
      "<b>Manage</b> holds the Sources table, the comparisons, the indexes, " +
      "the applets, the packages and config.toml.</p>" +
      "<p>The arrow beside a row shows what is under it. " +
      "Pick something to open it in the tab: a place lists what is " +
      "directly in it, newest first, and the search box at the top then " +
      "searches it and everything under it. Under <b>Data</b> a source lists " +
      "its documents the same way; under <b>Manage › Sources</b> it shows how " +
      "it syncs, and a step its part of that. A right-click shows what else " +
      "you can do with it.</p>" +
      "<p>☆ in a pane adds a link to what it shows to <b>Bookmarks</b>, " +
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
    selecting = setTimeout(() => openNode(nodeOpts(node)), 120);
  });
  el.addEventListener("open", (e) => {
    const { node, event } = (e as CustomEvent<{ node: TreeNode; event?: MouseEvent }>).detail;
    // The pick its first click left waiting would replace what this opens.
    clearTimeout(selecting);
    // A count in a chip opens what it counts, as on a chip anywhere; the
    // rest of the row opens the node, as a click does.
    const at = event?.composedPath()[0];
    const chip = (at as Element | undefined)?.closest?.(".chip-count") ? chipElAt(at) : null;
    const counted = chip && chipOf(chip, at);
    if (counted) void runChipAction("open", counted, chipHost);
    else openNode(nodeOpts(node));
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
});

/// What a row draws: its chip, a link's with a mark saying it is one; a
/// link to what is gone as its last name, greyed; the rest as text.
const SVG = "http://www.w3.org/2000/svg";
function labelIcon(): Node {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "lib-label-icon");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(SVG, "path");
  path.setAttribute("d", CARD_GLYPHS.label!);
  svg.append(path);
  return svg;
}

function rowLabel(node: TreeNode): (Node | string)[] {
  const c = treeChipCell(treeChip(node));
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
  if (node.annotationLabel !== undefined) return [labelIcon(), node.label];
  if (!c) return [node.label];
  if (node.target === undefined) return [c];
  return [c, mark("↪", "lib-link", "A link: what it names lives elsewhere")];
}

// A chip in a row is never wider than the row's label leaves it, and the
// row's own hover fill stands in for the chip's outline.
const TREE_CHIP_CSS = `.label { display: flex; align-items: center; gap: 4px; min-width: 0; }
.label > .chip { max-width: 100%; }
.label > .chip:hover { outline: none; }
.lib-label-icon { flex: none; width: 14px; height: 14px; fill: currentColor; opacity: .7; }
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
    <NameDialog v-if="asking" :asking="asking" />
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
.lib-failed {
  color: var(--datalib-error-fg);
  background: var(--datalib-error-bg);
}
</style>
