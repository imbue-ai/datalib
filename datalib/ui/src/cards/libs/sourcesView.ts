// `sourcesView()` in card source: the Manage screen as a card — the
// tree of what config.toml declares, with its actions and panels; `add`
// opens it on the Add source form, `packages` on the Packages dialog. See
// cards/SourcesCard.ce.vue; its logic is cards/sourcesCardModel.ts.
import SourcesCard from "../SourcesCard.ce.vue";
import sourcesCardCss from "../sourcesCard.css?inline";
import tableGridCss from "../tableGrid.css?inline";
import chipCss from "../chip.css?inline";
import ChipMenu from "../ChipMenu.ce.vue";
import slickCss from "@slickgrid-universal/common/dist/styles/css/slickgrid-theme-default.css?inline";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

export function sourcesView(opts?: { add?: boolean; packages?: boolean }): CardRender {
  return vueCard(
    SourcesCard,
    { add: opts?.add === true, packages: opts?.packages === true },
    { styleSources: [slickCss, tableGridCss, chipCss, sourcesCardCss, ChipMenu] },
  );
}
