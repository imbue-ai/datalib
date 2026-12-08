// What a document chip is (docs/dev/chips.md § "A document"): a node a
// producer names (a grid row's page, a place above the row, what an
// annotation is about), drawn by its title and its source's mark; how it
// looks, and its menu. Its double-click opens what the node is
// (`router/cardOfName.ts`): a page, the page at a message, else the
// node's card. It has no resolver: its producer sends the title, which
// changes only when the source is rendered again, and the grid row the
// producer read changes with it. The rules are pure; `documentCell` is
// the one function that makes DOM, through the same `drawChip` every
// chip uses.

import { parseNode, writeNode } from "@/uri";
import { drawChip, type ChipLook } from "./contacts";

/** How a document chip looks: its title, led by its source's mark.
 *  `detail` is what its producer says of it: the source a page is from,
 *  the kind of a place. */
export function documentLook(
  uri: string,
  title: string,
  icon: string | null,
  detail: string | null,
): ChipLook {
  return {
    text: title,
    ariaLabel: detail ? `${title}, ${detail}` : title,
    classes: ["handle-chip", "doc-chip"],
    initial: null,
    icon,
    photo: null,
    title: [title, ...(detail ? [detail] : []), uri].join("\n"),
  };
}

/** `Title (datalib:node/<uuid>)`, as every chip copies itself. */
export function documentCopyText(uri: string, title: string): string {
  return `${title} (${uri})`;
}

/** The same as a link, for whatever pastes rich text: the title, linked
 *  to the document's name. */
export function documentCopyHtml(uri: string, title: string): string {
  const escape = (v: string) => v.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
  return `<a href="${escape(uri)}">${escape(title)}</a>`;
}

/** The node's uuid: what Copy ID copies. */
export function documentId(uri: string): string | null {
  return parseNode(uri);
}

export type DocumentChipMenuId = "open" | "copy-id" | "copy-name" | "copy-both";
export type DocumentChipEntry = { id: DocumentChipMenuId; label: string; separator?: boolean };

/** The right-click menu: open it, then its copies, in the order
 *  `CHIP_ACTIONS` gives every chip's menu. The rest of the document title
 *  bar's menu (open at the source, copy as Markdown) needs the document itself,
 *  which a chip does not hold. */
export function documentMenu(uri: string, title: string): DocumentChipEntry[] {
  if (!parseNode(uri)) return [];
  return [
    { id: "open", label: `Open “${title}”` },
    { id: "copy-id", label: "Copy ID", separator: true },
    { id: "copy-name", label: `Copy “${title}”` },
    { id: "copy-both", label: "Copy title and link" },
  ];
}

/** A document chip for a grid cell. `uri` is a `datalib:node/` name,
 *  written again so a chip never carries a link the reader would not
 *  write itself. */
export function documentCell(
  uri: string,
  title: string,
  icon: string | null,
  detail: string | null,
): HTMLAnchorElement | null {
  const node = parseNode(uri);
  if (!node) return null;
  const doc = writeNode(node);
  const a = document.createElement("a");
  a.className = "chip";
  a.href = doc;
  a.dataset.doc = doc;
  a.dataset.shownAs = title;
  drawChip(a, documentLook(doc, title, icon, detail));
  return a;
}
