// The card a search's row opens, whichever view of the search draws it.
import type { SearchRow } from "@/api";
import { cardOfName } from "@/router/cardOfName";
import { writeNode } from "@/uri";
import type { Subject } from "./annotateMany";
import { documentSource } from "./cardSources";
import { hasTrack, openingView } from "./nodeViews";

type Opens = Partial<
  Pick<
    SearchRow,
    | "uuid"
    | "document_uuid"
    | "is_document"
    | "above_uuid"
    | "severity"
    | "kind"
    | "snippet"
    | "quoted_inside"
  >
>;

/** The document a row is in, at the row, or at what the row quotes from
 *  further into it; null for a row in none. */
export function documentOfRow(row: Opens): string | null {
  if (!row.document_uuid) return null;
  const quote = row.quoted_inside ? row.snippet : null;
  return documentSource(row.document_uuid, row.is_document ? null : (row.uuid ?? null), quote);
}

/** The node a row in no document opens as: itself, or, for a problem,
 *  what the problem is about. */
export function nodeOfRow(row: Opens): string | null {
  if (row.document_uuid) return null;
  return (row.severity ? row.above_uuid : row.uuid) || null;
}

/** The card of a row in a document: the document at the row, or the track
 *  view for a recording and what is in one; null for a row in none. */
export function cardOfRow(row: Opens): string | null {
  const { uuid, kind, document_uuid: doc } = row;
  if (!doc || !uuid || !hasTrack(kind)) return documentOfRow(row);
  return openingView({ node: writeNode(uuid), name: null, kind, doc }).source;
}

/** Open what a row is: its document at the row, else its node's card. */
export async function openRow(row: Opens, open: (source: string) => void): Promise<void> {
  const doc = cardOfRow(row);
  if (doc) return open(doc);
  const id = nodeOfRow(row);
  const card = id ? await cardOfName({ kind: "node", id }) : null;
  if (card) open(card);
}

/** A row as something to file, rate or drag: its node, and what to call it. */
export function subjectOf(row: Pick<SearchRow, "uuid" | "name" | "snippet" | "kind">): Subject {
  const said = row.name || (row.snippet ?? "").trim().slice(0, 80) || row.kind;
  return { target: writeNode(row.uuid), name: said || null };
}
