<script setup lang="ts">
// The track view on its own, with no library: drop a GPX file on it, or look
// at the sample week. Everything it draws is the app's `TrackMap.ce.vue`.
import { ref, shallowRef } from "vue";
import type { Focus, TrackDoc } from "@/cards/trackDoc";
import TrackMap from "@/cards/TrackMap.ce.vue";
import { parseGpx } from "./parseGpx";
import { sampleWeek } from "./sampleWeek";

const doc = shallowRef<TrackDoc>(sampleWeek());
/// Wednesday's track, with its run before work selected.
const run: Focus = { is: "track", n: 2, time: { start: 54.2 * 3600, end: 57.2 * 3600 } };
const focus = shallowRef<Focus | null>(run);
const streets = ref(false);
const over = ref(false);
const error = ref("");

async function open(file: File | undefined) {
  over.value = false;
  if (!file) return;
  error.value = "";
  try {
    const read = parseGpx(await file.text(), file.name);
    if (!read.count && !read.waypoints.length) throw new Error("it has no points");
    [doc.value, focus.value] = [read, null];
  } catch (e) {
    error.value = `Could not open ${file.name}: ${(e as Error).message}`;
  }
}
function sample() {
  error.value = "";
  [doc.value, focus.value] = [sampleWeek(), run];
}
</script>

<template>
  <div
    class="page"
    @dragover.prevent="over = true"
    @dragleave.self="over = false"
    @drop.prevent="open($event.dataTransfer?.files[0])"
  >
    <TrackMap
      :doc="doc"
      :focus="focus"
      :streets="streets"
      tile-url="https://tile.openstreetmap.org/{z}/{x}/{y}.png"
      :link-to="(uuid) => `datalib:node/${uuid}`"
      @streets="streets = $event"
      @trouble="error = $event"
    >
      <template #under-list>
        <div class="files">
          <label
            >Open GPX…<input
              type="file"
              accept=".gpx"
              @change="open(($event.target as HTMLInputElement).files?.[0])"
          /></label>
          <button @click="sample">Sample</button>
        </div>
      </template>
    </TrackMap>
    <div v-if="over" class="over">Drop to open</div>
    <button v-if="error" class="error" title="Dismiss" @click="error = ''">{{ error }}</button>
  </div>
</template>

<style>
.page {
  position: absolute;
  inset: 0;
}
.files {
  display: flex;
  gap: 6px;
  padding: 8px 10px 10px;
}
.files > * {
  padding: 6px 12px;
  border: 0;
  border-radius: 8px;
  font: 500 12px var(--datalib-font);
  color: var(--datalib-fg);
  background: color-mix(in srgb, var(--datalib-fg) 7%, transparent);
  cursor: pointer;
}
.files label {
  flex: 1;
  text-align: center;
}
.files input {
  position: absolute;
  width: 0;
  opacity: 0;
}
.over {
  position: absolute;
  z-index: 9;
  inset: 12px;
  display: grid;
  place-items: center;
  border: 2px dashed var(--datalib-accent);
  border-radius: 18px;
  font: 600 20px var(--datalib-font);
  background: color-mix(in srgb, var(--datalib-bg) 70%, transparent);
  pointer-events: none;
}
.error {
  position: absolute;
  z-index: 9;
  top: 12px;
  left: 50%;
  transform: translateX(-50%);
  max-width: 60%;
  padding: 8px 14px;
  border: 1px solid var(--datalib-border);
  border-radius: 12px;
  font: 13px var(--datalib-font);
  color: var(--datalib-error-fg);
  background: var(--datalib-bg);
}
</style>
