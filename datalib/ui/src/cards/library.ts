// The Library card's decisions, apart from what draws them: what a level
// of the tree holds, how it is ordered, what a node opens and what its card
// searches (cards/LibraryCard.ce.vue, cards/libs/nodeView.ts).
import type { LibraryChild } from "@/api";
import { filterToken } from "@/grid/query";
import {
  isConfigId,
  isUuid,
  parseApplet,
  parseContact,
  parseDoc,
  parseGroup,
  parseHandle,
  parseNode,
  parseStep,
  writeApplet,
  writeGroup,
  writeNode,
} from "@/uri";
import {
  appletBrowseSource,
  contactSubject,
  librarySource,
  nodeSource,
  personSource,
  sourceSource,
  type LibraryOpts,
  type NodeViewOpts,
} from "./cardSources";
import { LIBRARY_AREAS } from "@/generated/libraryAreas";
import { annotationsSource, MARK } from "./annotations";
import type { MenuItem } from "./chipActions";
import { SOURCES_CARD } from "./sourcesAsk";

/// The `datalib:` name a node card shows: a place's (`datalib:node/…`) or
/// a source's top (`datalib:group/…`). A layout saved by Datalib 0.56 to
/// 0.58 names it the way those builds wrote it, a bare uuid or
/// `source:<group id>`, and such a tab still opens: it is read here and
/// nowhere else, and nothing writes it. Null for anything else: a card's
/// arguments come from whoever wrote its source, and this one goes into a
/// search.
export function nodeCardName(node: unknown): string | null {
  if (typeof node !== "string") return null;
  if (parseGroup(node) !== null || parseNode(node) !== null) return node;
  const group = node.startsWith("source:") ? node.slice("source:".length) : null;
  if (group !== null) return isConfigId(group) ? writeGroup(group) : null;
  return isUuid(node) ? writeNode(node) : null;
}

/// One node of the tree, as `<vs-tree>` draws it.
export type TreeNode = {
  /// Its id in the tree: the names from the tree's top down to it, as a
  /// file's path is, so a node shown in two places (an applet under
  /// Applets and under Manage, a place under a link to it) is two rows.
  id: string;
  /// The `datalib:` name it is called by: what the tree route is asked
  /// for to open it, a link to it names and a pin of it opens.
  name: string;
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
  /// The source whose data this node is, or a link names, by its group id:
  /// the node is drawn as that group's chip.
  source?: string;
  /// A folder or a link a person keeps under Home.
  home?: boolean;
  /// What a link names.
  target?: string;
  /// A link whose target the library no longer has.
  gone?: boolean;
  /// Seen through a link of Home, not where it lives.
  viaLink?: true;
  /// A label a person made, which the Annotations applet places under its
  /// node: the label's uuid.
  annotationLabel?: string;
};

/// The contacts applet's node: the Contacts tab is the tree pinned there.
export const CONTACTS_APPLET = writeApplet("datalib_contacts");

/// The Annotations applet's node, under which it places a person's labels.
export const ANNOTATIONS_NODE = writeApplet("datalib_annotations");

/// A node as the tree route answers it under `parent`, as `<vs-tree>`
/// draws it. What each level holds and its order are the route's
/// (`library.rs` in the `unified_grid_and_search_index` applet).
export function treeNode(c: LibraryChild, parent: TreeNode | null = null): TreeNode {
  const viaLink = parent !== null && (parent.target !== undefined || parent.viaLink === true);
  return {
    id: parent ? `${parent.id}>${c.name}` : c.name,
    name: c.name,
    label: c.annotation_label ? `${MARK} ${c.label}` : c.label,
    hasChildren: c.has_children,
    ...(c.kind ? { kind: c.kind } : {}),
    ...(c.description ? { description: c.description } : {}),
    ...(c.doc ? { doc: c.doc } : {}),
    ...(c.mark ? { mark: c.mark } : {}),
    ...(c.source ? { source: c.source } : {}),
    ...(c.home ? { home: true } : {}),
    ...(c.target ? { target: c.target } : {}),
    ...(c.gone ? { gone: true } : {}),
    ...(viaLink ? { viaLink: true as const } : {}),
    ...(c.annotation_label ? { annotationLabel: parseNode(c.name) ?? "" } : {}),
  };
}

/// The `datalib:` name of each area of the tree Datalib makes, by its key
/// (`datalib_uri::library::Area`, from which it is generated).
export function areaName(key: keyof typeof LIBRARY_AREAS): string {
  return LIBRARY_AREAS[key];
}

const AREAS: ReadonlySet<string> = new Set(Object.values(LIBRARY_AREAS));

/// Whether `name` is one of the areas Datalib makes.
export function isArea(name: string): boolean {
  return AREAS.has(name);
}

/// The Library rooted at Manage, which shows the Sources table: the pin
/// that holds what the Sources card did, and what "Open Sources" shows.
export const MANAGE_CARD = librarySource({ root: areaName("manage"), name: "Manage" });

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

/// Whether `name` names a node of the tree, as the tree route takes one:
/// a group, a step, an applet, a node, a document (its page's node), or
/// one of your contacts.
export function isTreeName(name: string): boolean {
  return (
    parseGroup(name) !== null ||
    parseStep(name) !== null ||
    parseApplet(name) !== null ||
    parseNode(name) !== null ||
    parseDoc(name) !== null ||
    parseContact(name) !== null
  );
}

/// Whether a link of Home may name `name`: a node of the tree, or a
/// handle, which lives nowhere in it.
export function isLinkName(name: string): boolean {
  return isTreeName(name) || parseHandle(name) !== null;
}

/// Whether a Library card can be rooted at `root`: a group, an applet or
/// a node, which can hold others.
export function isRootName(root: string): boolean {
  return parseGroup(root) !== null || parseApplet(root) !== null || parseNode(root) !== null;
}

/// A Library card's arguments, as card source gave them, or why they will
/// not do: each goes into a request, so it is taken only as a name.
export function libraryCardProps(opts: Partial<LibraryOpts> | undefined): {
  root: string | null;
  name: string | null;
  reveal: string | null;
} {
  const root = opts?.root;
  if (root !== undefined && (typeof root !== "string" || !isRootName(root))) {
    throw new Error(
      'libraryTreeView roots the tree at a source, an applet or a node by its name: libraryTreeView({ root: "datalib:node/<uuid>" })',
    );
  }
  const reveal = opts?.reveal;
  if (reveal !== undefined && (typeof reveal !== "string" || !isTreeName(reveal))) {
    throw new Error(
      'libraryTreeView shows a source, a step, an applet, a node or a document where it lives, by its name: libraryTreeView({ reveal: "datalib:node/<uuid>" })',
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
export const HOME = areaName("home");

/// A folder or a link of Home where it lives, not as seen through a link
/// to the folder it is in: what a person can rename, move and remove.
export function isHomeEntry(n: TreeNode): boolean {
  return n.home === true && n.viaLink !== true;
}

/// Home itself or one of its folders, where it lives: what takes new
/// folders and links.
export function isHomeFolder(n: TreeNode): boolean {
  return n.name === HOME || (isHomeEntry(n) && n.target === undefined);
}

/// The uuid a folder or link of Home is kept by in its store.
export function homeUuid(n: TreeNode): string | null {
  return n.home ? parseNode(n.name) : null;
}

/// The `datalib:` name a link to `n` carries, a pin of it opens and a drag
/// of it carries: its own, and for a link of Home what it names.
export function nameOf(n: TreeNode): string {
  return (n.home ? n.target : undefined) ?? n.name;
}

/// The name a link may point at, from text a drag carried (a
/// `text/uri-list`'s first link, or a chip's own href); null for any
/// other text.
export function linkTargetOf(text: string): string | null {
  const first = text
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find((l) => l !== "" && !l.startsWith("#"));
  return first && isLinkName(first) ? first : null;
}

/// What dropping `dragged` on `target` does: a folder of Home's own moves
/// in; anything else gets a link there, called what it is called now.
/// Null when it cannot land there: only Home and its folders take a drop,
/// and a folder never goes into itself.
export type Drop =
  | { op: "move"; uuid: string; parent: string | null }
  | { op: "link"; target: string; name: string; parent: string | null };

export function dropOn(target: TreeNode | null, dragged: TreeNode[]): Drop[] | null {
  if (!target || !isHomeFolder(target) || dragged.length === 0) return null;
  const parent = target.name === HOME ? null : homeUuid(target);
  const drops: Drop[] = [];
  for (const n of dragged) {
    const uuid = isHomeEntry(n) ? homeUuid(n) : null;
    if (uuid) {
      if (uuid === parent) return null;
      drops.push({ op: "move", uuid, parent });
      continue;
    }
    drops.push({ op: "link", target: nameOf(n), name: n.label, parent });
  }
  return drops;
}

/// The cards the Manage entries show, by their name. Manage itself shows
/// the Sources table, so that a pin of Manage opens on it.
const MANAGE_PANES: Record<string, string> = {
  [areaName("manage")]: SOURCES_CARD,
  [areaName("manage/sources")]: SOURCES_CARD,
  [areaName("manage/packages")]: "sourcesView({ packages: true })",
  [areaName("manage/config")]: "configView()",
};

/// The chip a node of the tree is drawn as: a group as its own and a step
/// as its own (docs/dev/chips.md § "A group or a step"), a source's data as
/// its group's, a place as its node's (§ "A node"), a link of Home as what
/// it names'. Null for the rest, which draw as text: an area, an applet, a
/// contact label, a folder of Home, a link to what is gone.
export type TreeChip =
  | { kind: "group" | "step"; uri: string; shown: string; mark: string | null }
  | { kind: "node"; id: string; name: string; nodeKind: string; doc: string | null };

export function treeChip(node: TreeNode): TreeChip | null {
  if (node.gone) return null;
  if (node.source !== undefined) {
    return {
      kind: "group",
      uri: writeGroup(node.source),
      shown: node.label,
      mark: node.mark ?? null,
    };
  }
  if (node.home) return node.target ? linkChip(node.target, node.label) : null;
  if (node.annotationLabel !== undefined) return null;
  return chipOfName(node.name, node.label, node.mark ?? null, node.kind ?? "", node.doc ?? null);
}

/// The chip a name is drawn as, for a node or a link to one.
function chipOfName(
  name: string,
  shown: string,
  mark: string | null,
  nodeKind: string,
  doc: string | null,
): TreeChip | null {
  if (parseGroup(name) !== null) return { kind: "group", uri: name, shown, mark };
  if (parseStep(name) !== null) return { kind: "step", uri: name, shown, mark: null };
  const node = parseNode(name);
  if (node && !isArea(name)) return { kind: "node", id: node, name: shown, nodeKind, doc };
  return null;
}

/// A link of Home drawn as the chip of what it names.
function linkChip(target: string, shown: string): TreeChip | null {
  const doc = parseDoc(target);
  if (doc) return { kind: "node", id: doc.page, name: shown, nodeKind: "", doc: doc.page };
  return chipOfName(target, shown, null, "", null);
}

/// The card a node shows beside the tree, and opens as a card of its own:
/// a source's data its source card, a group that card's Sync tab, a step
/// that tab at its section,
/// an applet its screen, a person's label what is filed under it, a
/// Manage entry its table or file, a place its node card, a contact or a
/// handle the person's page. Null for a node that only holds others: an
/// area, Comparisons, Indexes, an applet with no screen, a folder of Home.
export function paneSource(opts: Shown): string | null {
  if (opts.folder) return null;
  if (opts.annotationLabel !== undefined) return annotationsSource({ label: opts.annotationLabel });
  if (opts.source !== undefined) return sourceSource({ group: opts.source });
  const name = opts.node;
  const group = parseGroup(name);
  if (group !== null) return sourceSource({ group, tab: "sync" });
  const step = parseStep(name);
  if (step !== null) return sourceSource({ group: step.split("/")[0], step, tab: "sync" });
  const applet = parseApplet(name);
  if (applet !== null) return appletBrowseSource(applet);
  if (name in MANAGE_PANES) return MANAGE_PANES[name];
  const contact = parseContact(name);
  if (contact !== null) return personSource(contactSubject(contact));
  const handle = parseHandle(name);
  if (handle !== null) return personSource(handle);
  const node = isArea(name) ? null : parseNode(name);
  return node ? nodeSource({ node: name, name: opts.name ?? null, doc: opts.doc ?? null }) : null;
}

/// What the tree opens onto the first time, before anything was opened in
/// it: Data, each source's data.
export const FIRST_OPEN = { expanded: [areaName("sources")] };

/// What each way of picking a node in the tree does: `pane` shows it
/// beside the tree, `card` opens its chip's card, as a chip's double-click
/// does everywhere. One table, so it can become a setting.
export const TREE_PICKS = {
  select: "pane",
  enter: "pane",
  doubleClickOnChip: "card",
  doubleClickElsewhere: "pane",
} as const satisfies Record<string, "pane" | "card">;

/// What a node's card holds its search to, in the search's own words:
/// what is directly in a place (`at:`), or the whole of a source
/// (`source:`).
export function scopeOf(name: string): string {
  const group = parseGroup(name);
  return group !== null
    ? filterToken("source", group, false)
    : filterToken("at", parseNode(name) ?? "", false);
}

/// What the pane beside the tree shows, by the node's name: what a node
/// card takes, a folder of Home (which only holds what is under it), a
/// person's label (what is filed under it), or a source's data (its
/// source's card).
export type Shown = {
  node: string;
  name?: string | null;
  doc?: string | null;
  folder?: true;
  annotationLabel?: string;
  source?: string;
};

/// What the pane shows for a node of the tree: a link shows what it
/// names, a folder of Home nothing of its own.
export function nodeOpts(node: TreeNode): Shown {
  if (node.home && node.target === undefined) {
    return { node: node.name, name: node.label, folder: true };
  }
  if (node.source !== undefined) {
    return {
      node: node.home && node.target ? node.target : node.name,
      name: node.label,
      source: node.source,
    };
  }
  if (node.home && node.target) {
    const doc = parseDoc(node.target);
    return doc
      ? { node: writeNode(doc.page), name: node.label, doc: doc.page }
      : { node: node.target, name: node.label };
  }
  if (node.annotationLabel !== undefined) {
    return { node: node.name, name: node.label, annotationLabel: node.annotationLabel };
  }
  return { node: node.name, name: node.label, ...(node.doc ? { doc: node.doc } : {}) };
}

/// What the pane shows once the tree is opened down to `at`, where
/// something the tree does not list lives: `open` is its name, as the
/// path route answers it (a thread at its place, a contact in the
/// contacts app); with none, `at` itself.
export function shownAt(at: TreeNode, open: string | undefined): Shown {
  if (open === undefined) return nodeOpts(at);
  const doc = parseDoc(open);
  if (doc) return { node: at.name, name: at.label, doc: doc.page };
  return { node: open };
}

/// A node card's arguments, as card source gave them, or why they will
/// not do. `node` goes into a search and `doc` names a document to read,
/// so each is taken only in the one shape it has.
export function nodeCardProps(opts: Partial<NodeViewOpts> | undefined): {
  node: string;
  name: string | null;
  doc: string | null;
} {
  const node = nodeCardName(opts?.node);
  if (node === null) {
    throw new Error(
      'nodeView needs the node it shows, by its name: nodeView({ node: "datalib:node/<uuid>" }) or nodeView({ node: "datalib:group/<id>" })',
    );
  }
  const doc = opts?.doc ?? null;
  if (doc !== null && !isUuid(doc)) {
    throw new Error(
      'nodeView takes the document a node is by its uuid: nodeView({ node, doc: "<uuid>" })',
    );
  }
  return { node, name: typeof opts?.name === "string" ? opts.name : null, doc };
}

/// The card a pin of `n` opens: the Library rooted at it, called what it
/// is called. Null for a node no card can be rooted at (a step).
export function pinOf(n: TreeNode): { source: string; name: string } | null {
  const root = nameOf(n);
  if (!isRootName(root)) return null;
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
  } else if (node.name !== HOME) {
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
