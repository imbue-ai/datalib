// `placesView()` in card source: the places map (cards/PlacesCard.ce.vue),
// a search's located rows counted in H3 cells. `q` is the search, as the
// grid's `q` is.
import PlacesCard from "../PlacesCard.ce.vue";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

export function placesView(opts?: { q?: string }): CardRender {
  return vueCard(PlacesCard, { opts: { q: opts?.q } });
}
