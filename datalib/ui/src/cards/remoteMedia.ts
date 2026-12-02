// A rendered document's references to remote hosts — an `<img
// src="https://…">` in an email, a video in a chat, a CSS background —
// and what the page does with them. Loading one tells its host who
// opened the document and when (a tracking pixel is exactly that), so
// the sanitizer strips every one, keeps it on the element as
// `data-remote-<attr>`, and the document view draws a placeholder naming
// the host. The app's CSP forbids the page from reaching a remote host
// at all.
//
// A body that names a remote image by its key (an email's, on
// `…/ref/email_remote_media/<url>`) loads it from the source's own blob
// store once its download has fetched it, which an allow row lets it do;
// one an allow row covers is marked as waiting for that download. Which
// rows cover what is decided on the server only
// (`http/src/remote_media.rs`); nothing here reads the rows. A body that
// names a remote image only by its URL is one its source keeps no copy
// of: it is shown by its host and never loads. The rules are pure so
// they are unit-testable; only `decorateRemoteMedia` touches a DOM, and
// `rewriteStyleUrls` borrows the browser's CSS parser.

export type RemoteKind = "image" | "media" | "style";

export type RemoteRef = {
  url: string;
  host: string;
  kind: RemoteKind;
  /** Whether it loads: its key held. */
  loaded: boolean;
  /** The key address the body names it by, if it names one. */
  key?: string;
};

/** A URL on a host other than this page: `http:`, `https:`, or
 *  protocol-relative. Other schemes are the sanitizer's and the CSP's
 *  business, and a bare path is one of our own. */
export function isRemoteUrl(value: string): boolean {
  return /^(https?:|\/\/)/i.test(value.trim());
}

/** The URL as the server needs it: absolute, with a scheme. */
export function absoluteRemote(value: string): string {
  const v = value.trim();
  return v.startsWith("//") ? `https:${v}` : v;
}

export function hostOf(value: string): string {
  try {
    return new URL(absoluteRemote(value)).host;
  } catch {
    return "";
  }
}

// ── Rewriting ──────────────────────────────────────────────────────────

/** Every remote URL in a `srcset` (or every URL `which` picks), and the
 *  srcset with each mapped — `null` from `map` drops that candidate. */
export function rewriteSrcset(
  srcset: string,
  map: (url: string) => string | null,
  which: (url: string) => boolean = isRemoteUrl,
): { srcset: string; remote: string[] } {
  const remote: string[] = [];
  const kept: string[] = [];
  for (const candidate of srcset.split(",")) {
    const parts = candidate.trim().split(/\s+/);
    const url = parts[0] ?? "";
    if (!url) continue;
    if (!which(url)) {
      kept.push(candidate.trim());
      continue;
    }
    remote.push(url);
    const mapped = map(url);
    if (mapped !== null) kept.push([mapped, ...parts.slice(1)].join(" "));
  }
  return { srcset: kept.join(", "), remote };
}

// A `url(…)` as the browser's CSS parser writes it back: quoted, or
// bare. One holding a backslash is not matched, and so is dropped below.
const CSS_URL = /url\(\s*(?:"([^"\\\n]*)"|'([^'\\\n]*)'|([^\s"'()\\]*))\s*\)/gi;

// What may still load once every `url(…)` this reads is taken out: one
// it could not read, `image-set()`, which takes a bare string as a URL,
// and an escape the parser kept as written.
const STILL_LOADS = /url\(|image-set\(|\bimage\(|\bsrc\(|\\/i;

/** Every remote `url(…)` in an inline style (or every one `which`
 *  picks), and the style with each mapped — `null` from `map` replaces
 *  the whole `url(…)` with `none`, which is a valid value wherever an
 *  image was. The style is read through the browser's own CSS parser,
 *  so an escape (`\75 rl(`) or a quoted `)` reads as it would load;
 *  a declaration that could still load anything after that is dropped,
 *  as is one the map left invalid. */
export function rewriteStyleUrls(
  style: string,
  map: (url: string) => string | null,
  which: (url: string) => boolean = isRemoteUrl,
): { style: string; remote: string[] } {
  const decl = document.createElement("div").style;
  decl.cssText = style;
  const remote: string[] = [];
  const names = Array.from({ length: decl.length }, (_, i) => decl.item(i));
  for (const name of names) {
    const value = decl.getPropertyValue(name);
    const important = decl.getPropertyPriority(name);
    if (STILL_LOADS.test(value.replace(CSS_URL, ""))) {
      decl.removeProperty(name);
      continue;
    }
    let changed = false;
    const next = value.replace(
      CSS_URL,
      (whole: string, dq?: string, sq?: string, bare?: string) => {
        const url = dq ?? sq ?? bare ?? "";
        if (!which(url)) return whole;
        remote.push(url);
        changed = true;
        const mapped = map(url);
        return mapped === null ? "none" : `url("${mapped}")`;
      },
    );
    if (!changed) continue;
    decl.removeProperty(name);
    decl.setProperty(name, next, important);
  }
  return { style: decl.cssText, remote };
}

/** The attributes the sanitizer keeps that a browser fetches from. An
 *  `href` is on `<a>` alone, where it is a link, the person's to click. */
export const LOADING_ATTRIBUTES = ["src", "poster", "srcset", "style"];

export function kindOf(nodeName: string, attr: string): RemoteKind {
  const name = nodeName.toLowerCase();
  if (attr === "style") return "style";
  if (name === "video" || name === "audio" || name === "source") return "media";
  return "image";
}

const BLOCKED_PREFIX = "data-remote-";
export const BLOCKED_CLASS = "remote-blocked";
/** On a held-back element a person has let load, whose key the source's
 *  download has not fetched yet. */
export const WAITING_CLASS = "remote-waiting";
/** On a held-back element its body names only by its URL: no source
 *  keeps a copy, so it never loads. */
export const NOT_KEPT_CLASS = "remote-not-kept";
/** The URL of the first reference held back on an element that its body
 *  names by a key: what its placeholder offers to load, though a bare URL
 *  sits in an earlier attribute. */
export const KEYED_ATTR = "data-remote-keyed";
export const CHIP_CLASS = "remote-media";

/** Take a remote reference off the element, keeping it for the
 *  placeholder. `stripped` is what the attribute becomes, or nothing. */
export function blockAttribute(el: Element, attr: string, stripped: string | null): void {
  const original = el.getAttribute(attr);
  if (original === null) return;
  el.setAttribute(`${BLOCKED_PREFIX}${attr}`, original);
  if (stripped === null) el.removeAttribute(attr);
  else el.setAttribute(attr, stripped);
  el.classList.add(BLOCKED_CLASS);
}

/** The one URL a blocked element is shown by. */
export function primaryUrl(el: Element): string | null {
  for (const attr of ["src", "poster"]) {
    const v = el.getAttribute(`${BLOCKED_PREFIX}${attr}`);
    if (v) return v;
  }
  const srcset = el.getAttribute(`${BLOCKED_PREFIX}srcset`);
  if (srcset) return rewriteSrcset(srcset, (u) => u).remote[0] ?? null;
  const style = el.getAttribute(`${BLOCKED_PREFIX}style`);
  if (style) return rewriteStyleUrls(style, (u) => u).remote[0] ?? null;
  return null;
}

/** A declared size of a pixel or two: an image there to be fetched,
 *  not seen. */
export function isTrackingPixel(el: Element): boolean {
  const dim = (attr: string) => {
    const v = el.getAttribute(attr);
    return v === null ? null : Number.parseInt(v, 10);
  };
  const w = dim("width");
  const h = dim("height");
  return w !== null && h !== null && w <= 2 && h <= 2;
}

/** A placeholder before every blocked image or media element: what it
 *  is and where it would load from, the full URL on hover, and a click
 *  to let it load, but for one no source keeps a copy of. Idempotent: an
 *  element that already has its placeholder gets no second one. */
export function decorateRemoteMedia(root: ParentNode): void {
  for (const el of Array.from(
    root.querySelectorAll<Element>(
      `img.${BLOCKED_CLASS}, video.${BLOCKED_CLASS}, audio.${BLOCKED_CLASS}`,
    ),
  )) {
    if (el.previousElementSibling?.classList.contains(CHIP_CLASS)) continue;
    const notKept = el.classList.contains(NOT_KEPT_CLASS);
    const url = (notKept ? null : el.getAttribute(KEYED_ATTR)) ?? primaryUrl(el);
    if (!url) continue;
    const doc = el.ownerDocument;
    const chip = doc.createElement(notKept ? "span" : "button");
    // Not `instanceof`: the body is in the document frame, another realm.
    if (!notKept) chip.setAttribute("type", "button");
    chip.className = CHIP_CLASS;
    const pixel = isTrackingPixel(el);
    if (pixel) chip.classList.add(`${CHIP_CLASS}--pixel`);
    const waiting = el.classList.contains(WAITING_CLASS);
    if (waiting) chip.classList.add(`${CHIP_CLASS}--waiting`);
    if (notKept) chip.classList.add(`${CHIP_CLASS}--not-kept`);
    else chip.dataset.remoteUrl = url;
    chip.title = notKept
      ? `${absoluteRemote(url)}\nThis source keeps no copy of it, so it is not shown.`
      : waiting
        ? `${absoluteRemote(url)}\nLet load: it shows once this source's next download has fetched it.`
        : `${absoluteRemote(url)}\nClick to load it from ${hostOf(url) || "its host"}.`;
    const icon = doc.createElement("span");
    icon.className = `${CHIP_CLASS}-icon`;
    icon.setAttribute("aria-hidden", "true");
    icon.textContent = el.nodeName.toLowerCase() === "img" ? "🖼" : "🎞";
    const host = doc.createElement("span");
    host.className = `${CHIP_CLASS}-host`;
    host.textContent = hostOf(url) || url;
    chip.append(icon, host);
    const alt = pixel ? "tracking pixel" : (el.getAttribute("alt") ?? "").trim();
    if (alt) {
      const label = doc.createElement("span");
      label.className = `${CHIP_CLASS}-alt`;
      label.textContent = alt;
      chip.append(label);
    }
    el.before(chip);
  }
}
