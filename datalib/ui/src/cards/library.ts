// The Library card's decisions, apart from what draws them: what a level
// of the tree holds, how it is ordered, what a node opens and what its card
// searches (cards/LibraryCard.ce.vue, cards/libs/nodeView.ts).
import type { LibraryChild } from "@/api";
import { filterToken } from "@/grid/query";
import { isUuid } from "@/uri";
import {
  appletBrowseSource,
  contactsSource,
  nodeSource,
  sourceSource,
  type NodeViewOpts,
} from "./cardSources";
import { uriFromEntity } from "./chipLinks";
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
  id: string;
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
};

/// A node as the tree route answers it, as `<vs-tree>` draws it. What each
/// level holds and its order are the route's (`library.rs` in the
/// `unified_grid_and_search_index` applet).
export function treeNode(c: LibraryChild): TreeNode {
  return {
    id: c.id,
    label: c.label,
    hasChildren: c.has_children,
    ...(c.kind ? { kind: c.kind } : {}),
    ...(c.description ? { description: c.description } : {}),
    ...(c.doc ? { doc: c.doc } : {}),
    ...(c.mark ? { mark: c.mark } : {}),
  };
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

/// The cards the Manage entries show, by their node.
const MANAGE_PANES: Record<string, string> = {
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
  const named = (prefix: string) =>
    node.id.startsWith(prefix) ? node.id.slice(prefix.length) : null;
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
  if (!isUuid(node.id)) return null;
  return {
    kind: "node",
    id: node.id,
    name: node.label,
    nodeKind: node.kind ?? "",
    doc: node.doc ?? null,
  };
}

/// The card a node shows beside the tree, and opens as a card of its own:
/// a group its source card, a step that card's Sync tab at its section,
/// an applet its screen, a Manage entry its table or file, a place its
/// node card. Null for a node that only holds others: an area,
/// Comparisons, Indexes, an applet with no screen.
export function paneSource(opts: NodeViewOpts): string | null {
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

/// What a node card shows for a node of the tree.
export function nodeOpts(node: TreeNode): NodeViewOpts {
  return { node: node.id, name: node.label, ...(node.doc ? { doc: node.doc } : {}) };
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
