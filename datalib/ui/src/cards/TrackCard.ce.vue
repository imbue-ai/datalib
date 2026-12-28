<script setup lang="ts">
// The track view as a card: a recording's points and waypoints, read from
// its files by the index applet (`/tracks/{document}`), on the map
// `TrackMap.ce.vue` draws, open on the track, segment or waypoint `part` is.
import { computed, onBeforeUnmount, onMounted, ref, shallowRef } from "vue";
import { subscribeLive } from "@/live";
import { outsideLink } from "@/outsideLink";
import { writeNode } from "@/uri";
import { basemapOn, loadBasemap, setBasemap } from "./basemap";
import { useApi } from "./cardApi";
import { buildDoc, focusOn, type Focus, type TrackDoc } from "./trackDoc";
import { forgetTracks, readTracks } from "./trackReads";
import TrackIcon from "./TrackIcon.ce.vue";
import TrackMap from "./TrackMap.ce.vue";
import type { CardCtx } from "./types";

const props = defineProps<{ ctx: CardCtx; document: string; part: string | null }>();
const api = useApi();

const doc = shallowRef<TrackDoc | null>(null);
const focus = shallowRef<Focus | null>(null);
const failed = ref("");
const notes = ref<string[]>([]);
const note = (why: string) => {
  if (!notes.value.includes(why)) notes.value = [...notes.value, why];
};
const tileUrl = `${window.location.origin}/api/map_tiles/{z}/{x}/{y}`;
const nothing = computed(() => doc.value && !doc.value.count && !doc.value.waypoints.length);

props.ctx.setTitle("Track");
props.ctx.setHelp(`
<p>Where a recording went. Its <b>tracks</b> and <b>waypoints</b> are listed
beside the map: click a track to select the time it took, or a waypoint to
see what it says. Click a line on the map to see when you were there and how
fast you went.</p>
<p>The bar at the bottom is the <b>time selected</b>, which is lit on the map.
Drag either end to change it, drag the bar to move both, or drag over the
speeds above it to choose afresh. Scroll over it to zoom the timeline.</p>
<p>The link beside a track or a waypoint copies its address, which opens this
view on it from anywhere.</p>
<p><b>Streets</b> draws OpenStreetMap underneath: the app fetches the tiles for
what you look at from tile.openstreetmap.org, which sees that area, and keeps
them. The switch holds for every map in this library. <b>Offline</b> draws the
outlines that come with the app.</p>
`);

async function load() {
  try {
    const read = await readTracks(props.document, api.fetchTracks);
    const built = buildDoc(read.title, read.lines, read.waypoints);
    read.unread.forEach(note);
    focus.value = props.part === null ? null : focusOn(built, props.part);
    if (props.part !== null && !focus.value && !read.unread.length)
      note("What this was opened on is no longer in the recording, so all of it is shown.");
    doc.value = built;
    props.ctx.setTitle(read.title);
  } catch (e) {
    failed.value = (e as Error).message;
  }
}

/// As the page's own links to its parts are written.
const linkTo = (uuid: string) => outsideLink(writeNode(uuid, doc.value?.title));

async function setStreets(on: boolean) {
  try {
    await setBasemap(on);
  } catch (e) {
    note(`Could not switch the map: ${(e as Error).message}`);
  }
}

let unsubscribe: (() => void) | null = null;
onMounted(() => {
  void load();
  loadBasemap().catch((e: unknown) => note(`The map's switch: ${(e as Error).message}`));
  // What is on screen stays as it is, under whoever is looking at it; the
  // next card opened on the recording reads it again.
  unsubscribe = subscribeLive({
    root: (e) => {
      if (e.kind === "index_changed") forgetTracks();
    },
    resync: forgetTracks,
  });
});
onBeforeUnmount(() => unsubscribe?.());
</script>

<template>
  <div class="track-card">
    <p v-if="failed" class="track-said" role="alert">{{ failed }}</p>
    <p v-else-if="!doc" class="track-said">Loading…</p>
    <p v-else-if="nothing" class="track-said">
      {{ notes.length ? notes.join(" ") : "This recording has no points in it." }}
    </p>
    <template v-else>
      <TrackMap
        :doc="doc"
        :focus="focus"
        :streets="basemapOn"
        :tile-url="tileUrl"
        :link-to="linkTo"
        @streets="setStreets"
        @trouble="note"
      />
      <div v-if="notes.length" class="track-note" role="alert">
        <span>{{ notes[0] }}</span>
        <button aria-label="Dismiss" @click="notes = notes.slice(1)">
          <TrackIcon name="close" />
        </button>
      </div>
    </template>
  </div>
</template>

<style>
.track-card {
  position: absolute;
  inset: 0;
  font: 13px/1.35 var(--datalib-font);
  color: var(--datalib-fg);
  background: var(--datalib-bg);
}
.track-said {
  margin: 0;
  padding: 24px;
  color: var(--datalib-muted);
}
.track-note {
  position: absolute;
  z-index: 4;
  top: 12px;
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  align-items: center;
  gap: 8px;
  max-width: 45%;
  padding: 7px 8px 7px 14px;
  border: 1px solid var(--datalib-border);
  border-radius: 12px;
  color: var(--datalib-error-fg);
  background: var(--datalib-bg);
}
.track-note button {
  display: grid;
  padding: 4px;
  border: 0;
  color: inherit;
  background: none;
  cursor: pointer;
}
</style>
