// Datalib's names: a `datalib:<kind>/<id>` link saying what something is,
// and the library it is in when it leaves the app
// (datalib/backend/uri/README.md). The Rust crate `datalib_uri` is the
// same; both read and write `tests/uri-fixtures.json` alike. A handle is
// named as its chip links to it, mostly in a scheme other apps follow
// (`mailto:`), so not every name starts `datalib:`.

import { handleFromUri, uriFromHandle } from "./cards/chipLinks";

// What a node, a photo and a contact are named by: a uuid
// (docs/dev/entity_ids.md). An id is put into a route, so one of any
// other shape (`..`) could name another route.
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** A uuid as Datalib writes one, with dashes, in either case. */
export function isUuid(id: unknown): id is string {
  return typeof id === "string" && UUID.test(id);
}

const UUID_LEN = 36;

const HEX32 = /^[0-9a-f]{32}$/i;

/** `s` when it is a whole uuid, dashed or 32 bare hex digits, in either
 *  case: lowercase with dashes. Mirrors `datalib_uuid_text::canonical`. */
function canonicalUuid(s: string): string | null {
  const hex = isUuid(s) ? s.replace(/-/g, "") : HEX32.test(s) ? s : null;
  if (hex === null) return null;
  const h = hex.toLowerCase();
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

/** The uuid a word ends in, lowercase with dashes: a bare one, or the last
 *  part of a slug or a link (`Shift-Roster-<id>`, `…/p/<id>?pvs=4`), as an
 *  `at:` or `under:` value is read. Mirrors `datalib_uuid_text::at_end`. */
export function uuidAtEnd(word: string): string | null {
  let w = word.trim().split(/[?#]/)[0]!;
  if (w.endsWith("/")) w = w.slice(0, -1);
  for (const len of [UUID_LEN, 32]) {
    const at = w.length - len;
    if (at < 0 || (at > 0 && w[at - 1] !== "-" && w[at - 1] !== "/")) continue;
    const id = canonicalUuid(w.slice(at));
    if (id) return id;
  }
  return null;
}

// What may stand before a node's uuid: anything up to a dash, but a
// character that would end the path or start another part of the link.
const SLUG = /^[^/?#]*-$/;

const SLUG_MAX = 60;

/** A title's ASCII letters and digits, a dash between each run, up to
 *  about sixty characters; accents dropped (`Café` is `Cafe`). Empty for
 *  a title with none, such as one in another script. */
export function titleSlug(title: string): string {
  const runs =
    title
      .normalize("NFKD")
      .replace(/\p{M}/gu, "")
      .match(/[A-Za-z0-9]+/g) ?? [];
  let out = "";
  for (const run of runs) {
    const next = out ? `${out}-${run}` : run;
    if (next.length > SLUG_MAX) return out || run.slice(0, SLUG_MAX);
    out = next;
  }
  return out;
}

const PHOTO = "datalib:photo/";

/** A photo or video, by its grid row's uuid. */
export function writePhoto(id: string): string {
  return PHOTO + id;
}

/** The photo's id, or `null` for anything that is not a `photo` name. */
export function parsePhoto(link: string): string | null {
  if (!link.startsWith(PHOTO)) return null;
  const id = link.slice(PHOTO.length);
  return isUuid(id) ? id : null;
}

const NODE = "datalib:node/";

/** A node of the library, by its uuid: a page, a message in one, a
 *  channel, a folder. With a `title`, it is written before the uuid as
 *  words and dashes (`datalib:node/Ten-Forward-<uuid>`), for a person to
 *  read; the uuid alone says which node, and a reader skips the words. */
export function writeNode(id: string, title = ""): string {
  const slug = titleSlug(title);
  return slug ? `${NODE}${slug}-${id}` : NODE + id;
}

/** The node's uuid, or `null` for anything that is not a `node` name. */
export function parseNode(link: string): string | null {
  if (!link.startsWith(NODE)) return null;
  const titled = link.slice(NODE.length);
  const id = titled.slice(-UUID_LEN);
  const words = titled.slice(0, -UUID_LEN);
  if (words !== "" && !SLUG.test(words)) return null;
  return isUuid(id) ? id : null;
}

// A config entry's id: path segments of the portable filename characters,
// none of them `.` or `..`, as the config loader takes one.
const CONFIG_ID =
  /^(?!\.{1,2}(?:\/|$))[A-Za-z0-9_.][A-Za-z0-9_.-]*(?:\/(?!\.{1,2}(?:\/|$))[A-Za-z0-9_.][A-Za-z0-9_.-]*)*$/;

/** Whether `id` is a config entry's id, as an applet's name carries
 *  it. */
export function isConfigId(id: unknown): id is string {
  return typeof id === "string" && CONFIG_ID.test(id);
}

const APPLET = "datalib:applet/";

/** An `[[applets]]` entry. */
export function writeApplet(id: string): string {
  return APPLET + id;
}

/** The applet's id, or `null` for anything that is not an `applet` name. */
export function parseApplet(link: string): string | null {
  if (!link.startsWith(APPLET)) return null;
  const id = link.slice(APPLET.length);
  return isConfigId(id) && !id.includes("/") ? id : null;
}

const CONTACT = "datalib:contact/";

/** One of your contacts, by its id in the contacts store. */
export function writeContact(id: string): string {
  return CONTACT + id;
}

/** The contact's id, or `null` for anything that is not a `contact` name. */
export function parseContact(link: string): string | null {
  if (!link.startsWith(CONTACT)) return null;
  const id = link.slice(CONTACT.length);
  return isUuid(id) ? id : null;
}

const ANNOTATION = "datalib:annotation/";

/** Something said about a thing, by its id in the Annotations store. */
export function writeAnnotation(id: string): string {
  return ANNOTATION + id;
}

/** The annotation's id, or `null` for anything that is not an
 *  `annotation` name. */
export function parseAnnotation(link: string): string | null {
  if (!link.startsWith(ANNOTATION)) return null;
  const id = link.slice(ANNOTATION.length);
  return isUuid(id) ? id : null;
}

const FILE = "datalib:file/";

/** A file in the library's folder, by its path from the library's root;
 *  the server says where that is on disk. Every byte of a segment but
 *  `A-Z a-z 0-9 - . _ ~` is written `%XX`. `null` for a path that is not
 *  one (`isLibraryPath`). */
export function writeFile(path: string): string | null {
  if (!isLibraryPath(path)) return null;
  const segment = (s: string) =>
    encodeURIComponent(s).replace(
      /[!'()*]/g,
      (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`,
    );
  return FILE + path.split("/").map(segment).join("/");
}

/** The file's path under the library's root, or `null` for anything that
 *  is not a `file` name. */
export function parseFile(link: string): string | null {
  if (!link.startsWith(FILE)) return null;
  const segments: string[] = [];
  for (const written of link.slice(FILE.length).split("/")) {
    if (!SEGMENT.test(written)) return null;
    let segment: string;
    try {
      segment = decodeURIComponent(written);
    } catch {
      return null;
    }
    if (segment.includes("/")) return null;
    segments.push(segment);
  }
  const path = segments.join("/");
  return isLibraryPath(path) ? path : null;
}

// A path segment as RFC 3986 lets a link hold one: `%XX` escapes and
// the characters it may hold as they are.
const SEGMENT = /^(?:[A-Za-z0-9\-._~!$&'()*+,;=:@]|%[0-9A-Fa-f]{2})*$/;

/** Whether `path` names a place under a folder, and no other: segments
 *  joined by `/`, none of them empty, `.` or `..`, and none holding a `\`
 *  or a NUL. */
export function isLibraryPath(path: string): boolean {
  return path
    .split("/")
    .every((s) => s !== "" && s !== "." && s !== ".." && !s.includes("\\") && !s.includes("\0"));
}

/** A way to reach someone, as it is stored (`email:…`, `slack:T/U`),
 *  written as its chip's link: `mailto:`, `tel:`, Slack's own link, a
 *  LinkedIn profile, else `datalib:handle/<kind>/<value>`. */
export function writeHandle(handle: string): string | null {
  return uriFromHandle(handle);
}

/** The handle a name is, as it is stored, or `null` for anything that
 *  names none this build knows. */
export function parseHandle(link: string): string | null {
  return handleFromUri(link);
}

const SCHEME = "datalib:";

/** A name, and the library it is in when the link names one. */
export type Link = { name: string; library: string | null };

const LIBRARY = "library=";

/** `name` as it leaves the app, carrying the library it is in as a
 *  query: `datalib:node/<uuid>?library=<uuid>`. A name in another app's
 *  scheme (a handle's `mailto:`) opens in that app and carries none. */
export function withLibrary(name: string, library: string): string {
  return name.startsWith(SCHEME) ? `${name}?${LIBRARY}${library}` : name;
}

/** The name a link carries and its library; `null` for a query that is
 *  anything but one library's uuid. The name is still to be read. */
export function splitLibrary(link: string): Link | null {
  const q = link.indexOf("?");
  if (!link.startsWith(SCHEME) || q === -1) return { name: link, library: null };
  const query = link.slice(q + 1);
  const library = query.startsWith(LIBRARY) ? query.slice(LIBRARY.length) : "";
  if (!isUuid(library)) return null;
  return { name: link.slice(0, q), library };
}
