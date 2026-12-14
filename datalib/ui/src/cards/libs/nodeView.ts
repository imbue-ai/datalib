// `nodeView({ node, name, doc, source, q })` in card source: one node of
// the library's tree as a Search card whose query starts with the place's
// term (`placeTerm`): the place and everything under it, or for a source's
// data, all of the source's documents. The term is in the toolbar's box
// like any other, so taking it out searches all your data. `q` is the
// search it opens on, its documents when none is given. A node that is a
// document itself (a page, a chat) leads with that document.
import GridCard from "../GridCard.ce.vue";
import { vueCard } from "../vueCard";
import type { NodeViewOpts } from "../cardSources";
import { nodeCardProps, placeQuery } from "../library";
import type { CardRender } from "../types";
import { STYLES } from "./gridView";

export function nodeView(opts?: Partial<NodeViewOpts>): CardRender {
  const { node, name, doc, source, q } = nodeCardProps(opts);
  const place = { node, name: name ?? "Library", ...(source ? { source } : {}) };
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
