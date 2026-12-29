// `placesView()` in card source: the places map (cards/PlacesCard.ce.vue),
// a search's located rows counted in H3 cells. `q` is the search, as the
// grid's `q` is; `at` a place to centre on and pin, `name` what it is
// called (a place chip's "Show on the map"); `node` is the place of the
// Library the search is of.
import PlacesCard from "../PlacesCard.ce.vue";
import PlacesPopup from "../PlacesPopup.ce.vue";
import { vueCard } from "../vueCard";
import type { PlacesViewOpts } from "../cardSources";
import type { CardRender } from "../types";
import { readPin } from "../placesMap";

export function placesView(opts?: PlacesViewOpts): CardRender {
  return vueCard(
    PlacesCard,
    {
      opts: { q: opts?.q, pin: readPin(opts?.at, opts?.name) },
      place: opts?.node ? { node: opts.node, name: opts.name ?? "" } : undefined,
    },
    { styleSources: [PlacesPopup] },
  );
}
