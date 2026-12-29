// The Annotations app as the UI calls it (`/applet/datalib_annotations/`):
// the labels a person makes and nests, and what they say about anything
// with a name: filings, stars, a thumbs up or down, comments. What a
// person said is drawn with `MARK` beside it, so it is told from what a
// source said; the Rust side draws the same (`datalib_annotations::MARK`).
// `docs/user/annotations_app.md` is the contract.

import { appletAbsent } from "@/api";
import { writeNode } from "@/uri";

export const ANNOTATIONS_APPLET = "/applet/datalib_annotations";
export const ANNOTATIONS_ID = "datalib_annotations";

/** What a person's own label, stars or comment is drawn with. */
export const MARK = "✊";

export type AnnotationKind = "filing" | "rating" | "pick" | "comment";
export type Role = "real" | "muted" | "bookmarks";

export type Label = {
  label_uuid: string;
  /** Its `datalib:node/<uuid>` name. */
  node: string;
  name: string;
  parent_uuid: string | null;
  role: Role | null;
  /** Its name and the names of the labels it is inside, from the top. */
  path: string[];
  /** How many things are filed directly under it. */
  filed: number;
  has_labels: boolean;
};

export type Annotation = {
  annotation_uuid: string;
  /** Its `datalib:annotation/<uuid>` name. */
  name: string;
  kind: AnnotationKind;
  target: string;
  shown_as: string | null;
  label_uuid: string | null;
  label_path?: string[];
  /** What the app made the label for, for a filing under one it made. */
  label_role?: Role;
  value: number | null;
  text: string | null;
  decided_how: "manual" | "agent";
  agent: string | null;
  reason: string | null;
  confidence: number | null;
  run: string | null;
  decided_at_utc: string;
  reviewed_at_utc: string | null;
  edited_at_utc: string | null;
  /** An agent's, waiting for a person. */
  awaiting: boolean;
};

/** How a request names a label: by its uuid, its role, or its name. */
export type LabelBy = { label_uuid: string } | { role: Role } | { label: string };

/** What to say where a library runs no Annotations app. */
export const NO_APP =
  "This library does not run the Annotations app. Turn it on in Add data source → Annotations app.";

/** Whether a failed call means the root runs no Annotations app. */
export function isAbsent(status: number, body: string): boolean {
  return appletAbsent(ANNOTATIONS_ID, status, body);
}

/** The error a call failed with: the app's own words where it gave any. */
export class AnnotationsError extends Error {
  constructor(
    message: string,
    readonly absent: boolean,
  ) {
    super(message);
  }
}

async function call<T>(path: string, init?: RequestInit): Promise<T> {
  const r = await fetch(`${ANNOTATIONS_APPLET}${path}`, {
    ...init,
    headers: init?.body ? { "content-type": "application/json" } : undefined,
  });
  const text = await r.text();
  if (!r.ok) {
    let msg = text;
    try {
      msg = (JSON.parse(text) as { error?: string }).error ?? text;
    } catch {
      // not JSON: the text itself is the message
    }
    const absent = isAbsent(r.status, text);
    throw new AnnotationsError(absent ? NO_APP : msg, absent);
  }
  return JSON.parse(text) as T;
}

const send = <T>(method: string, path: string, body: unknown) =>
  call<T>(path, { method, body: JSON.stringify(body) });

// ── Labels ─────────────────────────────────────────────────────────────

export async function labels(): Promise<Label[]> {
  return (await call<{ labels: Label[] }>("/labels")).labels;
}

/** A label and what is filed directly under it. */
export async function labelWithFiled(uuid: string): Promise<{ label: Label; filed: Annotation[] }> {
  return call(`/label/${encodeURIComponent(uuid)}`);
}

export async function makeLabel(name: string, parent: string | null = null): Promise<string> {
  const r = await send<{ label_uuid: string }>("POST", "/labels", { name, parent_uuid: parent });
  return r.label_uuid;
}

export async function renameLabel(uuid: string, name: string): Promise<void> {
  await send("POST", `/label/${encodeURIComponent(uuid)}/rename`, { name });
}

/** Puts a label inside `parent`, or at the top for none. */
export async function moveLabel(uuid: string, parent: string | null): Promise<void> {
  await send("POST", `/label/${encodeURIComponent(uuid)}/move`, { parent_uuid: parent });
}

export async function removeLabel(uuid: string): Promise<void> {
  await call(`/label/${encodeURIComponent(uuid)}`, { method: "DELETE" });
}

// ── What is said about things ──────────────────────────────────────────

/** Everything said about each target, by target. */
export async function about(targets: string[]): Promise<Record<string, Annotation[]>> {
  return (await send<{ about: Record<string, Annotation[]> }>("POST", "/about", { targets })).about;
}

/** File each target under a label (`true`), say it is not (`false`), or
 *  neither again (`null`). `shownAs` is what the targets are called: one
 *  name, or one each. */
export async function file(
  targets: string[],
  by: LabelBy,
  applies: boolean | null,
  shownAs: string | (string | null)[] | null = null,
): Promise<number> {
  const r = await send<{ changed: number }>("POST", "/file", {
    targets,
    ...by,
    in: applies,
    shown_as: shownAs,
  });
  return r.changed;
}

/** Mute problems, or unmute them: a muted one is still found by a search,
 *  and counts toward nothing. */
export async function muteProblems(
  problems: { uuid: string; name: string | null }[],
  muted: boolean,
): Promise<void> {
  await file(
    problems.map((p) => writeNode(p.uuid)),
    { role: "muted" },
    muted || null,
    problems.map((p) => p.name),
  );
}

export async function rate(
  targets: string[],
  stars: number | null,
  shownAs: string | (string | null)[] | null = null,
): Promise<void> {
  await send("POST", "/rate", { targets, stars, shown_as: shownAs });
}

export async function pick(
  targets: string[],
  value: 1 | -1 | null,
  shownAs: string | (string | null)[] | null = null,
): Promise<void> {
  await send("POST", "/pick", { targets, pick: value, shown_as: shownAs });
}

export async function comment(
  target: string,
  text: string,
  shownAs: string | null = null,
): Promise<string> {
  const r = await send<{ annotation_uuid: string }>("POST", "/comments", {
    target,
    text,
    shown_as: shownAs,
  });
  return r.annotation_uuid;
}

export async function removeAnnotation(uuid: string): Promise<void> {
  await call(`/annotation/${encodeURIComponent(uuid)}`, { method: "DELETE" });
}

export async function recent(limit = 50): Promise<Annotation[]> {
  return (await call<{ annotations: Annotation[] }>(`/recent?limit=${limit}`)).annotations;
}

// ── An agent's suggestions ─────────────────────────────────────────────

export async function suggestions(): Promise<Annotation[]> {
  return (await call<{ suggestions: Annotation[] }>("/suggestions")).suggestions;
}

export async function review(uuids: string[], yes: boolean): Promise<number> {
  const path = yes ? "/review/confirm" : "/review/reject";
  const r = await send<{ confirmed?: number; turned_down?: number }>("POST", path, {
    annotations: uuids,
  });
  return r.confirmed ?? r.turned_down ?? 0;
}

// ── What the sources said ──────────────────────────────────────────────

/** One thing a source said that a person's annotations say too: a label
 *  or keyword it filed the thing under, its stars, its pick. Drawn
 *  without the mark: it is the source's. */
export type SourceSaid = {
  kind: "label" | "keyword" | "rating" | "pick";
  value: string;
  source_id: string;
};

/** What the sources said of each target, read off the grid index by the
 *  grid applet (`POST /said_by_sources`). */
export async function saidBySources(targets: string[]): Promise<Record<string, SourceSaid[]>> {
  const r = await fetch("/applet/unified_grid_and_search_index/said_by_sources", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ targets }),
  });
  if (!r.ok) throw new Error(`said_by_sources → ${r.status}: ${await r.text()}`);
  return ((await r.json()) as { said: Record<string, SourceSaid[]> }).said;
}

/** What a source's own annotation says, in a few words. */
export function sourceSaidText(s: SourceSaid): string {
  switch (s.kind) {
    case "rating":
      return "\u2605".repeat(Number(s.value) || 0);
    case "pick":
      return s.value === "up" ? "picked" : "rejected";
    case "label":
    case "keyword":
      return s.value;
  }
}

// ── How it reads ───────────────────────────────────────────────────────

/** A label of a person's, as it is drawn: the mark, then its path. */
export function labelText(path: string[]): string {
  return `${MARK} ${path.join(" › ")}`;
}

/** What one thing holds now, from everything said about it. */
export type Held = {
  /** Filed in, settled: the labels it is under. */
  labels: Annotation[];
  /** Filed out, settled: the labels a person said it is not under. */
  notUnder: Annotation[];
  stars: number | null;
  pick: 1 | -1 | null;
  comments: Annotation[];
  /** An agent's, waiting for a person. */
  waiting: Annotation[];
};

export function held(said: Annotation[]): Held {
  const settled = said.filter((a) => !a.awaiting);
  const one = (kind: AnnotationKind) => settled.find((a) => a.kind === kind)?.value ?? null;
  const p = one("pick");
  return {
    labels: settled.filter((a) => a.kind === "filing" && a.value === 1),
    notUnder: settled.filter((a) => a.kind === "filing" && a.value === 0),
    stars: one("rating"),
    pick: p === 1 || p === -1 ? p : null,
    comments: settled.filter((a) => a.kind === "comment"),
    waiting: said.filter((a) => a.awaiting),
  };
}

/** The labels a person filed `target` under, but those with a role
 *  (`real` and `muted`, which say something else), and every label they could add:
 *  what a contact's page shows and offers. None on a root without the
 *  Annotations app. */
export async function labelsOn(
  target: string,
): Promise<{ on: Annotation[]; known: Label[]; absent: boolean }> {
  try {
    const [said, known] = await Promise.all([about([target]), labels()]);
    const on = held(said[target] ?? []).labels.filter((a) => !a.label_role);
    return { on, known: known.filter((l) => l.role === null), absent: false };
  } catch (e) {
    if (e instanceof AnnotationsError && e.absent) return { on: [], known: [], absent: true };
    throw e;
  }
}

/** What an agent's suggestion says, in a line. */
export function suggestionText(a: Annotation): string {
  switch (a.kind) {
    case "filing": {
      const label = (a.label_path ?? []).join(" › ") || "a label";
      return a.value === 0 ? `not under “${label}”` : `under “${label}”`;
    }
    case "rating":
      return `${"★".repeat(a.value ?? 0)} (${a.value} of 5)`;
    case "pick":
      return a.value === -1 ? "thumbs down" : "thumbs up";
    case "comment":
      return `“${a.text ?? ""}”`;
  }
}

/** The source of the Annotations card: the app, one label's filings, or
 *  everything said about one thing. */
export function annotationsSource(
  opts: { label?: string; target?: string; name?: string | null } = {},
): string {
  const given = Object.fromEntries(Object.entries(opts).filter(([, v]) => v != null));
  return Object.keys(given).length === 0
    ? "annotationsView()"
    : `annotationsView(${JSON.stringify(given)})`;
}
