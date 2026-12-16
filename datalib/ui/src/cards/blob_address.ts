/**
 * The two kinds of reference to our own origin a document body may load
 * (`datalib/backend/blob_store/README.md`), both answered by the server
 * itself, so nothing in a body is rewritten to reach them:
 *
 * - a file's key, `/data/<group>/<function>/ref/<edge table>/<ref>`, the
 *   ref one percent-encoded segment, which a document names whether or
 *   not the file is held; and a part of an email stored under one,
 *   `…/part/<hash>`;
 * - bytes at their hash, `/data/<group>/<function>/blob/<hash>`, and a
 *   part of an email stored there, `…/blob/<hash>/part/<hash>`.
 *
 * Its own module so the rule is unit-testable without mounting a
 * component.
 */

const NOWHERE = "http://own.invalid";
const PART = "(/part/[0-9a-f]{64})?";
const BLOB_ADDRESS = new RegExp(`^/data/[^/]+/[^/]+/blob/[0-9a-f]{64}${PART}$`);
const KEY_ADDRESS = new RegExp(`^/data/([^/%]+)/([^/%]+)/ref/([a-z0-9_]+)/([^/]+)${PART}$`);

/**
 * The address `value` names, or null. A body is whatever its sender
 * wrote, and anything it names on this origin is a GET with the
 * person's cookie, so the reference is resolved as the browser would
 * (`..`, `%2e%2e`, `\`) and must land exactly on an address. A relative
 * reference names nothing.
 */
export function blobAddress(value: string): string | null {
  const v = value.trim();
  if (!v.startsWith("/")) return null;
  let url: URL;
  try {
    url = new URL(v, `${NOWHERE}/`);
  } catch {
    return null;
  }
  if (url.origin !== NOWHERE) return null;
  const path = url.pathname;
  return BLOB_ADDRESS.test(path) || keyAt(path) ? path : null;
}

/** A file's key, read back from its address. */
export type FileKey = {
  /** The address as the document wrote it. */
  address: string;
  group: string;
  function: string;
  edge: string;
  ref: string;
};

/**
 * The key `address` names, when it is a key address exactly as
 * `datalib_blob_store::ref_address` writes one; null for anything else.
 */
export function keyAt(address: string): FileKey | null {
  const m = KEY_ADDRESS.exec(address);
  if (!m) return null;
  const [, group, fn, edge, encoded] = m;
  let ref: string;
  try {
    ref = decodeURIComponent(encoded);
  } catch {
    return null;
  }
  if (!ref || encodeRef(ref) !== encoded) return null;
  return { address, group, function: fn, edge, ref };
}

/**
 * Whether `key` names a third party's file by the URL it is fetched
 * from: its edge is named `<source>_remote_media`
 * (`datalib_blob_store::REMOTE_EDGE_SUFFIX`). Loading one would tell
 * its host who read the document, so the page holds it back until a
 * person lets the source's download fetch it.
 */
export function isThirdParty(key: FileKey): boolean {
  return key.edge.endsWith(REMOTE_EDGE_SUFFIX);
}

const REMOTE_EDGE_SUFFIX = "_remote_media";

/** A ref as the Rust side's `urlencoding::encode` writes it: every byte
 *  but `A-Z a-z 0-9 - _ . ~` as `%XX`. */
function encodeRef(ref: string): string {
  return encodeURIComponent(ref).replace(
    /[!'()*]/g,
    (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`,
  );
}
