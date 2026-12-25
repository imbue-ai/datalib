// Thin fetch wrapper for the Datalib HTTP API.

import type { ProbeNoun } from "./config/catalog";
import type {
  ChipKind,
  ColumnType,
  ConnectPhase,
  ConnectState,
  DagRunState,
  PassState,
  RunKind,
  JobKind,
  Network,
} from "./generated/enums";
import { ApiError, errorDetail, FailureError, isNotNow } from "./apiError";
import { pushToast } from "./toasts";

// The closed vocabularies the server serializes are generated from the
// Rust enums into `./generated/enums`, and re-exported here so callers
// keep one import. A variant added in Rust reaches these without a hand
// edit; `bazel run //datalib/backend/http:ui_enums.update` regenerates.
export type { ChipKind, ColumnType, ConnectPhase, ConnectState, DagRunState, PassState, JobKind };

// `DiffStatus` in datalib_schema, hand-kept in step.
export type DiffStatus = "added" | "removed" | "modified" | "unchanged";

/// A node above a row: its name, its kind, and the key that finds it
/// (`channel`, `project`, `org`, `account`) where its kind has one.
export type AboveNode = {
  uuid: string;
  name: string | null;
  kind: string;
  search_key: string | null;
};

export type SearchRow = {
  uuid: string;
  // The uuid of the rendered document the row is part of, its own
  // `is_document` row. What `{UNIFIED_GRID_AND_SEARCH_INDEX}/doc/{document_uuid}` is
  // asked for when the user clicks a row in the preview pane.
  document_uuid: string | null;
  message_index: number | null;
  snippet: string;
  sender: string;
  // When the thing came into being, as the source wrote it. Null when
  // the row has no source-side timestamp (a contact, or any row whose
  // underlying entity isn't event-shaped). The grid renders null as an
  // empty cell.
  created_at: string | null;
  // When it last changed, as the source wrote it: the last message of a
  // thread, a PR's updated_at, a vCard's REV. Null on a row not known
  // to have changed since created_at — most messages.
  modified_at: string | null;
  // When it last changed at its source: modified_at, else created_at,
  // unless the provider knows better. What newest-first sorts on.
  touched_at: string | null;
  // True on the one row per rendered document that *is* the document
  // (the thread, the PR, the page); false on every row inside one.
  // `is:document` in the search bar.
  is_document: boolean;
  // The row's own name, where it is a named thing: a document, a
  // channel, a folder. Null on a row inside a document.
  name: string | null;
  // The nodes above the row, top first, ending at its document: a
  // message's workspace, channel and thread, a file's folders. `above_uuid`
  // is the nearest, what the In cell's Keep only keeps; `above_ref` is the
  // In cell, one chip each, its document's a chip that opens it.
  above: AboveNode[];
  above_uuid: string | null;
  above_ref?: Identity[];
  // The provider's human label ("Slack") — a property of the source
  // *type*. Two Slack workspaces both say "Slack"; source_id is what
  // separates them.
  source: string;
  // The `datalib_nodes.provider` tag behind `source` (`slack`, `claude`).
  provider: string;
  // `source_id` resolved for the grid's Source column, by the applet
  // from the config: the group's name, led by the configured source's
  // own mark (Gmail, not Mail).
  source_ref?: Identity;
  // The **id** of the configured source this row came from: the group's
  // directory under the data root.
  // Empty when the row has no rendered document. The name a person gave
  // that group lives in config.toml, not here — the grid joins the two
  // client-side so renaming never needs a re-index.
  source_id: string;
  kind: string;
  author: string;
  // The author's handle where the source has one, and the Author cell
  // the applet resolves from it: the handle as a URI for its id, the
  // author as shown for its label (docs/dev/chips.md).
  author_handle: string | null;
  author_ref: Identity | null;
  // On a contact's own row: who it is about, its first email address and
  // phone number as written, and the Contact cell the applet resolves
  // from them (a chip where the address or number makes a handle).
  // Null on every other row.
  contact: string | null;
  email: string | null;
  phone: string | null;
  contact_ref?: Identity | null;
  // The Name cell the applet resolves: the row's own name. A contact's
  // own row's Contact chip; a document's chip, or the people a
  // conversation is named after; empty on a row inside a document.
  name_ref?: Identity[];
  // Public URL for the row's source artifact (Slack permalink, LinkedIn
  // post, …); empty when none.
  source_url: string;
  // The upstream's own id for this entity (the datalib_nodes
  // `upstream_id` column); empty when the provider hasn't been
  // ported onto `datalib_id` yet. This is what "Copy source ID(s)"
  // copies, as opposed to `uuid` — ours resolves inside datalib, this
  // one resolves upstream.
  upstream_id: string;
  // What sort of upstream thing the row is, in the provider's own
  // vocabulary (`"pull_request"`, `"pr_review_comment"`, `"page"`).
  // Empty when unset. Disambiguates `upstream_id`, whose numeric
  // ids overlap across a provider's API namespaces.
  upstream_entity_kind: string;
  // Bytes on disk for what this row describes (a measured file or
  // store, a sized artifact). Null for rows with no meaningful size.
  size_bytes: number | null;
  // How many things this row counts (rows in a measured table, pages in
  // a PDF). Null for rows that are a single thing.
  item_count: number | null;
  // How the row differs between the two commits its diff group compares
  // (`DiffStatus` in datalib_schema). Null on every real source's rows —
  // non-null is what says a row came from a diff tree.
  diff_status: DiffStatus | null;
  // For a modified row, the columns whose value differs, `|`-joined.
  diff_changed_columns: string | null;
  // The row's picture, as a `datalib:photo/<id>` name (`uri.ts`). Null on
  // a row with none of its own.
  image: string | null;
  // On a problem's own row (`kind:Problem`): `error` or `warning`, what
  // went wrong in one word, and the step that found it. Null elsewhere.
  severity: string | null;
  code: string | null;
  step_id: string | null;
  // Rank score. Present when the row came from a ranked free-text
  // search; omitted for a query of structured terms alone.
  score?: number;
  // The row's own name, `datalib:node/<uuid>` (`uri.ts`), for an agent
  // reading the rows; the grid opens a row by `RowsSpec.document`.
  link?: string;
};

// Subset of `query_echo` the UI inspects. The backend ships additional
// keys (free_text, filters, resolved_type, …) that we ignore; typing
// only what we consume keeps the contract narrow.
export type QueryEcho = {
  // Set when a free-text search failed to rank; the response then has no
  // rows, and the grid says why in a banner.
  search_error?: string | null;
  // True when free text was asked before any sync built a search index: no
  // rows, and not a failure.
  search_index_missing?: boolean;
  // What part of the search could not answer, when the rest did.
  partial?: string | null;
  [key: string]: unknown;
};

/// What a paged grid reads of its rows beyond their columns — see
/// `datalib_columns::RowsSpec`.
export type RowsSpec = {
  // The field that names a row.
  row_key: string;
  // The document a selected row opens: the first of `fields` the row has
  // a value in, at the section its `anchor` field names.
  document: { fields: string[]; anchor: string };
  // The search index ranks free text, best first; `like` matches a substring and keeps
  // the rows' order.
  free_text: "ranked" | "like";
};

/// One page of a paged table's rows: the search's, or the problems'.
export type RowsResponse<Row> = RowsSpec & {
  // Only the search has one.
  query_echo?: QueryEcho;
  // The columns the rows carry, typed — see `ColumnSpec`.
  columns: ColumnSpec[];
  // One page of the rows, from `offset`.
  rows: Row[];
  // Every row the search holds, not just this page's.
  total: number;
  // Where the next page starts; null when this one reaches the end.
  next_offset: number | null;
  // The search's alone, on its first page in an order newest first by a
  // date: how many rows are still to come. Null for any other order or
  // for free text.
  now_at?: number | null;
  // The index commit the search was read at; null with no index yet.
  at: string | null;
  // Backend-side errors that don't fail the response — e.g. the
  // structured-search SQL errored and we returned zero rows rather than
  // surface a 500. `api.ts` raises each as a toast so the user sees
  // them; the field is omitted when empty (serde `skip_serializing_if`).
  errors?: string[];
  // The errors are a refusal, until an upgrade has rebuilt the index.
  not_now?: boolean;
  // Why the query cannot be read as typed (the search's alone). Not an
  // error: mid-keystroke it is usually a filter not finished yet.
  refused?: string[];
  // The search's alone: which of the ids the request named in `among` are
  // among its rows. Absent when it named none.
  among?: string[];
  // The problems' alone: each row carries `muted` (`yes` or `no`), and
  // `POST <url>/mute` mutes or unmutes rows (`muteProblems`).
  mutes?: boolean;
};

export type SearchResponse = RowsResponse<SearchRow> & { query_echo: QueryEcho };

// Rendered markdown is write-only output. The backend ships the body verbatim
// (it holds no front matter) and the UI runs markdown-it on it. Per-section
// scrolling/highlighting uses the `<div data-section-uuid="…">`
// wrappers the renderer emits (one per message, plus nested ones for
// tool_use / tool_result / thinking blocks). The attribute value is
// the same as the node's `uuid` column.
// One row from the `edges` table joined with the destination
// markdown's title. The backend produces this list on every
// `{UNIFIED_GRID_AND_SEARCH_INDEX}/doc/{uuid}` response — see `EdgeRowOut` in
// `datalib/backend/core/src/repo.rs`. `src_anchor_uuid`/
// `dst_anchor_uuid` reference values the renderer emits as
// `data-section-uuid` attributes in the body; null means the
// corresponding side is the whole document.
export type EdgeOut = {
  edge_uuid: string;
  src_document_uuid: string;
  src_anchor_uuid: string | null;
  dst_document_uuid: string;
  dst_anchor_uuid: string | null;
  label: string | null;
  dst_title: string | null;
};

/// The words a problem's closed vocabularies take. Mirrors
/// `datalib_problems`; change both halves together.
export type ProblemSeverity = "error" | "warning" | "info";
export type ProblemStage =
  "fetch" | "parse" | "render" | "datalib_node" | "time_series" | "occurrences" | "embed" | "run";
export type ProblemOutcome = "dropped" | "nulled" | "ok";
export type ProblemReason =
  | "undeserializable"
  | "no_identity"
  | "coercion_failed"
  | "uncovered_type"
  | "unsupported_json"
  | "deliberate_loss"
  | "render_failed"
  | "fetch_failed"
  | "blob_missing"
  | "over_size_limit"
  | "not_found"
  | "forbidden"
  | "ignored"
  | "no_document"
  | "silent"
  | "network_refused"
  | "noted"
  | "no_picture"
  | "not_decoded";

/// One problem on a document, as the document view lists it above the
/// body. Mirrors the applet's `DocProblem`.
export type DocProblem = {
  problem_uuid: string;
  severity: ProblemSeverity;
  stage: ProblemStage;
  outcome: ProblemOutcome;
  reason: ProblemReason;
  field: string | null;
  rule: string | null;
  sample: string;
  /// The section this is about, when the record survived as a row; a
  /// dropped record has no section to jump to.
  item_uuid: string | null;
  first_seen_at_utc: string;
  /// A person muted it: still listed, and counted nowhere.
  muted: boolean;
};

/// One piece of a document's body, in order: a message (`uuid`), or a
/// piece of the page's frame (a title, a `<details>` opener). A message
/// in a box names the box's `class`, and `md` is what is inside it.
export type BodyPiece = { uuid: string | null; class?: string | null; md: string };
/// A fold a renderer drew around a run of pieces (a run of tool steps,
/// another version), with its class and its summary, HTML the renderer
/// escaped.
export type BodyFold = { fold: string; summary: string; pieces: BodyNode[] };
export type BodyNode = BodyPiece | BodyFold;

export type DocumentResponse = {
  document_uuid: string;
  name: string | null;
  /// The nodes above the document, top first: its channel and
  /// workspace, its project and organization, its folders.
  above: AboveNode[];
  created_at: string | null;
  source_label: string | null;
  source_url: string | null;
  /// The configured source this document came from, as the grid's
  /// Source column shows it; null when no node points at the doc.
  source_ref: Identity | null;
  /// The picture the document is, where it is one (`datalib:photo/…`):
  /// such a document has no page, and `pieces` is empty.
  image?: string | null;
  /// The body as the renderer's pieces, each fold a node around the
  /// pieces it holds, so each message renders as a fragment of its own
  /// (`renderDocument.ts`). Empty for a picture.
  pieces: BodyNode[];
  /// Asked for a page: the cursor of the page above it, or null at the
  /// document's start.
  before?: number | null;
  /// Asked for a page: the cursor of the page below it, or null at the
  /// document's end.
  after?: number | null;
  /// The render store's commit the pieces were read at; a cursor is good
  /// for that version only.
  version?: string | null;
  outgoing_edges: EdgeOut[];
  /// What render could not fully do to this document, errors first.
  problems: DocProblem[];
  /// Anything the applet could not read while answering.
  errors?: string[];
};

// One rendered document (its document row), as listed by the applet
// for the document-picker card. `document_uuid` is the same UUID
// `documentView(...)` / `{UNIFIED_GRID_AND_SEARCH_INDEX}/doc/{uuid}` take.
export type DocEntry = {
  document_uuid: string;
  title: string | null;
  kind: string;
  provider: string;
  created_at: string | null;
};
// --- Remote media (issue #648) --------------------------------------------
// A document's images on remote hosts are held back until a person lets
// them load. A decision is an allow row in `system/remote_media`, and the
// server is the one judge of what a row covers: the page asks it which
// of a document's references may load, and the source's download fetches
// those into its own blob store, where the page loads them by their key.
// Mirrors `app_schema::remote_media` and `http/src/remote_media.rs`.

export type AllowScope = "url" | "document" | "host" | "source" | "record";

export type RemoteAllow = {
  allow_uuid: string;
  scope: AllowScope;
  /// The URL, the document's document uuid, the host, or the source's id.
  key: string;
  created_at_utc: string;
  tz_offset: string | null;
};

/// The allow rows as a typed table, for `tableView({ url })`.
export const REMOTE_ALLOW_TABLE = "/api/remote_media/allow";

/// What a document is, for the rows that name it or its source; sent
/// with every ask, since a `document` or `source` row covers only what is
/// loaded for it.
export type RemoteContext = { document: string | null; source: string | null };

/// Which of the file keys a body names hold bytes in their source's blob
/// store, by address (`datalib/backend/blob_store/README.md`).
export async function checkKeys(addresses: string[], signal?: AbortSignal): Promise<Set<string>> {
  if (addresses.length === 0) return new Set();
  const r = await fetch("/api/data/held", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ addresses }),
    signal,
  });
  if (!r.ok) throw new Error(`POST /api/data/held → ${r.status}: ${await r.text()}`);
  const { held } = (await r.json()) as { held: string[] };
  return new Set(held);
}

/// Which of `urls` a row lets load for `ctx`, each with its row. A
/// URL not in the answer is held.
export async function checkRemote(
  ctx: RemoteContext,
  urls: string[],
  signal?: AbortSignal,
): Promise<Map<string, RemoteAllow>> {
  if (urls.length === 0) return new Map();
  const r = await fetch("/api/remote_media/check", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ document: ctx.document, source: ctx.source, urls }),
    signal,
  });
  if (!r.ok) throw new Error(`POST /api/remote_media/check → ${r.status}: ${await r.text()}`);
  const { allowed } = (await r.json()) as { allowed: { url: string; rule: RemoteAllow }[] };
  return new Map(allowed.map((a) => [a.url, a.rule]));
}

export async function allowRemote(scope: AllowScope, key: string): Promise<RemoteAllow> {
  const r = await fetch(REMOTE_ALLOW_TABLE, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ scope, key }),
  });
  if (!r.ok) throw new Error(`POST ${REMOTE_ALLOW_TABLE} → ${r.status}: ${await r.text()}`);
  return (await r.json()) as RemoteAllow;
}

export async function deleteRemoteAllow(allowUuid: string): Promise<void> {
  const r = await fetch(`${REMOTE_ALLOW_TABLE}/${encodeURIComponent(allowUuid)}`, {
    method: "DELETE",
  });
  if (!r.ok && r.status !== 404) throw new Error(`DELETE allow → ${r.status}: ${await r.text()}`);
}

// --- Applets ----------------------------------------------------------------

/** Whether a failed call means the root simply runs no applet `id`: the
 *  gateway's 502 names the applet it has no entry for. */
export function appletAbsent(id: string, status: number, body: string): boolean {
  if (status !== 502) return false;
  try {
    return (JSON.parse(body) as { error?: string }).error === `no applet "${id}"`;
  } catch {
    return false;
  }
}

// --- The unified_grid_and_search_index applet --------------------------------------------
export const UNIFIED_GRID_AND_SEARCH_INDEX = "/applet/unified_grid_and_search_index";

// Newest-first listing of rendered documents (capped server-side).
export function fetchDocs(signal?: AbortSignal): Promise<DocEntry[]> {
  return getJson<DocEntry[]>(`${UNIFIED_GRID_AND_SEARCH_INDEX}/docs`, signal);
}

/// One node of the tree, by uuid: what a `datalib:node/…` link opens.
export type TreeNodeAbout = {
  uuid: string;
  source_id: string;
  kind: string;
  name: string | null;
  /// The document it is or is in: its own uuid for a page, its page's
  /// for a message; null for a node that is neither.
  document_uuid: string | null;
};

/// The node `uuid` names; an `ApiError` with status 404 when the index
/// holds none.
export function fetchNode(uuid: string, signal?: AbortSignal): Promise<TreeNodeAbout> {
  const path = `${UNIFIED_GRID_AND_SEARCH_INDEX}/node/${encodeURIComponent(uuid)}`;
  return getJson<TreeNodeAbout>(path, signal, { toast: false });
}

/// One node of the Library tree, as `GET …/library/children` answers it
/// (`applets/src/unified_grid_and_search_index/library.rs`). Hand-kept in
/// step with it.
export type LibraryChild = {
  /// The `datalib:` name it is called by: what to ask for to open it.
  name: string;
  label: string;
  kind?: string;
  /// A word drawn after the label: how much is filed under a person's
  /// label.
  description?: string;
  /// How many rows of the index are below it, at any depth: what
  /// `under:` it finds besides itself. Absent for a node the index holds
  /// nothing below.
  items?: number;
  has_children: boolean;
  /// The document a place is, when it is one.
  doc?: string;
  /// A source's mark, by its icon name.
  mark?: string;
  /// The source whose data this node is, or a link names: drawn as that
  /// source's group, which lives under Manage › Sources.
  source?: string;
  /// That source's group's node, as its chip names it.
  source_node?: string;
  /// A folder or a link a person keeps under Home.
  home?: boolean;
  /// What a link names, a `datalib:` name.
  target?: string;
  /// A link whose target the library no longer has.
  gone?: boolean;
  /// A label a person made, in the Annotations app: drawn with ✊.
  annotation_label?: boolean;
  /// The group of the config this node is, or a link names, by its id.
  group?: string;
  /// The step of the config this node is, or a link names, by its id.
  step?: string;
  /// Who a conversation with no name of its own is named after, the most
  /// active first: by handle, and the name it showed for each.
  people?: NamedPerson[];
  /// Who wrote it, by handle: a message's sender.
  author?: string;
  /// A node of a source's tree, which the index holds.
  indexed?: boolean;
};

/// Someone a node is named after; one with no handle is known by the name
/// shown alone.
export type NamedPerson = { handle?: string; shown: string };

/// What lies directly under one node of the Library tree, whatever kind
/// it is; `null` asks for the top.
export async function fetchLibraryChildren(
  node: string | null,
  signal?: AbortSignal,
): Promise<LibraryChild[]> {
  const query = node === null ? "" : `?node=${encodeURIComponent(node)}`;
  const path = `${UNIFIED_GRID_AND_SEARCH_INDEX}/library/children${query}`;
  return (await getJson<{ children: LibraryChild[] }>(path, signal)).children;
}

/// One node of the Library tree itself, as the level holding it lists it;
/// an `ApiError` with status 404 when the library has none.
export async function fetchLibraryNode(node: string, signal?: AbortSignal): Promise<LibraryChild> {
  const path = `${UNIFIED_GRID_AND_SEARCH_INDEX}/library/node?node=${encodeURIComponent(node)}`;
  return (await getJson<{ node: LibraryChild }>(path, signal, { toast: false })).node;
}

/// Each of `names` as `fetchLibraryNode` answers it, by the name it was
/// asked by, but for whether it opens, which is not read; a name of
/// nothing in this library is absent. What a node chip is drawn from.
export async function fetchLibraryNodes(names: string[]): Promise<Map<string, LibraryChild>> {
  const r = await fetch(`${UNIFIED_GRID_AND_SEARCH_INDEX}/library/nodes`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ names }),
  });
  if (!r.ok) throw new Error(`library/nodes → ${r.status}: ${await r.text()}`);
  const body = (await r.json()) as { nodes: Record<string, LibraryChild> };
  return new Map(Object.entries(body.nodes));
}

/// Where a node of the Library tree lives, its canonical path: the nodes
/// to open from the top down to it, and, for one the tree does not list
/// (a thread, a contact), its name, to show at the last of them. A link
/// of Home answers where what it names lives. An `ApiError` with status
/// 404 for a node the library does not have.
export async function fetchLibraryPath(node: string, signal?: AbortSignal): Promise<LibraryPath> {
  const path = `${UNIFIED_GRID_AND_SEARCH_INDEX}/library/path?node=${encodeURIComponent(node)}`;
  return getJson<LibraryPath>(path, signal, { toast: false });
}

export type LibraryPath = { path: string[]; open?: string };

/// One change to Home (`applets/src/unified_grid_and_search_index/home.rs`):
/// `POST …/library/<what>`, answered with what it made or did, or refused
/// with why (`{"error": …}`).
async function changeHome<T>(what: string, body: unknown): Promise<T> {
  const url = `${UNIFIED_GRID_AND_SEARCH_INDEX}/library/${what}`;
  const r = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const text = await r.text();
  if (!r.ok) {
    let why = text.trim();
    try {
      why = (JSON.parse(text) as { error?: string }).error ?? why;
    } catch {
      // Not the applet's own JSON: say what came.
    }
    throw new Error(why || `POST ${url} → ${r.status}`);
  }
  return JSON.parse(text) as T;
}

/// Makes a folder in `parent` (null: Home itself); answers its uuid.
export async function makeHomeFolder(parent: string | null, name: string): Promise<string> {
  return (await changeHome<{ uuid: string }>("folder", { parent, name })).uuid;
}

/// Puts a link to `target` in `parent`, called `name` until the target is
/// gone; answers its uuid.
export async function makeHomeLink(
  parent: string | null,
  target: string,
  name: string,
): Promise<string> {
  return (await changeHome<{ uuid: string }>("link", { parent, target, name })).uuid;
}

export async function renameHomeEntry(uuid: string, name: string): Promise<void> {
  await changeHome("rename", { uuid, name });
}

export async function moveHomeEntry(uuid: string, parent: string | null): Promise<void> {
  await changeHome("move", { uuid, parent });
}

/// Removes a folder or a link, and everything in a folder; answers how
/// many entries went.
export async function removeHomeEntry(uuid: string): Promise<number> {
  return (await changeHome<{ removed: number }>("remove", { uuid })).removed;
}

// --- The embedding map ------------------------------------------------------
// `unified_grid_and_search_index/embedding_map`, joined to the grid by the applet
// (applets/src/unified_grid_and_search_index/map.rs). Hand-kept in step with it.

/// The step that writes the map, as `config.toml` composes its id.
export const EMBEDDING_MAP_STEP = "unified_grid_and_search_index/embedding_map";

export type MapPoint = {
  document_uuid: string;
  x: number;
  y: number;
  title: string;
  /// The provider as the configured source's own mark names it (Gmail).
  provider: string;
  /// The source as `config.toml` names it.
  source: string;
  source_id: string;
  kind: string;
  created_at: string | null;
};

export type EmbeddingMapResponse = {
  /// False until the step has written a map.
  present: boolean;
  made_at: string | null;
  seed: { kept: number; near_neighbours: number; fresh: number } | null;
  /// Documents not embedded yet, so not on the map.
  unembedded: number;
  /// Points whose document the grid no longer has.
  unplaced: number;
  points: MapPoint[];
  errors?: string[];
};

export async function fetchEmbeddingMap(signal?: AbortSignal): Promise<EmbeddingMapResponse> {
  const r = await getJson<EmbeddingMapResponse>(
    `${UNIFIED_GRID_AND_SEARCH_INDEX}/embedding_map`,
    signal,
  );
  for (const e of r.errors ?? []) pushToast(e);
  return r;
}

/// The documents a filter matches, in the grid's search-bar grammar.
export async function fetchMapMatches(q: string, signal?: AbortSignal): Promise<Set<string>> {
  const params = new URLSearchParams({ q });
  const r = await getJson<{ document_uuids: string[]; errors?: string[] }>(
    `${UNIFIED_GRID_AND_SEARCH_INDEX}/embedding_map/matches?${params.toString()}`,
    signal,
  );
  for (const e of r.errors ?? []) pushToast(e);
  return new Set(r.document_uuids);
}

// --- search index state ----------------------------------------------------
export type DocIndexState = {
  indexed: boolean | null;
  embedded: boolean | null;
  // Present when either field is null, or when an otherwise-fine
  // document is not indexed. Shown as the cell's tooltip.
  note?: string;
};

export type IndexStateResponse = {
  // False for a data root that has never synced — there is no
  // index.sqlite, so every document is legitimately un-indexed.
  index_present: boolean;
  summary: { documents: number; embedded: number };
  // document_uuid → state. Every requested uuid appears.
  docs: Record<string, DocIndexState>;
  errors?: string[];
};

// Ask which of these rendered documents the search index holds. POST
// because the uuid list is as long as the grid's result set; the
// backend dedupes and caps it.
export async function fetchIndexState(
  documentUuids: string[],
  signal?: AbortSignal,
): Promise<IndexStateResponse> {
  const r = await fetch(`${UNIFIED_GRID_AND_SEARCH_INDEX}/index_state`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ document_uuids: documentUuids }),
    signal,
  });
  if (!r.ok) {
    throw new Error(`POST ${UNIFIED_GRID_AND_SEARCH_INDEX}/index_state → ${r.status}`);
  }
  const data = (await r.json()) as IndexStateResponse;
  if (data.errors && data.errors.length > 0) {
    for (const e of data.errors) pushToast(e);
  }
  return data;
}

export type Health = {
  ok: boolean;
  version: string;
  // This launch's row in the run store's `processes`, so the log panel
  // can open on the server serving the page; null when nothing is
  // being recorded.
  process_id: string | null;
  root: string;
  root_exists: boolean;
  // Absolute path of the file the running server published its API token
  // to. Used to tell a coding agent where to read it (see handoff.ts) —
  // the token itself never enters the UI.
  token_file: string;
  // This library's id, which a copied `datalib:` link carries
  // (`outsideLink.ts`).
  library_id: string | null;
  // A person's terminal cannot reach this library's sign-ins, so the
  // wizard offers no command to run.
  protected_library: boolean;
};

// Last successful /api/health payload. `fetchHealth` fills it; consumers
// that need a fact from it but can't await (the wayfinder builders in
// handoff.ts, which run inside sync click handlers) read it from here.
let lastHealth: Health | null = null;

export function healthSnapshot(): Health | null {
  return lastHealth;
}

// `toast: false` is for a caller that shows the failure where it happened.
/// `method: "POST"` is for a read that does work first and answers the
/// same body, like a walk of the data root (`…/refresh`).
type GetOptions = { toast?: boolean; method?: "GET" | "POST" };

type Answer = { ok: boolean; status: number; type: string | null; body: string };

/// GETs asked in one task share one request: the cards a live frame
/// reaches, or a card's sections mounting together, all ask in the same
/// task. Cleared once the task is over,
/// so a later ask, which may follow a change, always goes out.
const askedThisTask = new Map<string, Promise<Answer>>();

function sharedGet(url: string): Promise<Answer> {
  let answer = askedThisTask.get(url);
  if (!answer) {
    answer = fetch(url).then(async (r) => ({
      ok: r.ok,
      status: r.status,
      type: r.headers.get("Content-Type"),
      body: await r.text(),
    }));
    askedThisTask.set(url, answer);
    queueMicrotask(() => askedThisTask.delete(url));
  }
  return answer;
}

async function getJson<T>(
  url: string,
  signal?: AbortSignal,
  { toast = true, method = "GET" }: GetOptions = {},
): Promise<T> {
  // A caller that can abort keeps its own request.
  if (method === "GET" && !signal) {
    let a: Answer;
    try {
      a = await sharedGet(url);
    } catch (e) {
      if (toast) pushToast(`${url}: ${(e as Error).message}`);
      throw e;
    }
    if (!a.ok) {
      const err = new ApiError(url, a.status, errorDetail(a.body));
      if (toast) toastFailure(err);
      throw err;
    }
    return jsonBody<T>(url, a.type, a.body, toast);
  }
  let r: Response;
  try {
    r = await fetch(url, { signal, method });
  } catch (e) {
    // Network error / aborted before headers. Don't toast on abort
    // (caller-initiated cancellation, e.g. debounced search supersession).
    if (toast && (e as { name?: string }).name !== "AbortError") {
      pushToast(`${url}: ${(e as Error).message}`);
    }
    throw e;
  }
  if (!r.ok) {
    let body = "";
    try {
      body = await r.text();
    } catch {
      // ignore
    }
    const err = new ApiError(url, r.status, errorDetail(body));
    if (toast) toastFailure(err);
    throw err;
  }
  return jsonBody<T>(url, r.headers.get("Content-Type"), await r.text(), toast);
}

function toastFailure(err: ApiError): void {
  pushToast(err.message, "error", null, isNotNow(err));
}

// Only a body that says it is JSON is read as JSON: some same-origin
// paths serve what a stranger sent, and a link can name any path.
function jsonBody<T>(url: string, type: string | null, body: string, toast: boolean): T {
  const media = (type ?? "").split(";")[0].trim().toLowerCase();
  if (media !== "application/json") {
    const err = new Error(`${url}: the answer is ${media || "untyped"}, not JSON`);
    if (toast) pushToast(err.message);
    throw err;
  }
  return JSON.parse(body) as T;
}

/// A key a search bar takes, and what its values are
/// (`datalib_columns::SearchKeySpec`).
export type SearchKeySpec = {
  key: string;
  aliases: string[];
  values: KeyValues;
  /// A bare value matches in part and a quoted one whole.
  partial: boolean;
};

/// `datalib_columns::KeyValues`: what decides how a value is offered and
/// drawn. A source, group or step is drawn as its chip.
export type KeyValues = {
  kind: "text" | "words" | "source" | "group" | "step" | "stamp" | "person" | "node" | "box";
  words?: string[];
};

/// `datalib_columns::ValueSuggestion`.
/// `label`: what to show for a value that is an id, a contact's name.
export type ValueSuggestion = { value: string; count?: number; label?: string };

/// The keys the search bar at `base` takes: `${base}/keys`, for `base` a
/// table's search (`/applet/unified_grid_and_search_index/search`, `/api/log`).
export function fetchSearchKeys(base: string, signal?: AbortSignal): Promise<SearchKeySpec[]> {
  return getJson<SearchKeySpec[]>(`${base}/keys`, signal, { toast: false });
}

/// What the search bar at `base` suggests for `key`'s value: the values
/// holding `typed` among the rows the rest of the query `q` keeps.
export function fetchSearchValues(
  base: string,
  key: string,
  typed: string,
  q: string,
  signal?: AbortSignal,
): Promise<ValueSuggestion[]> {
  const params = new URLSearchParams({ key, typed, q });
  return getJson<ValueSuggestion[]>(`${base}/values?${params}`, signal, { toast: false });
}

export async function fetchHealth(signal?: AbortSignal): Promise<Health> {
  const h = await getJson<Health>("/api/health", signal);
  lastHealth = h;
  return h;
}

/// Which page of a search, and in what order: `sort` is a column id and
/// a direction (`created_at:desc`), or none for newest first (the search's rank
/// for free text). `through` names a row the page must reach, however
/// far past `offset` it is. `within` narrows it to one group,
/// `[[column, value], …]` as JSON.

export type SearchPageSpec = {
  offset?: number;
  sort?: string | null;
  through?: string | null;
  within?: string | null;
  /// Record ids the answer says are or are not among the search's rows,
  /// wherever they fall (`RowsResponse.among`).
  among?: string[];
};

export const SEARCH = `${UNIFIED_GRID_AND_SEARCH_INDEX}/search`;

export function fetchSearch(
  q: string,
  limit = 200,
  signal?: AbortSignal,
  options: GetOptions = {},
  spec: SearchPageSpec = {},
): Promise<SearchResponse> {
  return fetchRows<SearchRow>(SEARCH, q, limit, signal, options, spec) as Promise<SearchResponse>;
}

/// A page of the table `url` serves: `/search`, or another table that
/// pages the way it does.
export async function fetchRows<Row>(
  url: string,
  q: string,
  limit = 200,
  signal?: AbortSignal,
  options: GetOptions = {},
  spec: SearchPageSpec = {},
): Promise<RowsResponse<Row>> {
  const params = new URLSearchParams({ q, limit: String(limit) });
  if (spec.offset) params.set("offset", String(spec.offset));
  if (spec.sort) params.set("sort", spec.sort);
  if (spec.through) params.set("through", spec.through);
  if (spec.within) params.set("within", spec.within);
  if (spec.among?.length) params.set("among", JSON.stringify(spec.among));
  const r = await getJson<RowsResponse<Row>>(`${url}?${params.toString()}`, signal, options);
  // Backend returned 200 but is telling us something went sideways
  // (schema mismatch, fallback path errored, etc.). Surface each entry
  // as its own toast — the dedupe window in `pushToast` keeps repeated
  // keystroke-driven searches from spamming the tray.
  if (r.errors && r.errors.length > 0) {
    for (const e of r.errors) pushToast(e, "error", null, r.not_now);
  }
  return r;
}

/// Mutes or unmutes problem rows, by id, at a problems table's `url`
/// (`RowsResponse.mutes`). A muted row stays in the table and counts
/// toward nothing: not a Manage row's count, not the Dashboard's Needs you.
export async function muteProblems(url: string, ids: string[], muted: boolean): Promise<void> {
  const r = await fetch(`${url}/mute`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ problem_uuids: ids, muted }),
  });
  if (!r.ok) throw new Error(`POST ${url}/mute → ${r.status}: ${await r.text()}`);
}

/// One group of a table's rows: its value in each grouped column, how
/// many rows it holds, and its newest row, which its labels are read from.
export type RowGroup<Row> = { values: (string | null)[]; count: number; sample: Row };

export type GroupsResponse<Row = SearchRow> = {
  groups: RowGroup<Row>[];
  // More groups than one answer carries; the rest are left out.
  truncated: boolean;
  at: string | null;
  // Only the search has these two.
  search_error?: string | null;
  search_index_missing?: boolean;
  errors: string[];
  not_now?: boolean;
  refused?: string[];
};

/// The groups the rows of `url` (the search's, by default) fall into by
/// `by`, grid column ids outermost first and comma-joined
/// (`source_ref,kind`), each with its true count.
export async function fetchGroups<Row = SearchRow>(
  q: string,
  by: string,
  signal?: AbortSignal,
  url: string = SEARCH,
): Promise<GroupsResponse<Row>> {
  const params = new URLSearchParams({ q, by });
  const r = await getJson<GroupsResponse<Row>>(`${url}/groups?${params.toString()}`, signal, {
    toast: false,
  });
  for (const e of r.errors) pushToast(e, "error", null, r.not_now);
  if (r.truncated)
    pushToast("There are more groups than the grid can show; the rest are left out.");
  return r;
}

/// Where a page of a document starts: at an item's piece, or before or
/// after a cursor a page gave; the first page with none.
export type DocumentPage = { limit: number; at?: string; before?: number; after?: number };

export function fetchDocument(
  documentUuid: string,
  page?: DocumentPage,
  signal?: AbortSignal,
): Promise<DocumentResponse> {
  // A document's id names it alone — no disambiguation needed.
  const q = new URLSearchParams({ pieces: "true" });
  if (page) {
    q.set("limit", String(page.limit));
    if (page.at !== undefined) q.set("at", page.at);
    if (page.before !== undefined) q.set("before", String(page.before));
    if (page.after !== undefined) q.set("after", String(page.after));
  }
  return getJson<DocumentResponse>(
    `${UNIFIED_GRID_AND_SEARCH_INDEX}/doc/${encodeURIComponent(documentUuid)}?${q}`,
    signal,
  );
}

/// A document's markdown whole, as one string.
export async function fetchDocumentBody(
  documentUuid: string,
  signal?: AbortSignal,
): Promise<string> {
  const doc = await getJson<{ body?: string }>(
    `${UNIFIED_GRID_AND_SEARCH_INDEX}/doc/${encodeURIComponent(documentUuid)}`,
    signal,
  );
  return doc.body ?? "";
}

// --- Config / setup API ----------------------------------------------------

// One thing wrong with the config, and how much of it that costs.
// Mirrors `datalib_config::diagnostics` — see that module for why there
// are four severities and not two. In short:
export type Severity = "fatal" | "rejected" | "blocked" | "warning";

export type Diagnostic = {
  severity: Severity;
  // Which `[[groups]]` / `[[steps]]` / `[[applets]]` entry, when it is
  // about one. `id` is null when the id itself is what's broken; `index`
  // is null for problems raised after loading, where the array position
  // has already shifted and the id is the identity.
  entry: {
    kind: "group" | "step" | "applet" | "lock" | "package";
    index: number | null;
    id: string | null;
  } | null;
  message: string;
  // What to do about it — kept separate so it can be rendered as
  // secondary text rather than glued onto the message.
  help: string | null;
  // Byte range in the config text, for selecting the offending key in
  // the editor. Points at the key itself where the loader could find
  // it, else at the entry's `[[steps]]` header.
  span: [number, number] | null;
  line: number | null;
  column: number | null;
};

export type ConfigResponse = {
  // Absolute path of `<root>/config.toml`.
  path: string;
  // Whether that file exists yet (false on a fresh data root).
  exists: boolean;
  // Raw config text ("" when missing).
  text: string;
  // Whether the file is a config at all — i.e. nothing `fatal`.
  // Deliberately not "has no problems": a config with a rejected step
  // still loads and the app still runs on it. Ask `diagnostics`.
  parsed_ok: boolean;
  // The fatal diagnostic's message when parsed_ok is false.
  error: string | null;
  // Everything wrong with the file. Empty for a clean config.
  diagnostics: Diagnostic[];
  // Whether the app can serve its own views at all. False when the
  // file is not a config, or when it loads without a usable
  // `unified_grid_and_search_index` applet — that applet serves the grid, search and
  // the document view, so without it every view is a 502 — or when
  // the root was written by a newer datalib (`newer_root`). A root
  // with no config is `exists: false` and the first-run screen's
  // business, not this flag's.
  app_ready: boolean;
  // Set when this build refuses the root: the stores a newer datalib
  // wrote, and the version running. Its own screen, since there is
  // nothing to edit.
  newer_root: NewerRoot | null;
  source_count: number;
  // How to invoke the latchkey CLI on this install: the app-bundled
  // launcher's absolute path when running from the packaged app, else
  // an `npx -y latchkey@<pin>` fallback. Spliced into the Setup tab's
  // copy-pasteable credential snippets.
  latchkey_cli: string;
  // The launch's upgrade (dag/README.md §"Upgrading a root"): the raw
  // stores being migrated, then what is offered for a re-render.
  upgrade: Upgrade;
  // The newest "Compact the library" since the server started, while it
  // runs and after; null when there has been none.
  compaction: Compaction | null;
};

/// How a pass over the steps stands with one of them. A step that shrank
/// its store says how big it was before and after.
export type PassRow = {
  step: string;
  state: PassState;
  error: string | null;
  store_bytes?: { before: number; after: number };
};

export type Upgrade = {
  // The upgrade is not over: the prepare pass runs, or a step it marked
  // `needs_rerun` has not run again (or been turned off), or the request
  // re-running them is still open. What the app shows may be incomplete
  // meanwhile; the upgrade pill says so.
  upgrading: boolean;
  // The prepare pass is running: a step it has not reached, and what
  // reads one, waits for it.
  migrating: boolean;
  // The server has run its pass, or found it had none to run.
  settled: boolean;
  // Every step whose command the pass runs with `--prepare` appended,
  // in the order it runs them.
  steps: PassRow[];
  // The steps whose `--prepare` run reported `needs_rerun`: the roots of
  // the re-render the app offers. Empty while migrating.
  rerender: string[];
  // The request the server opened to re-run them, while it is open. It
  // reaches the index below them, and every other sync waits for it.
  request: string | null;
};

/// Mirrors `supervisor::Compaction` (dag/README.md §"Resets and purges").
export type Compaction = {
  id: string;
  // `compact` when old versions of rendered documents go too.
  kind: JobKind;
  // The loop is still on it.
  running: boolean;
  // Why it was not done, once it is over.
  error: string | null;
  // Every step whose command it runs with `--compact` or `--collect`
  // appended, in order; empty until the loop starts it.
  steps: PassRow[];
};

export type NewerRoot = {
  running: string;
  stores: { store: string; wrote: string }[];
};

export type SaveConfigResponse = {
  // Whether the text is acceptable — and, for a save, whether it was
  // written. True only when every entry loads: the PUT route is stricter
  // than the loader on purpose, so that "saved" keeps meaning "saved
  // with nothing dropped". A warning leaves it true.
  ok: boolean;
  // The first diagnostic, for a caller that wants one line.
  error: string | null;
  // All of them, so an editor can show every problem at once instead
  // of one save per typo.
  diagnostics: Diagnostic[];
  source_count: number;
};

// Ask what the server makes of some config text without saving it —
// the editor's linter. Same verdict `saveConfig` would give, and the
// same shape, minus the write.
export async function checkConfig(text: string, signal?: AbortSignal): Promise<SaveConfigResponse> {
  const r = await fetch("/api/config/check", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ text }),
    signal,
  });
  if (!r.ok) throw new Error(`config check failed: ${r.status}`);
  return (await r.json()) as SaveConfigResponse;
}

export function fetchConfig(signal?: AbortSignal): Promise<ConfigResponse> {
  return getJson<ConfigResponse>("/api/config", signal);
}

// Server-generated minimal starter config. Used when the root has no
// config yet; the user fills in sources via the Setup tab's buttons.
export function fetchConfigScaffold(signal?: AbortSignal): Promise<ConfigResponse> {
  return getJson<ConfigResponse>("/api/config/scaffold", signal);
}

// What POST /api/config/init did. `created` is false both when a
// config was already there (`text` is that file, `error` null) and when
// the backend refused, in which case `error` says why.
export type InitConfigResponse = {
  created: boolean;
  path: string;
  text: string;
  error: string | null;
};

// Initialize an empty data library: write the starter config.toml into
// a root that has none. The "only if absent" check lives server-side
// (one `create_new`), so this can't clobber a config that appeared in
// between — a second window, a migration, an agent editing the root.
export async function initConfig(signal?: AbortSignal): Promise<InitConfigResponse> {
  const r = await fetch("/api/config/init", { method: "POST", signal });
  if (!r.ok) {
    let detail = "";
    try {
      detail = await r.text();
    } catch {
      // ignore
    }
    throw new Error(detail ? `${r.status}: ${detail}` : `POST /api/config/init → ${r.status}`);
  }
  return (await r.json()) as InitConfigResponse;
}

// One step of the config's DAG (GET /api/dag), in topological order.
// `deps` are the edges — the ids the step names as inputs.
export type DagStep = {
  id: string;
  command: string;
  inputs: string[];
  outputs: string[];
  deps: string[];
  // What this step did the last time a sync reached it, from the
  // runner's own state — so a sync started from a terminal shows up here
  // exactly like one the app kicked off. Null when never reached.
  last_run: DagStepRun | null;
  // What it is doing, or did, for the sync `run` names. Null means that
  // sync has not reached it, which reads as queued.
  current_state: DagRunState | null;
  // What the step's newest invocation has reported, from the run store
  // (system/runs/runs.sqlite). Null when it has reported nothing — which is
  // not zero, and should read as a spinner rather than an empty bar.
  progress: DagStepProgress | null;
};

// A step's live numbers and words. `metrics` is the current value per
// series, keyed `name` or `name{labels}`; `done_total` and `queued` are the
// two the runner derives for a step reporting a plain count, and the
// pair a bar can be drawn from. Empty means the step has reported only
// `msg`, no numbers.
export type DagStepProgress = {
  msg: string | null;
  metrics: Record<string, number>;
  // `warn` and `error` log lines so far in its newest invocation.
  errors: number;
  // For a running step: seconds since any metric moved (since it
  // started, if none did), and since it last logged. A long progress
  // age with a short log age is "busy but not advancing".
  progress_age_secs: number | null;
  log_age_secs: number | null;
  updated_at_utc: string;
};

// What a step is doing, or did, in one run: the runner's `RunState`,
// generated into `./generated/enums`. The backend writes these words
// into the loop's store, `system/supervisor.sqlite`, and the UI switches
// on them.

export type DagStepRun = {
  // The run (the request) its last invocation served — what
  // `/api/runs/{run}/log` takes. Empty for an outcome an older build
  // recorded.
  run_id: string;
  // That invocation, what `invocation:` in the log's search takes. Empty
  // for an outcome an older build recorded.
  invocation_id: string;
  started_at: string;
  finished_at: string | null;
  // Empty while the step is still running.
  status: DagRunState | "";
  attempts: number;
  error: string | null;
};

// The sync in flight — the oldest open request — or the one that closed
// last.
export type DagRun = {
  run_id: string;
  started_at: string;
  finished_at: string | null;
  // Whether a runner actually holds the root right now. An open record
  // with `live: false` is a run that died — the lock is the truth, not
  // the absence of `finished_at`.
  live: boolean;
};

export type DagResponse = {
  ok: boolean;
  error: string | null;
  steps: DagStep[];
  run: DagRun | null;
};

export function fetchDag(signal?: AbortSignal): Promise<DagResponse> {
  return getJson<DagResponse>("/api/dag", signal);
}

// PUT the edited config text, which always lands in
// `<root>/config.toml`. The backend validates before persisting; a
// validation failure comes back as `{ok:false, error}` (HTTP 200), not
// a thrown error, so the caller can show it inline.
export async function saveConfig(text: string, signal?: AbortSignal): Promise<SaveConfigResponse> {
  const r = await fetch("/api/config", {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ text }),
    signal,
  });
  if (!r.ok) {
    let detail = "";
    try {
      detail = await r.text();
    } catch {
      // ignore
    }
    throw new Error(detail ? `${r.status}: ${detail}` : `PUT /api/config → ${r.status}`);
  }
  return (await r.json()) as SaveConfigResponse;
}

// --- Packages (docs/dev/packages.md) ---------------------------------------

/// One build in a package manifest.
export type PackageArtifact = { url: string; sha256: string; size?: number | null };

/// What one function's step runs, and how the step reads and what it
/// locks. Mirrors `StepCommand` in datalib/backend/packages/src/manifest.rs.
export type PackageCommand = {
  command: string;
  reads?: "pinned" | "files" | null;
  locks?: string[];
  network?: Network;
};

/// A source type a package adds: its group `type`, the command each
/// function runs, the command that probes it, its add-source form in the
/// shape of `CatalogEntry`, and the applets each source of the type gets.
export type PackageSource = {
  type: string;
  commands: Record<string, PackageCommand>;
  probe?: string | null;
  wizard: Record<string, unknown>;
  applets: PackageApplet[];
};

export type PackageApplet = {
  id: string;
  command: string;
  params?: Record<string, unknown> | null;
  network?: Network;
};

/// `datalib-package.toml`, as the server parsed it.
export type PackageManifest = {
  schema: number;
  name: string;
  version: string;
  description?: string | null;
  homepage?: string | null;
  step_protocol?: number | null;
  artifacts: Record<string, PackageArtifact>;
  sources: PackageSource[];
  /// The slots of each lock its steps hold.
  locks?: Record<string, number>;
};

/// A manifest fetched for review: what adding it would pin.
export type PackageLookup = {
  url: string;
  sha256: string;
  manifest: PackageManifest;
  target: string;
  /// The build this platform would get, `[target or "any", build]`.
  artifact: [string, PackageArtifact] | null;
};

export type PackageState = "installed" | "fetching" | "failed";

/// A `[[packages]]` entry and whether it is unpacked here.
export type PackageView = {
  id: string;
  source: string | null;
  url: string;
  sha256: string;
  state: PackageState;
  error: string | null;
  manifest: PackageManifest | null;
  used_by: string[];
};

export type PackagesResponse = { target: string; packages: PackageView[] };

export function fetchPackages(signal?: AbortSignal): Promise<PackagesResponse> {
  return getJson<PackagesResponse>("/api/packages", signal, { toast: false });
}

/// Fetch a package's manifest for review. Writes nothing.
export async function lookupPackage(source: string): Promise<PackageLookup> {
  return (await (await post("/api/packages/lookup", { source })).json()) as PackageLookup;
}

/// Unpack the package pinned at (`url`, `sha256`) in this library,
/// answering once it is there.
export async function installPackage(url: string, sha256: string): Promise<PackageManifest> {
  return (await (await post("/api/packages/fetch", { url, sha256 })).json()) as PackageManifest;
}

// --- Sync API --------------------------------------------------------------

/// A request as `GET /api/requests` serves it: a sync of `roots` and
/// everything downstream of them. Mirrors `datalib_http::RequestView`.
export type SyncRequest = {
  id: string;
  roots: string[];
  /// Who opened it: `ui`, `cli`, or the name an agent passed.
  by: string;
  /// `open`, or how it ended.
  state: "open" | "done" | "failed" | "stopped" | "closed";
  stop_requested_by: string | null;
  failed_step: string | null;
};

export type StoragePart = { label: string; bytes: number };

/// Bytes for one declared tree. Keyed on the path: a step's id, or a
/// group's directory — the folder its steps write into, measured as a
/// tree of its own so the group row has a series rather than a sum.
export type OutputStorage = {
  /// The tree, data-root-relative: a step id, a group id, or "." for
  /// the root.
  path: string;
  /// Absolute, for the desktop app's reveal-in-file-manager IPC.
  abs: string;
  /// The directory doesn't exist yet. Distinct from a real zero, so the
  /// UI shows "—" rather than "0 B".
  present: boolean;
  bytes: number;
  parts?: StoragePart[];
  /// Recent measurements, oldest first — the sparkline behind the
  /// number. **Compacted**: the backend records a sample only when the
  /// value moves, and never twice within five seconds, so this is a
  /// step function and not an evenly-spaced series. The first entry may
  /// predate the window; it is the value the window opens at. See
  /// `config/sparkline.ts`, which is the only thing that should be
  /// interpreting it.
  history: UsageSample[];
};

/// One measurement. `at` is ISO-8601 with an explicit offset.
export type UsageSample = { at: string; bytes: number };

/// What the storage endpoint answers: the whole root, every declared
/// tree in it, and how far back the histories reach.
export type PipelineStorage = {
  /// The data root as a whole — including trees no step declares
  /// (`system/`, the stores). Its `path` is ".".
  root: OutputStorage;
  /// One per declared tree — every group's directory and every step's
  /// — in config order.
  outputs: OutputStorage[];
  /// The span each `history` covers, in seconds. Read rather than
  /// assumed, so the plot and the data can't disagree about what
  /// "recent" means.
  window_secs: number;
  /// When the last walk finished, in UTC, or null when none has yet —
  /// the only case in which a zero doesn't mean an empty disk.
  measured_at_utc: string | null;
};

/// The backend walks the disk on a tick *while a sync is running*, and
/// not at all between runs — so the routine poll is a cheap read of
/// what it last found, and on an idle root that answer can be old.
/// `refresh` asks it to walk first. Pass it at the two moments the
/// stale answer would be wrong on screen rather than merely old: the
/// first paint, and a sync going terminal. Refreshes that arrive
/// together share one walk server-side.
export function fetchPipelineStorage(
  refresh = false,
  signal?: AbortSignal,
): Promise<PipelineStorage> {
  return refresh
    ? getJson<PipelineStorage>("/api/pipeline/storage/refresh", signal, { method: "POST" })
    : getJson<PipelineStorage>("/api/pipeline/storage", signal);
}

/// Free space on the data root's disk (`GET /api/pipeline/disk`). The
/// backend looks every ten seconds whatever is running, and says so with
/// a `disk` live frame when the number moves or the steps are paused or
/// let go.
export type DiskFree = {
  /// Null before the first look, or when the volume can't be measured
  /// — never a zero, which would read as a full disk.
  available_bytes: number | null;
  total_bytes: number | null;
  /// The config's `[disk_space]` lines, defaults filled in: under the
  /// pause line the loop starts no step and stops the running ones,
  /// until free space reaches the resume line.
  pause_below_bytes: number;
  resume_at_bytes: number;
  /// Paused: no step starts, and running ones are stopped.
  low: boolean;
  /// Compacted like `OutputStorage.history`.
  history: UsageSample[];
  window_secs: number;
};

export function fetchPipelineDisk(signal?: AbortSignal): Promise<DiskFree> {
  return getJson<DiskFree>("/api/pipeline/disk", signal);
}

// `system` and `section` are the rows the config never named: `system/`,
// the run log and the app's own stores; and the Applets heading over the
// applets filed under no group.
export type ManageRowKind = "group" | "step" | "applet" | "system" | "section";
export type ManagePhase = "ingest" | "render" | "index" | "other";

// ── The column-type vocabulary ─────────────────────────────────────
// `ColumnType` is `datalib_columns`'s, generated into `./generated/enums`.
// A table's producer declares a `ColumnSpec` per column and the typed
// viewer (`cards/TableGrid.ce.vue`) draws each cell by its type.

export type ColumnSpec = {
  field: string;
  header: string;
  type: ColumnType;
  description?: string;
  default_visible: boolean;
  editable: boolean;
  // How the producer's search bar filters on this column: the key a term
  // starts with, and the row field holding the value it names.
  // `partial`: the key matches a bare value in part, so a value written
  // to be matched whole is quoted.
  search?: { key: string; field: string; partial?: boolean };
  // On an identity column: the row field of chips drawn after the label,
  // as bare counts. Double-clicking them is a double-click on that field.
  badges?: string;
  // Pixels the column starts at, where its type's usual width is wrong.
  width?: number;
  // Hidden while every row holds the same value in it.
  hide_when_uniform?: boolean;
  // The producer cannot order its rows by it, so it offers no sort.
  unsorted?: boolean;
};

/// Something resolved before it was sent: the id the producer joins on,
/// the label a person reads, and an icon *token* the viewer maps to an
/// asset (`"slack"`, `"step:ingest"`).
export type Identity = {
  id: string;
  label: string;
  icon?: string | null;
  detail?: string | null;
  /// The node this names, as a chip's URI (`datalib:node/<uuid>`), when
  /// the viewer should draw it as a chip it can open.
  entity?: string | null;
  /// The `[[groups]]` or `[[steps]]` entry `entity` is the node of, by
  /// its id, when it is one: drawn as that entry's chip, not a document's.
  group?: string | null;
  step?: string | null;
};

export type Sample = { at: string; value: number };

export type Timeseries = {
  /// Null is "nothing measured yet" — the absence of a plot, not zero.
  value: number | null;
  /// What the value counts; `bytes` is drawn as a size.
  unit: string;
  /// Oldest first; compacted, so a step function rather than a grid.
  samples: Sample[];
  /// How far back the plot reaches, in seconds; each series says its
  /// own.
  window_secs: number;
  detail?: string | null;
};

/// One figure with the reasoning behind it. Mirrors
/// `datalib_columns::Quantity`.
export type Quantity = {
  /// Null when there is no figure; `note` then says why in a word.
  value: number | null;
  /// `count`, `bytes` or `seconds`.
  unit: string;
  note?: string | null;
  detail?: string | null;
};

/// One row's status, reduced to a vocabulary the Status column can
/// draw. Mirrors `datalib_columns::Status`.
export type StatusView = {
  key: string;
  label: string;
  /// When this status was reached, drawn beside its glyph. Feeds the
  /// "Last synced" column too, so the two can never disagree about
  /// which run they describe.
  at: string | null;
  /// When it last succeeded, whatever it has done since. Feeds "Last
  /// success"; older than `at` when the runs since have failed.
  last_success_at?: string | null;
  detail: string | null;
};

export type Chip = { kind: ChipKind; text: string; title: string };

/// A button on a row. Data decides whether it appears and what it says;
/// the viewer's code decides what it does.
/// `datalib_columns::Membership`: whether a row is in the set its column
/// names — in, out, or not known (`null`) — and whether that is an
/// agent's answer no person has reviewed.
export type Membership = {
  applies: boolean | null;
  proposed?: boolean;
  title?: string | null;
};

export type Action = {
  id: string;
  label: string;
  enabled: boolean;
  /// The enabled button's hover: what pressing it does.
  hint?: string | null;
  disabled_reason?: string | null;
  danger?: boolean;
  /// Drawn as an on/off switch in this position rather than a button.
  on?: boolean | null;
};

/// One row of the Manage screen's tree, as `GET /api/manage/rows`
/// assembles it. Mirrors `datalib_http::manage::ManageRow`; the field
/// comments are there.
export type ManageRow = {
  id: string;
  key: string;
  path: string[];
  kind: ManageRowKind;
  /// A group's or a step's node, `datalib:node/<id as words>-<uuid>`: what
  /// its chip names it by. Null for any other row.
  node: string | null;
  group: string | null;
  written_group: string | null;
  inputs: string[];
  phase: ManagePhase;
  function: string | null;
  params: Record<string, unknown>;
  name: Identity;
  type: Identity | null;
  dropped: Diagnostic | null;
  status: StatusView;
  status_from: string | null;
  /// Work the step says is ahead of it; blank on a group, whose steps
  /// count different things.
  queue: Quantity;
  /// When that queue empties at its recent pace; a group's is its
  /// slowest step's, or a stall anywhere.
  eta: Quantity;
  /// At rest, what the step's own queue still held when its last run
  /// ended: work the next sync starts on. A group's is its first step
  /// that owes.
  owed: Quantity;
  /// The error and warning rows of the problems list the step found,
  /// less the muted ones: a red and a yellow chip, each only when above
  /// zero; and a grey one for what only its log holds. A group sums its
  /// steps'.
  problems: Chip[];
  /// The problems grid's query for exactly the rows the red and yellow
  /// chips count; null when they count none.
  problems_query: string | null;
  /// The items the step's store holds, as of the run it last counted
  /// in, with the series behind them. No value — drawn blank — for
  /// every row but a render step and the group above it.
  items: Timeseries;
  /// What its Modal Sandboxes cost, in millionths of a dollar at list
  /// price, over the runs the run store keeps. Blank for every row but
  /// an `embed` step that used Modal and the group above it.
  spend: Timeseries;
  last_synced: string | null;
  last_success: string | null;
  disk: Timeseries;
  actions: Action[];
  seeds: string[];
  reveal_blocked: string | null;
  /// The open requests this row has work left in: what Stop stops.
  /// Several for a step more than one source's sync reaches.
  stop_request_ids: string[];
  /// Who turned this step off, while it is off.
  turned_off_by: string | null;
  last_run_id: string;
  live_run_id: string | null;
  reveal_path: string | null;
  raw_store_path: string | null;
};

export type ManageResponse = {
  ok: boolean;
  /// Why there are no rows: the file is not TOML at all. An entry with
  /// a problem is a row with a `dropped` reason, not an error.
  error: string | null;
  columns: ColumnSpec[];
  /// The rows form a tree; each carries its `path`.
  tree: boolean;
  run: DagRun | null;
  storage: {
    root: OutputStorage;
    window_secs: number;
    measured_at_utc: string | null;
  };
  rows: ManageRow[];
  /// Why no sync can be opened right now: the launch is updating the
  /// stores for this version. Every row's Sync says the same.
  sync_paused: string | null;
};

/// The Manage screen's rows, joined server-side. `refresh` walks the
/// disk before answering — see `fetchPipelineStorage` for when that is
/// worth asking for.
export function fetchManageRows(refresh = false, signal?: AbortSignal): Promise<ManageResponse> {
  return refresh
    ? getJson<ManageResponse>("/api/manage/rows/refresh", signal, { method: "POST" })
    : getJson<ManageResponse>("/api/manage/rows", signal);
}

/// One metric series of one step over one run: a running total, or the
/// `queued` gauge. Mirrors `datalib_http::manage::dashboard`.
export type DashboardSeries = { name: string; labels: string; points: Sample[] };

export type DashboardStep = {
  id: string;
  /// Took part in the run shown; nothing below is set when it did not.
  /// What is set is its newest invocation in that run.
  in_run: boolean;
  state: string | null;
  attempt: number | null;
  started_at_utc: string | null;
  finished_at_utc: string | null;
  error: string | null;
  msg: string | null;
  series: DashboardSeries[];
  /// `warn` and `error` lines, counted up over the run.
  warnings: Sample[];
  errors: Sample[];
  disk: Sample[];
};

export type Dashboard = {
  group: string;
  run: RunInfo | null;
  live: boolean;
  /// The group's recent runs, newest first.
  runs: RunInfo[];
  steps: DashboardStep[];
  disk: Sample[];
};

/// One group's sync as time series: the newest run its steps took part
/// in, or `run`.
export function fetchGroupDashboard(
  group: string,
  run: string | null = null,
  signal?: AbortSignal,
): Promise<Dashboard> {
  const q = run ? `?run=${encodeURIComponent(run)}` : "";
  return getJson<Dashboard>(
    `/api/manage/groups/${encodeURIComponent(group)}/dashboard${q}`,
    signal,
  );
}

/// What any endpoint that serves a typed table answers with, as far as
/// the viewer needs: the columns it declares and the rows. Extra keys
/// are the endpoint's own.
export type TableResponse = {
  columns: ColumnSpec[];
  rows: Record<string, unknown>[];
  /// The field that identifies a row; `key` when the endpoint does not say.
  row_key?: string;
  tree?: boolean;
  error?: string | null;
  /// Things the endpoint could not do and still answered — a filter
  /// the grammar refused, say. The rows are what the rest matched.
  errors?: string[];
};

export function fetchTable(url: string, signal?: AbortSignal): Promise<TableResponse> {
  return getJson<TableResponse>(url, signal);
}

/// One table as it stood after one commit. Mirrors
/// `datalib_history::TableState`.
export type HistoryTable = {
  table: string;
  /// The source's records rather than datalib's own bookkeeping
  /// (`datalib_history::holds_records`): what a commit's totals count.
  records: boolean;
  /// Rows after the commit.
  rows: number;
  added: number;
  deleted: number;
  modified: number;
};

/// One `dolt_commit`. `date` is ISO-8601 with an explicit `+00:00`.
export type HistoryCommit = {
  hash: string;
  /// First parent; null on the root commit.
  parent: string | null;
  committer: string;
  date: string;
  message: string;
  /// The invocation that made the commit, when the message ends in the
  /// step's ` invocation=<id>` stamp: what its log is filed under.
  invocation: string | null;
  /// The run an older build's step made the commit in, when the message
  /// ends in the ` run=<id>` stamp those builds wrote instead.
  run: string | null;
  /// Every table, largest first, as of this commit.
  tables: HistoryTable[];
};

/// One `.doltlite_db` file's log, newest first.
export type StoreHistory = {
  /// The file, data-root-relative.
  path: string;
  commits: HistoryCommit[];
  /// The store has more commits than `limit` allowed.
  truncated: boolean;
};

/// What `GET /api/pipeline/history` answers for one declared tree: a
/// step's store(s), or for a group every store under its steps.
export type TreeHistory = {
  tree: string;
  stores: StoreHistory[];
};

export function fetchTreeHistory(tree: string, signal?: AbortSignal): Promise<TreeHistory> {
  return getJson<TreeHistory>(`/api/pipeline/history?tree=${encodeURIComponent(tree)}`, signal);
}

/// A refused call's reason, as the server gave it.
async function refusal(url: string, r: Response): Promise<Error> {
  const detail = (await r.text().catch(() => "")).trim();
  return new Error(detail || `POST ${url} → ${r.status}`);
}

async function post(url: string, body?: unknown): Promise<Response> {
  const r = await fetch(url, {
    method: "POST",
    headers: body === undefined ? {} : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!r.ok) throw await refusal(url, r);
  return r;
}

/// The open requests, then the newest closed ones.
export function fetchRequests(signal?: AbortSignal): Promise<SyncRequest[]> {
  return getJson<SyncRequest[]>("/api/requests", signal);
}

/// Sync `roots` and everything downstream of them, one request per
/// source they belong to; no roots syncs every source.
export async function openRequest(roots: string[], by?: string): Promise<SyncRequest[]> {
  return (await (await post("/api/requests", { roots, by })).json()) as SyncRequest[];
}

export async function stopRequest(id: string): Promise<void> {
  await post(`/api/requests/${encodeURIComponent(id)}/stop`);
}

export async function turnOffStep(id: string): Promise<void> {
  await post(`/api/steps/${encodeURIComponent(id)}/turn_off`);
}

export async function turnOnStep(id: string): Promise<void> {
  await post(`/api/steps/${encodeURIComponent(id)}/turn_on`);
}

/// Empty what the targets wrote, keeping the history, and sync what reads
/// them. The loop stops any of them running and empties them at once,
/// whatever else is syncing; "queued" when one has not stopped yet.
export async function resetSteps(targets: string[]): Promise<"done" | "queued"> {
  const r = await post("/api/reset", { targets });
  return r.status === 202 ? "queued" : "done";
}

/// Give back the disk no commit of any store reaches and write each store
/// back in order; with
/// `dropOldVersions`, also fold the history of every rendered document
/// store into one commit (`step_protocol.md` § Compact and collect). "queued" when it is still going after the server's wait.
export async function compactLibrary(dropOldVersions: boolean): Promise<"done" | "queued"> {
  const r = await post("/api/compact", {
    drop_old_versions_on_derived_data: dropOldVersions,
  });
  return r.status === 202 ? "queued" : "done";
}

/// Delete the trees of groups already gone from the config, and their
/// steps' rows in the loop's store. "queued" when one of their steps has
/// not stopped yet.
export async function purgeGroups(groups: string[]): Promise<"done" | "queued"> {
  const r = await post("/api/purge", { groups });
  return r.status === 202 ? "queued" : "done";
}

// --- The run store -----------------------------------------------------------

// The rows of `system/runs/runs.sqlite`, mirroring `app_schema::runs` in
// datalib/backend/app_schema/src/runs/ — hand-kept in step, like the
// other vocabularies here. Every stamp is UTC (`…+00:00`), with the
// offset it was written in beside it as `tz_offset` (`+02:00`).

// Which datalib program a process was: the runner (its own lines), a
// step it spawned, the app's server (its own, and its applets'), or a
// page of the app in a tab (what `telemetry.ts` reported from it).
export type LogProcess = "dag" | "step" | "http" | "applet" | "ui";

// One run: a request (a sync someone asked for) or a job (a reset,
// freeing disk, the prepare pass), with the invocations started for it;
// or a run an older build recorded per stretch of the loop being busy
// (`old`), shown as it was recorded.
export type RunInfo = {
  run_id: string;
  started_at_utc: string;
  // Null while it is open.
  finished_at_utc: string | null;
  tz_offset: string | null;
  // `sync` for a request; the job's kind (`reset`, `compact`, `collect`,
  // `purge`, `prepare`) for a job; an old run's own word.
  kind: RunKind | string | null;
  // A sentence: who asked, and for what.
  reason: string | null;
  // Who opened it; null for an old run.
  by: string | null;
  // How it ended: `done`, `failed` or `stopped`; null while open, and for
  // an old run.
  outcome: string | null;
  old: boolean;
};

// One invocation: one process the loop started for one step, its retries
// included, as the run store keeps it.
export type InvocationInfo = {
  invocation_id: string;
  step: string;
  group_id: string | null;
  // The verb appended to its command for one a job started (`prepare`,
  // `reset`, …); null for a step's own run.
  verb: string | null;
  // `running`, then how it ended.
  state: DagRunState | string;
  attempt: number;
  started_at_utc: string;
  finished_at_utc: string | null;
  // The `DATALIB_DAG_NOW` it was handed.
  now: string | null;
  error: string | null;
  msg: string | null;
  exit_code: number | null;
  signal: number | null;
  updated_at_utc: string;
  tz_offset: string | null;
};

// The invocations started for one request or job, oldest first; none for
// an old run.
export function fetchInvocations(run: string, signal?: AbortSignal): Promise<InvocationInfo[]> {
  return getJson<InvocationInfo[]>(`/api/runs/${encodeURIComponent(run)}/invocations`, signal);
}

// One process the store holds: a run of the runner, one attempt of one
// of its steps, a launch of the server, an applet it started, or a page.
// The log's unit — every line belongs to one.
export type ProcessInfo = {
  process_id: string;
  process: LogProcess | string;
  // The run an older build filed it under; null for every process this
  // build records.
  run_id: string | null;
  // For a step's attempt: the invocation it is an attempt of.
  invocation_id: string | null;
  // For a step's attempt: which step, which attempt.
  step: string | null;
  attempt: number | null;
  started_at_utc: string;
  // Null while it is going, or if nothing saw it end.
  finished_at_utc: string | null;
  // How it ended, when the runner watched it end: a step's exit code,
  // or the signal that ended it.
  exit_code: number | null;
  signal: number | null;
  tz_offset: string | null;
  // The commit it was built from, when known.
  git_hash: string | null;
  // For an applet's process: which applet, by its config id.
  applet: string | null;
  // The most resident memory it and everything below it held, in bytes;
  // null for a process nobody measured.
  peak_rss_bytes: number | null;
};

// Processes newest first; `run` narrows to one run's (the attempts of a
// request's or job's invocations, or an old run's runner and steps),
// `process` to one kind (`http`: the server's launches; `ui`: pages of
// the app).
export function fetchProcesses(
  opts: { run?: string; process?: string; limit?: number } = {},
  signal?: AbortSignal,
): Promise<ProcessInfo[]> {
  const params = new URLSearchParams();
  if (opts.run) params.set("run", opts.run);
  if (opts.process) params.set("process", opts.process);
  if (opts.limit != null) params.set("limit", String(opts.limit));
  const q = params.toString();
  return getJson<ProcessInfo[]>(`/api/processes${q ? `?${q}` : ""}`, signal);
}

// One log line, with what the store knows about the process that wrote
// it. Every writer is a process: a run is the runner's, the server's
// launch is its own.
export type RunLogLine = {
  // Assigned by the store, monotone within it; the tail cursor.
  seq: number;
  // The run an older build filed the line under; null for every line this
  // build writes.
  run_id: string | null;
  // The invocation of `step` the line is about; null for a line about
  // none (the runner's or the server's own) and for an old run's.
  invocation_id: string | null;
  // The process that wrote it.
  process_id: string;
  // A word this build may not know, like `level`; null when the store
  // no longer has the process.
  process: LogProcess | string | null;
  // Null for a line about the runner, or the server, rather than one step.
  step: string | null;
  // The config's `[[groups]]` entry the step is filed under; null for a
  // line with no step, or a step outside any group.
  group_id: string | null;
  attempt: number;
  // The line's own clock when it carried one, else when the runner read
  // it. UTC; `tz_offset` is the offset that clock was in.
  ts_utc: string;
  tz_offset: string | null;
  // Which pipe of the step it came from; null for a line the runner wrote.
  stream: "stdout" | "stderr" | null;
  // A word this build may not know: the store keeps what was written.
  level: "info" | "warn" | "error" | string;
  target: string | null;
  thread: string | null;
  msg: string;
  // A JSON object, as text, when the line carried structured fields.
  fields: string | null;
  // The commit the writing process was built from, when it knew: what
  // `filename` and `line_number` in `fields` are relative to.
  git_hash: string | null;
  // The nodes of `step` and `group_id`, as their chips name them.
  step_node: string | null;
  group_node: string | null;
};

// Recent runs, newest first; with `step`, only the runs an invocation of
// it served (and old runs it took part in).
export function fetchRuns(
  opts: { step?: string; limit?: number } = {},
  signal?: AbortSignal,
): Promise<RunInfo[]> {
  const params = new URLSearchParams();
  if (opts.step) params.set("step", opts.step);
  if (opts.limit != null) params.set("limit", String(opts.limit));
  const q = params.toString();
  return getJson<RunInfo[]>(`/api/runs${q ? `?${q}` : ""}`, signal);
}

// Log lines across every run the store holds, or one run's with `run`;
// `step` narrows to a step. `q` is the search bar, in the grammar every
// grid shares (`level:warn -target:sqlx "history"`); a key a log line
// does not have is a 400 whose text says so. Tail by remembering the
// last `seq` seen and passing it as `afterSeq` on the next `log` frame:
// `seq` is monotone across runs.
export function fetchLog(
  opts: {
    // The search, what the panel's pickers narrow it to included:
    // `run:`, `process_id:`, `step:`, `attempt:`.
    q?: string;
    // The lines after this `seq` (the tail), or the newest before it (an
    // older page); neither is the newest lines.
    afterSeq?: number;
    beforeSeq?: number;
    limit?: number;
  },
  signal?: AbortSignal,
): Promise<RunLogLine[]> {
  const params = new URLSearchParams();
  if (opts.q) params.set("q", opts.q);
  if (opts.afterSeq != null) params.set("after_seq", String(opts.afterSeq));
  if (opts.beforeSeq != null) params.set("before_seq", String(opts.beforeSeq));
  if (opts.limit != null) params.set("limit", String(opts.limit));
  return fetchLogLines(`/api/log?${params.toString()}`, signal);
}

// One line in full, with the process that wrote it — for the inspector.
export type LogLineResponse = { line: RunLogLine; process: ProcessInfo | null };

export function fetchLogLine(seq: number, signal?: AbortSignal): Promise<LogLineResponse> {
  return getJson<LogLineResponse>(`/api/log/${seq}`, signal);
}

// A query the log cannot read comes back 400 with a sentence for the
// search bar; that sentence is the whole error, shown where the lines
// would be rather than toasted with the URL in front of it.
async function fetchLogLines(url: string, signal?: AbortSignal): Promise<RunLogLine[]> {
  const r = await fetch(url, { signal });
  if (r.status === 400) throw new Error((await r.text()).trim());
  if (!r.ok) throw new Error(`${url} → ${r.status}`);
  return (await r.json()) as RunLogLine[];
}

// --- Authoring the `user` namespace ----------------------------------------

// What a write to the `user` namespace returns: the name, the content
// hash of the source just stored, and the metadata document as written.
// Everything read back comes from /api/frontend instead — this type is
// only the acknowledgement of a PUT.
export type LibEntry = {
  name: string;
  hash: string;
  meta: Meta;
};

// One `<name>.json` in a namespace directory, as the server read it.
// Either a component or a rename tombstone — the same two shapes the
// file on disk has.
export type Meta =
  | {
      title: string;
      description: string;
      component_hash: string;
      component_args: unknown[];
      // A glyph name (cards/icons.ts) or a mark in src/assets/.
      icon?: string;
      // A tool for working on the library, not a view of the data: the
      // gallery lists it under "Developer tools".
      dev_tool?: boolean;
      // The kinds of `datalib:` name this applet answers for (`photo`).
      serves?: string[];
    }
  | { renamed_to: string };

export type NamespaceView = {
  entries: Record<string, Meta>;
  // Files the namespace could not use, each with why.
  problems?: string[];
};

export type FrontendView = {
  // namespace → its components. `user` is the hand-authored one; the
  // rest are named after applets, but nothing downstream cares which.
  namespaces: Record<string, NamespaceView>;
  // applet id → why its write failed.
  applet_errors?: Record<string, string>;
};

export async function fetchFrontend(signal?: AbortSignal): Promise<FrontendView> {
  const r = await fetch("/api/frontend", { signal });
  if (!r.ok) throw new Error(`GET /api/frontend → ${r.status}`);
  return (await r.json()) as FrontendView;
}

// `description` semantics match the backend: undefined keeps whatever
// description is stored, "" clears it.
export async function putLib(
  name: string,
  source: string,
  description?: string,
  signal?: AbortSignal,
): Promise<LibEntry> {
  const r = await fetch(`/api/lib/${encodeURIComponent(name)}`, {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(description === undefined ? { source } : { source, description }),
    signal,
  });
  if (!r.ok) throw new Error(`PUT /api/lib/${name} → ${r.status}`);
  return (await r.json()) as LibEntry;
}

// A JSON document the UI keeps in the library (`http/src/ui_state.rs`):
// null when none has been kept yet.
export async function fetchUiState(name: string): Promise<unknown> {
  const r = await fetch(`/api/ui/state/${encodeURIComponent(name)}`);
  if (!r.ok) throw new Error(`GET /api/ui/state/${name} → ${r.status}`);
  return (await r.json()) as unknown;
}

// `keepalive` lets a write sent as the page goes away finish anyway.
export async function putUiState(
  name: string,
  value: unknown,
  opts: { keepalive?: boolean } = {},
): Promise<void> {
  const r = await fetch(`/api/ui/state/${encodeURIComponent(name)}`, {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(value),
    keepalive: opts.keepalive,
  });
  if (!r.ok) throw new Error(`PUT /api/ui/state/${name} → ${r.status}`);
}

// The places map's OpenStreetMap settings, and what the server keeps of
// its tiles (`http/src/map_tiles/`). While `on` is false the server
// refuses every tile; past `limit_bytes` it drops the least recently
// used, and with it null it keeps every tile. `held` is null, and `error`
// says why, when the store is not open.
export type MapTiles = {
  on: boolean;
  limit_bytes: number | null;
  held: { tiles: number; bytes: number } | null;
  error: string | null;
};

/// A field left out keeps its value; `limit_bytes: null` lifts the limit.
export type MapTilesChange = { on?: boolean; limit_bytes?: number | null };

async function mapTilesAnswer(r: Response, what: string): Promise<MapTiles> {
  if (!r.ok) throw new Error(`${what} → ${r.status}: ${await r.text()}`);
  return (await r.json()) as MapTiles;
}

export async function fetchMapTiles(): Promise<MapTiles> {
  return mapTilesAnswer(await fetch("/api/map_tiles"), "GET /api/map_tiles");
}

export async function putMapTiles(change: MapTilesChange): Promise<MapTiles> {
  const r = await fetch("/api/map_tiles", {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(change),
  });
  return mapTilesAnswer(r, "PUT /api/map_tiles");
}

/// Deletes every tile the server keeps.
export async function emptyMapTiles(): Promise<MapTiles> {
  const r = await fetch("/api/map_tiles/tiles", { method: "DELETE" });
  return mapTilesAnswer(r, "DELETE /api/map_tiles/tiles");
}

// Credentials and connection testing, for the Add-a-source wizard.

export type StoredAccount = {
  /// latchkey's account key. The empty string is a real value: it is
  /// how latchkey spells its one unnamed account for a service, and it
  /// is addressed by writing no `latchkey_settings.account` at all.
  account: string;
  credential_type: string | null;
  /// `valid`, `invalid`, `missing`, `unknown`.
  credential_status: string | null;
};

export type LatchkeyService = {
  service: string;
  /// `browser`, `set`, … — which ways this service can be authenticated.
  auth_options: string[];
  /// latchkey's own `auth set` command for this service, which knows
  /// the credential's shape (`-H "Authorization: …"`, `-u user:pass`).
  set_example: string | null;
  accounts: StoredAccount[];
  /// Whether latchkey knows this service at all. False means the name
  /// is free — the only state in which the wizard may register it.
  registered: boolean;
  /// How to invoke latchkey on the machine running the backend — a
  /// bundled path, or the `npx` fallback. Any command shown to a person
  /// has to start with this rather than a bare `latchkey`.
  cli: string;
  /// The latchkey gateway the backend is pointed at, if any. The
  /// credentials — and the browser that signs in to them — live there,
  /// so the wizard offers no login of its own.
  gateway: string | null;
  /// Set when latchkey itself could not be asked. Not fatal: the
  /// account can still be typed.
  error: string | null;
  /// What kind of trouble `error` is.
  issue: IssueKind | null;
  /// Where signing in will install the latchkey plugin that adds this
  /// service, when latchkey lacks it and datalib ships one.
  installs_plugin: string | null;
  /// Who names the account a browser login adds.
  account_naming: AccountNaming;
};

/// Mirrors `AccountNaming` in datalib/backend/http/src/connect.rs.
export type AccountNaming = "service" | "chosen";

/// How to teach latchkey a service it has never heard of, so that a
/// browser login exists for it. Mirrors `ServiceRegistration` in
/// datalib/backend/http/src/connect.rs.
export type ServiceRegistration = {
  base_api_url: string;
  login_url: string;
  login_flow: "cookie-capture" | "token-capture";
  login_flow_params: Record<string, unknown>;
};

/// What one probe item is. Mirrors `ProbeItemKind` in
/// datalib/backend/probe/src/lib.rs, hand-kept in step:
/// `mailbox` (emails are filed here), `keyword` (a Gmail flag —
/// downloadable, but never matched by the render-side filter),
/// `conversation` (one chat thread — a Claude chat, a Slack DM),
/// `channel` (a Slack or Discord channel), `calendar`, `address_book`, `label`
/// (one in Google Contacts), a Linear `team` or `project`, or a Discord `server`.
export type ProbeItemKind =
  | "mailbox"
  | "keyword"
  | "conversation"
  | "channel"
  | "calendar"
  | "address_book"
  | "label"
  | "team"
  | "project"
  | "server";

/// One row a probe offers a filter field. Mirrors `ProbeItem` in
/// datalib/backend/probe/src/lib.rs.
export type ProbeItem = {
  /// The exact string to put in the filter — a label path, a
  /// conversation uuid.
  path: string;
  kind: ProbeItemKind;
  /// A human name, when `path` is an opaque id.
  title: string | null;
  /// A short tag: a mailbox's role, a channel's `private`, a DM's
  /// `group`. Shown, never matched.
  role: string | null;
  messages: number | null;
  members: number | null;
  updated_at: string | null;
};

export type ProbeReport = {
  mode: string;
  account: {
    id: string;
    address: string | null;
    display_name: string | null;
    message_estimate: number | null;
  };
  items: ProbeItem[];
  notes: string[];
};

/// What kind of trouble a sign-in or a probe ran into. Mirrors
/// `IssueKind` in datalib/backend/probe/src/issue.rs; the wizard says
/// one sentence per kind (`config/issues.ts`).
export type IssueKind =
  | "no_credential"
  | "no_oauth_client"
  | "expired"
  | "rejected"
  | "forbidden"
  | "not_permitted"
  | "blocked"
  | "rate_limited"
  | "service_error"
  | "unreachable"
  | "gateway_unreachable"
  | "unexpected_response"
  | "no_runtime"
  | "no_browser"
  | "keychain"
  | "unknown";

/// A failure as the wizard shows it. Mirrors `Failure` in
/// datalib/backend/probe/src/issue.rs.
export type Failure = { issue: IssueKind; detail: string };

/// `ConnectState` and `ConnectPhase` (how one browser-login attempt is
/// going, and what a running one is doing) come from `./generated/enums`.

export type ConnectAttempt = {
  id: string;
  status: ConnectState;
  /// Which account latchkey filed the credential under — not the one
  /// asked for. `auth browser` ignores `--account` when storing and
  /// uses the identity the login yields (imbue-ai/latchkey#148), so its
  /// own report is the only reliable answer. Null when the flow had no
  /// identity to derive and used latchkey's unnamed default.
  account: string | null;
  /// What went wrong, once `failed`: the tail of latchkey's own message,
  /// or the server's words when latchkey said nothing useful.
  detail: string;
  phase: ConnectPhase;
  /// What kind of trouble it was, once `failed`.
  issue: IssueKind | null;
};

/// The server's message for a failed request, which for these routes is
/// a JSON `{error}` — the provider's own words ("Gmail
/// users.getProfile: HTTP 401 …"), which is the whole value of showing
/// it. Falls back to the raw body, then to the status code.
async function quietError(url: string, r: Response): Promise<Error> {
  let detail = "";
  let issue: IssueKind | undefined;
  try {
    const text = (await r.text()).trim();
    try {
      const body = JSON.parse(text) as { error?: string; issue?: IssueKind };
      detail = body.error ?? text;
      issue = body.issue;
    } catch {
      detail = text;
    }
  } catch {
    // ignore — the status line below is still worth reporting
  }
  detail ||= `${url} → ${r.status}`;
  return issue ? new FailureError({ issue, detail }) : new Error(detail);
}

async function quietJson<T>(url: string, init?: RequestInit): Promise<T> {
  const r = await fetch(url, init);
  if (!r.ok) throw await quietError(url, r);
  return (await r.json()) as T;
}

/// Which accounts latchkey holds for one service, and how another could
/// be added.
export function latchkeyService(service: string): Promise<LatchkeyService> {
  return quietJson<LatchkeyService>(`/api/latchkey/${encodeURIComponent(service)}`);
}

/// Start latchkey's browser login. Returns immediately with an id to
/// poll — the flow waits for a person, so there is nothing to await.
/// `createOAuthClient` has latchkey create the service's OAuth client
/// first (`auth browser-prepare`).
export function startLatchkeyConnect(
  service: string,
  account?: string,
  register?: ServiceRegistration,
  ephemeralBrowser = false,
  createOAuthClient = false,
): Promise<ConnectAttempt> {
  return quietJson<ConnectAttempt>(`/api/latchkey/${encodeURIComponent(service)}/connect`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      account: account ?? "",
      register: register ?? null,
      ephemeral_browser: ephemeralBrowser,
      create_oauth_client: createOAuthClient,
    }),
  });
}

/// Store a pasted OAuth client — Google Cloud's `client_secret.json`, or
/// latchkey's `{clientId, clientSecret}` — as the one the service signs
/// in with (`latchkey auth prepare`).
export function setLatchkeyOAuthClient(service: string, client: string): Promise<{ ok: true }> {
  return quietJson<{ ok: true }>(`/api/latchkey/${encodeURIComponent(service)}/oauth_client`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ client }),
  });
}

/// A credential pasted by hand. Mirrors `PastedCredential` in
/// datalib/backend/http/src/connect.rs.
export type PastedCredential =
  | { kind: "headers"; headers: string[] }
  | { kind: "basic"; username: string; password: string }
  | { kind: "directory"; path: string };

/// Store a pasted credential with `latchkey auth set`. An empty account
/// lets latchkey choose, which replaces the one it holds if it holds one.
export function setLatchkeyCredential(
  service: string,
  account: string,
  credential: PastedCredential,
): Promise<{ ok: true }> {
  return quietJson<{ ok: true }>(`/api/latchkey/${encodeURIComponent(service)}/credential`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ account, credential }),
  });
}

/// Poll one browser login. The server drops a finished attempt once it
/// has been read, so a second poll after `ok`/`failed` is a 404 — read
/// it once and keep the answer.
export function latchkeyConnectStatus(id: string): Promise<ConnectAttempt> {
  return quietJson<ConnectAttempt>(`/api/latchkey/connect/${encodeURIComponent(id)}/status`);
}

/// How far a picker's list has got: items fetched so far, and the
/// total when the service says it. Mirrors `ProbeProgress` in
/// datalib/backend/probe/src/lib.rs.
export type ProbeProgress = { done: number; total: number | null };

/// How one probe is going. Mirrors `ProbeState` / `ProbeStatus` in
/// datalib/backend/http/src/probe.rs.
export type ProbeState = "running" | "ok" | "failed";

export type ProbeStatus = {
  id: string;
  status: ProbeState;
  progress: ProbeProgress | null;
  report: ProbeReport | null;
  /// What went wrong, on `failed`.
  failure: Failure | null;
};

/// Start a probe: which account these credentials reach, and with
/// `list` one of a picker's lists as well. `params` is the **download**
/// params, even when the caller is configuring a render step: that is
/// where the credentials and the download mode live. Answers with the
/// probe's status, which may already be final.
export function startProbe(
  type: string,
  params: Record<string, unknown>,
  list: ProbeNoun | null,
): Promise<ProbeStatus> {
  return quietJson<ProbeStatus>("/api/probe", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ type, params, list }),
  });
}

/// Poll one probe. The server drops a finished probe once it has been
/// read, so read a final answer once and keep it.
export function probeStatus(id: string): Promise<ProbeStatus> {
  return quietJson<ProbeStatus>(`/api/probe/${encodeURIComponent(id)}`);
}

const PROBE_POLL_MS = 400;

/// A probe from start to finish, telling `onProgress` how far a list
/// has got on every poll. Rejects with a `FailureError`.
export async function runProbe(
  type: string,
  params: Record<string, unknown>,
  list: ProbeNoun | null,
  onProgress: (progress: ProbeProgress | null) => void = () => {},
): Promise<ProbeReport> {
  let status = await startProbe(type, params, list);
  while (status.status === "running") {
    onProgress(status.progress);
    await new Promise((resolve) => setTimeout(resolve, PROBE_POLL_MS));
    status = await probeStatus(status.id);
  }
  if (status.status === "failed" || !status.report) {
    throw new FailureError(
      status.failure ?? { issue: "unknown", detail: "the probe ended without an answer" },
    );
  }
  return status.report;
}
