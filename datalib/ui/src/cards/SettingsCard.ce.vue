<script setup lang="ts">
// `settingsView()`: the library's own settings, *Manage › Settings* in
// the Library tree. One section so far, the places map's OpenStreetMap
// tiles (`http/src/map_tiles/`): the switch every places card shares,
// how much of the tiles is kept, and emptying what is kept. The last two
// are every library's, but for a private one's.
// Opening the card only reads; each change is a person's click.
import { computed, onMounted, ref } from "vue";
import { emptyMapTiles, fetchMapTiles, putMapTiles, type MapTiles } from "@/api";
import { formatBytes } from "@/config/bytes";
import { noteMapTiles } from "./basemap";
import { NO_LIMIT, limitChoices, limitOf, limitValue } from "./settings";
import type { CardCtx } from "./types";

const props = defineProps<{ ctx: CardCtx }>();

const tiles = ref<MapTiles | null>(null);
const busy = ref(false);
const error = ref<string | null>(null);

props.ctx.setTitle("Settings");
props.ctx.setHelp(`
<p>Settings that belong to this library rather than to a source.</p>
<p><b>Map tiles.</b> The places map can draw OpenStreetMap under your
data. With it on, the app fetches the tiles for the area you look at from
tile.openstreetmap.org, which sees that area and this machine's address,
and keeps each tile for as long as OpenStreetMap says it is current. A
map you looked at recently draws from what is kept, without asking
again.</p>
<p>Once OpenStreetMap says a tile is out of date, the app asks for it
again. With no network, it draws the tile it kept, however old, so a map
you looked at before still works on a plane. OpenStreetMap does not allow
fetching tiles ahead of time for offline use, so the app keeps only tiles
a map has shown.</p>
<p>Every library on this computer uses the same kept tiles, so the limit
and <b>Empty</b> here are for all of them. A protected or encrypted
library keeps its own, inside it. There is no limit until you pick one;
past it, those used longest ago are deleted.</p>
`);

async function run(action: () => Promise<MapTiles>) {
  busy.value = true;
  try {
    const answer = await action();
    tiles.value = answer;
    noteMapTiles(answer);
    error.value = null;
  } catch (e) {
    error.value = (e as Error).message;
  } finally {
    busy.value = false;
  }
}

onMounted(() => run(fetchMapTiles));

const choices = computed(() => (tiles.value ? limitChoices(tiles.value.limit_bytes) : []));

function setOn(on: boolean) {
  void run(() => putMapTiles({ on }));
}

function setLimit(value: string) {
  void run(() => putMapTiles({ limit_bytes: limitOf(value) }));
}

function empty() {
  void run(emptyMapTiles);
}
</script>

<template>
  <div class="settings">
    <section class="settings-section">
      <h2>Map tiles</h2>
      <p v-if="!tiles && !error" class="settings-muted">loading…</p>
      <template v-if="tiles">
        <label class="settings-row">
          <input
            type="checkbox"
            :checked="tiles.on"
            :disabled="busy"
            @change="setOn(($event.target as HTMLInputElement).checked)"
          />
          <span>Draw OpenStreetMap under the places map</span>
        </label>
        <p class="settings-note">
          The app fetches the tiles for the area you look at from tile.openstreetmap.org, which sees
          that area and this machine's address. Off, it fetches nothing.
        </p>
        <label class="settings-row">
          <span>Most to keep</span>
          <select
            :value="limitValue(tiles.limit_bytes)"
            :disabled="busy"
            @change="setLimit(($event.target as HTMLSelectElement).value)"
          >
            <option :value="NO_LIMIT">no limit</option>
            <option v-for="c in choices" :key="c" :value="String(c)">
              {{ formatBytes(c) }}
            </option>
          </select>
        </label>
        <div class="settings-row">
          <span v-if="tiles.held">
            Kept now: {{ tiles.held.tiles.toLocaleString() }}
            {{ tiles.held.tiles === 1 ? "tile" : "tiles" }},
            {{ formatBytes(tiles.held.bytes) }}
          </span>
          <button
            type="button"
            :disabled="busy || !tiles.held || tiles.held.tiles === 0"
            :title="
              tiles.shared
                ? 'Delete every kept tile, for every library that shares them; a map fetches what it shows again'
                : 'Delete every kept tile; a map fetches what it shows again'
            "
            @click="empty"
          >
            Empty
          </button>
        </div>
        <p class="settings-note">
          With no network, a map draws from the tiles kept. OpenStreetMap does not allow fetching
          tiles ahead of time, so only tiles a map has shown are kept.
        </p>
        <p v-if="tiles.shared" class="settings-note">
          Every library on this computer uses the same tiles, so the limit and Empty are for all of
          them.
        </p>
        <p v-else-if="tiles.held" class="settings-note">
          This library keeps its own tiles, inside it.
        </p>
        <p v-if="tiles.error" class="settings-error">{{ tiles.error }}</p>
      </template>
      <p v-if="error" class="settings-error">{{ error }}</p>
    </section>
  </div>
</template>

<style>
.settings {
  position: absolute;
  inset: 0;
  overflow: auto;
  padding: var(--datalib-pad);
  box-sizing: border-box;
  font: var(--datalib-font-size) / 1.4 var(--datalib-font, system-ui, sans-serif);
  color: var(--datalib-fg, inherit);
  background: var(--datalib-bg, transparent);
}
.settings-section {
  display: flex;
  flex-direction: column;
  gap: var(--datalib-gap);
  max-width: 40em;
}
.settings-section h2 {
  margin: 0;
  font-size: inherit;
  font-weight: 600;
}
.settings-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.settings-note,
.settings-muted {
  margin: 0;
  color: var(--datalib-muted);
}
.settings-error {
  margin: 0;
  color: var(--datalib-error-fg);
  white-space: pre-wrap;
}
</style>
