// `libraryTreeView()` in card source: the library as a tree, the node
// opened in it shown beside; `libraryTreeView({ root, name })` the tree
// under one node, as a pinned node opens. See cards/LibraryCard.ce.vue.
import LibraryCard from "../LibraryCard.ce.vue";
import ChipMenu from "../ChipMenu.ce.vue";
import chipCss from "../chip.css?inline";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";
import type { LibraryOpts } from "../cardSources";
import { libraryCardProps } from "../library";

export function libraryTreeView(opts?: Partial<LibraryOpts>): CardRender {
  return vueCard(LibraryCard, libraryCardProps(opts), { styleSources: [ChipMenu, chipCss] });
}
