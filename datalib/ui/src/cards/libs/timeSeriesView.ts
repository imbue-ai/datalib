// `timeSeriesView()` in card source: every time series in the time-series
// index, or with `node` those of one source or about one node, picked from
// a list and drawn on one chart. See
// cards/TimeSeriesCard.ce.vue.
import TimeSeriesCard from "../TimeSeriesCard.ce.vue";
import ChipMenu from "../ChipMenu.ce.vue";
import EntityChip from "../EntityChip.ce.vue";
import TimeWindowPicker from "../TimeWindowPicker.ce.vue";
import chipCss from "../chip.css?inline";
import { PLOT_CSS } from "../plot/plotCss";
import { vueCard } from "../vueCard";
import type { TimeSeriesViewOpts } from "../cardSources";
import type { CardRender } from "../types";

export function timeSeriesView(opts?: TimeSeriesViewOpts): CardRender {
  return vueCard(
    TimeSeriesCard,
    { of: opts },
    {
      styleSources: [EntityChip, ChipMenu, TimeWindowPicker, chipCss, PLOT_CSS],
    },
  );
}
