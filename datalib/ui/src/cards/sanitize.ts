// The one place rendered markdown is made safe to put in the page.
//
// A message body reaches the markdown as the sender wrote it, and
// markdown-it runs with `html: true` because the section wrappers the
// renderers emit are HTML. So a message can carry any tag, and this page
// holds the API session. Only the tags and attributes named in `TAGS`
// and `ATTRS` survive: what the renderers and markdown-it write, and a
// few text-level tags of markdown someone else wrote. Every other tag
// goes, a form and its controls among them, keeping its text; a script,
// a style, a frame, an SVG or MathML goes with everything inside it.
// Every other attribute goes, event handlers among them. The UI
// decorates the body after this runs. No iframe survives: nothing a
// renderer writes frames a page, and an `.html` attachment framed would
// sit inside the app's own chrome.
//
// A style keeps only the properties `STYLE` names. A message's box is the
// containing block of whatever its body positions (`contain: paint` in
// `documentBody.css`), so a body that could move a block out of its text
// could draw a fake author, time or chip over the message's own header.
//
// A link is an `<a>`, in one of the schemes the app opens, and opens in
// place or in a new window, never over the frame's parent: no `<area>`,
// no MathML `href`, no other `target`. What a click on one does is the
// document card's to decide (`chatLink.ts`).
//
// A chip — a link the app draws as a person, a group or a step — is
// marked only by the app's own markdown plugin (`chipLinks.js`), which
// signs its marks with the `chipMark` the caller passes; a mark the
// body's own HTML carries is taken off.
//
// A reference to a remote host — an image, a video, a CSS background —
// is not a script but a request the browser would make on the sender's
// behalf, telling them who opened the document and when. Every such
// reference is taken off its element and kept as `data-remote-<attr>`
// for the document view to show in its place (`remoteMedia.ts`). One the
// body names only by its URL is one its source keeps no copy of, and it
// never loads. Nothing leaves here pointing at a remote host, and the
// app's CSP refuses anything that still does.
//
// A reference to our own origin is a request too, sent with the
// person's cookie, so it loads only if it is a file's address in a
// source's blob store (`blobAddress`). Anything else on this origin, a
// relative reference included, is dropped. A file's key is named whether
// or not the file is held; one the caller's `held` says is not is drawn
// as its name, not downloaded, for the document view to offer to fetch
// (`fetchFile.ts`). A third party's file named by its key (`isThirdParty`)
// is the exception: it is a remote reference held back until it is held,
// shown by the URL its key names, as the remote references below are.
import DOMPurify from "dompurify";
import { blobAddress, isThirdParty, keyAt } from "./blob_address";
import {
  BLOCKED_CLASS,
  blockAttribute,
  WAITING_CLASS,
  hostOf,
  isRemoteUrl,
  kindOf,
  LOADING_ATTRIBUTES,
  KEYED_ATTR,
  NOT_KEPT_CLASS,
  rewriteSrcset,
  rewriteStyleUrls,
  type RemoteRef,
} from "./remoteMedia";

export type SanitizeOptions = {
  /** The value the markdown plugin signed this render's chip links
   *  with. Absent: no link is a chip. */
  chipMark?: string;
  /** Which remote references a person let load — the server's own
   *  answer, asked beforehand. One the body names by its key is then
   *  marked as waiting for its source's download. Absent: none. */
  accept?: (url: string) => boolean;
  /** Which file keys hold bytes — the server's answer, asked
   *  beforehand. Absent: every key is drawn as written. */
  held?: (address: string) => boolean;
};

export type Sanitized = {
  html: string;
  /** Every remote reference the body carried, held or not: in
   *  document order, but for a body rendered in sections,
   *  whose frame's come first. */
  remote: RemoteRef[];
  /** Every file key the body names, as written, in document order. */
  keys: string[];
};

// DOMPurify's hooks are global and synchronous, so the options and the
// findings of the call in progress live here for its duration.
let accept: (url: string) => boolean = () => false;
let found: RemoteRef[] = [];
let foundKeys: string[] = [];
let held: ((address: string) => boolean) | null = null;
let chipMark: string | null = null;

const CHIP_MARK = "data-chip-mark";
const CHIP_ATTRS = [
  "data-handle",
  "data-entity",
  "data-contact",
  "data-contact-page",
  "data-chip-header",
];

// What the renderers write (the `div.msg` wrappers, `details`/`summary`,
// `time`, `audio`/`video`, `ins`/`del`, `sub`/`sup`, `small`, `dl`,
// tables), what markdown-it writes, and the text-level tags of markdown
// an assistant or a pull request's author wrote.
const TAGS = [
  "a",
  "abbr",
  "audio",
  "b",
  "blockquote",
  "br",
  "caption",
  "cite",
  "code",
  "col",
  "colgroup",
  "dd",
  "del",
  "details",
  "div",
  "dl",
  "dt",
  "em",
  "figcaption",
  "figure",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "hr",
  "i",
  "img",
  "ins",
  "kbd",
  "li",
  "mark",
  "ol",
  "p",
  "picture",
  "pre",
  "q",
  "s",
  "samp",
  "small",
  "source",
  "span",
  "strong",
  "sub",
  "summary",
  "sup",
  "table",
  "tbody",
  "td",
  "tfoot",
  "th",
  "thead",
  "time",
  "tr",
  "u",
  "ul",
  "var",
  "video",
];

const ATTRS = [
  "alt",
  "class",
  "colspan",
  "controls",
  "datetime",
  "height",
  "href",
  "id",
  "loading",
  "open",
  "poster",
  "rel",
  "rowspan",
  "src",
  "srcset",
  "start",
  "style",
  // `_blank` is the one target a link keeps (the hook below).
  "target",
  "title",
  "width",
  "data-section-uuid",
  "data-page-title-uuid",
  "data-time-series",
  // Kept only on a link this render signed (`keepOnlyRenderedChips`).
  CHIP_MARK,
  ...CHIP_ATTRS,
];

// The ones of `ATTRS` whose value is a URL.
const URL_ATTRS = ["href", "src", "srcset", "poster"];

// The properties a style keeps, each with its longhands: the alignment
// markdown-it writes on a table's cells, a body's colors and type, and
// the two that hold an image the person may let load. None moves a box.
const STYLE = [
  "text-align",
  "color",
  "background",
  "font-weight",
  "font-style",
  "text-decoration",
  "padding",
  "list-style",
];

/** Neither remote nor another scheme (`data:`, `blob:`, which the CSP
 *  judges): a path the browser resolves against this origin. */
function isOwn(url: string): boolean {
  return !isRemoteUrl(url) && !/^[a-z][a-z0-9+.-]*:/i.test(url.trim());
}

function toOwn(url: string): string | null {
  return blobAddress(url);
}

function record(url: string, node: Node, attr: string, loaded: boolean, key?: string): void {
  found.push({ url, host: hostOf(url), kind: kindOf(node.nodeName, attr), loaded, key });
}

/** The keys `value` names: itself, or each candidate of a srcset. */
function keysIn(attr: string, value: string): string[] {
  if (attr !== "srcset") return keyAt(value) ? [value] : [];
  return rewriteSrcset(
    value,
    (u) => u,
    (u) => keyAt(u) !== null,
  ).remote;
}

/** The attribute as its sender wrote it: each third party's key as the
 *  URL it names. */
function asSent(attr: string, value: string): string {
  const url = (address: string) => keyAt(address)?.ref ?? address;
  if (attr !== "srcset") return url(value);
  return rewriteSrcset(value, url, (u) => keyAt(u) !== null).srcset;
}

DOMPurify.addHook("afterSanitizeAttributes", (node) => {
  const el = node as Element;
  if (!el.attributes) return;
  // `_blank` is the one target a link may name: any other loads the link
  // over the frame's parent, the whole app.
  if (el.hasAttribute("target") && el.getAttribute("target") !== "_blank") {
    el.removeAttribute("target");
  }
  keepOnlyRenderedChips(el);
  keepStyleProperties(el);
  // A link loads nothing, so it is not among the loading attributes; a
  // link to a file key is still a key the body names.
  const href = el.getAttribute("href");
  if (href !== null && blobAddress(href) === href && keyAt(href)) foundKeys.push(href);
  // A bare reference never loads. A bare src, poster or srcset hides its
  // element, marked not kept, only when nothing else the element names
  // loads; a bare url() in its style is a background, and the element
  // shows without it. A keyed one held back here waits for a click.
  let bare = false;
  let bareBackground = false;
  let shows = false;
  let keyedHeldBack = false;
  for (const attr of LOADING_ATTRIBUTES) {
    const raw = el.getAttribute(attr);
    if (raw === null) continue;
    const value = ownPass(el, attr, raw);
    if (value === null) continue;
    const keys = keysIn(attr, value);
    foundKeys.push(...keys);
    const remoteKeys = keys.filter((k) => isThirdParty(keyAt(k)!));
    if (remoteKeys.length > 0) {
      // All or nothing: a srcset half held would still name a host.
      const all = remoteKeys.every((k) => held?.(k) ?? false);
      for (const k of remoteKeys) record(keyAt(k)!.ref, node, attr, all, k);
      if (all) {
        shows = true;
        continue;
      }
      if (remoteKeys.some((k) => accept(keyAt(k)!.ref))) el.classList.add(WAITING_CLASS);
      if (!keyedHeldBack) el.setAttribute(KEYED_ATTR, keyAt(remoteKeys[0])!.ref);
      el.setAttribute(attr, asSent(attr, value));
      blockAttribute(el, attr, null);
      keyedHeldBack = true;
    } else if (attr === "srcset") {
      const { remote } = rewriteSrcset(value, (u) => u);
      if (remote.length === 0) {
        shows = true;
        continue;
      }
      for (const u of remote) record(u, node, attr, false);
      blockAttribute(el, attr, null);
      bare = true;
    } else if (attr === "style") {
      const { style: stripped, remote } = rewriteStyleUrls(value, () => null);
      if (remote.length === 0) continue;
      for (const u of remote) record(u, node, attr, false);
      blockAttribute(el, attr, stripped);
      bareBackground = true;
    } else if (isRemoteUrl(value)) {
      record(value, node, attr, false);
      blockAttribute(el, attr, null);
      bare = true;
    } else {
      shows = true;
    }
  }
  if (keyedHeldBack) return;
  if (bare && !shows) el.classList.add(NOT_KEPT_CLASS);
  else if (bare || bareBackground) el.classList.remove(BLOCKED_CLASS);
});

/** The style as the browser's own CSS parser reads it, so a shorthand
 *  (`inset`, `margin`) is judged by the longhands it sets. */
function keepStyleProperties(el: Element): void {
  const style = el.getAttribute("style");
  if (style === null) return;
  const decl = document.createElement("div").style;
  decl.cssText = style;
  const names = Array.from({ length: decl.length }, (_, i) => decl.item(i));
  for (const name of names) {
    if (!STYLE.some((p) => name === p || name.startsWith(`${p}-`))) decl.removeProperty(name);
  }
  if (decl.length === 0) el.removeAttribute("style");
  else el.setAttribute("style", decl.cssText);
}

function keepOnlyRenderedChips(el: Element): void {
  const signed = chipMark !== null && el.getAttribute(CHIP_MARK) === chipMark;
  el.removeAttribute(CHIP_MARK);
  if (signed) return;
  for (const name of CHIP_ATTRS) el.removeAttribute(name);
  if (el.classList.contains("chip")) {
    el.classList.remove("chip");
    if (el.classList.length === 0) el.removeAttribute("class");
  }
}

/** The attribute with its references to our own origin made safe, and
 *  written back; null when nothing is left of it. */
function ownPass(el: Element, attr: string, value: string): string | null {
  let next: string | null;
  if (attr === "srcset") next = rewriteSrcset(value, toOwn, isOwn).srcset || null;
  else if (attr === "style") next = rewriteStyleUrls(value, toOwn, isOwn).style;
  else if (isOwn(value)) next = toOwn(value);
  else next = value;
  if (next === value) return value;
  if (next === null) el.removeAttribute(attr);
  else el.setAttribute(attr, next);
  return next;
}

export function sanitizeRenderedHtml(html: string, options: SanitizeOptions = {}): Sanitized {
  accept = options.accept ?? (() => false);
  held = options.held ?? null;
  chipMark = options.chipMark ?? null;
  found = [];
  const clean = DOMPurify.sanitize(html, {
    // The schemes the app opens (`externalLinks.ts`), the two a chip link
    // can carry — Slack's deep link for a user, and `datalib:` for our
    // own entities (docs/dev/chips.md) — and a relative path. An href in
    // any other scheme is dropped. An email's `cid:` image the renderer
    // could not match to an attachment would load nothing anyway.
    ALLOWED_URI_REGEXP:
      /^(?:(?:https?|mailto|tel|slack|datalib):|[^a-z]|[a-z+.-]+(?:[^a-z+.\-:]|$))/i,
    ALLOWED_TAGS: TAGS,
    ALLOWED_ATTR: ATTRS,
    // DOMPurify reads every other attribute's value as a URL in those
    // schemes, which would drop a chip's `data-handle="email:…"`.
    ADD_URI_SAFE_ATTR: ATTRS.filter((a) => !URL_ATTRS.includes(a)),
    // Else every `data-*` and `aria-*` attribute would pass besides the
    // ones `ATTRS` names.
    ALLOW_DATA_ATTR: false,
    ALLOW_ARIA_ATTR: false,
  });
  const remote = found;
  const keys = foundKeys;
  found = [];
  foundKeys = [];
  chipMark = null;
  const isHeld = held;
  held = null;
  const unheld = isHeld ? keys.filter((k) => !isHeld(k)) : [];
  return { html: unheld.length ? drawnUnheld(clean, new Set(unheld)) : clean, remote, keys };
}

/// `clean` with each element naming a key in `unheld` drawn as the file's
/// name, not downloaded: an image by its alt text, a link by its text. A
/// player goes, since the link the render writes below it names the file.
/// Parsed in a template, whose content is inert: nothing in it loads.
function drawnUnheld(clean: string, unheld: Set<string>): string {
  const t = document.createElement("template");
  t.innerHTML = clean;
  for (const el of Array.from(t.content.querySelectorAll("img, a, audio, video"))) {
    const address = el.getAttribute(el.localName === "a" ? "href" : "src");
    if (address === null || !unheld.has(address)) continue;
    if (el.localName === "audio" || el.localName === "video") {
      el.remove();
      continue;
    }
    const name = (el.localName === "img" ? el.getAttribute("alt") : el.textContent) || "file";
    const missing = document.createElement("span");
    missing.className = "file-missing";
    missing.dataset.key = address;
    missing.textContent = `${name} — not downloaded`;
    el.replaceWith(missing);
  }
  return t.innerHTML;
}
