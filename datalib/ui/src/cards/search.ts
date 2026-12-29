// What the Search card's controls decide, as pure functions over the
// query string, which is the card's only record of a search: the source
// chips read it and rewrite it, so a filter that was typed and one that
// was clicked are the same thing.
// Also which words of a snippet to mark.
import { filterToken, isFilterWord, queryWords, unquoteValue } from "@/grid/query";
import { DEFAULT_QUERY } from "./searchDefaults";

const SOURCE = /^source:/;

const carried = (w: string) => unquoteValue(w.slice(w.indexOf(":") + 1));

/// What `query` ranks: its bare words, quotes off.
export function freeText(query: string): string {
  return queryWords(query)
    .filter((w) => !isFilterWord(w))
    .map(unquoteValue)
    .filter(Boolean)
    .join(" ");
}

/// The one source `query` is narrowed to: the value of its `source:`
/// filter when it has exactly one. Null for none, or for several.
export function pickedSource(query: string): string | null {
  const picked = queryWords(query).filter((w) => SOURCE.test(w));
  return picked.length === 1 ? carried(picked[0]) : null;
}

/// The keys a search is held to a place by, which its tab name ends with.
const PLACE_KEYS: ReadonlySet<string> = new Set(["under", "source"]);

/// A search's tab name: the query, each value in it (a person, a date, a
/// place) called what `nameOf` calls it under its key where it knows. A
/// search held to one place it names is called the place, after what else
/// it asks ("Search: tactical in Bridge crew"); a search for everything with
/// one person is called that, as the menu entry that opens it is.
export function searchTitle(
  query: string,
  nameOf: (value: string, key: string) => string | null,
): string {
  const named = queryWords(query).map((w) => {
    const colon = w.indexOf(":");
    if (colon <= 0) return { w, key: null, name: null };
    const key = w.slice(0, colon);
    const name = nameOf(unquoteValue(w.slice(colon + 1)), key.replace(/^-/, ""));
    return { w: name ? `${key}:${name}` : w, key, name };
  });
  if (named.length === 0) return "Search";
  const places = named.filter((n) => n.key !== null && PLACE_KEYS.has(n.key) && n.name);
  if (places.length === 1) {
    const place = places[0]!;
    const rest = named.filter((n) => n !== place && n.w !== DEFAULT_QUERY);
    return rest.length ? `Search: ${rest.map((n) => n.w).join(" ")} in ${place.name}` : place.name!;
  }
  const [only] = named;
  if (named.length === 1 && only!.key === "with" && only!.name)
    return `Everything with ${only!.name}`;
  return `Search: ${named.map((n) => n.w).join(" ")}`;
}

/// `query` narrowed to the source `id`, or to no source for null: every
/// `source:` filter it had is replaced. An excluded source
/// (`-source:`) is left alone.
export function setSource(query: string, id: string | null): string {
  const kept = queryWords(query).filter((w) => !SOURCE.test(w));
  if (id !== null) kept.push(filterToken("source", id, false));
  return kept.join(" ");
}

/// The similarity a search by meaning needs with no `semantic:` of its own
/// (`Semantic::DEFAULT` in `datalib_unified_grid_and_search_index`).
export const DEFAULT_CUTOFF = 0.65;
const SEMANTIC = /^semantic:/;

/// The cutoff `query` searches by meaning at, or null with `semantic:off`.
/// The last `semantic:` wins, as on the server.
export function semanticOf(query: string): number | null {
  const last = queryWords(query)
    .filter((w) => SEMANTIC.test(w))
    .pop();
  if (!last) return DEFAULT_CUTOFF;
  const value = carried(last);
  if (value === "off") return null;
  const cutoff = Number(value);
  return value === "on" || !Number.isFinite(cutoff) ? DEFAULT_CUTOFF : cutoff;
}

/// `query` at this cutoff, or with meaning left out for null. The default
/// is written as nothing, so a query is only as long as it says something.
export function setSemantic(query: string, cutoff: number | null): string {
  const kept = queryWords(query).filter((w) => !SEMANTIC.test(w));
  if (cutoff === null) kept.push("semantic:off");
  else if (cutoff !== DEFAULT_CUTOFF) kept.push(`semantic:${cutoff}`);
  return kept.join(" ");
}

const PER_DOCUMENT = "is:document";

export function isOneRowPerDocument(query: string): boolean {
  return queryWords(query).includes(PER_DOCUMENT);
}

export function setOneRowPerDocument(query: string, on: boolean): string {
  const kept = queryWords(query).filter((w) => w !== PER_DOCUMENT);
  if (on) kept.push(PER_DOCUMENT);
  return kept.join(" ");
}

/// A result's title and the text under it, in a list of what `within`
/// holds: a name that only repeats `within` (a channel's threads, each
/// named for the channel) says nothing, so its author leads instead, else
/// the first line of its text, which the text under it then leaves out.
/// Text that is the name again, as a problem's is, is not drawn under it.
export function titleWithin(
  row: { name: string | null; author: string | null; snippet: string; kind: string },
  within: string | null,
): { title: string; snippet: string; repeats: boolean } {
  const name = row.name?.trim() || null;
  const repeats = name !== null && name === within?.trim();
  if (!repeats) {
    const snippet = row.snippet.trim() === name ? "" : row.snippet;
    return { title: name ?? (row.kind || "Untitled"), snippet, repeats };
  }
  const [first, ...rest] = row.snippet.trim().split("\n");
  const author = row.author?.trim();
  if (author) return { title: author, snippet: row.snippet, repeats };
  return first?.trim()
    ? { title: first.trim(), snippet: rest.join("\n").trim(), repeats }
    : { title: name, snippet: "", repeats };
}

export type Part = { text: string; hit: boolean };

/// `snippet` split so the words of `query` stand out. Matching is on
/// whole words, case-blind; a result found by meaning may mark nothing,
/// which is the truth about it.
export function markWords(snippet: string, query: string): Part[] {
  const words = [
    ...new Set(
      freeText(query)
        .toLowerCase()
        .split(/[^\p{L}\p{N}]+/u)
        .filter((w) => w.length > 1),
    ),
  ];
  if (words.length === 0) return [{ text: snippet, hit: false }];
  const escaped = words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  const re = new RegExp(`(?<![\\p{L}\\p{N}])(${escaped.join("|")})(?![\\p{L}\\p{N}])`, "giu");
  const out: Part[] = [];
  let last = 0;
  for (const m of snippet.matchAll(re)) {
    const at = m.index ?? 0;
    if (at > last) out.push({ text: snippet.slice(last, at), hit: false });
    out.push({ text: m[0], hit: true });
    last = at + m[0].length;
  }
  if (last < snippet.length) out.push({ text: snippet.slice(last), hit: false });
  return out;
}
