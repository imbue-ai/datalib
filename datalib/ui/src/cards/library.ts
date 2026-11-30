// The Library card's decisions, apart from what draws them: what a level
// of the tree holds, how it is ordered, what a node opens and what its card
// searches (cards/LibraryCard.ce.vue, cards/libs/nodeView.ts).
import type { LibraryChild } from "@/api";
import { filterToken } from "@/grid/query";
import { isUuid, parseDoc, parseNode, writeNode } from "@/uri";
import {
  appletBrowseSource,
  contactsSource,
  librarySource,
  nodeSource,
  sourceSource,
  type LibraryOpts,
  type NodeViewOpts,
} from "./cardSources";
import LIBRARY_NODES from "./libraryNodes.json";
import { entityFromUri, uriFromEntity } from "./chipLinks";
import type { MenuItem } from "./chipActions";
import { SOURCES_CARD } from "./sourcesAsk";

/// A group id, as the config loader takes one: path segments of the
/// portable filename characters, none of them `.` or `..`.
const GROUP_ID =
  /^(?!\.{1,2}(?:\/|$))[A-Za-z0-9_.][A-Za-z0-9_.-]*(?:\/(?!\.{1,2}(?:\/|$))[A-Za-z0-9_.][A-Za-z0-9_.-]*)*$/;

/// Whether `node` is what a node card takes: a node's uuid, or a source's
/// top. A card's arguments come from whoever wrote its source, and this
/// one goes into a request's path.
export function isNodeId(node: unknown): node is string {
  if (typeof node !== "string") return false;
  const group = node.startsWith("source:") ? node.slice("source:".length) : null;
  return group === null ? isUuid(node) : GROUP_ID.test(group);
}

/// One node of the tree, as `<vs-tree>` draws it.
export type TreeNode = {
  /// Its id in the tree, which no other node has.
  id: string;
  /// What the tree route is asked for to open it, where that is not its
  /// `id`: a node under a link, whose `id` is led by the link's, since
  /// what the link names is in the tree where it lives too.
  node?: string;
  label: string;
  /// An image's URL, drawn before the label: a source's mark.
  icon?: string;
  kind?: string;
  description?: string;
  hasChildren: boolean;
  /// The document the place is, when it is one: a Notion page, a contact
  /// group's card.
  doc?: string;
  /// A source's mark, by its icon name: what its chip leads with until the
  /// server says what the source is now.
  mark?: string;
  /// A folder or a link a person keeps under Home.
  home?: boolean;
  /// What a link names.
  target?: string;
  /// A link whose target the library no longer has.
  gone?: boolean;
  /// The `datalib:` name it is called by, where it has one.
  name?: string;
};

/// What the tree route is asked for to open `n`.
export function routeOf(n: TreeNode): string {
  return n.node ?? n.id;
}

/// A node as the tree route answers it under `parent`, as `<vs-tree>`
/// draws it. What each level holds and its order are the route's
/// (`library.rs` in the `unified_grid_and_search_index` applet). Under a
/// link, and under anything under one, a node's `id` is led by its
/// parent's.
export function treeNode(c: LibraryChild, parent: TreeNode | null = null): TreeNode {
  const under = parent !== null && (parent.target !== undefined || parent.node !== undefined);
  return {
    id: under ? `${parent.id}>${c.id}` : c.id,
    ...(under ? { node: c.id } : {}),
    label: c.label,
    hasChildren: c.has_children,
    ...(c.kind ? { kind: c.kind } : {}),
    ...(c.description ? { description: c.description } : {}),
    ...(c.doc ? { doc: c.doc } : {}),
    ...(c.mark ? { mark: c.mark } : {}),
    ...(c.home ? { home: true } : {}),
    ...(c.target ? { target: c.target } : {}),
    ...(c.gone ? { gone: true } : {}),
    ...(c.name ? { name: c.name } : {}),
  };
}

/// The `datalib:` name of each node Datalib makes, by how the tree route
/// spells it (`libraryNodes.json`, which the route reads too).
export function fixedName(spelling: keyof typeof LIBRARY_NODES): string {
  return writeNode(LIBRARY_NODES[spelling]);
}

/// The Library rooted at Manage, which shows the Sources table: the pin
/// that holds what the Sources card did, and what "Open Sources" shows.
export const MANAGE_CARD = librarySource({ root: fixedName("manage:"), name: "Manage" });

/// What the menu entry that shows a thing where it lives says: the place
/// `realpath` would name for it, a link followed to what it names.
export const LOCATE_LABEL = "Show in canonical location";

/// A thing asked to be shown where it lives, held in this page's memory
/// until the whole Library takes it: the tab already open may not have
/// drawn its card yet, and one that has not hears no `card.reopened`.
/// One the Library is opened for takes it at once, so an older one was
/// never taken and is dropped rather than shown on the next open.
let askedToLocate: { name: string; at: number } | null = null;
const TAKEN_WITHIN_MS = 10_000;

export function askToLocate(name: string, now = Date.now()): void {
  askedToLocate = { name, at: now };
}

/// The thing waiting to be shown where it lives, once.
export function takeLocateAsk(now = Date.now()): string | null {
  const ask = askedToLocate;
  askedToLocate = null;
  return ask && now - ask.at <= TAKEN_WITHIN_MS ? ask.name : null;
}

/// The tree route's node a `datalib:` name is: a source's group, a step,
/// or a node or a document by its uuid. Null for any other name.
export function nodeOfName(name: string): string | null {
  const entity = entityFromUri(name);
  if (entity) {
    if (!GROUP_ID.test(entity.id)) return null;
    return `${entity.kind === "group" ? GROUP_NODE : STEP_NODE}${entity.id}`;
  }
  return parseNode(name) ?? parseDoc(name)?.page ?? null;
}

/// The tree route's node a `datalib:` name is, for a Library card rooted
/// there: a source's group, or a node by its uuid (a place, a folder or
/// link of Home, a node Datalib makes). Null for any other name.
export function rootNodeOf(root: string): string | null {
  const entity = entityFromUri(root);
  if (entity?.kind === "group")
    return GROUP_ID.test(entity.id) ? `${GROUP_NODE}${entity.id}` : null;
  return parseNode(root);
}

/// A Library card's arguments, as card source gave them, or why they will
/// not do: `root` goes into a request, so it is taken only as a name
/// `rootNodeOf` reads.
export function libraryCardProps(opts: Partial<LibraryOpts> | undefined): {
  root: string | null;
  name: string | null;
  reveal: string | null;
} {
  const root = opts?.root;
  if (root !== undefined && (typeof root !== "string" || rootNodeOf(root) === null)) {
    throw new Error(
      'libraryTreeView roots the tree at a source or a node by its name: libraryTreeView({ root: "datalib:node/<uuid>" })',
    );
  }
  const reveal = opts?.reveal;
  if (reveal !== undefined && (typeof reveal !== "string" || nodeOfName(reveal) === null)) {
    throw new Error(
      'libraryTreeView shows a source, a step, a node or a document where it lives, by its name: libraryTreeView({ reveal: "datalib:node/<uuid>" })',
    );
  }
  return {
    root: root ?? null,
    name: typeof opts?.name === "string" ? opts.name : null,
    reveal: reveal ?? null,
  };
}

/// Home, the person's own part of the tree: the folders they made and the
/// links in them (datalib/backend/home/README.md).
export const HOME_NODE = "home:";

/// A folder or a link of Home where it lives, not as seen through a link
/// to the folder it is in: what a person can rename, move and remove.
export function isHomeEntry(n: TreeNode): boolean {
  return n.home === true && n.node === undefined;
}

/// Home itself or one of its folders, where it lives: what takes new
/// folders and links.
export function isHomeFolder(n: TreeNode): boolean {
  return n.id === HOME_NODE || (isHomeEntry(n) && n.target === undefined);
}

/// The `datalib:` name a link to `n` carries, a pin of it opens and a drag
/// of it carries: the one the tree route says it is called by, and for a
/// link of Home what it names. Null for what has none: an applet, a
/// contact label.
export function nameOf(n: TreeNode): string | null {
  return (n.home ? n.target : undefined) ?? n.name ?? null;
}

/// The name a link may point at, from text a drag carried (a
/// `text/uri-list`'s first link, or a chip's own href); null for any
/// other text. The kinds the Home store takes: a group, a step, a node,
/// a document.
export function linkTargetOf(text: string): string | null {
  const first = text
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find((l) => l !== "" && !l.startsWith("#"));
  if (!first) return null;
  const entity = entityFromUri(first);
  if (entity) return GROUP_ID.test(entity.id) ? first : null;
  return parseNode(first) || parseDoc(first) ? first : null;
}

/// What dropping `dragged` on `target` does: a folder of Home's own moves
/// in; anything else with a name gets a link there, called what it is
/// called now. Null when it cannot land there: only Home and its folders
/// take a drop, and a folder never goes into itself.
export type Drop =
  | { op: "move"; uuid: string; parent: string | null }
  | { op: "link"; target: string; name: string; parent: string | null };

export function dropOn(target: TreeNode | null, dragged: TreeNode[]): Drop[] | null {
  if (!target || !isHomeFolder(target) || dragged.length === 0) return null;
  const parent = target.id === HOME_NODE ? null : target.id;
  const drops: Drop[] = [];
  for (const n of dragged) {
    if (isHomeEntry(n)) {
      if (n.id === parent) return null;
      drops.push({ op: "move", uuid: n.id, parent });
      continue;
    }
    const name = nameOf(n);
    if (!name) return null;
    drops.push({ op: "link", target: name, name: n.label, parent });
  }
  return drops;
}

/// Your contacts' place in the tree, ahead of the sources: its labels are
/// its children, as an address book's groups are. Picking it lists your
/// contacts beside the tree; picking a label, those that carry it.
export const CONTACTS_NODE = "contacts:";
const LABEL_NODE = "contacts:label:";

/// What a node of your contacts lists: every contact (`label: null`), or
/// those carrying one label. Null for a node of a source.
export function contactsNodeOf(id: string): { label: string | null } | null {
  if (id === CONTACTS_NODE) return { label: null };
  return id.startsWith(LABEL_NODE) ? { label: id.slice(LABEL_NODE.length) } : null;
}

const GROUP_NODE = "source:";
const STEP_NODE = "step:";
const APPLET_NODE = "applet:";
const MANAGED_APPLET_NODE = "manage:applet:";

/// The cards the Manage entries show, by their node. Manage itself shows
/// the Sources table, so that a pin of Manage opens on it.
const MANAGE_PANES: Record<string, string> = {
  "manage:": SOURCES_CARD,
  "manage:sources": SOURCES_CARD,
  "manage:packages": "sourcesView({ packages: true })",
  "manage:config": "configView()",
};

/// The chip a node of the tree is drawn as: a group as its own and a step
/// as its own (docs/dev/chips.md § "A group or a step"), a place as its
/// node's (§ "A node"). Null for the rest, which draw as text: an area,
/// an entry under Manage, Contacts and its labels, an applet.
export type TreeChip =
  | { kind: "group" | "step"; uri: string; shown: string; mark: string | null }
  | { kind: "node"; id: string; name: string; nodeKind: string; doc: string | null };

export function treeChip(node: TreeNode): TreeChip | null {
  if (node.home) return node.target && !node.gone ? linkChip(node.target, node.label) : null;
  const route = routeOf(node);
  const named = (prefix: string) => (route.startsWith(prefix) ? route.slice(prefix.length) : null);
  const group = named(GROUP_NODE);
  if (group !== null) {
    if (!GROUP_ID.test(group)) return null;
    return {
      kind: "group",
      uri: uriFromEntity("group", group),
      shown: node.label,
      mark: node.mark ?? null,
    };
  }
  const step = named(STEP_NODE);
  if (step !== null) {
    if (!GROUP_ID.test(step)) return null;
    return { kind: "step", uri: uriFromEntity("step", step), shown: node.label, mark: null };
  }
  if (!isUuid(route)) return null;
  return {
    kind: "node",
    id: route,
    name: node.label,
    nodeKind: node.kind ?? "",
    doc: node.doc ?? null,
  };
}

/// A link of Home drawn as the chip of what it names.
function linkChip(target: string, shown: string): TreeChip | null {
  const entity = entityFromUri(target);
  if (entity) return { kind: entity.kind, uri: target, shown, mark: null };
  const node = parseNode(target);
  if (node) return { kind: "node", id: node, name: shown, nodeKind: "", doc: null };
  const doc = parseDoc(target);
  if (doc) return { kind: "node", id: doc.page, name: shown, nodeKind: "", doc: doc.page };
  return null;
}

/// The node of the tree route a link's target is, as a pane shows it.
function targetOpts(target: string, name: string): NodeViewOpts | null {
  const entity = entityFromUri(target);
  if (entity)
    return { node: `${entity.kind === "group" ? GROUP_NODE : STEP_NODE}${entity.id}`, name };
  const node = parseNode(target);
  if (node) return { node, name };
  const doc = parseDoc(target);
  return doc ? { node: doc.page, name, doc: doc.page } : null;
}

/// The card a node shows beside the tree, and opens as a card of its own:
/// a group its source card, a step that card's Sync tab at its section,
/// an applet its screen, a Manage entry its table or file, a place its
/// node card. Null for a node that only holds others: an area,
/// Comparisons, Indexes, an applet with no screen.
export function paneSource(opts: Shown): string | null {
  if (opts.folder) return null;
  const id = opts.node;
  const named = (prefix: string) => (id.startsWith(prefix) ? id.slice(prefix.length) : null);
  const contacts = contactsNodeOf(id);
  if (contacts) return contactsSource(contacts.label);
  const group = named(GROUP_NODE);
  if (group !== null) return sourceSource({ group });
  const step = named(STEP_NODE);
  if (step !== null) {
    return sourceSource({ group: step.split("/")[0], step, tab: "sync" });
  }
  const applet = named(MANAGED_APPLET_NODE) ?? named(APPLET_NODE);
  if (applet !== null) return appletBrowseSource(applet);
  if (id in MANAGE_PANES) return MANAGE_PANES[id];
  return isUuid(id) ? nodeSource(opts) : null;
}

/// What the tree opens onto the first time, before anything was opened in
/// it: the sources.
export const FIRST_OPEN = { expanded: ["sources:"] };

/// What each way of picking a node in the tree does: `pane` shows it
/// beside the tree, `card` opens its chip's card, as a chip's double-click
/// does everywhere. One table, so it can become a setting.
export const TREE_PICKS = {
  select: "pane",
  enter: "pane",
  doubleClickOnChip: "card",
  doubleClickElsewhere: "pane",
} as const satisfies Record<string, "pane" | "card">;

/// What a node's card holds its search to: what is directly in a place, or
/// the whole of a source.
export function scopeOf(node: string): string {
  return node.startsWith("source:")
    ? filterToken("source", node.slice("source:".length), false)
    : filterToken("at", node, false);
}

/// What the pane beside the tree shows: a node as a node card takes it,
/// or a folder of Home, which only holds what is under it in the tree.
export type Shown = NodeViewOpts & { folder?: true };

/// What the pane shows for a node of the tree: a link shows what it
/// names, a folder of Home nothing of its own.
export function nodeOpts(node: TreeNode): Shown {
  if (node.home && node.target === undefined) {
    return { node: routeOf(node), name: node.label, folder: true };
  }
  if (node.home && node.target) {
    return (
      targetOpts(node.target, node.label) ?? { node: routeOf(node), name: node.label, folder: true }
    );
  }
  return { node: routeOf(node), name: node.label, ...(node.doc ? { doc: node.doc } : {}) };
}

/// A node card's arguments, as card source gave them, or why they will
/// not do. `node` goes into a request's path and `doc` names a document
/// to read, so each is taken only in the one shape it has.
export function nodeCardProps(opts: Partial<NodeViewOpts> | undefined): {
  node: string;
  name: string | null;
  doc: string | null;
} {
  if (!isNodeId(opts?.node)) {
    throw new Error(
      'nodeView needs the node it shows, by uuid or as "source:<group id>": nodeView({ node: "<uuid>" })',
    );
  }
  const doc = opts.doc ?? null;
  if (doc !== null && !isUuid(doc)) {
    throw new Error(
      'nodeView takes the document a node is by its uuid: nodeView({ node, doc: "<uuid>" })',
    );
  }
  return { node: opts.node, name: typeof opts.name === "string" ? opts.name : null, doc };
}

/// The card a pin of `n` opens: the Library rooted at it, called what it
/// is called. Null for a node no card can be rooted at (a step).
export function pinOf(n: TreeNode): { source: string; name: string } | null {
  const root = nameOf(n);
  if (!root || rootNodeOf(root) === null) return null;
  return { source: librarySource({ root, name: n.label }), name: n.label };
}

/// What the tree's menu adds after a chip's own entries: a new folder in
/// Home or one of its folders; renaming and removing a folder or a link
/// where it lives; a link in Home to anything with a name; and pinning
/// anything a Library card can be rooted at.
export type TreeAction = "new-folder" | "rename" | "remove" | "add-to-home" | "pin";
const TREE_ACTION = "tree:";
const TREE_ACTIONS: readonly TreeAction[] = [
  "new-folder",
  "rename",
  "remove",
  "add-to-home",
  "pin",
];

export function treeMenu(node: TreeNode): MenuItem[] {
  const out: MenuItem[] = [];
  const item = (action: TreeAction, label: string, danger = false) =>
    out.push({ id: `${TREE_ACTION}${action}`, label, ...(danger ? { danger } : {}) });
  if (isHomeFolder(node)) item("new-folder", "New folder…");
  if (isHomeEntry(node)) {
    item("rename", "Rename…");
    item("remove", node.target === undefined ? "Remove folder" : "Remove link", true);
  } else if (nameOf(node)) {
    item("add-to-home", "Add a link to Home");
  }
  if (pinOf(node)) item("pin", "Pin to sidebar");
  if (out.length) out[0] = { ...out[0], separator: true };
  return out;
}

/// The tree action a menu entry's id names, or null for a chip's own.
export function treeActionOf(id: string): TreeAction | null {
  if (!id.startsWith(TREE_ACTION)) return null;
  const action = id.slice(TREE_ACTION.length);
  return TREE_ACTIONS.find((a) => a === action) ?? null;
}
