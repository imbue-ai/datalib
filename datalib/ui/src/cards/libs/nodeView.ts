// `nodeView({ node, name, doc, q })` in card source: one node of the
// library's tree as a Search card whose query starts with the place's
// term (`placeTerm`): the place and everything under it, a source's data
// all of the source. The term is in the toolbar's box
// like any other, so taking it out searches all your data. `q` is the
// search it opens on, its documents when none is given. A node that is a
// document itself (a page, a chat) leads with that document.
import GridCard from "../GridCard.ce.vue";
import { vueCard } from "../vueCard";
import type { NodeViewOpts } from "../cardSources";
import { nodeCardProps, placeQuery } from "../library";
import type { CardRender } from "../types";
import { STYLES } from "./searchView";

export function nodeView(opts?: Partial<NodeViewOpts>): CardRender {
  const { node, name, doc, q } = nodeCardProps(opts);
  const place = { node, name: name ?? "Library" };
  return vueCard(
    GridCard,
    {
      q: q ?? placeQuery(place, null),
      place,
      lead: doc ?? undefined,
      view: "list",
    },
    STYLES,
  );
}
