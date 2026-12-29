// `libraryTreeView()` in card source: the library as a tree, down the
// sidebar. See cards/LibraryCard.ce.vue.
import LibraryCard from "../LibraryCard.ce.vue";
import NameDialog from "../NameDialog.ce.vue";
import ChipMenu from "../ChipMenu.ce.vue";
import chipCss from "../chip.css?inline";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

export function libraryTreeView(): CardRender {
  return vueCard(LibraryCard, {}, { styleSources: [ChipMenu, NameDialog, chipCss] });
}
