// Links clicked in a rendered document's body: which link, and how it
// was clicked. The document card decides where each goes: a page links
// another page or a node by its `datalib:` name. Also the link a 🔗 button
// copies.

import { outsideLink } from "@/outsideLink";
import { noteClick } from "./openHow";
import { writeNode } from "@/uri";

/**
 * A click the browser should keep: a button other than the first. A
 * modifier is the app's, which opens a tab of its own or a card beside
 * the view (`openHow.ts`).
 */
export function isBrowserClick(ev: MouseEvent): boolean {
  return ev.button !== 0;
}

/** A link a click in a rendered body landed on: the href as written
 *  (a `datalib:` name is read from that), the URL the browser resolved,
 *  and whether the click asked for a new tab. Null when the click is
 *  not on a link, or on a same-page anchor, which the body scrolls to
 *  itself. Reads the target by node type: inside the document frame it
 *  belongs to the frame's window, where `instanceof Element` is false. */
export type ClickedLink = { href: string; resolved: string; browserClick: boolean };

export function linkFromClick(ev: MouseEvent): ClickedLink | null {
  const t = ev.target as Node | null;
  const el = t?.nodeType === Node.ELEMENT_NODE ? (t as Element) : (t?.parentElement ?? null);
  const a = el?.closest<HTMLAnchorElement>("a[href]");
  if (!a) return null;
  const href = a.getAttribute("href") ?? "";
  if (href.startsWith("#")) return null;
  noteClick(ev);
  return { href, resolved: a.href, browserClick: isBrowserClick(ev) };
}

/**
 * The frame's last listener on a click: one no listener of the app's
 * took has its default cancelled, so no kind of link in a body follows
 * itself — an `<area>`, SVG's `<a>`, MathML's `href`, or whatever the
 * sanitizer let through. The browser keeps only what a body needs it
 * for: a `<summary>` opening its `<details>`, and a media element's own
 * controls. A same-page anchor is scrolled to here: followed, it would
 * load the app's own URL in the frame, which is what an `about:srcdoc`
 * document resolves `#id` against.
 */
export function finishFrameClick(ev: MouseEvent): void {
  if (ev.defaultPrevented) return;
  const t = ev.target as Node | null;
  const el = t?.nodeType === Node.ELEMENT_NODE ? (t as Element) : (t?.parentElement ?? null);
  if (el && keepsDefault(el)) return;
  ev.preventDefault();
  if (el && ev.type === "click" && !isBrowserClick(ev)) samePageTarget(el)?.scrollIntoView?.();
}

function keepsDefault(el: Element): boolean {
  return el.closest("summary, audio, video") !== null && el.closest("a, area, [href]") === null;
}

function samePageTarget(el: Element): Element | null {
  const href = el.closest("a[href]")?.getAttribute("href") ?? "";
  if (!href.startsWith("#")) return null;
  let id: string;
  try {
    id = decodeURIComponent(href.slice(1));
  } catch {
    return null;
  }
  const doc = el.ownerDocument;
  return doc.getElementById(id) ?? doc.getElementsByName(id)[0] ?? null;
}

/** The link a 🔗 button (`chatSections.js`) copies: the node it names,
 *  the page or a message on it, with the page's title before it. */
export function linkOfButton(btn: HTMLElement, title = ""): string {
  return outsideLink(writeNode(btn.dataset.uuid ?? "", title));
}

/** A 🔗 button inside a copied selection becomes the link it copies,
 *  written out as the 🔗 and the uuid it names, so a plain-text paste
 *  keeps the id and search still finds it. */
export function rewriteLinkButtonsForCopy(
  fragment: DocumentFragment | Element,
  title = "",
): boolean {
  const buttons = Array.from(fragment.querySelectorAll<HTMLElement>("button.copy-link[data-uuid]"));
  for (const btn of buttons) {
    const a = btn.ownerDocument.createElement("a");
    a.href = linkOfButton(btn, title);
    a.textContent = `🔗 ${btn.dataset.uuid ?? ""}`;
    btn.replaceWith(a);
  }
  return buttons.length > 0;
}
