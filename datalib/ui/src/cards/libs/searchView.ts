// `searchView()`, the Search card: one query over the unified grid and
// search index, shown as a list unless `view` asks for the table. A search given a `name`
// keeps it; one without names itself after the live query; no `q` opens on
// `DEFAULT_QUERY`. A search of a place of the Library says so in its
// query (`under:`), as the node card a pick in the tree opens does.
import GridCard from "../GridCard.ce.vue";
import SearchList from "../SearchList.ce.vue";
import { DEFAULT_QUERY } from "../searchDefaults";
import tableGridCss from "../tableGrid.css?inline";
import chipCss from "../chip.css?inline";
import ChipMenu from "../ChipMenu.ce.vue";
import NameDialog from "../NameDialog.ce.vue";
// The grid's theme has to be in the same root as the grid; head
// styles stop at the shadow boundary.
import slickCss from "@slickgrid-universal/common/dist/styles/css/slickgrid-theme-default.css?inline";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

export type SearchOpts = {
  q?: string;
  columns?: string[];
  name?: string;
  view?: "list" | "table";
};

export const STYLES = {
  styleSources: [SearchList, slickCss, tableGridCss, chipCss, ChipMenu, NameDialog],
};

/// The view card source asked for, or why it will not do.
export function searchViewArg(view: unknown): "list" | "table" {
  if (view === undefined || view === null) return "list";
  if (view === "list" || view === "table") return view;
  throw new Error(`a search is shown as "list" or "table", not as ${JSON.stringify(view)}`);
}

export function searchView(opts?: SearchOpts): CardRender {
  return vueCard(
    GridCard,
    {
      q: opts?.q || DEFAULT_QUERY,
      columns: opts?.columns,
      name: opts?.name,
      view: searchViewArg(opts?.view),
    },
    STYLES,
  );
}
