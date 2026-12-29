<script setup lang="ts">
// The places map as a card: a search's located rows counted in H3 cells, and
// under them the recorded tracks that went through each, drawn by MapLibre GL
// from vector tiles the index applet answers at `/cells/{z}/{x}/{y}` and
// `/track_cells/{z}/{x}/{y}` (`datalib/backend/h3_tiles/README.md`). MapLibre
// pans, zooms, fetches and keeps the tiles. Clicking a cell shows the
// cards of what is in it (`PlacesPopup.ce.vue`); double-clicking it opens
// the search narrowed to it.
// What the card decides is in `placesMap.ts`; this file draws and listens.
import type { LngLat, Map as MapLibre, MapLayerMouseEvent, MapMouseEvent } from "maplibre-gl";
import workerUrl from "maplibre-gl/dist/maplibre-gl-worker.mjs?url";
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue";
import { subscribeLive } from "@/live";
import { track } from "@/telemetry";
import { basemapOn, loadBasemap, loadOutlinesGeoJson, setBasemap } from "./basemap";
import { useApi } from "./cardApi";
import { searchSource } from "./cardSources";
import { holdsPlace, type Place } from "./library";
import { noteClick } from "./openHow";
import PlacesPopup from "./PlacesPopup.ce.vue";
import {
  bboxTerm,
  boundsOf,
  cellsTileUrl,
  countOf,
  countStrength,
  decodeState,
  encodeState,
  heldThere,
  inRoom,
  isDarkColor,
  outlineCorners,
  PIN_ZOOM,
  pinGeoJson,
  cellTerm,
  popupBox,
  shortCount,
  withTerm,
  type Counted,
  type Pin,
  type PopupBox,
  type View,
} from "./placesMap";
import type { CardCtx } from "./types";

const props = defineProps<{
  ctx: CardCtx;
  opts: { q?: string; pin?: Pin | null };
  place?: Place;
}>();
const pin = props.opts.pin ?? null;
const api = useApi();

const saved = decodeState(props.ctx.initialState);
const query = ref(props.ctx.initialState ? saved.q : (props.opts.q ?? ""));
const applied = ref(query.value);
const detail = ref(saved.detail);
const tracksOn = ref(saved.tracks);

type Hovered = { cell: string; nodes: number; tracks: number };
const hovered = shallowRef<Hovered | null>(null);
const tip = ref<{ x: number; y: number } | null>(null);
const samples = new Map<string, string[] | null>();
const sample = ref<string[] | null>(null);
const inView = ref<{ rows: number; cells: number; trackCells: number } | null>(null);
const loading = ref(false);
const loadError = ref<string | null>(null);
const basemapError = ref<string | null>(null);

const wrap = ref<HTMLElement | null>(null);
const host = ref<HTMLElement | null>(null);
let map: MapLibre | null = null;
let unmounted = false;
let styleReady = false;
// The view follows the data until a person pans or zooms; then it is
// theirs, until they press Fit. A map opened on a place starts there.
let autoFit = saved.view === null && pin === null;
let fitsLeft = 4;
const dark = window.matchMedia("(prefers-color-scheme: dark)");

// --- the title, the help, the state -----------------------------------
function retitle() {
  if (props.place && holdsPlace(applied.value, props.place)) {
    return props.ctx.setTitle(props.place.name || "Places");
  }
  const named = pin ? pin.name || `${pin.lat}, ${pin.lng}` : "";
  props.ctx.setTitle(
    applied.value ? `Places: ${applied.value}` : named ? `Places: ${named}` : "Places",
  );
}
retitle();
props.ctx.setHelp(`
<p>Where a search's rows are, on a map: every row with a location (a
geotagged photo, for one) counted in the <a href="https://h3geo.org">H3</a>
hexagon it falls in. The hexagons are as small as keeps a few hundred of
them on screen, and get smaller as you zoom in; <b>Finer</b> and
<b>Coarser</b> move that by a step.</p>
<p>The hexagons under those, in another colour and with no number, are where
your <b>recorded tracks</b> went: the darker, the more recordings went through.
Give the search a time (<code>after:</code>, <code>before:</code>) to see where
you were then. A track is indexed by hexagon, a few hundred meters wide unless
its source says otherwise, so zooming in further only draws those larger.
<b>Tracks</b> turns them off.</p>
<p>The search bar takes the search's grammar. Free text places its best
matches, not every mention.</p>
<p>The land, lakes and borders come with the app, from Natural Earth, and
need no network.</p>
<p><b>OpenStreetMap</b> starts off. With it on, the map underneath is OpenStreetMap's:
the app fetches the tiles for what you look at from tile.openstreetmap.org,
which sees that area, and keeps each for as long as OpenStreetMap says it
is current. With no network, an area you looked at before draws from the
tiles kept. Turn it off and the app fetches nothing; the switch holds for
every map in this library. <b>Manage › Settings</b> sets how much the app
keeps, and empties it.</p>
<p>Drag to pan, scroll or pinch to zoom, <b>Fit</b> to see everything.
Hover a hexagon to see what is in it, and click it to see the cards of
the things there, over the map: swipe sideways through them, or use the
arrows. <b>Esc</b> closes them. Double-click a hexagon to open the search
narrowed to it (<code>h3:&lt;cell&gt;</code>), with a modifier key in a
new tab. <b>Search this area</b> opens the search narrowed to what the map
shows (<code>bbox:west,south,east,north</code>).</p>
<p>Opened from a place in a document (its <b>Show on the map</b>), the map
starts there and marks it with a red dot.</p>
`);

function currentView(): View | null {
  if (!map) return null;
  const c = map.getCenter();
  return { lng: c.lng, lat: c.lat, zoom: map.getZoom() };
}

function saveState() {
  props.ctx.host.setState(
    encodeState({
      q: applied.value,
      view: autoFit ? null : currentView(),
      detail: detail.value,
      tracks: tracksOn.value,
    }),
  );
}

let saveTimer: ReturnType<typeof setTimeout> | null = null;
function saveSoon() {
  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(saveState, 400);
}

// --- the search ------------------------------------------------------------
let debounce: ReturnType<typeof setTimeout> | null = null;
watch(query, (q) => {
  if (debounce) clearTimeout(debounce);
  debounce = setTimeout(() => apply(q), 350);
});

function tileUrl(counted: Counted): string {
  return cellsTileUrl(window.location.origin, counted, applied.value, detail.value);
}

/// Ask for every cell tile again: a new search or detail, or a new index.
function reloadCells() {
  loadError.value = null;
  hovered.value = null;
  tip.value = null;
  popup.value = null;
  for (const counted of COUNTED) {
    const source = map?.getSource(counted);
    if (source && "setTiles" in source)
      (source as { setTiles(t: string[]): void }).setTiles([tileUrl(counted)]);
  }
}

function apply(q: string) {
  if (debounce) clearTimeout(debounce);
  if (q === applied.value) return;
  applied.value = q;
  samples.clear();
  retitle();
  saveState();
  reloadCells();
  if (autoFit) refit();
}

function setDetail(d: number) {
  detail.value = Math.max(-3, Math.min(3, d));
  saveState();
  reloadCells();
}

/// MapLibre fetches a source's tiles only while a layer that draws it shows.
function toggleTracks() {
  tracksOn.value = !tracksOn.value;
  saveState();
  onLeave();
  showTracks();
}

function showTracks() {
  if (!map || !styleReady) return;
  for (const id of TRACK_LAYERS)
    map.setLayoutProperty(id, "visibility", tracksOn.value ? "visible" : "none");
}

function refit() {
  autoFit = true;
  fitsLeft = 4;
  saveState();
  map?.jumpTo({ center: [0, 20], zoom: 0 });
}

/// Fit the map to the cells the tiles in hand hold, then again once the
/// finer cells of the new view arrive, a few times.
function fitToData() {
  if (!map || !autoFit || fitsLeft <= 0) return;
  const features = (tracksOn.value ? COUNTED : (["cells"] as const)).flatMap(
    (counted) => map?.querySourceFeatures(counted, { sourceLayer: "cells" }) ?? [],
  );
  const b = boundsOf(features.flatMap((f) => outlineCorners(f.geometry)));
  if (!b) return;
  fitsLeft--;
  const before = map.getZoom();
  map.fitBounds(
    [
      [b.west, b.south],
      [b.east, b.north],
    ],
    { padding: 48, maxZoom: 13, duration: 0 },
  );
  const after = map.getZoom();
  if (Math.abs(after - before) < 0.25) fitsLeft = 0;
  track("places_fit", {
    q: applied.value,
    cells: new Set(features.map((f) => String(f.properties.cell))).size,
    bounds: b,
    zoom_before: before,
    zoom_after: after,
    fits_left: fitsLeft,
  });
}

/// Where it opens (here, a new tab, beside) is the click's (`openHow.ts`);
/// the map's own events never reach the window, so the click is noted here.
function openSearch(q: string, ev: MouseEvent) {
  noteClick(ev);
  props.ctx.host.open(searchSource(q, "list"));
}

function searchThisArea(ev: MouseEvent) {
  if (!map) return;
  const b = map.getBounds();
  openSearch(
    withTerm(
      applied.value,
      bboxTerm({ west: b.getWest(), south: b.getSouth(), east: b.getEast(), north: b.getNorth() }),
    ),
    ev,
  );
}

// --- the map ----------------------------------------------------------------
function css(name: string, fallback: string): string {
  const v = wrap.value ? getComputedStyle(wrap.value).getPropertyValue(name).trim() : "";
  return v || fallback;
}

type Colors = { bg: string; fg: string; accent: string; track: string; dark: boolean };
function colors(): Colors {
  const bg = css("--datalib-bg", dark.matches ? "#111111" : "#ffffff");
  return {
    bg,
    fg: css("--datalib-fg", dark.matches ? "#eeeeee" : "#1a1a1a"),
    accent: css("--datalib-accent", "#2563eb"),
    track: css("--datalib-warn-dot", "#e5a100"),
    dark: isDarkColor(bg) || (bg.startsWith("#") ? false : dark.matches),
  };
}

/// The raster paint that sits OpenStreetMap's tiles under the theme:
/// inverted and dimmed on a dark one (a brightness range run backwards
/// inverts), washed out on a light one.
type RasterPaint = Record<
  | "raster-brightness-min"
  | "raster-brightness-max"
  | "raster-hue-rotate"
  | "raster-saturation"
  | "raster-contrast",
  number
>;

function rasterPaint(c: Colors): RasterPaint {
  return c.dark
    ? {
        "raster-brightness-min": 0.85,
        "raster-brightness-max": 0.1,
        "raster-hue-rotate": 180,
        "raster-saturation": -0.3,
        "raster-contrast": -0.1,
      }
    : {
        "raster-brightness-min": 0,
        "raster-brightness-max": 1,
        "raster-hue-rotate": 0,
        "raster-saturation": -0.4,
        "raster-contrast": 0,
      };
}

function paint() {
  if (!map) return;
  const c = colors();
  map.setPaintProperty("background", "background-color", c.bg);
  for (const id of ["land", "lakes-line", "borders"]) {
    const prop = id === "land" ? "fill-color" : "line-color";
    map.setPaintProperty(id, prop, c.fg);
  }
  map.setPaintProperty("lakes", "fill-color", c.bg);
  map.setPaintProperty("cells-fill", "fill-color", c.accent);
  map.setPaintProperty("tracks-fill", "fill-color", c.track);
  for (const [id, color] of [
    ["cells-line", c.accent],
    ["tracks-line", c.track],
  ])
    map.setPaintProperty(id, "line-color", [
      "case",
      ["boolean", ["feature-state", "hover"], false],
      c.fg,
      color,
    ]);
  const raster = rasterPaint(c);
  for (const k of Object.keys(raster) as (keyof RasterPaint)[])
    map.setPaintProperty("osm", k, raster[k]);
  labelColors = c;
  // Every count image was drawn in the old colours.
  for (const id of drawnLabels) if (map.hasImage(id)) map.removeImage(id);
  drawnLabels.clear();
  map.triggerRepaint();
}

let labelColors: Colors | null = null;
const drawnLabels = new Set<string>();

/// A count's label as an image, drawn on demand in the page's own font:
/// MapLibre draws text only from glyph files, which the app does not
/// carry, but it draws any image a layer names.
function drawLabel(id: string) {
  if (!map || !id.startsWith("n:")) return;
  const c = labelColors ?? colors();
  const count = Number(id.slice(2));
  const text = shortCount(count);
  const dpr = window.devicePixelRatio || 1;
  const font = `600 ${12 * dpr}px ${css("--datalib-font", "system-ui, sans-serif")}`;
  const probe = document.createElement("canvas").getContext("2d")!;
  probe.font = font;
  const w = Math.ceil(probe.measureText(text).width + 6 * dpr);
  const h = Math.ceil(16 * dpr);
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const g = canvas.getContext("2d")!;
  g.font = font;
  g.textAlign = "center";
  g.textBaseline = "middle";
  g.lineJoin = "round";
  g.lineWidth = 3 * dpr;
  g.strokeStyle = c.bg;
  g.strokeText(text, w / 2, h / 2);
  g.fillStyle = c.bg;
  g.fillText(text, w / 2, h / 2);
  g.globalAlpha = countStrength(count);
  g.fillStyle = c.fg;
  g.fillText(text, w / 2, h / 2);
  map.addImage(id, g.getImageData(0, 0, w, h), { pixelRatio: dpr });
  drawnLabels.add(id);
}

/// MapLibre is most of a megabyte, so it is fetched when a map is first
/// opened rather than with the app.
async function buildMap() {
  const { Map: MapLibreMap, setWorkerUrl } = await import("maplibre-gl");
  setWorkerUrl(workerUrl);
  if (!host.value || unmounted) return;
  const c = colors();
  const start =
    saved.view ??
    (pin ? { lng: pin.lng, lat: pin.lat, zoom: PIN_ZOOM } : { lng: 0, lat: 20, zoom: 0 });
  map = new MapLibreMap({
    container: host.value,
    center: [start.lng, start.lat],
    zoom: start.zoom,
    attributionControl: false,
    dragRotate: false,
    pitchWithRotate: false,
    maxPitch: 0,
    style: {
      version: 8,
      sources: {
        outlines: { type: "geojson", data: { type: "FeatureCollection", features: [] } },
        osm: {
          type: "raster",
          tiles: [`${window.location.origin}/api/map_tiles/{z}/{x}/{y}`],
          tileSize: 256,
          maxzoom: 19,
        },
        cells: {
          type: "vector",
          tiles: [tileUrl("cells")],
          maxzoom: 22,
          promoteId: "cell",
        },
        track_cells: {
          type: "vector",
          tiles: [tileUrl("track_cells")],
          maxzoom: 22,
          promoteId: "cell",
        },
        pin: { type: "geojson", data: pinGeoJson(pin) },
      },
      layers: [
        { id: "background", type: "background", paint: { "background-color": c.bg } },
        {
          id: "land",
          type: "fill",
          source: "outlines",
          filter: [
            "any",
            ["all", ["==", ["get", "layer"], "land110"], ["<", ["zoom"], 3]],
            ["all", ["==", ["get", "layer"], "land50"], [">=", ["zoom"], 3]],
          ],
          paint: { "fill-color": c.fg, "fill-opacity": 0.1, "fill-outline-color": c.fg },
        },
        {
          id: "lakes",
          type: "fill",
          source: "outlines",
          minzoom: 2,
          filter: ["==", ["get", "layer"], "lakes50"],
          paint: { "fill-color": c.bg },
        },
        {
          id: "lakes-line",
          type: "line",
          source: "outlines",
          minzoom: 2,
          filter: ["==", ["get", "layer"], "lakes50"],
          paint: { "line-color": c.fg, "line-opacity": 0.25, "line-width": 0.75 },
        },
        {
          id: "borders",
          type: "line",
          source: "outlines",
          minzoom: 2,
          filter: ["==", ["get", "layer"], "borders50"],
          paint: { "line-color": c.fg, "line-opacity": 0.3, "line-dasharray": [4, 3] },
        },
        {
          id: "osm",
          type: "raster",
          source: "osm",
          layout: { visibility: basemapOn.value ? "visible" : "none" },
          paint: rasterPaint(c),
        },
        {
          id: "tracks-fill",
          type: "fill",
          source: "track_cells",
          "source-layer": "cells",
          layout: { visibility: tracksOn.value ? "visible" : "none" },
          paint: {
            "fill-color": c.track,
            "fill-opacity": ["interpolate", ["linear"], ["ln", ["get", "count"]], 0, 0.1, 7, 0.5],
          },
        },
        {
          id: "tracks-line",
          type: "line",
          source: "track_cells",
          "source-layer": "cells",
          layout: { visibility: tracksOn.value ? "visible" : "none" },
          paint: {
            "line-color": c.track,
            "line-opacity": ["case", ["boolean", ["feature-state", "hover"], false], 1, 0.3],
            "line-width": ["case", ["boolean", ["feature-state", "hover"], false], 2.5, 0.5],
          },
        },
        {
          id: "cells-fill",
          type: "fill",
          source: "cells",
          "source-layer": "cells",
          paint: {
            "fill-color": c.accent,
            "fill-opacity": [
              "interpolate",
              ["linear"],
              ["ln", ["+", 1, ["get", "count"]]],
              0,
              0.03,
              8,
              0.35,
            ],
          },
        },
        {
          id: "cells-line",
          type: "line",
          source: "cells",
          "source-layer": "cells",
          paint: {
            "line-color": c.accent,
            "line-opacity": ["case", ["boolean", ["feature-state", "hover"], false], 1, 0.35],
            "line-width": ["case", ["boolean", ["feature-state", "hover"], false], 2.5, 1],
          },
        },
        {
          id: "labels",
          type: "symbol",
          source: "cells",
          "source-layer": "labels",
          layout: {
            "icon-image": ["concat", "n:", ["to-string", ["get", "count"]]],
            "symbol-sort-key": ["-", 0, ["get", "count"]],
          },
        },
        {
          id: "pin",
          type: "circle",
          source: "pin",
          paint: {
            "circle-radius": 7,
            "circle-color": "#d93025",
            "circle-stroke-width": 2,
            "circle-stroke-color": c.bg,
          },
        },
      ],
    },
  });
  labelColors = c;
  map.setMissingStyleImageResolver((id) => drawLabel(id));
  map.on("dataloading", (e) => {
    const { sourceId } = e as { sourceId?: string };
    if (COUNTED.some((counted) => counted === sourceId)) loading.value = true;
  });
  map.on("idle", () => {
    loading.value = false;
    countInView();
    fitToData();
  });
  map.on("error", (e) => {
    const sourceId = (e as { sourceId?: string }).sourceId;
    if (sourceId === "osm") return;
    loadError.value = e.error?.message ?? "the map could not load";
  });
  map.on("movestart", (e) => {
    if ((e as { originalEvent?: Event }).originalEvent) autoFit = false;
  });
  map.on("moveend", () => {
    if (!autoFit) saveSoon();
  });
  map.on("mousemove", CELL_LAYERS, onHover);
  map.on("mouseleave", CELL_LAYERS, onLeave);
  map.on("click", onClick);
  map.on("dblclick", CELL_LAYERS, onDblClick);
  map.on("move", placePopup);
  map.on("resize", placePopup);
  // A style change before the style has loaded throws, so what arrives
  // sooner (the switch, the outlines) is applied once it has.
  map.on("load", () => {
    styleReady = true;
    showBasemap();
    showTracks();
    loadOutlinesGeoJson().then(
      (data) => {
        const source = map?.getSource("outlines");
        if (source && "setData" in source) (source as { setData(d: unknown): void }).setData(data);
      },
      (e: unknown) => {
        basemapError.value = (e as Error).message;
      },
    );
  });
}

/// The cells drawn in the map's frame, each once however many tiles it
/// spans, and the rows they hold.
function countInView() {
  if (!map) return;
  const counts = new Map<string, number>();
  const trackCells = new Set<string>();
  for (const f of map.queryRenderedFeatures({ layers: ["cells-fill", "tracks-fill"] })) {
    if (f.source === "track_cells") trackCells.add(String(f.properties.cell));
    else counts.set(String(f.properties.cell), Number(f.properties.count));
  }
  let rows = 0;
  for (const n of counts.values()) rows += n;
  inView.value = { rows, cells: counts.size, trackCells: trackCells.size };
}

// --- pointer -------------------------------------------------------------
/// A cell's count can be drawn larger than the cell, so it counts as the cell.
const CELL_LAYERS = ["labels", "cells-fill", "tracks-fill"];
const TRACK_LAYERS = ["tracks-fill", "tracks-line"];
const COUNTED = ["cells", "track_cells"] as const;

function setHoverState(cell: string | null, on: boolean) {
  if (!cell || !map) return;
  for (const source of COUNTED)
    map.setFeatureState({ source, sourceLayer: "cells", id: cell }, { hover: on });
}

function onHover(e: MapLayerMouseEvent) {
  const f = e.features?.[0];
  if (!f || !map) return;
  const cell = String(f.properties.cell);
  if (hovered.value?.cell !== cell) {
    setHoverState(hovered.value?.cell ?? null, false);
    // Zoomed in past the tracks' own resolution, theirs is a larger hexagon
    // around this one, and a search of this one finds them too.
    const through = e.features?.find((h) => h.source === "track_cells");
    hovered.value = {
      cell,
      nodes: f.source === "cells" ? Number(f.properties.count) : 0,
      tracks: Number(through?.properties.count ?? 0),
    };
    setHoverState(cell, true);
    loadSample(cell);
  }
  map.getCanvas().style.cursor = "pointer";
  tip.value = { x: e.point.x, y: e.point.y };
}

function onLeave() {
  setHoverState(hovered.value?.cell ?? null, false);
  hovered.value = null;
  tip.value = null;
  if (map) map.getCanvas().style.cursor = "";
}

/// The cards of what is in the clicked cell, over the map where it was
/// clicked: the popup keeps to that spot as the map moves.
const popup = shallowRef<{ q: string; spot: LngLat; box: PopupBox } | null>(null);

function onClick(e: MapMouseEvent) {
  const [f] = map?.queryRenderedFeatures(e.point, { layers: CELL_LAYERS }) ?? [];
  popup.value = null;
  const box = f && boxAt(e.lngLat);
  if (!box) return;
  const q = withTerm(applied.value, cellTerm(String(f.properties.cell)));
  popup.value = { q, spot: e.lngLat, box };
}

function boxAt(spot: LngLat): PopupBox | null {
  if (!map || !host.value) return null;
  const room = { width: host.value.clientWidth, height: host.value.clientHeight };
  const point = map.project(spot);
  return inRoom(point, room) ? popupBox(point, room) : null;
}

function placePopup() {
  if (!popup.value) return;
  const box = boxAt(popup.value.spot);
  popup.value = box && { ...popup.value, box };
}

function onDblClick(e: MapLayerMouseEvent) {
  const f = e.features?.[0];
  if (!f) return;
  e.preventDefault();
  popup.value = null;
  openSearch(withTerm(applied.value, cellTerm(String(f.properties.cell))), e.originalEvent);
}

let sampleTimer: ReturnType<typeof setTimeout> | null = null;
function loadSample(cell: string) {
  if (sampleTimer) clearTimeout(sampleTimer);
  const key = `${applied.value}\n${cell}`;
  sample.value = samples.get(key) ?? null;
  if (samples.has(key)) return;
  sampleTimer = setTimeout(async () => {
    try {
      const r = await api.fetchSearch(withTerm(applied.value, cellTerm(cell)), 4, undefined, {
        toast: false,
      });
      samples.set(
        key,
        r.rows.map((row) => row.name || row.snippet || "(untitled)"),
      );
    } catch {
      samples.set(key, []);
    }
    if (hovered.value?.cell === cell) sample.value = samples.get(key) ?? [];
  }, 200);
}

const tipStyle = computed(() => {
  const t = tip.value;
  const box = wrap.value?.getBoundingClientRect();
  if (!t || !box) return {};
  const left = t.x + 16 + 280 > box.width ? Math.max(4, t.x - 16 - 280) : t.x + 16;
  const top = Math.min(t.y + 12, Math.max(4, box.height - 140));
  return { left: `${left}px`, top: `${top}px` };
});

const summary = computed(() => {
  const v = inView.value;
  if (!v) return "";
  const nodes = `${countOf(v.rows, "located row")} in view · ${countOf(v.cells, "cell")}`;
  return v.trackCells ? `${nodes} · tracks through ${countOf(v.trackCells, "cell")}` : nodes;
});

// --- the basemap switch -----------------------------------------------------
async function toggleBasemap() {
  try {
    await setBasemap(!basemapOn.value);
    basemapError.value = null;
  } catch (e) {
    basemapError.value = (e as Error).message;
  }
}

function showBasemap() {
  if (map && styleReady)
    map.setLayoutProperty("osm", "visibility", basemapOn.value ? "visible" : "none");
}

watch(basemapOn, showBasemap);

// --- lifecycle -----------------------------------------------------------
let observer: ResizeObserver | null = null;
let unsubscribeLive: (() => void) | null = null;
const onScheme = () => paint();
onMounted(() => {
  void buildMap();
  observer = new ResizeObserver(() => map?.resize());
  if (wrap.value) observer.observe(wrap.value);
  dark.addEventListener("change", onScheme);
  loadBasemap().catch((e: unknown) => {
    basemapError.value = (e as Error).message;
  });
  unsubscribeLive = subscribeLive(
    {
      root: (e) => {
        if (e.kind === "index_changed") {
          samples.clear();
          reloadCells();
        }
      },
      resync: () => reloadCells(),
    },
    { onScreen: wrap.value ?? undefined },
  );
});
onBeforeUnmount(() => {
  unmounted = true;
  observer?.disconnect();
  unsubscribeLive?.();
  dark.removeEventListener("change", onScheme);
  map?.remove();
  map = null;
  for (const t of [debounce, sampleTimer, saveTimer]) if (t) clearTimeout(t);
});
</script>

<template>
  <div class="places-card">
    <div class="places-bar">
      <input
        v-model="query"
        class="places-search"
        type="search"
        placeholder="Search: free text, source:…, after:2025-01-01"
        spellcheck="false"
        @keydown.enter="apply(query)"
      />
      <button type="button" title="Bigger hexagons" @click="setDetail(detail - 1)">Coarser</button>
      <button type="button" title="Smaller hexagons" @click="setDetail(detail + 1)">Finer</button>
      <button type="button" title="Show everything the search located" @click="refit">Fit</button>
      <button
        type="button"
        title="Open the search narrowed to what the map shows"
        @click="searchThisArea"
      >
        Search this area
      </button>
      <button
        type="button"
        class="places-switch"
        :aria-pressed="tracksOn"
        title="Shade the hexagons your recorded tracks went through"
        @click="toggleTracks"
      >
        Tracks: {{ tracksOn ? "on" : "off" }}
      </button>
      <button
        type="button"
        class="places-switch"
        :aria-pressed="basemapOn === true"
        :disabled="basemapOn === null"
        :title="
          basemapOn
            ? 'On: the map underneath is fetched from tile.openstreetmap.org, which sees the area you look at. Click to turn it off for every map in this library.'
            : 'Off: nothing is fetched from OpenStreetMap. Click to draw its map underneath, for every map in this library.'
        "
        @click="toggleBasemap"
      >
        OpenStreetMap: {{ basemapOn ? "on" : "off" }}
      </button>
    </div>
    <div class="places-status">
      <span>{{ summary }}</span>
      <span v-if="detail" class="places-muted">
        {{ detail > 0 ? `${detail} finer` : `${-detail} coarser` }} than the zoom picks
      </span>
      <span v-if="loading" class="places-muted">loading…</span>
      <span v-if="basemapError" class="places-error">{{ basemapError }}</span>
    </div>
    <div ref="wrap" class="places-canvas-wrap" @keydown.esc="popup = null">
      <div ref="host" class="places-map"></div>
      <PlacesPopup
        v-if="popup"
        :key="`${popup.spot.lng},${popup.spot.lat}`"
        :ctx="ctx"
        :q="popup.q"
        :box="popup.box"
        @close="popup = null"
        @search="openSearch(popup.q, $event)"
      />
      <div v-if="hovered && tip && !popup" class="places-tip" :style="tipStyle">
        <div class="places-tip-title">
          {{ heldThere(hovered) }}
        </div>
        <ul v-if="sample && sample.length" class="places-tip-list">
          <li v-for="(t, i) in sample" :key="i">{{ t }}</li>
        </ul>
        <div v-else-if="sample === null" class="places-muted">loading…</div>
        <div class="places-tip-meta">
          {{ hovered.cell }} · click to see them, double-click to search
        </div>
      </div>
      <div v-if="loadError" class="places-empty places-error">{{ loadError }}</div>
      <div v-if="basemapOn" class="places-attribution">
        ©
        <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener"
          >OpenStreetMap</a
        >
        contributors
      </div>
      <div v-else class="places-attribution">
        Outlines:
        <a href="https://www.naturalearthdata.com/" target="_blank" rel="noopener">Natural Earth</a>
      </div>
    </div>
  </div>
</template>

<style src="maplibre-gl/dist/maplibre-gl.css"></style>

<style>
.places-card {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  font: var(--datalib-font-size) / 1.4 var(--datalib-font, system-ui, sans-serif);
  color: var(--datalib-fg, inherit);
  background: var(--datalib-bg, transparent);
}
.places-bar {
  display: flex;
  gap: 8px;
  align-items: center;
  padding: 8px 10px 4px;
  flex-wrap: wrap;
}
.places-search {
  flex: 1 1 220px;
  min-width: 0;
  padding: 4px 8px;
  font: inherit;
  color: inherit;
  background: var(--datalib-input-bg, transparent);
  border: 1px solid var(--datalib-border, #8884);
  border-radius: var(--datalib-radius);
}
.places-search:focus {
  outline: none;
  border-color: var(--datalib-accent);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--datalib-accent) 18%, transparent);
}
.places-card button {
  font: inherit;
  color: inherit;
  background: var(--datalib-input-bg, transparent);
  border: 1px solid var(--datalib-border, #8884);
  border-radius: var(--datalib-radius);
  padding: 3px 8px;
  cursor: pointer;
}
.places-card button:hover {
  background: var(--datalib-hover);
}
.places-status {
  display: flex;
  gap: 10px;
  align-items: baseline;
  padding: 0 10px 6px;
  font-size: var(--datalib-font-size-small);
  font-variant-numeric: tabular-nums;
  border-bottom: 1px solid var(--datalib-border, #8884);
}
.places-muted {
  color: var(--datalib-muted, inherit);
}
.places-canvas-wrap {
  position: relative;
  flex: 1;
  min-height: 0;
  overflow: hidden;
}
.places-map {
  position: absolute;
  inset: 0;
}
.places-tip {
  position: absolute;
  z-index: 2;
  width: 280px;
  pointer-events: none;
  padding: 8px 10px;
  background: var(--datalib-bg, #fff);
  border: 1px solid var(--datalib-border, #8884);
  border-radius: var(--datalib-radius);
  box-shadow: 0 4px 16px rgba(0, 0, 0, 0.18);
}
.places-tip-title {
  font-weight: 600;
}
.places-tip-list {
  margin: 4px 0;
  padding-left: 16px;
  font-size: var(--datalib-font-size-small);
}
.places-tip-list li {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.places-tip-meta {
  color: var(--datalib-muted, inherit);
  font-size: var(--datalib-font-size-small);
  font-variant-numeric: tabular-nums;
}
.places-empty {
  position: absolute;
  inset: 0;
  z-index: 2;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  text-align: center;
  pointer-events: none;
}
.places-card button.places-switch[aria-pressed="true"] {
  border-color: var(--datalib-accent);
  color: var(--datalib-accent);
}
.places-attribution {
  position: absolute;
  z-index: 2;
  right: 0;
  bottom: 0;
  padding: 1px 6px;
  font-size: 11px;
  color: var(--datalib-muted, inherit);
  background: color-mix(in srgb, var(--datalib-bg, #fff) 80%, transparent);
}
.places-attribution a {
  color: inherit;
}
.places-error {
  color: var(--datalib-log-error, inherit);
}
</style>
