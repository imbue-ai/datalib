// Which search card the toolbar's box is the search box of. Search cards say
// here that they exist and when they show; the box reads and runs the query of
// the one last used among those on screen. A layout can show two side by side,
// so "the one showing" is not enough.
import { computed, shallowRef, type Ref } from "vue";
import type { Within } from "@/cards/cardSources";
import type { Place } from "@/cards/library";

export type SearchCard = {
  id: string;
  /** The query, which the card owns. */
  query: Ref<string>;
  /** The query as last run. */
  lastRun: Ref<string>;
  /** The place of the Library the card is held to, which the box shows. */
  place: Place | null;
  run(q: string): void;
  /** Opens `source` from the card, in its tab. */
  open(source: string): void;
};

/// What Enter in the box does: run the query in the card, when the card is
/// already the search asked for (held to the same place, or to none, in this
/// tab); otherwise open a search held to `within`. A place's list is never
/// that search: it holds only what is directly in the place, and a search
/// from it covers everything under it.
export function whatEnterDoes(
  card: Pick<SearchCard, "place"> | null,
  keepPlace: boolean,
  newTab: boolean,
): "run" | { within: Within | null } {
  const place = card?.place ?? null;
  const within =
    place && keepPlace
      ? { node: place.node, name: place.name, ...(place.source ? { source: place.source } : {}) }
      : null;
  const same = (within?.node ?? null) === (place?.node ?? null);
  return card && !newTab && same && !place?.listing ? "run" : { within };
}

export type CardEntry = { card: SearchCard; shown: boolean; usedAt: number };

/// The card the box speaks for: the last used of those on screen, or none.
export function activeOf(entries: readonly CardEntry[]): SearchCard | null {
  let active: CardEntry | null = null;
  for (const e of entries) {
    if (e.shown && (!active || e.usedAt > active.usedAt)) active = e;
  }
  return active?.card ?? null;
}

export type BoxMove = {
  /** What the box holds. */
  draft: string;
  /** What the cards last gave the box. A draft that differs was typed. */
  shown: string;
  /** The query of the card now on screen, or "" with none. */
  query: string;
  /** Whether a card was on screen before this move. */
  hadCard: boolean;
  /** Whether the keyboard is in the box. */
  inBox: boolean;
};

/// What the box holds once its card, or that card's query, has moved. The box
/// follows the card, except over typed text that is still being worked on, or
/// that a card arriving would replace: a card can land long after the box is up.
export function draftAfterMove(move: BoxMove): string {
  const typed = move.draft !== move.shown;
  return typed && (move.inBox || !move.hadCard) ? move.draft : move.query;
}

const entries = shallowRef<CardEntry[]>([]);
let clock = 0;

export const activeSearch = computed(() => activeOf(entries.value));

function update(id: string, change: (e: CardEntry) => CardEntry) {
  entries.value = entries.value.map((e) => (e.card.id === id ? change(e) : e));
}

export function registerSearchCard(card: SearchCard) {
  entries.value = [...entries.value, { card, shown: false, usedAt: ++clock }];
  return {
    /// Coming on screen counts as being used: it is what was asked for.
    setShown: (shown: boolean) =>
      update(card.id, (e) => ({ ...e, shown, usedAt: shown ? ++clock : e.usedAt })),
    used: () => update(card.id, (e) => ({ ...e, usedAt: ++clock })),
    remove: () => {
      entries.value = entries.value.filter((e) => e.card.id !== card.id);
    },
  };
}
