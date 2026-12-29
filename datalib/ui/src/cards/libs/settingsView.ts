// `settingsView()` in card source: the library's own settings,
// *Manage › Settings*. See cards/SettingsCard.ce.vue.
import SettingsCard from "../SettingsCard.ce.vue";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

export function settingsView(): CardRender {
  return vueCard(SettingsCard, {});
}
