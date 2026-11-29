// A row entry another card hands to the Sources card: the ones that need
// the config's text and the card's own editors (the source form, the Name
// cell's editor, the removal question). Held in this page's memory and
// never in a card's source, so a link can open the Sources card but never
// start one of these (docs/dev/cards.md § "Card source").

import { shallowRef } from "vue";

/** The Sources card's source. */
export const SOURCES_CARD = "sourcesView()";

export type SourcesAsk = {
  action: "edit" | "rename" | "remove";
  kind: string;
  id: string;
  /// When it was asked (`Date.now()`): one the card is opened for answers
  /// it at once, so an older one was never answered and is dropped rather
  /// than sprung on the next open of the card.
  at: number;
};

const ANSWERED_WITHIN_MS = 10_000;

const pending = shallowRef<SourcesAsk | null>(null);

export function askSources(ask: Omit<SourcesAsk, "at">, now = Date.now()): void {
  pending.value = { ...ask, at: now };
}

/** The ask waiting for a Sources card, once: the card that takes it
 *  answers it, and no other does. */
export function takeSourcesAsk(now = Date.now()): SourcesAsk | null {
  const ask = pending.value;
  pending.value = null;
  return ask && now - ask.at <= ANSWERED_WITHIN_MS ? ask : null;
}
