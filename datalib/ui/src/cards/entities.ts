// What a chip naming a group's or a step's node is
// (docs/dev/chips.md): `entities`, the resolver behind datalib-http's
// `/api/entities`, and the rules for how such a chip looks, copies and
// opens. The rules are pure and unit-tested; `entityCell` is the one
// function that makes DOM, through the same `drawChip` a person's chip
// uses.

import type { ManageRow, StatusView } from "@/api";
import { formatRelative } from "@/config/timeFormat";
import { changed, subscribeLive, type RootEvent } from "@/live";
import { pushToast } from "@/toasts";
import { drawChip, type ChipLook } from "./contacts";
import { logSource, sourceSource } from "./cardSources";
import { countOf, statusTone } from "./dashboard";
import { followProblems, onProblemsCounted, problemChips, problemsSource } from "./problems";
import { Resolver } from "./resolver";

/** `datalib_http::manage::EntityView`, hand-kept: a group or a step as
 *  the config and the loop's store (`system/supervisor.sqlite`) say it
 *  is now, and its row of the Sources table, whose actions are the
 *  chip's menu. */
export type EntityView = {
  label: string;
  icon: string | null;
  detail: string | null;
  status: StatusView;
  row?: ManageRow;
};

export const entities = new Resolver<EntityView>(
  async (uris) => {
    followLive();
    const r = await fetch("/api/entities", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ entities: uris }),
    });
    if (!r.ok) throw new Error(`entities → ${r.status}: ${await r.text()}`);
    const body = (await r.json()) as { entities: Record<string, EntityView> };
    return new Map(Object.entries(body.entities));
  },
  // The toast dedupes itself, so a page of chips failing says so once.
  (e) => pushToast(`Chips: ${e.message}`),
);

/** A `[[groups]]` or `[[steps]]` entry of the config, by its id. */
export type ConfigEntry = { kind: "group" | "step"; id: string };

/** The key `entries` is asked about an entry by. */
export function entryKey(entry: ConfigEntry): string {
  return `${entry.kind}/${entry.id}`;
}

/** Groups and steps asked for by their config ids, where the id is all
 *  a caller has (a typed `source:` term, a card's arguments): the same
 *  answers as `entities`, whose `row.node` is the node's name. */
export const entries = new Resolver<EntityView>(
  async (keys) => {
    followLive();
    const asked = keys.map((k) => ({
      kind: k.slice(0, k.indexOf("/")),
      id: k.slice(k.indexOf("/") + 1),
    }));
    const ids = (kind: string) => asked.filter((a) => a.kind === kind).map((a) => a.id);
    const r = await fetch("/api/entities", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ groups: ids("group"), steps: ids("step") }),
    });
    if (!r.ok) throw new Error(`entities → ${r.status}: ${await r.text()}`);
    const body = (await r.json()) as {
      groups: Record<string, EntityView>;
      steps: Record<string, EntityView>;
    };
    return new Map([
      ...Object.entries(body.groups).map(([id, v]) => [`group/${id}`, v] as const),
      ...Object.entries(body.steps).map(([id, v]) => [`step/${id}`, v] as const),
    ]);
  },
  (e) => pushToast(`Chips: ${e.message}`),
);

/** The group or step a chip's node is, as `/api/entities` answered for
 *  it; null until it has answered, and for a node of anything else. */
export function entryOf(uri: string): ConfigEntry | null {
  const byId = entries.keysWhere((v) => v.row?.node === uri)[0];
  const row = entities.get(uri)?.row ?? (byId === undefined ? undefined : entries.get(byId)?.row);
  return row && (row.kind === "group" || row.kind === "step")
    ? { kind: row.kind, id: row.id }
    : null;
}

/** Whether a live frame can have moved what a group or step chip shows:
 *  its status (the loop's store, which the Manage rows read) or its
 *  name (the config). */
export function movesEntities(e: RootEvent): boolean {
  return changed(e, "manage.rows") || e.kind === "config_changed";
}

/// How often, at most, a burst of `manage.rows` frames asks again. During
/// a sync those frames come about once a second, and a page of chips has
/// many to ask about.
export const REVALIDATE_EVERY_MS = 5000;

/** `run` now, then at most once per `everyMs` however often it is called,
 *  with one more call at the end of a window that was asked for, so the
 *  last change is never dropped. */
export function throttled(run: () => void, everyMs: number): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let owed = false;
  const windowEnds = () => {
    timer = null;
    if (owed) {
      owed = false;
      run();
      timer = setTimeout(windowEnds, everyMs);
    }
  };
  return () => {
    if (timer) {
      owed = true;
      return;
    }
    run();
    timer = setTimeout(windowEnds, everyMs);
  };
}

/// A status moves on its own while a sync runs, so the answers held are
/// asked again on the frames that can have moved one: a config change at
/// once, the Manage rows moving at most every `REVALIDATE_EVERY_MS`.
/// Subscribed on the first question, for the life of the page: the
/// toolbar keeps the one live connection open regardless.
let following = false;
function followLive() {
  if (following) return;
  following = true;
  const revalidate = () => {
    entities.revalidate();
    entries.revalidate();
  };
  const rowsMoved = throttled(revalidate, REVALIDATE_EVERY_MS);
  followProblems();
  onProblemsCounted(() => {
    entities.redraw();
    entries.redraw();
  });
  subscribeLive({
    root: (e) => {
      if (!movesEntities(e)) return;
      if (e.kind === "config_changed") revalidate();
      else rowsMoved();
    },
    resync: revalidate,
  });
}

/** Where a chip is drawn changes what it needs to say. `keepShown`
 *  keeps the producer's text where the context already names the rest —
 *  a step drawn under its group reads "Download", not "Work Slack ·
 *  Download" — and leaves the whole name to the hover. `quiet` drops the
 *  status mark and the problem counts where both sit right beside the
 *  chip. */
export type EntityContext = { keepShown?: boolean; quiet?: boolean };

/** How a group or step chip looks: the name the config gives it now (or,
 *  until the answer lands, the one the producer sent), the mark of its
 *  type or its phase, then its status and its problem counts. */
export function entityLook(
  uri: string,
  shown: string,
  view: EntityView | undefined,
  fallbackIcon: string | null,
  { keepShown = false, quiet = false }: EntityContext = {},
): ChipLook {
  const row = view?.row;
  const name = view?.label || shown || row?.id || uri;
  const text = (keepShown && shown) || name;
  const status = view?.status;
  // What the mark stands for — a source's type, a step's phase — so a
  // screen reader hears what the eye reads off the mark.
  const kind = row?.kind === "step" ? "step" : "source";
  const what = view?.detail ? `${view.detail} ${kind}` : kind;
  const marked = quiet ? undefined : status;
  const counts = quiet ? [] : problemCounts(view);
  const said = [text, what, ...(status ? [status.label] : []), ...counts.map(countOf)];
  const look: ChipLook = {
    text,
    ariaLabel: said.join(", "),
    classes: ["handle-chip", "entity-chip", ...(marked ? [`entity-${marked.key}`] : [])],
    initial: null,
    icon: view?.icon ?? fallbackIcon,
    photo: null,
    title: "",
    ...(marked
      ? { status: { key: marked.key, label: marked.label, tone: statusTone(marked.key) } }
      : {}),
    ...(counts.length ? { counts: counts.map((c) => ({ kind: c.kind, text: c.text })) } : {}),
  };
  return { ...look, title: entityTitle(uri, { text: name }, view) };
}

/** The hover: what it is, and where it stands. */
export function entityTitle(
  uri: string,
  look: Pick<ChipLook, "text">,
  view: EntityView | undefined,
): string {
  const id = view?.row?.id ?? uri;
  const lines = [`${look.text} (${id})`];
  if (view?.detail) lines.push(view.detail);
  if (view?.status) {
    const { label, detail, at } = view.status;
    const since = at ? ` ${formatRelative(at, Date.now())}` : "";
    lines.push(detail ? `${label}${since}: ${detail}` : `${label}${since}`);
  }
  const counts = problemCounts(view);
  if (counts.length) lines.push(`Problems: ${counts.map(countOf).join(", ")}`);
  return lines.join("\n");
}

/** Its errors and warnings, less the muted ones: what the Sources card
 *  draws as red and amber pills after the name. */
function problemCounts(view: EntityView | undefined): ManageRow["problems"] {
  return view?.row ? problemChips(view.row) : [];
}

/** The list of the problems a chip's red and amber pills count. */
export function entityProblemsSource(uri: string): string | null {
  const e = entryOf(uri);
  return e && problemsSource(e, entities.get(uri)?.label || e.id);
}

/** A chip as copied text: its name and its URI, so a paste loses neither. */
export function entityCopyText(uri: string, name: string): string {
  return `${name} (${uri})`;
}

/** The group a step id is filed under: its first segment. */
function groupOf(stepId: string): string {
  return stepId.split("/")[0];
}

/** What double-clicking a chip opens: a group's card, or for a step, its
 *  group's card at the step's own section. Null for a URI
 *  naming neither. */
export function entityCardSource(uri: string): string | null {
  const e = entryOf(uri);
  if (!e) return null;
  if (e.kind === "group") return sourceSource({ group: e.id });
  return sourceSource({ group: groupOf(e.id), step: e.id });
}

/** A step's log, at its end: a step chip's "Show its log". */
export function entityLogSource(uri: string): string | null {
  const e = entryOf(uri);
  return e?.kind === "step" ? logSource({ step: e.id, jumpToEnd: true }) : null;
}

/** The right-click menu for a group or step chip, as ids `chipActions`
 *  binds: open it, a step's log, copy the id, the name or both, and
 *  browse a group's documents — in the order `CHIP_ACTIONS` gives every
 *  chip's menu. */
export type EntityMenuId = "open" | "log" | "copy-id" | "copy-name" | "copy-both" | "browse";
export type EntityMenuEntry = { id: EntityMenuId; label: string; separator?: boolean };

export function entityMenu(uri: string, name: string): EntityMenuEntry[] {
  const e = entryOf(uri);
  if (!e) return [];
  const out: EntityMenuEntry[] = [
    {
      id: "open",
      label: e.kind === "group" ? "Open this source" : "Show it in its sync dashboard",
    },
  ];
  if (e.kind === "step") out.push({ id: "log", label: "Show its log" });
  out.push({ id: "copy-id", label: `Copy ${e.id}`, separator: true });
  // A source never named in the wizard is called by its id: one Copy.
  if (name !== e.id) {
    out.push(
      { id: "copy-name", label: `Copy “${name}”` },
      { id: "copy-both", label: `Copy “${entityCopyText(uri, name)}”` },
    );
  }
  if (e.kind === "group") out.push({ id: "browse", label: `Browse ${name}`, separator: true });
  return out;
}

/** The search that lists a group's documents, as its Browse does. */
export function browseQuery(uri: string): string | null {
  const e = entryOf(uri);
  return e?.kind === "group" ? `source:${e.id} is:document` : null;
}

/** A group or step chip for a grid cell, drawn from what is known now. */
export function entityCell(
  uri: string,
  shown: string,
  view: EntityView | undefined,
  fallbackIcon: string | null,
  context: EntityContext = {},
): HTMLAnchorElement {
  const a = document.createElement("a");
  a.className = "chip";
  a.href = uri;
  a.dataset.entity = uri;
  a.dataset.shownAs = shown;
  if (fallbackIcon) a.dataset.icon = fallbackIcon;
  drawChip(a, entityLook(uri, shown, view, fallbackIcon, context));
  return a;
}

/** A chip for a group or a step known only by its config id: its node's
 *  chip once `entries` has answered, and a chip with no node, called by
 *  `shown`, until then. */
export function entryCell(
  entry: ConfigEntry,
  shown: string,
  fallbackIcon: string | null,
  context: EntityContext = {},
): HTMLAnchorElement {
  const view = entries.get(entryKey(entry));
  const node = view?.row?.node;
  if (node) return entityCell(node, shown, view, fallbackIcon, context);
  const a = document.createElement("a");
  a.className = "chip";
  a.dataset.shownAs = shown;
  drawChip(a, entityLook("", shown || entry.id, undefined, fallbackIcon, context));
  return a;
}

/** Re-draw every group or step chip under `root` from `entities`,
 *  asking about the ones not yet known: a document's decorate pass. */
export async function decorateEntities(root: HTMLElement): Promise<void> {
  const chips = Array.from(root.querySelectorAll<HTMLElement>("a.chip[data-entity]"));
  if (chips.length === 0) return;
  for (const c of chips) {
    if (c.dataset.shownAs === undefined) c.dataset.shownAs = c.textContent ?? "";
  }
  await entities.ask(new Set(chips.map((c) => c.dataset.entity ?? "")));
  for (const c of chips) {
    if (!c.isConnected) continue;
    const uri = c.dataset.entity ?? "";
    const view = entities.get(uri);
    drawChip(c, entityLook(uri, c.dataset.shownAs ?? "", view, c.dataset.icon ?? null));
  }
}
