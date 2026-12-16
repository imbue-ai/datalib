// What agents suggested about people that waits for the person: links and
// contacts, from the contacts app (`GET /applet/datalib_contacts/
// suggestions`), and labels on a contact or a sender, from the
// Annotations app (`GET /applet/datalib_annotations/suggestions`), put
// together by whom they are about. The contacts card's suggestions and a
// person's page say them the same way. None of it is a contact, a link or
// a label anything else reads until Yes. docs/dev/contacts.md § "Agents
// propose, a person decides".

import { parseContact, parseHandle } from "@/uri";
import {
  AnnotationsError,
  review as reviewAnnotations,
  suggestions as annotationSuggestions,
  type Annotation,
} from "./annotations";
import { CONTACTS_APPLET, confirmReview, rejectReview } from "./contacts";

/** The role of the label agents curate, in when someone or something is
 *  not spam (`datalib_annotations::Role::Real`). */
export const REAL = "real";

/** A label an agent says a person or sender is under, or is not. `real`
 *  is the label with that role, whatever it is called. */
export type SuggestedLabel = { label: string; applies: boolean; real?: boolean };

/** One suggestion: the contacts app's, with the Annotations app's labels
 *  on the same person put beside it. */
export type Suggestion = {
  /** What Yes (`/review/confirm`) and No (`/review/reject`) are sent for
   *  on the contacts app: a contact as `contact:<id>`, a handle as itself. */
  subject: string;
  contact_id: string | null;
  name: string | null;
  /** The agent made the contact, and none of it is the person's yet. */
  new_contact: boolean;
  /** The handle the labels are about, for a handle's own labels. */
  handle?: string | null;
  /** The handles the agent says are this contact's. */
  handles: string[];
  /** What the contact has already. */
  held: string[];
  labels?: SuggestedLabel[];
  /** The Annotations app's suggestions behind `labels`, by uuid. */
  annotations?: string[];
  agents: string[];
  runs: string[];
  reasons: string[];
  confidence: number | null;
};

export async function loadSuggestions(): Promise<Suggestion[]> {
  const r = await fetch(`${CONTACTS_APPLET}/suggestions`);
  if (!r.ok) throw new Error(`suggestions → ${r.status}: ${await r.text()}`);
  const links = ((await r.json()) as { suggestions: Suggestion[] }).suggestions;
  let labels: Annotation[] = [];
  try {
    labels = await annotationSuggestions();
  } catch (e) {
    // A root with no Annotations app has only the contacts app's to say.
    if (!(e instanceof AnnotationsError && e.absent)) throw e;
  }
  return withLabels(links, labels);
}

/** The contacts app's suggestions with the Annotations app's waiting
 *  filings on a contact or a handle put beside them: on the suggestion
 *  about the same subject, else as one of their own. Anything else an
 *  agent said waits in the Annotations card. */
export function withLabels(links: Suggestion[], waiting: Annotation[]): Suggestion[] {
  const out = links.map((s) => ({ ...s, labels: [...(s.labels ?? [])] }));
  for (const a of waiting) {
    if (a.kind !== "filing") continue;
    const contact = parseContact(a.target);
    const handle = contact ? null : parseHandle(a.target);
    if (!contact && !handle) continue;
    const subject = contact ? `contact:${contact}` : handle!;
    let s = out.find((x) => x.subject === subject);
    if (!s) {
      s = {
        subject,
        contact_id: contact,
        name: contact ? a.shown_as : null,
        new_contact: false,
        handle,
        handles: [],
        held: [],
        labels: [],
        agents: [],
        runs: [],
        reasons: [],
        confidence: null,
      };
      out.push(s);
    }
    s.labels!.push({
      label: a.label_role === "real" ? REAL : (a.label_path ?? []).join(" \u203a "),
      applies: a.value !== 0,
      ...(a.label_role === "real" ? { real: true } : {}),
    });
    s.annotations = [...(s.annotations ?? []), a.annotation_uuid];
    for (const [v, into] of [
      [a.agent, s.agents],
      [a.run, s.runs],
      [a.reason, s.reasons],
    ] as const) {
      if (v && !into.includes(v)) into.push(v);
    }
    if (a.confidence !== null && (s.confidence === null || a.confidence < s.confidence)) {
      s.confidence = a.confidence;
    }
  }
  return out;
}

/** Say Yes or No to each of `answered`: its links on the contacts app,
 *  its labels on the Annotations app. How many were answered. */
export async function answerSuggestions(answered: Suggestion[], yes: boolean): Promise<number> {
  const links = answered.filter((s) => s.handles.length > 0 || s.new_contact).map((s) => s.subject);
  const labels = answered.flatMap((s) => s.annotations ?? []);
  let n = 0;
  if (links.length) n += await (yes ? confirmReview(links) : rejectReview(links));
  if (labels.length) n += await reviewAnnotations(labels, yes);
  return n;
}

/** A suggestion in words: a sentence around the name it is about, why,
 *  and who said it. "These two are **Will Riker**", "This is also
 *  **Deanna Troi**", "**Q** is not real (spam)", "This is not real
 *  (spam)" beside a handle's chip. */
export type Said = {
  before: string;
  name: string | null;
  after: string;
  because: string | null;
  by: string;
};

const COUNT = ["", "This", "These two", "These three", "These four"];

function these(n: number): string {
  return n === 1 ? "This is" : `${COUNT[n] ?? `These ${n}`} are`;
}

export function labelPhrase(l: SuggestedLabel): string {
  if (l.real || l.label === REAL) return l.applies ? "real" : "not real (spam)";
  return l.applies ? `in “${l.label}”` : `not in “${l.label}”`;
}

export function said(s: Suggestion): Said {
  const n = s.handles.length;
  const labels = (s.labels ?? []).map(labelPhrase).join(", ");
  const runs = s.runs.length ? ` (${s.runs.join(", ")})` : "";
  const why = {
    because: s.reasons.length ? s.reasons.map((r) => r.replace(/[.\s]+$/, "")).join("; ") : null,
    by: `${s.agents.join(" and ") || "an agent"}${runs}`,
  };
  if (n > 0) {
    return {
      before: s.new_contact ? these(n) : `${these(n)} also`,
      name: s.name,
      after: labels ? `, who is ${labels}` : "",
      ...why,
    };
  }
  if (s.handle === null && s.name)
    return { before: "", name: s.name, after: ` is ${labels}`, ...why };
  return { before: `This is ${labels}`, name: null, after: "", ...why };
}

/** The suggestions a page about `handles` (and the contact `contactId`,
 *  where it is one) should put to the person: any naming one of them, or
 *  about that contact. */
export function suggestionsAbout(
  all: Suggestion[],
  handles: Iterable<string>,
  contactId: string | null,
): Suggestion[] {
  const mine = new Set(handles);
  return all.filter(
    (s) =>
      (contactId !== null && s.contact_id === contactId) ||
      [...s.handles, ...s.held, ...(s.handle ? [s.handle] : [])].some((h) => mine.has(h)),
  );
}

/** One run of one agent, and the subjects it suggested something for:
 *  what *Yes to all* agrees with. A suggestion more than one run made is
 *  in each. */
export type Run = { agent: string; run: string | null; subjects: string[] };

export function runsOf(all: Suggestion[]): Run[] {
  const out: Run[] = [];
  for (const s of all) {
    const agents = s.agents.length ? s.agents : ["an agent"];
    const runs = s.runs.length ? s.runs : [null];
    for (const agent of agents) {
      for (const run of runs) {
        let r = out.find((o) => o.agent === agent && o.run === run);
        if (!r) out.push((r = { agent, run, subjects: [] }));
        if (!r.subjects.includes(s.subject)) r.subjects.push(s.subject);
      }
    }
  }
  return out;
}
