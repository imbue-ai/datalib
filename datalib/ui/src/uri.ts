// Datalib's names: a `datalib:<kind>/<id>` link saying what something is,
// and the library it is in when it leaves the app
// (datalib/backend/uri/README.md). The Rust crate `datalib_uri` is the
// same; both read and write `tests/uri-fixtures.json` alike. A handle is
// named as its chip links to it, mostly in a scheme other apps follow
// (`mailto:`), so not every name starts `datalib:`.

import { handleFromUri, uriFromHandle } from "./cards/chipLinks";

/** A rendered page, and a section of it: a message's uuid, its
 *  `data-section-uuid`. */
export type DocName = { page: string; section: string | null };

const DOC = "datalib:doc/";

// What a page, a section and a photo are named by: a uuid
// (docs/dev/entity_ids.md). An id is put into a route, so one of any
// other shape (`..`) could name another route.
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** A uuid as Datalib writes one, with dashes, in either case. */
export function isUuid(id: unknown): id is string {
  return typeof id === "string" && UUID.test(id);
}

/** With a `title`, the page's uuid is written after it, as words and
 *  dashes (`datalib:doc/Ten-Forward-<uuid>`), for a person to read. The
 *  uuid alone says which page; a reader skips the words. */
export function writeDoc(name: DocName, title = ""): string {
  const slug = titleSlug(title);
  const page = slug ? `${slug}-${name.page}` : name.page;
  return name.section === null ? DOC + page : `${DOC}${page}#${name.section}`;
}

/** `null` for anything that is not a `doc` name, never a guess. */
export function parseDoc(link: string): DocName | null {
  if (!link.startsWith(DOC)) return null;
  const rest = link.slice(DOC.length);
  const hash = rest.indexOf("#");
  const titled = hash === -1 ? rest : rest.slice(0, hash);
  const section = hash === -1 ? "" : rest.slice(hash + 1);
  const page = titled.slice(-UUID_LEN);
  const words = titled.slice(0, -UUID_LEN);
  if (words !== "" && !SLUG.test(words)) return null;
  if (!isUuid(page) || (section !== "" && !isUuid(section))) return null;
  return { page, section: section === "" ? null : section };
}

const UUID_LEN = 36;

// What may stand before a page's uuid: anything up to a dash, but a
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

/** A node of a source's tree, by its `data_nodes` uuid. */
export function writeNode(id: string): string {
  return NODE + id;
}

/** The node's uuid, or `null` for anything that is not a `node` name. */
export function parseNode(link: string): string | null {
  if (!link.startsWith(NODE)) return null;
  const id = link.slice(NODE.length);
  return isUuid(id) ? id : null;
}

// A config entry's id: path segments of the portable filename characters,
// none of them `.` or `..`, as the config loader takes one.
const CONFIG_ID =
  /^(?!\.{1,2}(?:\/|$))[A-Za-z0-9_.][A-Za-z0-9_.-]*(?:\/(?!\.{1,2}(?:\/|$))[A-Za-z0-9_.][A-Za-z0-9_.-]*)*$/;

/** Whether `id` is a config entry's id, as a group's, a step's or an
 *  applet's name carries it. */
export function isConfigId(id: unknown): id is string {
  return typeof id === "string" && CONFIG_ID.test(id);
}

const GROUP = "datalib:group/";
const STEP = "datalib:step/";
const APPLET = "datalib:applet/";

/** A `[[groups]]` entry: a source, a comparison, an index. */
export function writeGroup(id: string): string {
  return GROUP + id;
}

/** The group's id, or `null` for anything that is not a `group` name. */
export function parseGroup(link: string): string | null {
  if (!link.startsWith(GROUP)) return null;
  const id = link.slice(GROUP.length);
  return isConfigId(id) ? id : null;
}

/** A `[[steps]]` entry, `<group>/<function>`. */
export function writeStep(id: string): string {
  return STEP + id;
}

/** The step's id, or `null` for anything that is not a `step` name. */
export function parseStep(link: string): string | null {
  if (!link.startsWith(STEP)) return null;
  const id = link.slice(STEP.length);
  return isConfigId(id) && id.includes("/") ? id : null;
}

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

/** `name` as it leaves the app, carrying the library it is in, before a
 *  page's section as a web address's query goes before its fragment:
 *  `datalib:doc/<page>?library=<uuid>#<section>`. A name in another app's
 *  scheme (a handle's `mailto:`) opens in that app and carries none. */
export function withLibrary(name: string, library: string): string {
  if (!name.startsWith(SCHEME)) return name;
  const hash = name.indexOf("#");
  if (hash === -1) return `${name}?${LIBRARY}${library}`;
  return `${name.slice(0, hash)}?${LIBRARY}${library}${name.slice(hash)}`;
}

/** The name a link carries and its library; `null` for a query that is
 *  anything but one library's uuid. The name is still to be read. */
export function splitLibrary(link: string): Link | null {
  if (!link.startsWith(SCHEME)) return { name: link, library: null };
  const q = link.indexOf("?");
  const hash = link.indexOf("#");
  if (q === -1 || (hash !== -1 && hash < q)) return { name: link, library: null };
  const end = hash === -1 ? link.length : hash;
  const query = link.slice(q + 1, end);
  const library = query.startsWith(LIBRARY) ? query.slice(LIBRARY.length) : "";
  if (!isUuid(library)) return null;
  return { name: link.slice(0, q) + link.slice(end), library };
}
