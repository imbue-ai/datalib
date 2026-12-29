// `trackView("md-uuid", "part-uuid")` in card source: a recording on the
// map (cards/TrackCard.ce.vue), open on the track, segment or waypoint
// named, as `documentView` is on a section.
import TrackCard from "../TrackCard.ce.vue";
import TrackIcon from "../TrackIcon.ce.vue";
import TrackMap from "../TrackMap.ce.vue";
import TrackTimes from "../TrackTimes.ce.vue";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";
import { isUuid } from "@/uri";

const STYLES = { styleSources: [TrackMap, TrackTimes, TrackIcon] };

export function trackView(document: string, part?: string | null): CardRender {
  // Both go into the request, and card source can come from a link.
  if (!isUuid(document) || !(part === undefined || part === null || isUuid(part))) {
    throw new Error(
      'trackView takes a recording\'s uuid and that of something in it, as in trackView("<uuid>", "<uuid>")',
    );
  }
  return vueCard(TrackCard, { document, part: part ?? null }, STYLES);
}
