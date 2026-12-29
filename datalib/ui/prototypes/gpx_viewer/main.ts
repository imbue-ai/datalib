import "@/theme.css";
import TrackIcon from "@/cards/TrackIcon.ce.vue";
import TrackMap from "@/cards/TrackMap.ce.vue";
import TrackTimes from "@/cards/TrackTimes.ce.vue";
import type { CardCtx } from "@/cards/types";
import { vueCard } from "@/cards/vueCard";
import App from "./App.ce.vue";

const root = document.getElementById("app")!.attachShadow({ mode: "open" });
// It is a page and not a card, so it asks the card's surroundings for nothing.
vueCard(App, {}, { styleSources: [TrackMap, TrackTimes, TrackIcon] })(root, {} as CardCtx);
