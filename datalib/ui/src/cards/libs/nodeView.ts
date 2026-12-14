// `nodeView({ node, name, doc, source })` in card source: one node of the
// library's tree as the Search card held to it (`scopeOf`): what is
// directly in it, newest first. The toolbar's box searches from it, under
// it (`underOf`). A node that is a document itself (a page, a chat) leads
// with that document; a source's data (`source`) holds all of the
// source's documents (`placeTerm`).
import GridCard from "../GridCard.ce.vue";
import { DEFAULT_QUERY } from "../searchDefaults";
import { vueCard } from "../vueCard";
import type { NodeViewOpts } from "../cardSources";
import { nodeCardProps } from "../library";
import type { CardRender } from "../types";
import { STYLES } from "./gridView";

export function nodeView(opts?: Partial<NodeViewOpts>): CardRender {
  const { node, name, doc, source } = nodeCardProps(opts);
  return vueCard(
    GridCard,
    {
      q: DEFAULT_QUERY,
      place: { node, name: name ?? "Library", listing: true, ...(source ? { source } : {}) },
      name: name ?? "Library",
      lead: doc ?? undefined,
      view: "list",
    },
    STYLES,
  );
}
