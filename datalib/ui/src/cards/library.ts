// The Library tree.s decisions, apart from what draws them: what a level
// of the tree holds, how it is ordered, what a node opens and what its card
// searches (cards/LibraryCard.ce.vue, cards/libs/nodeView.ts).
import type { LibraryChild, NamedPerson } from "@/api";
import { filterToken, queryWords, unquoteValue } from "@/grid/query";
import { DEFAULT_QUERY } from "./searchDefaults";
import {
  isUuid,
  parseApplet,
  parseContact,
  parseHandle,
  parseNode,
  uuidAtEnd,
  writeApplet,
  writeContact,
  writeHandle,
  writeNode,
} from "@/uri";
import { entries, entryKey, type ConfigEntry } from "./entities";
import {
  appletBrowseSource,
  contactSubject,
  documentSource,
  nodeSource,
  personSource,
  sourceSource,
  type NodeViewOpts,
} from "./cardSources";
import { LIBRARY_AREAS } from "@/generated/libraryAreas";
import { annotationsSource, MARK } from "./annotations";
import type { MenuItem } from "@/grid/menu";
import { SOURCES_CARD } from "./sourcesAsk";
import { parseCardSource } from "./cardCall";
import { DATA, viewsOf } from "./nodeViews";
import type { ViewId } from "./viewOrder";

/// The `datalib:` name a node card shows, `datalib:node/<uuid>`; null for
/// anything else: a card's arguments come from whoever wrote its source,
/// and this one goes into a search.
export function nodeCardName(node: unknown): string | null {
  return typeof node === "string" && parseNode(node) !== null ? node : null;
}

/// One node of the tree, as `<vs-tree>` draws it.
export type TreeNode = {
  /// Its id in the tree: the names from the tree's top down to it, as a
  /// file's path is, so a node shown in two places (an applet under
  /// Applets and under Manage, a place under a link to it) is two rows.
  id: string;
  /// The `datalib:` name it is called by: what the tree route is asked
  /// for to open it, and what a link to it names.
  name: string;
  label: string;
  /// An image's URL, drawn before the label: a source's mark.
  icon?: string;
  /// What the node is ("Slack Channel"), for its chip; not `kind`, which
  /// `<vs-tree>` would draw after the label.
  nodeKind?: string;
  description?: string;
  /// How many rows are below it, at any depth: what `under:` it finds
  /// besides itself. Drawn at the row's right edge.
  count?: number;
  hasChildren: boolean;
  /// The document the place, or what a link of Home names, is, when it is
  /// one: a Notion page, a contact group's card.
  doc?: string;
  /// A source's mark, by its icon name: what its chip leads with until the
  /// server says what the source is now.
  mark?: string;
  /// The source whose data this node is, or a link names, by its group id:
  /// the node is drawn as that group's chip.
  source?: string;
  /// That group's node, as its chip names it.
  sourceNode?: string;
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
  /// The group of the config this node is, or a link names, by its id.
  group?: string;
  /// The step of the config this node is, or a link names, by its id.
  step?: string;
  /// Who a conversation with no name of its own is named after: its chip
  /// is titled by what each is called now.
  people?: NamedPerson[];
};

/// The contacts applet's node.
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
    ...(c.kind ? { nodeKind: c.kind } : {}),
    ...(c.description ? { description: c.description } : {}),
    ...(c.items !== undefined ? { count: c.items } : {}),
    ...(c.doc ? { doc: c.doc } : {}),
    ...(c.mark ? { mark: c.mark } : {}),
    ...(c.source ? { source: c.source } : {}),
    ...(c.source_node ? { sourceNode: c.source_node } : {}),
    ...(c.home ? { home: true } : {}),
    ...(c.target ? { target: c.target } : {}),
    ...(c.gone ? { gone: true } : {}),
    ...(viaLink ? { viaLink: true as const } : {}),
    ...(c.annotation_label ? { annotationLabel: parseNode(c.name) ?? "" } : {}),
    ...(c.group ? { group: c.group } : {}),
    ...(c.step ? { step: c.step } : {}),
    ...(c.people?.length ? { people: c.people } : {}),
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

/// What the menu entry that shows a thing where it lives says: the place
/// `realpath` would name for it, a link followed to what it names.
export const LOCATE_LABEL = "Show in canonical location";

/// Whether `name` names a node of the tree, as the tree route takes one:
/// an applet, a node (a page, a group or a step among them), or one of
/// your contacts.
export function isTreeName(name: string): boolean {
  return parseApplet(name) !== null || parseNode(name) !== null || parseContact(name) !== null;
}

/// Whether a link of Home may name `name`: a node of the tree, or a
/// handle, which lives nowhere in it.
export function isLinkName(name: string): boolean {
  return isTreeName(name) || parseHandle(name) !== null;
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

/// The `datalib:` name a link to `n` carries and a drag
/// of it carries: its own, and for a link of Home what it names.
export function nameOf(n: TreeNode): string {
  return (n.home ? n.target : undefined) ?? n.name;
}

/// What a label is called, without the mark its row is drawn with.
export function labelName(n: TreeNode): string {
  return n.label.slice(MARK.length + 1);
}

/// Whether names may be dropped on `n`: Home and its folders keep links to
/// them, a label files them.
export function takesNames(n: TreeNode): boolean {
  return isHomeFolder(n) || n.annotationLabel !== undefined;
}

/// What dropping things on a node does. On Home or a folder of it, its own
/// folders and links move in and anything else gets a link there, called
/// what it is called now. On a label, a label goes inside it, to the top on
/// the app's own node, and anything else is filed under it.
export type Drop =
  | { op: "move"; uuid: string; parent: string | null }
  | { op: "link"; target: string; name: string; parent: string | null }
  | { op: "nest"; label: string; parent: string | null }
  | { op: "file"; target: string; name: string; label: string };

/// Null when they cannot land on `target`, and for a folder or a label
/// dropped on itself.
export function dropOn(target: TreeNode | null, dragged: TreeNode[]): Drop[] | null {
  if (!target || dragged.length === 0) return null;
  const label = target.annotationLabel;
  if (label !== undefined || target.name === ANNOTATIONS_NODE) {
    const labels = dragged.flatMap((n) => n.annotationLabel ?? []);
    if (labels.length === dragged.length) {
      if (labels.some((l) => l === label)) return null;
      return labels.map((l) => ({ op: "nest", label: l, parent: label ?? null }));
    }
    if (labels.length > 0) return null;
  }
  if (!takesNames(target)) return null;
  const parent = target.name === HOME ? null : homeUuid(target);
  const drops: Drop[] = [];
  for (const n of dragged) {
    const uuid = label === undefined && isHomeEntry(n) ? homeUuid(n) : null;
    if (uuid) {
      if (uuid === parent) return null;
      drops.push({ op: "move", uuid, parent });
      continue;
    }
    drops.push(...dropNames(target, [{ target: nameOf(n), name: n.label }])!);
  }
  return drops;
}

/// The same for names from outside the tree.
export function dropNames(
  target: TreeNode,
  names: { target: string; name: string }[],
): Drop[] | null {
  const label = target.annotationLabel;
  if (label !== undefined) return names.map((n) => ({ op: "file", ...n, label }));
  if (!isHomeFolder(target)) return null;
  const parent = target.name === HOME ? null : homeUuid(target);
  return names.map((n) => ({ op: "link", ...n, parent }));
}

/// The cards the Manage entries show, by their name. Manage itself shows
/// the Sources table.
/// The views that run a search, so can look for words.
const SEARCHING: readonly ViewId[] = ["list", "table", "map"];

const MANAGE_PANES: Record<string, string> = {
  [areaName("manage")]: SOURCES_CARD,
  [areaName("manage/sources")]: SOURCES_CARD,
  [areaName("manage/packages")]: "packagesView()",
  [areaName("manage/config")]: "configView()",
};

/// The chip a node of the tree is drawn as: a group as its own and a step
/// as its own (docs/dev/chips.md), a source's data as
/// its group's, a place as its node's (§ "A node"), a link of Home as what
/// it names'. Null for the rest, which draw as text: an area, an applet, a
/// contact label, a folder of Home, a link to what is gone.
export type TreeChip =
  | { kind: "group" | "step"; uri: string; shown: string; mark: string | null }
  | {
      kind: "node";
      id: string;
      name: string;
      nodeKind: string;
      doc: string | null;
      people: NamedPerson[];
    };

export function treeChip(node: TreeNode): TreeChip | null {
  if (node.gone) return null;
  if (node.source !== undefined) {
    return node.sourceNode
      ? { kind: "group", uri: node.sourceNode, shown: node.label, mark: node.mark ?? null }
      : null;
  }
  if (node.home) {
    return node.target
      ? chipOfName(node.target, node, node.label, null, "", node.doc ?? null)
      : null;
  }
  if (node.annotationLabel !== undefined) return null;
  return chipOfName(
    node.name,
    node,
    node.label,
    node.mark ?? null,
    node.nodeKind ?? "",
    node.doc ?? null,
    node.people ?? [],
  );
}

/// The chip a name is drawn as, for a node or a link to one: a group's or
/// a step's when the tree says the name is one.
function chipOfName(
  name: string,
  entry: { group?: string; step?: string },
  shown: string,
  mark: string | null,
  nodeKind: string,
  doc: string | null,
  people: NamedPerson[] = [],
): TreeChip | null {
  if (entry.group !== undefined) return { kind: "group", uri: name, shown, mark };
  if (entry.step !== undefined) return { kind: "step", uri: name, shown, mark: null };
  const node = parseNode(name);
  if (node && !isArea(name)) return { kind: "node", id: node, name: shown, nodeKind, doc, people };
  return null;
}

/// The card a node of the tree opens as: Data, a source's data, a place and
/// a document the first of its views (`viewsOf`), or the first that
/// searches when there are words in the toolbar's box (`showing`,
/// `placeQuery`); a heading its document at it; a source's group its card
/// (how it syncs), a step that card at its section, an applet its screen,
/// a person's label what is filed under it, a Manage entry its table or
/// file, a contact or a handle the person's page. Null for a node that
/// only holds others: Bookmarks, Comparisons, Indexes, an applet with no
/// screen, a folder of Bookmarks.
export function paneSource(opts: Shown, showing: string | null = null): string | null {
  if (opts.folder) return null;
  if (opts.annotationLabel !== undefined) return annotationsSource({ label: opts.annotationLabel });
  const name = opts.node;
  const placeName = opts.name ?? null;
  if (opts.group !== undefined) return sourceSource({ group: opts.group });
  if (opts.step !== undefined)
    return sourceSource({ group: opts.step.split("/")[0], step: opts.step });
  const applet = parseApplet(name);
  if (applet !== null) return appletBrowseSource(applet);
  if (name in MANAGE_PANES) return MANAGE_PANES[name];
  const contact = parseContact(name);
  if (contact !== null) return personSource(contactSubject(contact));
  const handle = parseHandle(name);
  if (handle !== null) return personSource(handle);
  const node = isArea(name) && name !== DATA ? null : parseNode(name);
  if (!node) return null;
  const place = { node: name, name: placeName ?? "" };
  const section = opts.section ?? null;
  const q = placeQuery(place, showing);
  const views = viewsOf({ ...opts, name: placeName }, q);
  // Words to look for are searched for under the node, whichever of its
  // views comes first: a document that holds nothing has no such view of
  // its own, and lists where the words are in it.
  if (hasWords(showing)) {
    const searching = views.find((v) => SEARCHING.includes(v.id));
    return searching?.source ?? nodeSource({ node: name, name: placeName, q });
  }
  if (opts.doc && section !== null) return documentSource(opts.doc, section);
  return views[0].source;
}

/// What the tree opens onto the first time, before anything was opened in
/// it: Data, each source's data.
export const FIRST_OPEN = { expanded: [areaName("sources")] };

/// A place of the Library a node card opens on: its `datalib:` name and
/// what it is called.
export type Place = { node: string; name: string };

/// Whether `showing` asks for anything but documents and where to look.
/// Whether a query looks for anything beyond where it looks.
export function hasWords(showing: string | null): boolean {
  return wordsOf(showing).some((w) => w !== DEFAULT_QUERY);
}

/// The term a search holds itself to a place by: the place and everything
/// under it, however deep (`under:`). A source's data is a place like any
/// other, above every node of the source.
export function placeTerm(place: Place): string {
  return filterToken("under", parseNode(place.node) ?? "", false);
}

/// The keys that say where a search looks. A pick of a place replaces
/// them, as a pick of a folder in a file browser replaces the folder.
const WHERE_KEYS: ReadonlySet<string> = new Set(["under", "at", "source"]);

/// What a query asks for, less where it looks.
function wordsOf(query: string | null): string[] {
  return queryWords(query ?? "").filter((w) => {
    const colon = w.indexOf(":");
    return colon <= 0 || !WHERE_KEYS.has(w.slice(0, colon));
  });
}

/// What picking `place` searches: its term first, then what the box held
/// (`showing`) less where that looked, or every document of
/// the place when nothing was. An excluded place (`-under:`) stays out.
export function placeQuery(place: Place, showing: string | null): string {
  const kept = wordsOf(showing);
  return [placeTerm(place), ...(kept.length ? kept : [DEFAULT_QUERY])].join(" ");
}

/// Whether `q` still searches `place`, as the place's card opened on it:
/// a query without its term is a search of its own, under its own crumbs.
export function holdsPlace(q: string, place: Place): boolean {
  return queryWords(q).includes(placeTerm(place));
}

/// The cards whose `q` is a search: its results, and where they are.
const SEARCHES: ReadonlySet<string> = new Set(["searchView", "placesView"]);

/// The node a search is in, by its `datalib:` name: its one `under:` or
/// `at:` term's, for the crumbs over it. Null for a search in none or
/// several, and for any other card.
export function withinOf(source: string): string | null {
  try {
    const call = parseCardSource(source);
    const [opts] = call.args as { q?: unknown }[];
    if (!SEARCHES.has(call.name) || typeof opts?.q !== "string") return null;
    const places = queryWords(opts.q).filter((w) => /^(under|at):/.test(w));
    const id =
      places.length === 1
        ? uuidAtEnd(unquoteValue(places[0]!.slice(places[0]!.indexOf(":") + 1)))
        : null;
    return id ? writeNode(id) : null;
  } catch {
    return null;
  }
}

/// What the pane beside the tree shows, by the node's name: what a node
/// card takes, a folder of Home (which only holds what is under it), or a
/// person's label (what is filed under it).
export type Shown = {
  node: string;
  name?: string | null;
  doc?: string | null;
  /// Where in `doc` the node is, when it is a part of it: a heading.
  section?: string;
  folder?: true;
  annotationLabel?: string;
  /// The group or step of the config the node is, as the tree says.
  group?: string;
  step?: string;
  /// The source whose data the node is.
  source?: string;
  hasChildren?: boolean;
};

/// The document the node `name` is, or is a heading of, and then where.
export function docOf(name: string, doc: string | undefined): Pick<Shown, "doc" | "section"> {
  if (!doc) return {};
  const own = parseNode(name);
  return own !== null && own !== doc ? { doc, section: own } : { doc };
}

/// What the pane shows for a node of the tree: a link shows what it
/// names, a folder of Home nothing of its own.
export function nodeOpts(node: TreeNode): Shown {
  if (node.home && node.target === undefined) {
    return { node: node.name, name: node.label, folder: true };
  }
  const entry = {
    ...(node.group !== undefined ? { group: node.group } : {}),
    ...(node.step !== undefined ? { step: node.step } : {}),
    ...(node.source !== undefined ? { source: node.source } : {}),
    ...(node.hasChildren ? { hasChildren: true } : {}),
  };
  if (node.home && node.target) {
    return {
      node: node.target,
      name: node.label,
      ...entry,
      ...docOf(node.target, node.doc),
    };
  }
  if (node.annotationLabel !== undefined) {
    return { node: node.name, name: node.label, annotationLabel: node.annotationLabel };
  }
  return { node: node.name, name: node.label, ...entry, ...docOf(node.name, node.doc) };
}

/// What the pane shows once the tree is opened down to `at`, where
/// something the tree does not list lives: `open` is its name, as the
/// path route answers it (a thread or a page that is no place, shown as
/// the document at its place; a contact in the contacts app); with none,
/// `at` itself.
export function shownAt(at: TreeNode, open: string | undefined): Shown {
  if (open === undefined) return nodeOpts(at);
  const doc = parseNode(open);
  if (doc) return { node: at.name, name: at.label, doc };
  return { node: open };
}

/// A node card's arguments, as card source gave them, or why they will
/// not do. `node` goes into a search and `doc` names a document to read,
/// so each is taken only in the one shape it has.
export function nodeCardProps(opts: Partial<NodeViewOpts> | undefined): {
  node: string;
  name: string | null;
  doc: string | null;
  section: string | null;
  q: string | null;
} {
  const node = nodeCardName(opts?.node);
  if (node === null) {
    throw new Error(
      'nodeView needs the node it shows, by its name: nodeView({ node: "datalib:node/<uuid>" })',
    );
  }
  const doc = opts?.doc ?? null;
  if (doc !== null && !isUuid(doc)) {
    throw new Error(
      'nodeView takes the document a node is by its uuid: nodeView({ node, doc: "<uuid>" })',
    );
  }
  const section = opts?.section ?? null;
  if (section !== null && !isUuid(section)) {
    throw new Error("nodeView takes the part of its document a node is by its uuid");
  }
  const q = opts?.q ?? null;
  if (q !== null && typeof q !== "string") {
    throw new Error('nodeView takes the search it opens on as text: nodeView({ node, q: "…" })');
  }
  return { node, name: typeof opts?.name === "string" ? opts.name : null, doc, section, q };
}

/// What the tree's menu adds after a chip's own entries: a new folder in
/// Home or one of its folders; renaming and removing a folder or a link
/// where it lives; making, renaming and removing a label; and a link in
/// Home to anything with a name.
const TREE_ACTION = "tree:";
const TREE_ACTIONS = [
  "new-folder",
  "rename",
  "remove",
  "add-to-home",
  "new-label",
  "rename-label",
  "remove-label",
] as const;
export type TreeAction = (typeof TREE_ACTIONS)[number];

export function treeMenu(node: TreeNode): MenuItem[] {
  const out: MenuItem[] = [];
  const item = (action: TreeAction, label: string, danger = false) =>
    out.push({ id: `${TREE_ACTION}${action}`, label, ...(danger ? { danger } : {}) });
  if (isHomeFolder(node)) item("new-folder", "New folder…");
  if (node.name === ANNOTATIONS_NODE) item("new-label", "New label…");
  if (node.annotationLabel !== undefined) {
    item("new-label", "New label inside…");
    item("rename-label", "Rename…");
    item("remove-label", "Remove label…", true);
  }
  if (isHomeEntry(node)) {
    item("rename", "Rename…");
    item("remove", node.target === undefined ? "Remove folder" : "Remove link", true);
  } else if (node.name !== HOME) {
    item("add-to-home", "Add to Bookmarks");
  }
  if (out.length) out[0] = { ...out[0], separator: true };
  return out;
}

/// The tree action a menu entry's id names, or null for a chip's own.
export function treeActionOf(id: string): TreeAction | null {
  if (!id.startsWith(TREE_ACTION)) return null;
  const action = id.slice(TREE_ACTION.length);
  return TREE_ACTIONS.find((a) => a === action) ?? null;
}

/// The cards that show a node of the tree without arguments.
const AREA_CARDS: Record<string, string> = {
  dashboardView: DATA,
  sourcesView: areaName("manage/sources"),
  packagesView: areaName("manage/packages"),
  configView: areaName("manage/config"),
  contactsView: writeApplet("datalib_contacts"),
  annotationsView: writeApplet("datalib_annotations"),
  timeSeriesView: DATA,
};

/// The group or step a source card shows, by its arguments.
function cardEntry(opts: Record<string, unknown>): ConfigEntry | null {
  if (typeof opts.step === "string") return { kind: "step", id: opts.step };
  return typeof opts.group === "string" ? { kind: "group", id: opts.group } : null;
}

/// Asks the server what `treeNameOf` needs and the card's arguments do
/// not say: a source card names its group or step by id, and the node's
/// name is the server's to write.
export async function knowTreeName(source: string): Promise<void> {
  let call;
  try {
    call = parseCardSource(source);
  } catch {
    return;
  }
  if (call.name !== "sourceView") return;
  const [first] = call.args as unknown[];
  const entry = cardEntry(
    (typeof first === "object" && first !== null ? first : {}) as Record<string, unknown>,
  );
  if (entry) await entries.ask([entryKey(entry)]);
}

/// The `datalib:` name of what the card `source` shows, which the tree
/// knows where to find (`fetchLibraryPath`): a document's node, a place, a
/// source or one of its steps, a person, a screen of Manage or an applet.
/// Null for a card that shows no one thing (a search, the logs).
export function treeNameOf(source: string): string | null {
  let call;
  try {
    call = parseCardSource(source);
  } catch {
    return null;
  }
  const [first] = call.args as unknown[];
  const opts = (typeof first === "object" && first !== null ? first : {}) as Record<
    string,
    unknown
  >;
  switch (call.name) {
    case "documentView":
      return typeof first === "string" && isUuid(first) ? writeNode(first) : null;
    case "nodeView":
    case "placesView":
      return typeof opts.node === "string" ? opts.node : null;
    case "timeSeriesView":
      return typeof opts.node === "string" ? opts.node : DATA;
    case "sourceView": {
      const entry = cardEntry(opts);
      return entry ? (entries.get(entryKey(entry))?.row?.node ?? null) : null;
    }
    case "personView": {
      if (typeof first !== "string") return null;
      if (first.startsWith("contact:")) return writeContact(first.slice("contact:".length));
      return writeHandle(first);
    }
    default:
      return call.args.length === 0 ? (AREA_CARDS[call.name] ?? null) : null;
  }
}
