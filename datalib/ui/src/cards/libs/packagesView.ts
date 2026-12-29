// `packagesView()` in card source: the packages the library's config
// lists. See cards/PackagesCard.ce.vue.
import PackagesCard from "../PackagesCard.ce.vue";
import PackageReview from "@/components/PackageReview.ce.vue";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

export function packagesView(): CardRender {
  return vueCard(PackagesCard, {}, { styleSources: [PackageReview] });
}
