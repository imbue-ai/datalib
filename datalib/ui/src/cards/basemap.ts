// What the places map draws under its cells. The outlines it carries
// (`basemap/README.md`), loaded once for every card in the page. And
// whether OpenStreetMap's tiles go over them: one switch for the library,
// kept by the server (`http/src/map_tiles/`), which refuses every tile
// while it is off. Every places card and the Settings card read the one
// ref, so turning it off in one turns it off in all.
import { ref } from "vue";
import { fetchMapTiles, putMapTiles, type MapTiles } from "@/api";
import outlinesUrl from "./basemap/natural_earth.json?url";
import { outlinesGeoJson, type Outlines, type OutlinesGeoJson } from "./placesMap";

let outlines: Promise<OutlinesGeoJson> | null = null;

export function loadOutlinesGeoJson(): Promise<OutlinesGeoJson> {
  outlines ??= fetch(outlinesUrl)
    .then(async (r) => {
      if (!r.ok) throw new Error(`GET ${outlinesUrl} → ${r.status}`);
      return outlinesGeoJson((await r.json()) as Outlines);
    })
    .catch((e: unknown) => {
      outlines = null;
      throw e;
    });
  return outlines;
}

/// `null` until the server has said.
export const basemapOn = ref<boolean | null>(null);
let asked: Promise<void> | null = null;

export function loadBasemap(): Promise<void> {
  asked ??= fetchMapTiles().then(
    (b) => {
      basemapOn.value = b.on;
    },
    (e: unknown) => {
      asked = null;
      throw e;
    },
  );
  return asked;
}

export async function setBasemap(on: boolean): Promise<void> {
  noteMapTiles(await putMapTiles({ on }));
}

/// What the server said last, for every card that draws the switch.
export function noteMapTiles(t: MapTiles): void {
  basemapOn.value = t.on;
}
