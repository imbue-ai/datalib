// What a chip naming a node is (docs/dev/chips.md § "A node"): a page, a
// message in one, a channel, a label, a folder — any `datalib:node/…`, and
// a group or a step of the config, which is drawn as its own chip
// (`entities.ts`). Wherever it is drawn it is titled the same way, from
// what `nodes` says of it: its name, and for a conversation with no name
// of its own, the people it is named after as `people` says they are
// called now. A producer's name is shown until `nodes` answers; the
// Library tree hands over the node as it read it. The rules are pure;
// `nodeCell` is the one function that makes DOM, through the same
// `drawChip` every chip uses.

import { computed, onBeforeUnmount, ref, type ComputedRef } from "vue";
import { fetchLibraryNodes, type LibraryChild, type NamedPerson } from "@/api";
import { changed, subscribeLive, type RootEvent } from "@/live";
import { pushToast } from "@/toasts";
import { isUuid, parseNode, writeNode } from "@/uri";
import {
  chipLook,
  drawChip,
  NOBODY,
  people,
  peopleTitle,
  personName,
  type ChipLook,
  type Who,
} from "./contacts";
import { documentSource } from "./cardSources";
import { viewsOf } from "./nodeViews";
import { entities, entityCardSource, entityCell } from "./entities";
import type { TreeChip } from "./library";
import { Resolver } from "./resolver";

/** What is known of a node: what `POST /library/nodes` answers, or what
 *  the Library tree read of it; a producer that knows only its name gives
 *  its `label` alone. */
export type NodeFacts = Pick<LibraryChild, "label"> &
  Partial<
    Pick<
      LibraryChild,
      "kind" | "doc" | "people" | "author" | "mark" | "group" | "step" | "indexed" | "has_children"
    >
  >;

/** The most names one question asks about (`library.rs::MOST_NAMES`). */
const MOST_NAMES = 500;

/** Each node by its `datalib:node/…` name, as the index applet's Library
 *  routes answer it. A name of nothing in this library is absent. */
export const nodes = new Resolver<LibraryChild>(
  async (names) => {
    followLive();
    const out = new Map<string, LibraryChild>();
    for (let i = 0; i < names.length; i += MOST_NAMES) {
      for (const [k, v] of await fetchLibraryNodes(names.slice(i, i + MOST_NAMES))) out.set(k, v);
    }
    return out;
  },
  // The toast dedupes itself, so a page of chips failing says so once.
  (e) => pushToast(`Library: ${e.message}`),
);

/** Whether a live frame can have moved what a node is called: the index
 *  took a render (a node renamed, or its people), the config changed (a
 *  group renamed), or a person changed a label. */
export function movesNodes(e: RootEvent): boolean {
  return e.kind === "index_changed" || e.kind === "config_changed" || changed(e, "curated");
}

let following = false;
function followLive() {
  if (following) return;
  following = true;
  subscribeLive({
    root: (e) => {
      if (movesNodes(e)) nodes.revalidate();
    },
    resync: () => nodes.revalidate(),
  });
}

/** The name `nodes` keys a node by: `datalib:node/<uuid>`, however the
 *  link spelled it; null for a link that names no node. */
export function nodeKey(uri: string): string | null {
  const id = parseNode(uri);
  return id ? writeNode(id) : null;
}

/** Someone a node is named after, with what the contacts app says of
 *  their handle: `null` for one with no handle. */
export type NamedWho = { person: NamedPerson; who: Who | null };

/** Each of `named` with what `people` says of them now, asking about any
 *  it has not answered. */
export function namedWho(named: NamedPerson[]): NamedWho[] {
  return named.map((person) => ({
    person,
    who: person.handle ? (people.lookup(person.handle) ?? null) : null,
  }));
}

/** What a node named after `named` is called: each one's name, the
 *  contacts app's where they are on a contact of yours, else the name a
 *  source gave them; `name`, the index's, for a node named after nobody. */
export function nodeTitle(name: string, named: NamedWho[]): string {
  if (named.length === 0) return name;
  return named
    .map(({ person, who }) =>
      person.handle ? personName(person.handle, person.shown, who ?? NOBODY) : person.shown,
    )
    .join(", ");
}

/** What the node `uri` names is called now: from `known`, else what
 *  `nodes` says, else `shown`, the name its producer gave. */
export function titleOfNode(uri: string, shown: string, known?: NodeFacts): string {
  const key = nodeKey(uri);
  const facts = known ?? (key ? nodes.lookup(key) : undefined);
  return nodeTitle(facts?.label || shown, namedWho(facts?.people ?? []));
}

/** What a producer says of a node beside its name: its source's mark, and
 *  a line for its tooltip (the source a page is from, a place's kind). */
export type Said = { icon?: string | null; detail?: string | null };

/** How a node chip looks: its title (`nodeTitle`), led by the face of the
 *  one person it is named after, else of whoever wrote it, else by its
 *  source's mark; on hover its title, the name the index gives it when
 *  that differs, what it is, who wrote it and its link. */
export function nodeLook(uri: string, facts: NodeFacts, said: Said = {}): ChipLook {
  const named = namedWho(facts.people ?? []);
  const text = nodeTitle(facts.label, named);
  const [one] = named.length === 1 && named[0]!.person.handle ? named : [];
  const author = facts.author
    ? { handle: facts.author, who: people.lookup(facts.author) ?? NOBODY }
    : null;
  const lead = one
    ? chipLook(one.person.handle!, one.person.shown, one.who ?? NOBODY)
    : author
      ? chipLook(author.handle, "", author.who)
      : null;
  const what = said.detail ?? facts.kind ?? null;
  const by = author ? personName(author.handle, "", author.who) : null;
  return {
    text,
    ariaLabel: what ? `${text}, ${what}` : text,
    classes: ["handle-chip", "node-chip"],
    initial: lead?.initial ?? null,
    icon: lead ? lead.icon : (facts.mark ?? said.icon ?? null),
    photo: lead?.photo ?? null,
    title: [
      text,
      ...(text === facts.label ? [] : [facts.label]),
      ...(what ? [what] : []),
      ...(by ? [`By ${by}`] : []),
      uri,
    ].join("\n"),
  };
}

/** How a chip naming no node of this library looks: `shown`, what it was
 *  written as, marked as naming nothing here (a node deleted since, a link
 *  from another library, a mistyped id), so a search `under:` it is seen
 *  to find nothing for that reason. */
export function absentNodeLook(uri: string, shown: string): ChipLook {
  return {
    text: shown,
    ariaLabel: `${shown}, not in this library`,
    classes: ["handle-chip", "node-chip", "node-chip-absent"],
    initial: null,
    icon: null,
    photo: null,
    title: [shown, "Not in this library", uri].join("\n"),
  };
}

/** The card a node opens: a row of a page as the page at that row, a group
 *  or a step as its card, and any other node of a source's tree as the
 *  first of its views (nodeViews.ts). Null for
 *  one the Library shows where it lives instead (a person's label), and for a group or step `entities` has not answered. */
export function nodeCardOf(uri: string, facts: NodeFacts, title: string): string | null {
  const id = parseNode(uri);
  if (!id) return null;
  if (facts.group !== undefined || facts.step !== undefined) return entityCardSource(uri);
  if (facts.doc && facts.doc !== id) return documentSource(facts.doc, id);
  if (!facts.doc && !facts.indexed) return null;
  const node = {
    node: writeNode(id),
    name: title,
    doc: facts.doc,
    hasChildren: facts.has_children,
  };
  return viewsOf(node)[0].source;
}

export type NodeChipMenuId = "open" | "copy-id" | "copy-name" | "copy-both";
export type NodeChipEntry = { id: NodeChipMenuId; label: string; separator?: boolean };

/** The right-click menu: open it, then its copies, in the order
 *  `CHIP_ACTIONS` gives every chip's menu. */
export function nodeMenu(uri: string, title: string): NodeChipEntry[] {
  if (!parseNode(uri)) return [];
  return [
    { id: "open", label: `Open “${title}”` },
    { id: "copy-id", label: "Copy ID", separator: true },
    { id: "copy-name", label: `Copy “${title}”` },
    { id: "copy-both", label: "Copy title and link" },
  ];
}

/** `Title (datalib:node/<uuid>)`, as every chip copies itself. */
export function nodeCopyText(uri: string, title: string): string {
  return `${title} (${uri})`;
}

/** The same as a link, for whatever pastes rich text: the title, linked
 *  to the node's name. */
export function nodeCopyHtml(uri: string, title: string): string {
  const escape = (v: string) => v.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
  return `<a href="${escape(uri)}">${escape(title)}</a>`;
}

/** A node's chip, named by `uri`, drawn from what is known now: `known`,
 *  else what `nodes` says (asking it), else `shown`, the producer's name,
 *  marked once `nodes` has said there is no such node. A group or a step
 *  is drawn as its own chip. Anything that is no node's name draws no
 *  chip. */
export function nodeCell(
  uri: string,
  shown: string,
  opts: { known?: NodeFacts } & Said = {},
): HTMLAnchorElement | null {
  const key = nodeKey(uri);
  if (!key) return null;
  const facts = opts.known ?? nodes.lookup(key);
  if (facts && (facts.group !== undefined || facts.step !== undefined)) {
    return entityCell(uri, facts.label || shown, entities.lookup(uri), facts.mark ?? null);
  }
  const look =
    !facts && nodes.isAbsent(key)
      ? absentNodeLook(key, shown)
      : nodeLook(key, facts ?? { label: shown }, opts);
  const a = document.createElement("a");
  a.className = "chip";
  a.href = key;
  a.dataset.node = key;
  if (isUuid(facts?.doc)) a.dataset.nodeDoc = facts.doc;
  a.dataset.shownAs = look.text;
  drawChip(a, look);
  return a;
}

/** The chip the Library draws a node of its tree as, wherever it draws
 *  one: its rows and the breadcrumbs over the browser. A step is called
 *  what the Sources table calls it under its group, which is drawn just
 *  before it. */
export function treeChipCell(c: TreeChip | null): HTMLElement | null {
  if (!c) return null;
  if (c.kind === "node") {
    const known = {
      label: c.name,
      kind: c.nodeKind,
      people: c.people,
      ...(c.doc ? { doc: c.doc } : {}),
    };
    return nodeCell(writeNode(c.id), c.name, { known });
  }
  const view = entities.lookup(c.uri);
  if (c.kind === "group") return entityCell(c.uri, c.shown, view, c.mark);
  return entityCell(c.uri, view?.row?.name.label ?? c.shown, view, null, { keepShown: true });
}

/** Calls `redraw` whenever what a node chip shows may have changed: a
 *  node's answer, a person it is named after or by, or a group's or a
 *  step's. Returns the unsubscribe. */
export function onNodeChipsMoved(redraw: () => void): () => void {
  const stops = [nodes.subscribe(redraw), people.subscribe(redraw), entities.subscribe(redraw)];
  return () => stops.forEach((stop) => stop());
}

/** The title of the node `uri()` names, kept current as `nodes` and
 *  `people` answer; `shown()` until they do. For a card's own title. */
export function useNodeTitle(
  uri: () => string | null,
  shown: () => string,
): { title: ComputedRef<string>; named: ComputedRef<NamedPerson[]> } {
  const moved = ref(0);
  const stop = onNodeChipsMoved(() => moved.value++);
  onBeforeUnmount(stop);
  const facts = computed(() => {
    void moved.value;
    const key = nodeKey(uri() ?? "");
    return key ? nodes.lookup(key) : undefined;
  });
  return {
    title: computed(() => {
      void moved.value;
      const u = uri();
      return u ? titleOfNode(u, shown(), facts.value) : shown();
    }),
    named: computed(() => facts.value?.people ?? []),
  };
}

/** Draws the heading a render wrote over a conversation named after its
 *  people (`<h1 class="page-title" data-page-title-uuid>`, `documentUuid`
 *  its own) as their chips, as the search list titles it; the render's
 *  text stays in the document for any other viewer, and comes back when
 *  `named` is empty. One named without a handle is no chip, so then the
 *  heading is their names as text (`nodeTitle`). */
export function decoratePageTitle(
  root: HTMLElement,
  documentUuid: string,
  named: NamedPerson[],
): void {
  const h1 = [...root.querySelectorAll<HTMLElement>("h1.page-title[data-page-title-uuid]")].find(
    (el) => el.dataset.pageTitleUuid === documentUuid,
  );
  if (!h1) return;
  let held = h1.querySelector<HTMLElement>(":scope > .page-title-people");
  if (!held) {
    held = h1.ownerDocument.createElement("span");
    held.className = "page-title-people";
    const rendered = h1.ownerDocument.createElement("span");
    rendered.className = "page-title-text";
    const keep = [...h1.childNodes].filter(
      (n) => !(n.nodeType === Node.ELEMENT_NODE && (n as Element).matches(".source-link")),
    );
    rendered.append(...keep);
    h1.prepend(rendered, held);
  }
  const rendered = h1.querySelector<HTMLElement>(":scope > .page-title-text");
  const handles = named.flatMap((p) => (p.handle ? [{ handle: p.handle, shownAs: p.shown }] : []));
  if (named.length === 0) {
    held.replaceChildren();
    if (rendered) rendered.hidden = false;
    return;
  }
  if (rendered) rendered.hidden = true;
  if (handles.length === named.length) held.replaceChildren(peopleTitle(handles));
  else held.replaceChildren(nodeTitle("", namedWho(named)));
}
