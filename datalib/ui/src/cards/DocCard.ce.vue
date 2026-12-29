<script setup lang="ts">
// Document card: fetches the unified_grid_and_search_index applet's /doc/{documentUuid} and renders it via
// ChatBody. Fully determined by its props (which come from the card
// source, e.g. `documentView("md-uuid", "section-uuid")`):
// - a title bar that does not scroll (`DocTitleBar`) offers what the
//   document does as a whole (`documentMenu.ts`); this card runs it;
// - navigation (edge clicks, a `datalib:` name a link carries) opens a new
//   card via ctx.host.open — never a bus message;
// - hovering an edge source advertises the destination on the bus
//   (`edge.hover`); every doc card subscribes and puts a transient
//   highlight on the target span when the destination is its own doc.
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import {
  REMOTE_ALLOW_TABLE,
  healthSnapshot,
  type AllowScope,
  type DocumentResponse,
  type QuotedAt,
  type DocProblem,
  type EdgeOut,
  type RemoteAllow,
  type RemoteContext,
} from "@/api";
import { useApi } from "@/cards/cardApi";
import { copyToClipboard } from "@/clipboard";
import { outsideLink } from "@/outsideLink";
import { changed, oneAtATime, subscribeLive } from "@/live";
import ChatBody from "./ChatBody.ce.vue";
import { absoluteRemote, type RemoteRef } from "./remoteMedia";
import { bodyOf, renderDocument } from "./renderDocument";
import { PAGE, holds, withPage } from "./pieceWindow";
import { isBrowserClick, type ClickedLink } from "./chatLink";
import { cardOfName } from "@/router/cardOfName";
import { pathOfLink, routeOfLink } from "@/router/names";
import { asElement } from "./docFrame";
import { messageAncestor } from "./chatSections.js";
import { fetchKeys, fetchMissingFile, missingFileAt, type MissingFile } from "./fetchFile";
import { openExternal } from "@/externalLinks";
import { isDesktopApp, revealActionLabel, revealInFileManager } from "@/desktop";
import { pushToast } from "@/toasts";
import { endWait, startWait, type Wait } from "@/telemetry";
import DocTitleBar from "./DocTitleBar.ce.vue";
import { sourceSource } from "./cardSources";
import {
  documentCopyText,
  documentLink,
  documentTitle,
  outlinkOf,
  type DocumentAction,
} from "./documentMenu";
import { severityWord, shownProblems } from "./problems";
import { ensureFrontend } from "./frontendRegistry";
import { ctxInside } from "./cardInside";
import { compileCardSource } from "./cardSource";
import { photoViewSource } from "./photos";
import { parsePhoto, writeNode } from "@/uri";
import { useNodeTitle } from "./nodeChip";
import { PHOTOS_APP, setApplet } from "@/config/builtinApplets";
import {
  TOPIC_CONFIG_WRITTEN,
  TOPIC_EDGE_HOVER,
  type CardCtx,
  type EdgeHoverPayload,
  type Teardown,
} from "./types";

const {
  allowRemote,
  checkKeys,
  checkRemote,
  fetchConfig,
  fetchDocument,
  fetchDocumentBody,
  fetchQuote,
  deleteRemoteAllow,
  saveConfig,
} = useApi();

const props = defineProps<{
  ctx: CardCtx;
  // The document this card fetches and displays. Same value the
  // applet's `/doc/{document_uuid}` takes.
  documentUuid: string | null;
  // Section uuid inside the doc to highlight and scroll to. Matches
  // the renderer-emitted `data-section-uuid` attributes.
  sectionUuid: string | null;
  // Where words quoted of that section, or of the document, are: to mark
  // and scroll to.
  quotedAt: QuotedAt | null;
}>();

function docSource(md: string, anchor: string | null): string {
  const args = [md, anchor].map((a) => JSON.stringify(a)).join(", ");
  return `documentView(${args})`;
}

/// A link clicked in the document frame, which never navigates itself.
/// A `datalib:` name (another page, a node) opens its card beside this
/// one, or its `/name/…` address in a tab when the click asked for one;
/// a page of this app opens in a tab; anything else in the browser the
/// person uses.
async function onFrameLink(link: ClickedLink) {
  const address = pathOfLink(link.href);
  if (address && !link.browserClick) {
    const route = routeOfLink(link.href, null);
    if ("refused" in route) {
      pushToast(route.refused);
      return;
    }
    const card = await cardOfName(route.open);
    if (card) props.ctx.host.open(card);
    return;
  }
  const url = address ? new URL(address, location.href).href : link.resolved;
  if (new URL(url).origin === location.origin) window.open(url, "_blank", "noopener");
  else void openExternal(url);
}

/// A chip asked for everything with its person: a search card on that
/// query, beside this one.
function onOpenSearch(q: string) {
  props.ctx.host.open(`searchView(${JSON.stringify({ q })})`);
}

// Falsy anchor → "whole-doc destination", don't seed a highlight target.
function edgeSource(edge: EdgeOut): string {
  return docSource(edge.dst_document_uuid, edge.dst_anchor_uuid || null);
}

function onOpenEdge(edge: EdgeOut) {
  props.ctx.host.open(edgeSource(edge));
}

// The doc-level edge list draws real links: a plain click opens the
// destination beside this card, anything else is the browser's.
function onEdgeLinkClick(ev: MouseEvent, edge: EdgeOut) {
  if (isBrowserClick(ev)) return;
  ev.preventDefault();
  onOpenEdge(edge);
}

function publishHover(target: { md: string; anchor: string | null } | null) {
  const payload: EdgeHoverPayload = target
    ? { documentUuid: target.md, sectionUuid: target.anchor }
    : null;
  props.ctx.bus.publish(TOPIC_EDGE_HOVER, payload, {
    from: props.ctx.cardId,
  });
}

function onHoverEdge(target: { md: string; anchor: string | null } | null) {
  publishHover(target);
}

function onDocLevelHover(edge: EdgeOut) {
  publishHover({
    md: edge.dst_document_uuid,
    anchor: edge.dst_anchor_uuid || null,
  });
}

function onDocLevelLeave() {
  publishHover(null);
}

// Incoming edge-hover highlight: any doc card (including this one)
// may advertise a hovered edge; when its destination anchor lives in
// our doc, light the span up. Whole-doc destinations (null anchor)
// are deliberately not surfaced.
const hoverAnchor = ref<string | null>(null);

function isEdgeHoverTarget(p: unknown): p is NonNullable<EdgeHoverPayload> {
  if (!p || typeof p !== "object") return false;
  const o = p as Record<string, unknown>;
  return typeof o.documentUuid === "string" && "sectionUuid" in o;
}

const unsubHover = props.ctx.bus.subscribe(TOPIC_EDGE_HOVER, (payload) => {
  const t = isEdgeHoverTarget(payload) ? payload : null;
  hoverAnchor.value =
    t && props.documentUuid && t.documentUuid === props.documentUuid ? t.sectionUuid : null;
});
onBeforeUnmount(unsubHover);

// Doc-level outgoing edges (whole-doc source) drive the
// "destinations" list at the top of the preview. Span-level edges
// (truthy `src_anchor_uuid`) drive inline clickable highlights
// inside the body and are NOT listed here — they appear in context
// where the user can read what they're navigating from.
const docLevelOutgoing = computed<EdgeOut[]>(() => {
  if (!chat.value) return [];
  return (chat.value.outgoing_edges ?? []).filter((e) => !e.src_anchor_uuid);
});

const chat = ref<DocumentResponse | null>(null);
const loading = ref(false);
const error = ref<string | null>(null);

// ── The problems banner: what render could not fully do to this
// document, above the body, errors first. A line about a record that
// survived as a section jumps to it, and is drawn in that section too
// (`sectionProblems.ts`); a dropped record has no section, and its line
// says so instead. Past the first few lines the rest are
// folded away until opened, so a long list leaves the body its room.
const problems = computed<DocProblem[]>(() => chat.value?.problems ?? []);
const problemErrors = computed<string[]>(() => chat.value?.errors ?? []);
const problemsOpen = ref(false);
const problemLines = computed(() =>
  shownProblems(problemErrors.value, problems.value, problemsOpen.value),
);
const problemsFoldable = computed(() => problemsOpen.value || problemLines.value.hidden > 0);
/// The section a banner line was clicked for: overrides the card's own
/// target so the body scrolls and highlights in place rather than
/// opening a second card.
const jumpTo = ref<string | null>(null);
watch(
  () => props.documentUuid,
  () => {
    jumpTo.value = null;
    problemsOpen.value = false;
    keysNamed.value = [];
    keysFetched.value = [];
  },
);

function onProblemJump(p: DocProblem) {
  if (!p.item_uuid) return;
  // Re-set through null so clicking the same line twice scrolls again.
  jumpTo.value = null;
  void Promise.resolve().then(() => {
    jumpTo.value = p.item_uuid;
  });
}

// ── Remote images. The body names a remote image its source keeps by
// its key, which loads once the source's download has fetched it into
// its blob store; the sanitizer holds back every other remote reference
// (`remoteMedia.ts`). The card renders the body once without mounting it
// to learn the references, asks `/api/remote_media/check` which of the
// keyed ones an allow row covers and `/api/data/held` which keys hold
// bytes, and only then shows the document, so the first paint is
// already the server's answer. The banner says how many are held and
// from where, offers to let them load — one, a host's worth, this
// document's, this source's — and names the rows that let the rest
// load, each deletable. A decision is a row in the server's store; a
// decision that lets one load opens a sync of that download, and the
// card asks about the keys again each time a step's state moves until
// they are held. A remote image the body names only by its URL is one
// no source keeps; the banner counts it as not shown, with nothing to
// offer.
const remoteRefs = ref<RemoteRef[]>([]);
/// The server's answer: the row covering each reference it lets load,
/// keyed by the URL as the body wrote it.
const remoteCovered = ref<Map<string, RemoteAllow>>(new Map());
const remoteBusy = ref(false);
const remoteError = ref<string | null>(null);
/// What `quotedAt` says, read once: a later version may say it no longer.
const quote = ref<string | null>(null);

function contextOf(doc: DocumentResponse): RemoteContext {
  return { document: doc.document_uuid, source: doc.source_ref?.id ?? null };
}

/// Each once, in order.
function unique(items: string[]): string[] {
  return [...new Set(items)];
}

/// The server's answers about `doc`'s body: the row covering each remote
/// URL it lets load, and which of the file keys the body names hold bytes.
async function askAbout(
  doc: DocumentResponse,
): Promise<{ covered: Map<string, RemoteAllow>; held: Set<string> }> {
  const drawn = renderDocument(doc.pieces, { document: doc.document_uuid });
  keysNamed.value = unique([...keysNamed.value, ...drawn.keys]);
  const [covered, held] = await Promise.all([
    checkRemote(contextOf(doc), unique(drawn.remote.flatMap((r) => (r.key ? [r.url] : [])))),
    checkKeys(unique(drawn.keys)),
  ]);
  return { covered, held };
}

/// The server's answer about the body's file keys: the addresses that
/// hold bytes. One that does not is drawn as not downloaded, offering
/// **Fetch this file** (`fetchFile.ts`). The body names a key the same
/// way held or not, so a fetch that lands is learned by asking again
/// when the index commits, not from the body.
const keysHeld = ref<Set<string>>(new Set());
/// Every key the bodies asked about name, held or not, since the card
/// opened this document.
const keysNamed = ref<string[]>([]);

/// Bumped when a decision changes what may load, which makes the body
/// draw anew under the new answer. A page loaded later adds its own answers
/// to `remoteCovered` without a bump, so what is drawn stays as it is.
const remoteDecided = ref(0);
const remoteAccept = computed(() => {
  void remoteDecided.value;
  return (url: string) => remoteCovered.value.has(url);
});
const keyHeld = computed(() => {
  void remoteDecided.value;
  return (address: string) => keysHeld.value.has(address);
});

/// One entry per distinct URL: the one named by its key, where the body
/// names it both bare and by its key, since that one can load.
const remoteUnique = computed<RemoteRef[]>(() => {
  const byUrl = new Map<string, RemoteRef>();
  for (const r of remoteRefs.value) {
    const seen = byUrl.get(r.url);
    if (!seen || (!seen.key && r.key)) byUrl.set(r.url, r);
  }
  return [...byUrl.values()];
});
/// Named by a key its source's download has not fetched, and not let load.
const remotePending = computed(() =>
  remoteUnique.value.filter((r) => r.key && !r.loaded && !remoteCovered.value.has(r.url)),
);
/// Let load, and named by a key its source's download has not fetched.
const remoteWaiting = computed(() =>
  remoteUnique.value.filter((r) => r.key && !r.loaded && remoteCovered.value.has(r.url)),
);
const remoteLoaded = computed(() => remoteUnique.value.filter((r) => r.loaded));
/// Named only by its URL: no source keeps a copy, so it never loads.
const remoteNotKept = computed(() => remoteUnique.value.filter((r) => !r.key));

/// The hosts still held, most-referenced first.
const remoteHosts = computed<{ host: string; count: number }[]>(() => {
  const counts = new Map<string, number>();
  for (const r of remotePending.value) {
    const host = r.host || r.url;
    counts.set(host, (counts.get(host) ?? 0) + 1);
  }
  return [...counts.entries()]
    .map(([host, count]) => ({ host, count }))
    .sort((a, b) => b.count - a.count || a.host.localeCompare(b.host));
});

/// The rows letting this document's references load, each once.
const remoteRules = computed<RemoteAllow[]>(() => {
  const seen = new Set<string>();
  const rules: RemoteAllow[] = [];
  for (const rule of remoteCovered.value.values()) {
    if (!seen.has(rule.allow_uuid)) {
      seen.add(rule.allow_uuid);
      rules.push(rule);
    }
  }
  return rules;
});

/// "remote images", or "remote images and media" when a video or audio
/// element is among them; singular for one.
function remoteNoun(n: number): string {
  if (remoteRefs.value.some((r) => r.kind === "media")) {
    return n === 1 ? "remote image or media file" : "remote images and media";
  }
  return n === 1 ? "remote image" : "remote images";
}

function ruleLabel(rule: RemoteAllow): string {
  switch (rule.scope) {
    case "source":
      return `everything from ${chat.value?.source_ref?.label ?? rule.key}`;
    case "document":
      return "everything in this document";
    case "host":
      return `everything on ${rule.key}`;
    default:
      return rule.key;
  }
}

async function remoteWrite(what: () => Promise<unknown>, thenFetch = false) {
  const doc = chat.value;
  if (!doc || remoteBusy.value) return;
  remoteBusy.value = true;
  remoteError.value = null;
  try {
    await what();
    const answers = await askAbout(doc);
    remoteCovered.value = answers.covered;
    keysHeld.value = answers.held;
    remoteDecided.value += 1;
    if (thenFetch) await fetchKeys(remoteWaiting.value.flatMap((r) => (r.key ? [r.key] : [])));
  } catch (e) {
    remoteError.value = (e as Error).message;
  } finally {
    remoteBusy.value = false;
  }
}

function allow(scope: AllowScope, key: string | null) {
  if (!key) return;
  // A `url` row names the URL as the server will see it.
  const named = scope === "url" ? absoluteRemote(key) : key;
  void remoteWrite(() => allowRemote(scope, named), true);
}

function deleteAllow(rule: RemoteAllow) {
  void remoteWrite(() => deleteRemoteAllow(rule.allow_uuid));
}

function openRemoteTable(url: string, title: string) {
  props.ctx.host.open(`tableView(${JSON.stringify({ url, title })})`);
}

// Right-click in the body: what was pointed at, decided at the click —
// the selection, else the message under the cursor, else the document —
// so every action the menu offers acts on the same thing.
type PointedAt =
  | { kind: "selection"; text: string }
  | ({ kind: "file" } & MissingFile)
  | { kind: "message"; uuid: string }
  | { kind: "document"; uuid: string };

const ctxMenuVisible = ref(false);
const ctxMenuPos = ref({ x: 0, y: 0 });
const ctxTarget = ref<PointedAt | null>(null);

/// Where a right-click happened: this window, or the document frame —
/// whose selection it is, and how far its viewport sits from this one.
type ClickView = { win: Window; dx: number; dy: number };

function onPaneContextMenu(ev: MouseEvent, view: ClickView = { win: window, dx: 0, dy: 0 }) {
  if (!chat.value) return;
  const selected = view.win.getSelection()?.toString() ?? "";
  const message = messageAncestor(asElement(ev.target));
  const missing = missingFileAt(asElement(ev.target));
  let pointed: PointedAt;
  if (selected.trim()) pointed = { kind: "selection", text: selected };
  else if (missing) pointed = { kind: "file", ...missing };
  else if (message) pointed = { kind: "message", uuid: message };
  else pointed = { kind: "document", uuid: chat.value.document_uuid };
  ev.preventDefault();
  ctxTarget.value = pointed;
  ctxMenuPos.value = { x: ev.clientX + view.dx, y: ev.clientY + view.dy };
  ctxMenuVisible.value = true;
}

function closeCtxMenu() {
  ctxMenuVisible.value = false;
  ctxTarget.value = null;
}

const copyLabel = computed(() => {
  const t = ctxTarget.value;
  if (!t) return "Copy";
  if (t.kind === "selection") return "Copy selected text";
  if (t.kind === "file") return "Copy file ID";
  if (t.kind === "message") return "Copy message ID";
  return "Copy document ID";
});

function copyTargetText(): string {
  const t = ctxTarget.value;
  if (!t) return "";
  if (t.kind === "selection") return t.text;
  if (t.kind === "file") return t.key.ref;
  return t.uuid;
}

const fetchableFile = computed(() => {
  const t = ctxTarget.value;
  return t?.kind === "file" ? t : null;
});

async function onFetchFile() {
  const file = fetchableFile.value;
  closeCtxMenu();
  if (!file) return;
  try {
    await fetchMissingFile(file.key);
    keysFetched.value = [...keysFetched.value, file.key.address];
    pushToast(`Fetching ${file.name}: ${file.key.group} is syncing`, "info");
  } catch (e) {
    pushToast(`Could not ask for ${file.name}: ${(e as Error).message}`);
  }
}

async function onCopy() {
  const text = copyTargetText();
  if (!text) {
    closeCtxMenu();
    return;
  }
  await copyToClipboard(text);
  closeCtxMenu();
}

// ── The title bar's buttons and menu (`documentMenu.ts`).
const revealLabel = isDesktopApp() ? revealActionLabel() : null;

async function copy(text: string, what = text) {
  if (await copyToClipboard(text)) pushToast(`Copied ${what}`, "info");
  else pushToast("The clipboard refused the copy");
}

async function onDocAction(id: DocumentAction) {
  const doc = chat.value;
  if (!doc) return;
  const root = healthSnapshot()?.root ?? null;
  const target = outlinkOf(doc, { revealLabel, root })?.target ?? null;
  switch (id) {
    case "open-url":
      if (target) await openExternal(target);
      return;
    case "reveal":
      // A reveal the app refused still leaves the person the path.
      if (target && !(await revealInFileManager(target))) await copy(target);
      return;
    case "copy-path":
      if (target) await copy(target);
      return;
    case "open-source":
      if (doc.source_ref) props.ctx.host.open(sourceSource({ group: doc.source_ref.id }));
      return;
    case "copy-link":
      return copy(outsideLink(documentLink(doc)), "the link");
    case "copy-id":
      return copy(doc.document_uuid);
    case "copy-name":
      return copy(docTitle.value);
    case "copy-both":
      return copy(documentCopyText(doc, docTitle.value));
    case "copy-markdown":
      return copy(await fetchDocumentBody(doc.document_uuid), "the Markdown");
  }
}

/// The person's wait for the document named, from the card opening or
/// from naming another, to its body drawn in the frame (ChatBody's
/// `painted`).
let wait: Wait | null = startWait("open");

function shown(outcome: "shown" | "failed", more = {}) {
  if (!wait) return;
  endWait("doc_shown", wait, {
    card: props.ctx.cardId,
    card_type: props.ctx.cardType,
    outcome,
    ...more,
  });
  wait = null;
}

/// The page of `uuid` that holds item `at`, else its first page. An item
/// the document draws inside another's piece (a reaction) has no page of
/// its own, so the document comes whole for it.
async function windowOf(uuid: string, at: string | null): Promise<DocumentResponse> {
  const doc = await fetchDocument(uuid, at ? { limit: PAGE, at } : { limit: PAGE });
  const partial = doc.before != null || doc.after != null;
  return at && partial && !holds(doc.pieces, at) ? fetchDocument(uuid) : doc;
}

/// Show `doc` in place of what is shown, under the server's answer about
/// its remote media.
async function showWindow(doc: DocumentResponse) {
  const answers = await askAbout(doc);
  remoteCovered.value = answers.covered;
  keysHeld.value = answers.held;
  remoteDecided.value += 1;
  chat.value = doc;
}

watch(
  // One UUID per rendered file — when `documentUuid` changes, refetch
  // the file. No row-uuid disambiguation needed: provider-specific
  // sharding (beeper's per-period files) is already encoded in the
  // document_uuid the parent passes.
  () => props.documentUuid,
  async (uuid) => {
    if (!uuid) {
      chat.value = null;
      wait = null;
      return;
    }
    wait ??= startWait("open");
    loading.value = true;
    error.value = null;
    remoteRefs.value = [];
    remoteError.value = null;
    try {
      // The server's answer before the document shows, so the first
      // render is already under it: a placeholder that then vanished
      // would read as a flicker, and a held image that then loaded as
      // a leak.
      const at = props.quotedAt;
      // A search for documents quotes a message and names no section.
      const holding = props.sectionUuid ?? (at && at.node !== uuid ? at.node : null);
      const [doc, words] = await Promise.all([
        windowOf(uuid, holding),
        // The document opens without its quote where that cannot be read.
        at ? fetchQuote(uuid, at).catch(() => null) : null,
      ]);
      quote.value = words;
      await showWindow(doc);
    } catch (e) {
      error.value = (e as Error).message;
      shown("failed");
    } finally {
      loading.value = false;
    }
  },
  { immediate: true },
);

// A message the window does not hold (another row of the same document,
// a problem's jump) loads the page around it.
watch(
  () => jumpTo.value ?? props.sectionUuid,
  async (at) => {
    const uuid = props.documentUuid;
    const doc = chat.value;
    if (!uuid || !doc || !at || loading.value || holds(doc.pieces, at)) return;
    try {
      const page = await windowOf(uuid, at);
      if (uuid === props.documentUuid) await showWindow(page);
    } catch (e) {
      if (uuid === props.documentUuid) error.value = (e as Error).message;
    }
  },
);

// The page above or below what is shown, when the reader nears that end.
// A page read at another version of the document would not line up with
// what is shown, so the window is read again instead.
let paging = false;
async function onNeedMore(where: "above" | "below") {
  const uuid = props.documentUuid;
  const doc = chat.value;
  const cursor = where === "above" ? doc?.before : doc?.after;
  if (!uuid || !doc || cursor == null || paging || loading.value) return;
  paging = true;
  try {
    const page = await fetchDocument(
      uuid,
      where === "above" ? { limit: PAGE, before: cursor } : { limit: PAGE, after: cursor },
    );
    if (uuid !== props.documentUuid || chat.value !== doc) return;
    if (page.version !== doc.version) {
      await showWindow(await windowOf(uuid, jumpTo.value ?? props.sectionUuid));
      return;
    }
    const answers = await askAbout(page);
    if (uuid !== props.documentUuid || chat.value !== doc) return;
    remoteCovered.value = new Map([...remoteCovered.value, ...answers.covered]);
    keysHeld.value = new Set([...keysHeld.value, ...answers.held]);
    chat.value = withPage(doc, page, where);
  } catch (e) {
    if (uuid === props.documentUuid) error.value = (e as Error).message;
  } finally {
    paging = false;
  }
}

// The body and the problems banner are both read from the index, so an
// open card asks again when the index commits, for the window it shows.
// It redraws only when the answer differs: every source's commit moves the
// index, and a redraw for nothing would throw away the reader's place; a
// banner that changed over the same pieces keeps them as they are drawn.
const cardEl = ref<HTMLElement | null>(null);
const refresh = oneAtATime(async () => {
  const uuid = props.documentUuid;
  const was = chat.value;
  if (!uuid || !was || loading.value) return;
  try {
    const limit = Math.min(Math.max(PAGE, was.pieces.length), 1000);
    const partial = was.before != null || was.after != null;
    const doc = await fetchDocument(
      uuid,
      partial ? { limit, ...(was.before != null ? { after: was.before } : {}) } : undefined,
    );
    if (uuid !== props.documentUuid || chat.value !== was) return;
    error.value = null;
    if (JSON.stringify(doc.pieces) === JSON.stringify(was.pieces)) {
      if (JSON.stringify(doc) !== JSON.stringify(was)) chat.value = { ...doc, pieces: was.pieces };
      await askKeysAgain(uuid, chat.value);
      return;
    }
    const answers = await askAbout(doc);
    if (uuid !== props.documentUuid || chat.value !== was) return;
    remoteCovered.value = answers.covered;
    keysHeld.value = answers.held;
    remoteDecided.value += 1;
    chat.value = doc;
  } catch (e) {
    if (uuid === props.documentUuid) error.value = (e as Error).message;
  }
});
/// The keys a download was asked to fetch and has not yet: the remote
/// images let load, and the files fetched from this card.
const keysFetched = ref<string[]>([]);
const keysAwaited = computed(() =>
  [...remoteWaiting.value.flatMap((r) => (r.key ? [r.key] : [])), ...keysFetched.value].filter(
    (k) => !keysHeld.value.has(k),
  ),
);

/// Asks again about the keys the body names but are not held, and draws
/// the body anew if one has landed since.
async function askKeysAgain(uuid: string, was: DocumentResponse | null) {
  const unheld = keysNamed.value.filter((k) => !keysHeld.value.has(k));
  if (unheld.length === 0) return;
  const landed = await checkKeys(unheld);
  if (landed.size === 0 || uuid !== props.documentUuid || chat.value !== was) return;
  keysHeld.value = new Set([...keysHeld.value, ...landed]);
  remoteDecided.value += 1;
}

let unsubscribeLive: (() => void) | null = null;
onMounted(() => {
  unsubscribeLive = subscribeLive(
    {
      root: (e) => {
        if (e.kind === "index_changed") refresh();
        // A download that fetched a key moves no document, so no index.
        else if (changed(e, "dag") && keysAwaited.value.length > 0 && props.documentUuid) {
          void askKeysAgain(props.documentUuid, chat.value);
        }
      },
      resync: refresh,
    },
    { onScreen: cardEl.value ?? undefined },
  );
});
onBeforeUnmount(() => unsubscribeLive?.());

const photoId = computed(() => (chat.value?.image ? parsePhoto(chat.value.image) : null));

// A photo has no page: its body is the view of the applet that serves
// photos, drawn here under the title bar from that applet's routes,
// inside a shadow root of its own.
const frontendLoaded = ref(false);
watch(
  photoId,
  (id) => {
    if (id) void ensureFrontend().finally(() => (frontendLoaded.value = true));
  },
  { immediate: true },
);
const photoSource = computed(() => (photoId.value ? photoViewSource(photoId.value) : null));
const photoEl = ref<HTMLDivElement | null>(null);
let photoTeardown: Teardown | null = null;
/// Counts the draws, so a view that compiles after the next is never drawn.
let photoDraws = 0;
watch(
  [photoSource, photoEl],
  async ([source, el]) => {
    const draw = ++photoDraws;
    photoTeardown?.();
    photoTeardown = null;
    if (!source || !el) return;
    try {
      const { render } = await compileCardSource(source);
      if (draw !== photoDraws) return;
      const root = el.shadowRoot ?? el.attachShadow({ mode: "open" });
      root.replaceChildren();
      photoTeardown = render(root, ctxInside(props.ctx, "photo", "documentView"));
      shown("shown");
    } catch (e) {
      if (draw !== photoDraws) return;
      error.value = (e as Error).message;
      shown("failed");
    }
  },
  { flush: "post" },
);
onBeforeUnmount(() => photoTeardown?.());

// Until an applet serves photos, a photo offers to add one; the view
// above draws as soon as its frontend says it serves them.
const photosAppletState = ref<"idle" | "adding" | "added">("idle");
const photosAppletError = ref<string | null>(null);

async function addPhotosApplet() {
  photosAppletState.value = "adding";
  photosAppletError.value = null;
  try {
    const cfg = await fetchConfig();
    if (!cfg.exists) throw new Error("This library has no config.toml to add it to.");
    const res = await saveConfig(setApplet(cfg.text, PHOTOS_APP, true));
    if (!res.ok) throw new Error(res.error ?? "config.toml refused the photos applet.");
    props.ctx.bus.publish(TOPIC_CONFIG_WRITTEN, null);
    photosAppletState.value = "added";
    await ensureFrontend();
  } catch (e) {
    photosAppletState.value = "idle";
    photosAppletError.value = (e as Error).message;
  }
}

// What the document is called, as its chip is wherever it is drawn: a
// conversation named after its people by what each is called now.
const { title: docTitle, named: titlePeople } = useNodeTitle(
  () => (chat.value ? writeNode(chat.value.document_uuid) : null),
  () => (chat.value ? documentTitle(chat.value) : ""),
);

// Chrome title: generic while nothing is loaded (the uuid means
// nothing to a human), the document's own name once the fetch lands.
watch(
  () => (chat.value ? docTitle.value : null),
  (title) => props.ctx.setTitle(title || "Document"),
  { immediate: true },
);
</script>

<template>
  <section
    ref="cardEl"
    class="chat-preview"
    :data-document-uuid="chat?.document_uuid ?? null"
    @contextmenu="onPaneContextMenu"
  >
    <DocTitleBar
      v-if="chat"
      :doc="chat"
      :title="docTitle"
      :reveal-label="revealLabel"
      @act="onDocAction"
    />
    <div class="doc-scroll">
      <p v-if="!documentUuid" class="empty">Select a row to preview the conversation.</p>
      <p v-else-if="loading && !chat" class="empty">loading…</p>
      <p v-else-if="error" class="error">error: {{ error }}</p>
      <template v-else-if="chat">
        <ul v-if="problems.length || problemErrors.length" class="problems">
          <li v-for="e in problemLines.errors" :key="e" class="problem problem-error">
            <span class="problem-severity">error</span>
            <span class="problem-text">{{ e }}</span>
          </li>
          <li
            v-for="p in problemLines.problems"
            :key="p.uuid"
            :class="['problem', `problem-${p.severity}`, { 'problem-muted': p.muted }]"
            :data-problem-uuid="p.uuid"
            :title="p.first_seen_at ? `${p.code}, first seen ${p.first_seen_at}` : p.code"
          >
            <span class="problem-severity">{{ severityWord(p.severity) }}</span>
            <span class="problem-text">
              <a
                v-if="p.item_uuid"
                class="problem-jump"
                href="#"
                @click.prevent="onProblemJump(p)"
                >{{ p.message }}</a
              >
              <template v-else>{{ p.message }}</template>
            </span>
            <span v-if="p.muted" class="problem-muted-tag" title="Muted: it counts toward nothing"
              >muted</span
            >
          </li>
          <li v-if="problemsFoldable" class="problem problem-fold">
            <button
              type="button"
              class="problem-fold-button"
              :aria-expanded="problemsOpen"
              @click="problemsOpen = !problemsOpen"
            >
              {{ problemsOpen ? "Show fewer" : `Show ${problemLines.hidden} more` }}
            </button>
          </li>
        </ul>
        <div
          v-if="remoteUnique.length"
          class="remote-banner"
          :class="{ 'remote-banner--pending': remotePending.length }"
        >
          <template v-if="remotePending.length">
            <span class="remote-banner-text">
              <strong>{{ remotePending.length }}</strong> {{ remoteNoun(remotePending.length) }} not
              loaded — loading one tells its host you opened this, once.
            </span>
            <span class="remote-banner-hosts">
              <button
                v-for="h in remoteHosts"
                :key="h.host"
                type="button"
                class="remote-host"
                :disabled="remoteBusy"
                :title="`Load everything on ${h.host}, here and in every other document`"
                @click="allow('host', h.host)"
              >
                {{ h.host }}<span v-if="h.count > 1" class="remote-host-count">×{{ h.count }}</span>
              </button>
            </span>
            <span class="remote-banner-actions">
              <button
                type="button"
                class="remote-action remote-load-all"
                :disabled="remoteBusy"
                title="Load everything in this document"
                @click="allow('document', chat.document_uuid)"
              >
                Load all
              </button>
              <button
                v-if="chat.source_ref"
                type="button"
                class="remote-action"
                :disabled="remoteBusy"
                :title="`Load remote images in every document from ${chat.source_ref.label} without asking`"
                @click="allow('source', chat.source_ref.id)"
              >
                Always for {{ chat.source_ref.label }}
              </button>
            </span>
          </template>
          <span v-else-if="remoteWaiting.length" class="remote-banner-text remote-banner-waiting">
            <strong>{{ remoteWaiting.length }}</strong> {{ remoteNoun(remoteWaiting.length) }} let
            load — they show once {{ chat.source_ref?.label ?? "this source" }}'s next download has
            fetched them.
          </span>
          <span v-else-if="remoteLoaded.length" class="remote-banner-text">
            {{ remoteNoun(remoteLoaded.length).replace(/^remote/, "Remote") }} loaded.
          </span>
          <span v-if="remoteNotKept.length" class="remote-banner-text remote-banner-not-kept">
            <strong>{{ remoteNotKept.length }}</strong> {{ remoteNoun(remoteNotKept.length) }} not
            shown — {{ chat.source_ref?.label ?? "this source" }} keeps no copy of
            {{ remoteNotKept.length === 1 ? "it" : "them" }}.
          </span>
          <span v-if="remoteRules.length" class="remote-banner-rules">
            <span class="remote-rules-label">Let through by</span>
            <span v-for="rule in remoteRules" :key="rule.allow_uuid" class="remote-rule">
              {{ ruleLabel(rule) }}
              <button
                type="button"
                class="remote-rule-forget"
                :disabled="remoteBusy"
                :title="`Forget this rule (allowed ${rule.created_at_utc})`"
                @click="deleteAllow(rule)"
              >
                ✕
              </button>
            </span>
          </span>
          <span class="remote-banner-links">
            <a href="#" @click.prevent="openRemoteTable(REMOTE_ALLOW_TABLE, 'Remote media rules')"
              >all rules</a
            >
          </span>
          <span v-if="remoteError" class="remote-banner-error">{{ remoteError }}</span>
        </div>
        <ul v-if="docLevelOutgoing.length" class="outgoing-edges">
          <li v-for="e in docLevelOutgoing" :key="e.edge_uuid">
            <span class="edge-arrow" aria-hidden="true">→</span>
            <!-- Producers should set `label` to the human-readable
               handle they want shown in the list (perseus labels a
               cross-edition edge with the counterpart edition's short
               id, e.g. "perseus-eng2"). When
               absent, we fall back to the destination doc's title
               and finally the bare uuid. When BOTH label and title
               are set we show "label (title)" — label first, since
               that's what the producer chose to lead with, with the
               title in parens as supplementary context. -->
            <a
              class="edge-source-link"
              :href="ctx.host.hrefFor(edgeSource(e))"
              @click="onEdgeLinkClick($event, e)"
              @mouseenter="onDocLevelHover(e)"
              @mouseleave="onDocLevelLeave"
              :title="e.dst_title ?? e.dst_document_uuid"
              >{{ e.label || e.dst_title || e.dst_document_uuid }}</a
            >
            <span v-if="e.label && e.dst_title && e.label !== e.dst_title" class="edge-dst-title"
              >({{ e.dst_title }})</span
            >
          </li>
        </ul>
        <div v-if="photoId" class="photo-body">
          <p v-if="frontendLoaded && !photoSource" class="empty photo-applet-missing">
            <template v-if="photosAppletState === 'added'">
              Added the photos applet. The photo shows here once it has started.
            </template>
            <template v-else>
              This is a photo. Add the photos applet to the config to see it.
              <button
                type="button"
                class="remote-action"
                :disabled="photosAppletState === 'adding'"
                @click="addPhotosApplet"
              >
                Add the photos applet
              </button>
            </template>
            <span v-if="photosAppletError" class="remote-banner-error">{{
              photosAppletError
            }}</span>
          </p>
          <div v-else ref="photoEl" data-testid="photo-view" />
        </div>
        <div v-else class="doc-body">
          <ChatBody
            :pieces="chat.pieces"
            :document-uuid="chat.document_uuid"
            :doc-title="docTitle"
            :title-people="titlePeople"
            :selected-section-uuid="jumpTo ?? sectionUuid"
            :quote="jumpTo ? null : quote"
            :outgoing-edges="chat.outgoing_edges"
            :hover-anchor-uuid="hoverAnchor"
            @open-edge="onOpenEdge"
            @hover-edge="onHoverEdge"
            @painted="shown('shown', { bytes: bodyOf(chat).length })"
            @need-more="onNeedMore"
            :remote-accept="remoteAccept"
            :key-held="keyHeld"
            :source-id="chat.source_ref?.id ?? null"
            :problems="problems"
            @remote-media="remoteRefs = $event"
            @remote-load="allow('url', $event)"
            @frame-link="onFrameLink"
            @frame-contextmenu="onPaneContextMenu"
            @open-search="onOpenSearch"
            @open-card="props.ctx.host.open($event)"
          />
        </div>
      </template>
    </div>
    <div
      v-if="ctxMenuVisible"
      class="ctx-overlay"
      @click="closeCtxMenu"
      @contextmenu.prevent="closeCtxMenu"
    >
      <div
        class="ctx-menu"
        :style="{ top: ctxMenuPos.y + 'px', left: ctxMenuPos.x + 'px' }"
        @click.stop
      >
        <div v-if="fetchableFile" class="ctx-item" @click="onFetchFile">Fetch this file</div>
        <div class="ctx-item" @click="onCopy">{{ copyLabel }}</div>
      </div>
    </div>
  </section>
</template>

<style scoped>
/* The title bar, which stays, over a column that scrolls: the banners
   at their own height, then the body, which scrolls inside its frame
   and takes what is left — never less than most of the pane, so a long
   problems list cannot squeeze it away. */
.chat-preview {
  display: flex;
  flex-direction: column;
  height: 100%;
}
.doc-scroll {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow-y: auto;
  /* No padding at the *top*. A sticky message header stops at the
     scrollport's padding edge, while the content behind it keeps
     scrolling up through that padding and stays visible — so a top
     padding shows a sliver of text floating above the pinned bar. The
     gap comes back below as padding on the first child, where it
     scrolls away with the content instead. */
  padding: 0 1rem 0.75rem;
  box-sizing: border-box;
  /* Reading text: never below 14px, whatever the density. */
  font-size: max(14px, calc(var(--datalib-font-size) + 2px));
}
.doc-scroll > * {
  flex: none;
}
.doc-body {
  flex: 1 1 0;
  min-height: 70%;
  /* The frame pads its own body. */
  margin: 0 -1rem -0.75rem;
}
/* A photo's body is as tall as its applet draws it, and the column
   scrolls past it as it does past a long page. */
.photo-body {
  padding-top: 0.75rem;
}
.doc-scroll > .empty,
.doc-scroll > .error {
  padding-top: 0.75rem;
}
.doc-scroll > .problems:first-child,
.doc-scroll > .remote-banner:first-child {
  margin-top: 0.75rem;
}
.empty,
.error {
  color: var(--datalib-muted);
  padding: 1rem;
}
.error {
  color: var(--datalib-error-fg);
}
.problems {
  /* Above the body and the edges: what render could not do to this
     document is the first thing a reader should see. */
  list-style: none;
  padding: 0;
  margin: 0 0 0.5rem;
  font-size: 0.85rem;
  border-top: 1px solid var(--datalib-border);
  border-bottom: 1px solid var(--datalib-border);
}
.problem {
  display: flex;
  gap: 0.5rem;
  align-items: baseline;
  padding: 0.25rem 0;
}
.problem-severity {
  flex: 0 0 auto;
  font-size: 0.7rem;
  line-height: 1rem;
  padding: 0 0.4rem;
  border-radius: 0.5rem;
  text-transform: uppercase;
  background: color-mix(in srgb, currentColor 12%, transparent);
}
.problem-error .problem-severity {
  color: var(--datalib-log-error);
}
.problem-warning .problem-severity {
  color: var(--datalib-log-warn);
}
.problem-text {
  flex: 1 1 auto;
  min-width: 0;
}
/* Muted from a search: still listed, faded. */
.problem-muted {
  opacity: 0.6;
}
.problem-muted-tag {
  flex: 0 0 auto;
  font-size: 0.7rem;
  color: var(--datalib-muted);
}
.problem-fold-button {
  font: inherit;
  font-size: 0.75rem;
  padding: 0;
  color: var(--datalib-muted);
  background: none;
  border: none;
  cursor: pointer;
  text-decoration: underline dotted;
}
.problem-fold-button:hover {
  color: inherit;
}
.problem-jump {
  color: inherit;
  text-decoration: underline dotted;
}
/* The remote-images banner: above the body with the problems, since
   what the document would fetch from elsewhere is something to know
   before reading it. Muted once everything is loaded. */
.remote-banner {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.35rem 0.6rem;
  margin: 0 0 0.5rem;
  padding: 0.4rem 0;
  font-size: 0.8rem;
  color: var(--datalib-muted);
  border-top: 1px solid var(--datalib-border);
  border-bottom: 1px solid var(--datalib-border);
}
.remote-banner--pending {
  color: inherit;
}
.remote-banner-text,
.remote-banner-rules,
.remote-banner-error {
  flex: 1 1 100%;
}
.remote-banner-hosts,
.remote-banner-actions,
.remote-banner-rules {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 0.3rem;
  align-items: center;
}
.remote-banner-actions,
.remote-banner-links {
  margin-left: auto;
}
.remote-banner-links {
  font-size: 0.75rem;
  color: var(--datalib-muted);
}
.remote-banner-links a {
  color: inherit;
  text-decoration: underline dotted;
}
.remote-host,
.remote-action,
.remote-rule {
  font: inherit;
  font-size: 0.75rem;
  line-height: 1.3;
  padding: 0.1rem 0.5rem;
  color: inherit;
  background: var(--datalib-input-bg, #fff);
  border: 1px solid var(--datalib-border, #d8d8d8);
  border-radius: 999px;
}
.remote-host,
.remote-action {
  cursor: pointer;
}
.remote-host:hover,
.remote-action:hover {
  background: var(--datalib-hover, #f0f0f0);
}
.remote-host:disabled,
.remote-action:disabled,
.remote-rule-forget:disabled {
  opacity: 0.5;
  cursor: default;
}
.remote-host {
  font-family: var(--datalib-mono);
}
.remote-host-count {
  margin-left: 0.3rem;
  color: var(--datalib-muted);
}
.remote-load-all {
  border-color: var(--datalib-accent);
}
.remote-rules-label {
  font-size: 0.75rem;
}
.remote-rule {
  display: inline-flex;
  align-items: center;
  gap: 0.3rem;
}
.remote-rule-forget {
  font: inherit;
  font-size: 0.7rem;
  line-height: 1;
  padding: 0 0.15rem;
  color: var(--datalib-muted);
  background: transparent;
  border: none;
  cursor: pointer;
}
.remote-rule-forget:hover {
  color: var(--datalib-error-fg);
}
.remote-banner-error {
  color: var(--datalib-error-fg);
}
.photo-applet-missing .remote-action {
  margin-left: 0.4rem;
}
.photo-applet-missing .remote-banner-error {
  display: block;
  margin-top: 0.4rem;
}
.outgoing-edges {
  /* The doc-level outgoing edges list sits above the rendered body
     and below the meta line. List markers off so the leading arrow
     glyph stands in. */
  list-style: none;
  padding: 0;
  margin: 0 0 0.5rem;
  font-size: 0.85rem;
  border-top: 1px solid var(--datalib-border);
  border-bottom: 1px solid var(--datalib-border);
  padding: 0.4rem 0;
}
.outgoing-edges li {
  margin: 0.15rem 0;
}
.edge-arrow {
  color: var(--datalib-muted, #94a3b8);
  margin-right: 0.4rem;
}
.edge-source-link {
  /* Match the inline span styling in `ChatBody.ce.vue`: dotted muted
     underline so it reads as a link without the "external blue"
     baggage, and the same hover fill so source and destination
     (lit up via `.hover-dst`) share a color. */
  color: inherit;
  text-decoration: underline;
  text-decoration-style: dotted;
  text-decoration-color: var(--datalib-muted, #94a3b8);
  text-underline-offset: 2px;
  border-radius: 3px;
  transition: background-color 100ms ease-in-out;
}
.edge-source-link:hover {
  background: color-mix(in srgb, var(--datalib-accent) 28%, transparent);
}
.edge-dst-title {
  color: var(--datalib-muted, #94a3b8);
  margin-left: 0.4rem;
  font-size: 0.8rem;
}
.ctx-overlay {
  position: fixed;
  inset: 0;
  z-index: 1500;
  background: transparent;
}
.ctx-menu {
  position: fixed;
  background: var(--datalib-input-bg, #fff);
  color: var(--datalib-fg, #000);
  border: 1px solid var(--datalib-border, #ccc);
  border-radius: var(--datalib-radius);
  box-shadow: 0 2px 10px rgba(0, 0, 0, 0.2);
  min-width: 180px;
  padding: 4px 0;
  z-index: 1501;
  font-size: 14px;
}
.ctx-item {
  padding: 8px 16px;
  cursor: pointer;
  user-select: none;
}
.ctx-item:hover {
  background: var(--datalib-accent, #eee);
}
</style>
