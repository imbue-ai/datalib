// What a chip naming a node of a source's tree is (docs/dev/chips.md § "A
// node"): a channel, a label, a folder, a page — any node of the tree.
// Its name and kind come from the index, which change only when its source
// renders again; a conversation with no name of its own is titled by the
// people it is named after, as the contacts app calls them now. The rules
// are pure; `nodeCell` is the one function that makes DOM, through the
// same `drawChip` every chip uses.

import type { NamedPerson } from "@/api";
import { isUuid, parseNode, writeNode } from "@/uri";
import {
  chipLook,
  drawChip,
  NOBODY,
  people,
  personName,
  type ChipLook,
  type Who,
} from "./contacts";
import { nodeSource } from "./cardSources";

/** Someone a node is named after, with what the contacts app says of
 *  their handle: `null` for one with no handle. */
export type NamedWho = { person: NamedPerson; who: Who | null };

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

/** How a node chip looks: its title (`nodeTitle`), led by the photo of the
 *  one person it is named after when there is one; its kind and its name
 *  as a link on hover, after the name the index gives it when that
 *  differs. */
export function nodeLook(
  uri: string,
  name: string,
  kind: string,
  named: NamedWho[] = [],
): ChipLook {
  const text = nodeTitle(name, named);
  const [one] = named.length === 1 && named[0]!.person.handle ? named : [];
  const lead = one ? chipLook(one.person.handle!, one.person.shown, one.who ?? NOBODY) : null;
  return {
    text,
    ariaLabel: `${text}, ${kind}`,
    classes: ["handle-chip", "node-chip"],
    initial: lead?.initial ?? null,
    icon: lead?.icon ?? null,
    photo: lead?.photo ?? null,
    title: [text, ...(text === name ? [] : [name]), kind, uri].join("\n"),
  };
}

/** What double-clicking it opens: the node's card, the search held to it,
 *  led by its document when it is one. */
export function nodeCardSource(uri: string, name: string, doc: string | null): string | null {
  if (!parseNode(uri)) return null;
  return nodeSource({ node: uri, name, ...(doc ? { doc } : {}) });
}

export type NodeChipMenuId = "open" | "copy-id" | "copy-name" | "copy-both";
export type NodeChipEntry = { id: NodeChipMenuId; label: string; separator?: boolean };

/** The right-click menu: open it, then its copies, in the order
 *  `CHIP_ACTIONS` gives every chip's menu. Its card is the search held to
 *  it, so there is no "Everything in". */
export function nodeMenu(uri: string, name: string): NodeChipEntry[] {
  if (!parseNode(uri)) return [];
  return [
    { id: "open", label: `Open “${name}”` },
    { id: "copy-id", label: "Copy ID", separator: true },
    { id: "copy-name", label: `Copy “${name}”` },
    { id: "copy-both", label: "Copy name and link" },
  ];
}

/** A node's chip. `id` is its uuid, `doc` the document it is, when it is
 *  one, and `named` who it is named after, asked of `people` as it draws;
 *  anything not a uuid draws no chip, since the link goes into a card's
 *  source. */
export function nodeCell(
  id: string,
  name: string,
  kind: string,
  doc: string | null,
  named: NamedPerson[] = [],
): HTMLAnchorElement | null {
  if (!isUuid(id)) return null;
  const uri = writeNode(id);
  const look = nodeLook(
    uri,
    name,
    kind,
    named.map((person) => ({
      person,
      who: person.handle ? (people.lookup(person.handle) ?? null) : null,
    })),
  );
  const a = document.createElement("a");
  a.className = "chip";
  a.href = uri;
  a.dataset.node = uri;
  if (isUuid(doc)) a.dataset.nodeDoc = doc;
  a.dataset.shownAs = look.text;
  drawChip(a, look);
  return a;
}
