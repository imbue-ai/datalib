<script setup lang="ts">
// `libraryTreeView()`: the library as VS Code's tree (`<vs-tree>`,
// third-party/vscode-tree) — Datalib's areas (Sources, Applets, Manage),
// each source's steps and then its places, and Home, the folders and
// links a person keeps (made, renamed, moved and removed here, by the menu
// and by dragging), a level at a time, each level
// one answer of the tree route (`…/library/children`) and each node drawn
// as its chip — and, beside it, the card of the node picked there
// (`paneSource`: a place's node card, a source's card, the Sources
// table), drawn in a shadow root of its own the way the Search card draws
// its preview. A chip's double-click and right-click are a chip's
// everywhere (docs/dev/chips.md § Clicks). What is open in the tree, and
// the node shown, are the card's state. The rules are cards/library.ts.
import { onBeforeUnmount, onMounted, ref, useTemplateRef, watchEffect } from "vue";
import type { VsTree, VsTreeNode, VsTreeViewState } from "vs-tree";
import type { LibraryPath } from "@/api";
import { useApi } from "@/cards/cardApi";
import { confirmAction } from "@/desktop";
import { changed, oneAtATime, subscribeLive } from "@/live";
import { pushToast } from "@/toasts";
import { parseContact, parseDoc, parseHandle, parseNode } from "@/uri";
import { TOPIC_CARD_REOPENED, type CardCtx, type CardRender, type Teardown } from "./types";
import { libraryReveal, revealSource } from "./cardSources";
import { compileCardSource } from "./cardSource";
import { cardType } from "./cardId";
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
  takeLocateAsk,
  paneSource,
  pinOf,
  treeChip,
  treeNode,
  type Drop,
  type TreeAction,
  type Shown,
  type TreeChip,
  type TreeNode,
  ANNOTATIONS_NODE,
} from "./library";

// `root`: the `datalib:` name the tree is rooted at, for a pinned node;
// null for the whole library. `reveal`: a node to show where it lives
// (`library.ts::libraryCardProps`).
const props = defineProps<{
  ctx: CardCtx;
  root: string | null;
  name: string | null;
  reveal: string | null;
}>();
const api = useApi();

type State = { tree?: VsTreeViewState; node?: Shown | null };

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
const shown = ref<Shown | null>(null);
const paneTitle = ref("");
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

// The node the tree is rooted at, as the route says it is; null for the
// whole library.
let rootNode: TreeNode | null = null;

const dataSource = {
  async getChildren(node: VsTreeNode | null): Promise<VsTreeNode[]> {
    if (node !== null) return levelUnder(node as TreeNode);
    try {
      const level = await levelUnder(rootNode);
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

async function show(opts: Shown | null) {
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

/// Shows what `name` names where it lives (its canonical location, a link
/// followed to what it names): opens each node on its path from the top,
/// selects it and shows it beside the tree. A thing outside this tree's
/// root is shown by the whole Library.
/// Opens the tree down `steps`, names below its root, and answers the last
/// node: null for no steps, undefined when one is not where it should be.
async function openDown(steps: string[], name: string): Promise<TreeNode | null | undefined> {
  // A row's id is the names from the tree's top down to it.
  let id = rootNode?.id ?? null;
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

async function locate(name: string) {
  if (!isTreeName(name) || !tree) return;
  let where: LibraryPath;
  try {
    where = await api.fetchLibraryPath(name);
  } catch (e) {
    pushToast(`Could not find where ${name} lives: ${(e as Error).message}`);
    return;
  }
  const from = rootNode ? where.path.indexOf(rootNode.name) : -1;
  if (rootNode && from < 0) {
    props.ctx.host.openCards(revealSource(name));
    return;
  }
  await treeReady;
  // A refresh replaces the nodes the tree holds, and `expand` does nothing
  // with one it no longer holds, so the walk takes its turn among them.
  const opening = reading.then(() => openDown(where.path.slice(from + 1), name));
  reading = opening.then(
    () => undefined,
    () => undefined,
  );
  const last = await opening;
  if (last === undefined || !tree) return;
  if (last) tree.select(last);
  const at = last ?? rootNode;
  if (!at) return;
  void show(shownAt(at, where.open));
}

// Opening the whole Library again, to show something, lands here once
// its card is drawn; before, the ask waits for it (`takeLocateAsk`).
const stopReopened = props.ctx.bus.subscribe(TOPIC_CARD_REOPENED, (payload) => {
  const { cardId, source } = payload as { cardId: string; source: string };
  const reveal = cardId === props.ctx.cardId ? libraryReveal(source) : null;
  if (!reveal) return;
  takeLocateAsk();
  void locate(reveal);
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
      if (shown.value?.node === node.name) void show(null);
      await changeHome("remove it", () => api.removeHomeEntry(uuid), null);
      return;
    }
    case "pin": {
      const pin = pinOf(node);
      if (pin) props.ctx.host.pin(pin.source, pin.name);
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
  const uuid = parseNode(target) ?? parseDoc(target)?.page;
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
  if (opts.folder || opts.annotationLabel !== undefined) {
    el.replaceChildren(paneTitle.value || opts.name || "");
    return;
  }
  const node: TreeNode = {
    id: opts.node,
    name: opts.node,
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

/// The node `root` names, as the route says it is; null, having said why,
/// when the library has none.
async function readRoot(root: string): Promise<TreeNode | null> {
  try {
    return treeNode(await api.fetchLibraryNode(root));
  } catch (e) {
    failed.value = `${props.name ?? root} is not in this library: ${(e as Error).message}`;
    loading.value = false;
    return null;
  }
}

onMounted(async () => {
  props.ctx.setTitle(props.name ?? "Library");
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
      "<p>Pick something to see it beside the tree: a place lists what is " +
      "directly in it, newest first, and the box above searches within it; a " +
      "source shows its card, and a step its part of the card's Sync tab. " +
      "A double-click on a name opens its card, and a right-click shows what " +
      "else you can do with it. ↗ opens what is shown as a card of its own.</p>" +
      "<p><b>Pin to sidebar</b>, on the right-click menu, keeps any of it one " +
      "click away: the tree under it, with what you pick beside it.</p>" +
      "<p>The tree keeps what you opened, and what you showed, when you come back.</p>",
  );
  if (props.root !== null) {
    rootNode = await readRoot(props.root);
    if (!rootNode) return;
    if (!props.name) props.ctx.setTitle(rootNode.label);
  }
  try {
    await import("vs-tree");
  } catch (e) {
    failed.value = `The tree could not load: ${(e as Error).message}`;
    loading.value = false;
    return;
  }
  const el = document.createElement("vs-tree") as VsTree;
  el.setAttribute("aria-label", "Library");
  el.viewState = state.tree ?? (rootNode ? {} : FIRST_OPEN);
  el.addEventListener("viewstatechange", save);
  el.extraCss = chipCss + TREE_CHIP_CSS;
  el.renderLabel = (node, label) => label.append(...rowLabel(node as TreeNode));
  el.dragAndDrop = dragAndDrop;
  // Arrowing through the tree shows each place it stops on, once it stops.
  el.addEventListener("select", (e) => {
    const [node] = (e as CustomEvent<{ nodes: TreeNode[] }>).detail.nodes;
    clearTimeout(selecting);
    if (!node || nodeOpts(node).node === shown.value?.node) return;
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
  // A tree opened to show something shows it, once; a rooted tree opens
  // on its root's own card, as a pin of Manage on the Sources table.
  const asked = rootNode ? null : takeLocateAsk();
  const reveal = asked ?? (state.node ? null : props.reveal);
  if (reveal) {
    void locate(reveal);
    return;
  }
  const first = state.node ?? (rootNode ? nodeOpts(rootNode) : null);
  if (first) void show(first);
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
  teardown?.();
  stopReopened();
  stopEntities();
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
  --vs-tree-drop-bg: color-mix(in srgb, var(--datalib-accent) 10%, var(--datalib-bg));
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
