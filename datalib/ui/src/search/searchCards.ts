// Which search card the toolbar's box is the search box of. Search cards say
// here that they exist and when they show; the box reads and runs the query of
// the one last used among those on screen. A layout can show two side by side,
// so "the one showing" is not enough.
import { computed, ref, shallowRef, type Ref } from "vue";

export type SearchCard = {
  id: string;
  /** The query, which the card owns. */
  query: Ref<string>;
  /** The query as last run. */
  lastRun: Ref<string>;
  /** Whether the card runs `q` itself: a place's card runs only a query
   *  that still searches its place (`library.ts::holdsPlace`). */
  holds(q: string): boolean;
  run(q: string): void;
  /** Opens `source` from the card, in its tab. */
  open(source: string): void;
};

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

/// What the toolbar's box holds, run or not. A pick in the Library keeps its
/// words, so words typed and then a place picked search that place.
export const boxDraft = ref("");

/// The node the pane in use shows, for the box to speak for while no
/// search card is on screen: a document's page, a source's sync.
export type PaneNode = {
  /// The search of everything under the node, as a pick of it searches.
  query: string;
  /// Whether `q` still searches the node.
  holds(q: string): boolean;
  /// The source of the node searched for `q`, which holds it.
  within(q: string): string;
};
export const paneNode = shallowRef<PaneNode | null>(null);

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
