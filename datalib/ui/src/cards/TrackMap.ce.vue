<script setup lang="ts">
// A recording on a map: its tracks and waypoints beside it, and the time
// selector under it, which lights the part of the tracks recorded in the
// chosen time. It draws the `doc` it is given and fetches nothing but map
// tiles, so that whatever has a recording can show it.
import type { GeoJSONSource, Map as MapLibre, Marker } from "maplibre-gl";
import workerUrl from "maplibre-gl/dist/maplibre-gl-worker.mjs?url";
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue";
import { copyToClipboard } from "@/clipboard";
import { timeView, zoneName, type Shape } from "@/config/timeView";
import { loadOutlinesGeoJson } from "./basemap";
import { isDarkColor } from "./placesMap";
import {
  boxOf,
  meanSpeed,
  mercX,
  mercY,
  nearest,
  whereAt,
  within,
  type Focus,
  type TrackDoc,
} from "./trackDoc";
import TrackIcon from "./TrackIcon.ce.vue";
import { COLOURS, TrackLayer, type Look, type RGB } from "./trackLayer";
import { lasting, span, timeText, type Range } from "./trackTime";
import TrackTimes from "./TrackTimes.ce.vue";

const props = defineProps<{
  doc: TrackDoc;
  /// What to show first; with none, all of it.
  focus: Focus | null;
  /// Whether OpenStreetMap is drawn underneath; null until that is known.
  streets: boolean | null;
  tileUrl: string;
  /// The link to a node, for whoever copies it.
  linkTo: (uuid: string) => string;
}>();
const emit = defineEmits<{ streets: [on: boolean]; trouble: [why: string] }>();

const page = ref<HTMLElement | null>(null);
const host = ref<HTMLElement | null>(null);
const side = ref<HTMLElement | null>(null);
const bottom = ref<HTMLElement | null>(null);
const strip = ref<InstanceType<typeof TrackTimes> | null>(null);
const listOpen = ref(true);
const cursor = ref<number | null>(null);
const selection = ref<Range>({ start: 0, end: 0 });
/// What was picked last, in the list or by whoever opened this.
const picked = shallowRef<{ is: Focus["is"]; n: number } | null>(null);
const isPicked = (is: Focus["is"], n: number) => picked.value?.is === is && picked.value.n === n;

// --- colours ----------------------------------------------------------------
const scheme = window.matchMedia("(prefers-color-scheme: dark)");
const themed = ref(0);
/// A theme colour as `#rrggbb`, however the stylesheet spells it: a canvas
/// gives every opaque colour back that way.
const speller = document.createElement("canvas").getContext("2d")!;
function css(name: string): string {
  const of = page.value ?? document.documentElement;
  speller.fillStyle = getComputedStyle(of).getPropertyValue(name).trim();
  return speller.fillStyle as string;
}
const colours = computed(() => {
  void themed.value;
  return Array.from({ length: COLOURS }, (_, n) => css(`--viz-series-${n + 1}`));
});
const colourOf = (n: number) => colours.value[n % COLOURS];
const rgb = (hex: string): RGB =>
  [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255) as RGB;

/// Outside the chosen time a track is a quiet version of its own colour:
/// most of the way to the map's grey, and solid, so that where it doubles
/// back it does not darken.
function look(): Look {
  const ground = rgb(css("--datalib-bg"));
  const grey = rgb(css("--datalib-faint"));
  const track = colours.value.map(rgb);
  const dim = track.map((c) => c.map((v, i) => v * 0.35 + grey[i] * 0.4 + ground[i] * 0.25) as RGB);
  return { track, dim, casing: ground };
}

/// Two theme colours mixed, as `#rrggbb`, which is what MapLibre reads.
function mix(a: string, b: string, share: number): string {
  const [from, to] = [rgb(css(a)), rgb(css(b))];
  const channel = (v: number) =>
    Math.round(v * 255)
      .toString(16)
      .padStart(2, "0");
  return `#${from.map((v, i) => channel(v + (to[i] - v) * share)).join("")}`;
}
const isDark = () => isDarkColor(css("--datalib-bg"));
const water = () => mix("--datalib-bg", "--datalib-accent", isDark() ? 0.1 : 0.14);
const land = () => mix("--datalib-bg", "--datalib-fg", isDark() ? 0.09 : 0.035);
const rasterPaint = (dark: boolean) => ({
  "raster-brightness-min": dark ? 0.85 : 0,
  "raster-brightness-max": dark ? 0.1 : 1,
  "raster-hue-rotate": dark ? 180 : 0,
  "raster-saturation": dark ? -0.3 : -0.4,
  "raster-contrast": dark ? -0.1 : 0,
});

// --- words ------------------------------------------------------------------
const ms = (t: number) => props.doc.t0 + t * 1000;
const said = (t: number, shape: Shape) => timeText(ms(t), timeView.value, shape);
const when = (t: number, seconds = true) => said(t, { day: "short", clock: true, seconds });
const clock = (t: number) => said(t, { clock: true, seconds: true });
const day = (t: number) => (timeView.value.t0 ? "From T0" : said(t, { day: "short" }));
const far = (m: number) =>
  m < 1000 ? `${Math.round(m)} m` : `${(m / 1000).toFixed(m < 100_000 ? 1 : 0)} km`;
const measured = computed(() => {
  const { t0, zone } = timeView.value;
  const at = { ms: ms(selection.value.start), offsetMin: null };
  return t0 ? "Times are counted from T0" : `Times are ${zoneName(at, zone)}`;
});
const held = computed(() => within(props.doc, selection.value));
const chosen = (time: Range | null) =>
  time !== null && time.end >= selection.value.start && time.start <= selection.value.end;

// --- the map ----------------------------------------------------------------
let map: MapLibre | null = null;
let layer: TrackLayer | null = null;
let ends: Marker[] = [];
let here: Marker | null = null;
let gone = false;
/// Nobody has moved the map, so when its room changes it is framed again.
let framed = true;

type Tip = {
  lng: number;
  lat: number;
  title: string;
  /// How far over the place it stands, to clear a waypoint's pin.
  rise: number;
  /// Written when drawn, so that its times follow the status bar's clock.
  lines: () => string[];
  uuid: string | null;
  pinned: boolean;
  time: Range | null;
};
const tip = shallowRef<Tip | null>(null);
/// Half of `.tip`'s widest, so that it stays whole beside the map's edge.
const TIP_REACH = 150;
const tipAt = ref({ x: 0, y: 0, below: false });

function placeTip() {
  if (!map || !tip.value) return;
  const p = map.project([tip.value.lng, tip.value.lat]);
  const wide = host.value!.clientWidth;
  tipAt.value = {
    x: Math.max(TIP_REACH, Math.min(wide - TIP_REACH, p.x)),
    y: p.y,
    below: p.y < 190,
  };
}

function lineOf(n: number) {
  const { segments } = props.doc.tracks[n];
  return segments.map((s) => ({
    type: "Feature" as const,
    properties: { is: "line", n, colour: colourOf(n) },
    geometry: {
      type: "LineString" as const,
      coordinates: Array.from({ length: s.to - s.from }, (_, i) => [
        props.doc.lng[s.from + i],
        props.doc.lat[s.from + i],
      ]),
    },
  }));
}

/// What MapLibre draws itself: the waypoints and the planned routes.
function things() {
  const { waypoints, tracks } = props.doc;
  const pins = waypoints.map((w, n) => ({
    type: "Feature" as const,
    properties: { is: "waypoint", n },
    geometry: { type: "Point" as const, coordinates: [w.lng, w.lat] },
  }));
  const routes = tracks.flatMap((tr, n) => (tr.is === "route" ? lineOf(n) : []));
  return { type: "FeatureCollection" as const, features: [...pins, ...routes] };
}

/// The picked track when it has no times, which no selection can light.
function untimed() {
  const p = picked.value;
  const lit = p?.is === "track" && !props.doc.tracks[p.n].time;
  return { type: "FeatureCollection" as const, features: lit ? lineOf(p.n) : [] };
}

const PIN = { wide: 30, high: 38, ratio: 3 };
function pin(): ImageData {
  const c = document.createElement("canvas");
  [c.width, c.height] = [PIN.wide * PIN.ratio, PIN.high * PIN.ratio];
  const g = c.getContext("2d")!;
  g.scale(PIN.ratio, PIN.ratio);
  const shape = new Path2D(
    "M15 34 C13 28.5 5.5 23 5.5 14.5 A9.5 9.5 0 0 1 24.5 14.5 C24.5 23 17 28.5 15 34 Z",
  );
  g.shadowColor = "rgb(0 0 0 / 0.35)";
  g.shadowBlur = 3 * PIN.ratio;
  g.shadowOffsetY = PIN.ratio;
  g.lineWidth = 2.5;
  g.lineJoin = "round";
  g.strokeStyle = css("--datalib-bg");
  g.stroke(shape);
  g.shadowColor = "transparent";
  g.fillStyle = css("--datalib-fg");
  g.fill(shape);
  g.beginPath();
  g.arc(15, 14.5, 3.4, 0, 7);
  g.fillStyle = css("--datalib-bg");
  g.fill();
  return g.getImageData(0, 0, c.width, c.height);
}

/// Room at each side for the panels over the map, less where it is too
/// small to spare that much.
function clear() {
  const all = host.value!.getBoundingClientRect();
  const list = side.value?.getBoundingClientRect();
  const time = bottom.value?.getBoundingClientRect();
  const beside = list && list.width < all.width / 2 && list.height > 80;
  const room = {
    top: 56,
    right: 64,
    left: beside ? list.right - all.left + 32 : 40,
    bottom: time ? all.bottom - time.top + 32 : 40,
  };
  const across = Math.min(1, (all.width * 0.7) / (room.left + room.right));
  const down = Math.min(1, (all.height * 0.7) / (room.top + room.bottom));
  return {
    top: room.top * down,
    bottom: room.bottom * down,
    left: room.left * across,
    right: room.right * across,
  };
}

const CLOSEST = 17;
function fit(r: Range | null, track: number | null = null, duration = 400) {
  const b = boxOf(props.doc, r, track);
  if (b) map?.fitBounds(b, { padding: clear(), maxZoom: CLOSEST, duration });
}

function centre(lng: number, lat: number, duration: number) {
  if (!map) return;
  const { clientWidth, clientHeight } = host.value!;
  const c = clear();
  const all = boxOf(props.doc, null);
  const whole = all && map.cameraForBounds(all, { padding: c, maxZoom: CLOSEST });
  map.easeTo({
    center: [lng, lat],
    zoom: Math.max(framed ? 0 : map.getZoom(), whole?.zoom ?? 0, 14),
    offset: [
      (c.left + clientWidth - c.right) / 2 - clientWidth / 2,
      (c.top + clientHeight - c.bottom) / 2 - clientHeight / 2,
    ],
    duration,
  });
}

/// The map on what this was opened to show.
function frame(duration = 0) {
  const f = props.focus;
  if (f?.is === "waypoint") {
    const w = props.doc.waypoints[f.n];
    centre(w.lng, w.lat, duration);
  } else fit(f?.time ?? null, f?.n ?? null, duration);
  placeTip();
}

/// Starts on the doc: all of its time, or what `focus` names.
function begin() {
  const f = props.focus;
  cursor.value = null;
  picked.value = f && { is: f.is, n: f.n };
  selection.value = {
    ...((f?.is === "track" ? f.time : null) ?? props.doc.time ?? { start: 0, end: 0 }),
  };
  tip.value = f?.is === "waypoint" ? { ...waypointTip(f.n), pinned: true } : null;
  framed = true;
}

async function build() {
  const gl = await import("maplibre-gl");
  gl.setWorkerUrl(workerUrl);
  if (gone || !host.value) return;
  const [sea, ground, line] = [water(), land(), css("--datalib-faint")];
  const outline = (name: string) => ["==", ["get", "layer"], name] as never;
  const nothing = { type: "FeatureCollection" as const, features: [] };
  map = new gl.Map({
    container: host.value,
    attributionControl: false,
    dragRotate: false,
    pitchWithRotate: false,
    maxPitch: 0,
    style: {
      version: 8,
      sources: {
        outlines: { type: "geojson", data: nothing },
        osm: { type: "raster", tiles: [props.tileUrl], tileSize: 256, maxzoom: 19 },
        things: { type: "geojson", data: nothing },
        untimed: { type: "geojson", data: nothing },
      },
      layers: [
        { id: "background", type: "background", paint: { "background-color": sea } },
        {
          id: "land",
          type: "fill",
          source: "outlines",
          filter: outline("land50"),
          paint: { "fill-color": ground },
        },
        {
          id: "lakes",
          type: "fill",
          source: "outlines",
          filter: outline("lakes50"),
          paint: { "fill-color": sea },
        },
        {
          id: "borders",
          type: "line",
          source: "outlines",
          filter: outline("borders50"),
          paint: { "line-color": line, "line-opacity": 0.6 },
        },
        {
          id: "osm",
          type: "raster",
          source: "osm",
          layout: { visibility: "none" },
          paint: rasterPaint(isDark()),
        },
        {
          id: "routes",
          type: "line",
          source: "things",
          filter: ["==", ["get", "is"], "line"],
          layout: { "line-cap": "round" },
          paint: {
            "line-color": css("--datalib-muted"),
            "line-width": 2.5,
            "line-dasharray": [0.1, 2],
          },
        },
        {
          id: "untimed",
          type: "line",
          source: "untimed",
          layout: { "line-cap": "round", "line-join": "round" },
          paint: { "line-color": ["get", "colour"], "line-width": 4.5 },
        },
        {
          id: "waypoints",
          type: "symbol",
          source: "things",
          filter: ["==", ["get", "is"], "waypoint"],
          layout: {
            "icon-image": "pin",
            "icon-anchor": "bottom",
            "icon-offset": [0, 4],
            "icon-allow-overlap": true,
          },
        },
      ],
    },
  });
  map.touchZoomRotate.disableRotation();
  frame();
  map.on("load", () => {
    map!.addImage("pin", pin(), { pixelRatio: PIN.ratio });
    layer = new TrackLayer(props.doc, look());
    layer.selection = selection.value;
    map!.addLayer(layer, "untimed");
    const dot = (is: string) => {
      const el = document.createElement("div");
      el.className = `track-dot ${is}`;
      return new gl.Marker({ element: el });
    };
    ends = [dot("from"), dot("to")];
    here = dot("here");
    // What changed while it loaded.
    setData("things", things());
    showEnds();
    retheme();
    showStreets();
    loadOutlinesGeoJson().then(
      (data) => setData("outlines", data),
      (e: unknown) => emit("trouble", `The outlines of land did not load: ${(e as Error).message}`),
    );
  });
  map.on("error", (e) => {
    // A tile OpenStreetMap does not answer leaves the outlines under it.
    if ((e as { sourceId?: string }).sourceId === "osm") return;
    emit("trouble", e.error?.message ?? "The map could not load");
  });
  map.on("movestart", (e) => {
    if ((e as { originalEvent?: Event }).originalEvent) framed = false;
  });
  map.on("move", placeTip);
  map.on("mousemove", (e) => {
    pointer = { x: e.point.x, y: e.point.y };
    if (!asked) asked = requestAnimationFrame(lookUnder);
  });
  map.on("mouseout", () => {
    if (!tip.value?.pinned) tip.value = null;
    cursor.value = null;
  });
  map.on("click", (e) => {
    const found = under(e.point.x, e.point.y);
    tip.value = found && { ...found.tip, pinned: true };
    placeTip();
  });
}

function setData(source: string, data: unknown) {
  (map?.getSource(source) as GeoJSONSource | undefined)?.setData(data as never);
}

let pointer = { x: 0, y: 0 };
let asked = 0;
function lookUnder() {
  asked = 0;
  if (!map) return;
  const found = under(pointer.x, pointer.y);
  map.getCanvas().style.cursor = found ? "pointer" : "";
  cursor.value = found?.t ?? null;
  if (tip.value?.pinned) return;
  tip.value = found?.tip ?? null;
  placeTip();
}

function waypointTip(n: number): Tip {
  const w = props.doc.waypoints[n];
  const place = `${w.lat.toFixed(5)}, ${w.lng.toFixed(5)}`;
  const lines = () =>
    [...w.description.split("\n"), w.t === null ? "" : when(w.t, false), place].filter(Boolean);
  return {
    lng: w.lng,
    lat: w.lat,
    title: w.name,
    rise: 42,
    lines,
    uuid: w.uuid,
    pinned: false,
    time: null,
  };
}

/// What is under a place on the screen: a waypoint, else the nearest point
/// of a track or a route.
function under(px: number, py: number): { tip: Tip; t: number | null } | null {
  if (!map?.getLayer("waypoints")) return null;
  const d = props.doc;
  const [hit] = map.queryRenderedFeatures(
    [
      [px - 4, py - 4],
      [px + 4, py + 4],
    ],
    { layers: ["waypoints"] },
  );
  if (hit) {
    const n = Number(hit.properties.n);
    return { tip: waypointTip(n), t: d.waypoints[n].t };
  }
  const spot = map.unproject([px, py]);
  const reach = 9 / (512 * 2 ** map.getZoom());
  const i = nearest(d, mercX(spot.lng), mercY(spot.lat), reach, selection.value);
  if (i < 0) return null;
  const tr = d.tracks[d.trackOf[i]];
  const seg = tr.segments.find((s) => i >= s.from && i < s.to)!;
  const t = Number.isNaN(d.t[i]) ? null : d.t[i];
  const kmh = t === null ? 0 : meanSpeed(d, seg, t - 5, t + 5) * 3.6;
  const told = () => (t === null ? [] : [when(t), `${kmh.toFixed(1)} km/h`]);
  return {
    t,
    tip: {
      lng: d.lng[i],
      lat: d.lat[i],
      title: tr.name,
      rise: 16,
      lines: () => [...told(), ...tr.description.split("\n")].filter(Boolean),
      uuid: tr.uuid,
      pinned: false,
      time: tr.time,
    },
  };
}

function showEnds() {
  if (!map) return;
  [selection.value.start, selection.value.end].forEach((t, k) => {
    const spot = whereAt(props.doc, t);
    if (spot) ends[k]?.setLngLat([spot.lng, spot.lat]).addTo(map!);
    else ends[k]?.remove();
  });
}

function showStreets() {
  if (!map || !layer) return;
  layer.outlined = props.streets === true;
  map.setLayoutProperty("osm", "visibility", props.streets ? "visible" : "none");
}

function retheme() {
  themed.value++;
  if (!map || !layer) return;
  map.setPaintProperty("background", "background-color", water());
  map.setPaintProperty("land", "fill-color", land());
  map.setPaintProperty("lakes", "fill-color", water());
  map.setPaintProperty("borders", "line-color", css("--datalib-faint"));
  for (const [k, v] of Object.entries(rasterPaint(isDark())))
    map.setPaintProperty("osm", k as never, v as never);
  map.updateImage("pin", pin());
  map.setPaintProperty("routes", "line-color", css("--datalib-muted"));
  setData("untimed", untimed());
  layer.look = look();
  map.triggerRepaint();
}

watch(selection, (s) => {
  if (!layer) return;
  layer.selection = s;
  map!.triggerRepaint();
  showEnds();
});
watch(picked, () => setData("untimed", untimed()));
watch(cursor, (t) => {
  if (!here || !map) return;
  const spot = t === null ? null : whereAt(props.doc, t);
  if (spot) here.setLngLat([spot.lng, spot.lat]).addTo(map);
  else here.remove();
});
watch(() => props.streets, showStreets);
watch([() => props.doc, () => props.focus], ([doc], [was]) => {
  begin();
  if (doc !== was) {
    layer?.setDoc(doc);
    setData("things", things());
  }
  // The time panel's height depends on the doc, and the framing on that.
  void nextTick(() => frame(doc === was ? 300 : 0));
});

let observer: ResizeObserver | null = null;
begin();
onMounted(() => {
  listOpen.value = page.value!.clientWidth > 640;
  scheme.addEventListener("change", retheme);
  observer = new ResizeObserver(() => {
    map?.resize();
    if (framed) frame();
    else placeTip();
  });
  observer.observe(page.value!);
  void nextTick(build);
});
onBeforeUnmount(() => {
  gone = true;
  observer?.disconnect();
  scheme.removeEventListener("change", retheme);
  if (asked) cancelAnimationFrame(asked);
  map?.remove();
  map = null;
});

// --- what the buttons do ----------------------------------------------------
function pickTrack(n: number) {
  const { time } = props.doc.tracks[n];
  picked.value = { is: "track", n };
  if (time) selection.value = { ...time };
  else show(null, n);
}
function pickWaypoint(n: number) {
  picked.value = { is: "waypoint", n };
  tip.value = { ...waypointTip(n), pinned: true };
  framed = false;
  centre(tip.value.lng, tip.value.lat, 300);
  placeTip();
}
function show(r: Range | null, track: number | null = null) {
  framed = false;
  fit(r, track);
}
function zoomBy(n: number) {
  framed = false;
  map?.easeTo({ zoom: map.getZoom() + n, duration: 200 });
}

const copied = ref<{ uuid: string; worked: boolean } | null>(null);
async function copy(uuid: string) {
  copied.value = { uuid, worked: await copyToClipboard(props.linkTo(uuid)) };
  setTimeout(() => (copied.value = null), 1500);
}
const copyIcon = (uuid: string) =>
  copied.value?.uuid !== uuid ? "link" : copied.value.worked ? "check" : "close";
const copyWord = (uuid: string) =>
  copied.value?.uuid !== uuid ? "Copy link" : copied.value.worked ? "Copied" : "Could not copy";
</script>

<template>
  <div ref="page" class="page" @keydown.esc="tip = null">
    <div ref="host" class="host" />

    <aside ref="side" class="panel side">
      <header>
        <div class="title">
          <strong :title="doc.title">{{ doc.title }}</strong>
          <small>{{ doc.count.toLocaleString() }} points</small>
        </div>
        <button
          class="icon"
          :aria-expanded="listOpen"
          :aria-label="listOpen ? 'Hide the list' : 'Show the list'"
          @click="listOpen = !listOpen"
        >
          <TrackIcon :name="listOpen ? 'up' : 'down'" />
        </button>
      </header>
      <div v-if="listOpen" class="list">
        <template v-if="doc.tracks.length">
          <h2>Tracks</h2>
          <div
            v-for="(tr, n) in doc.tracks"
            :key="n"
            class="row"
            :class="{ quiet: tr.time && !chosen(tr.time) }"
            :aria-current="isPicked('track', n) || undefined"
          >
            <button
              class="pick"
              :title="tr.time ? 'Select this track\'s time' : 'Show it on the map'"
              @click="pickTrack(n)"
            >
              <i
                :class="tr.is"
                :style="{ '--c': tr.is === 'route' ? 'var(--datalib-faint)' : colourOf(n) }"
              />
              <span
                >{{ tr.name
                }}<small
                  >{{ far(tr.distance) }} ·
                  {{
                    tr.time ? lasting(span(tr.time)) : tr.is === "route" ? "planned" : "no times"
                  }}</small
                ></span
              >
            </button>
            <button
              v-if="tr.uuid"
              class="anchor"
              :aria-label="`${copyWord(tr.uuid)} to ${tr.name}`"
              :title="copyWord(tr.uuid)"
              @click="copy(tr.uuid)"
            >
              <TrackIcon :name="copyIcon(tr.uuid)" />
            </button>
          </div>
        </template>
        <template v-if="doc.waypoints.length">
          <h2>Waypoints</h2>
          <div
            v-for="(w, n) in doc.waypoints"
            :key="n"
            class="row"
            :aria-current="isPicked('waypoint', n) || undefined"
          >
            <button class="pick" title="Show it on the map" @click="pickWaypoint(n)">
              <TrackIcon name="pin" /><span>{{ w.name }}</span>
            </button>
            <button
              v-if="w.uuid"
              class="anchor"
              :aria-label="`${copyWord(w.uuid)} to ${w.name}`"
              :title="copyWord(w.uuid)"
              @click="copy(w.uuid)"
            >
              <TrackIcon :name="copyIcon(w.uuid)" />
            </button>
          </div>
        </template>
      </div>
      <slot v-if="listOpen" name="under-list" />
    </aside>

    <div class="controls">
      <div class="panel segments" role="group" aria-label="Map">
        <button
          :aria-pressed="streets === false"
          :disabled="streets === null"
          title="Outlines that come with the app; no network"
          @click="emit('streets', false)"
        >
          Offline
        </button>
        <button
          :aria-pressed="streets === true"
          :disabled="streets === null"
          title="OpenStreetMap: the map underneath is fetched from tile.openstreetmap.org, which sees the area you look at. It is on or off for every map in this library."
          @click="emit('streets', true)"
        >
          Streets
        </button>
      </div>
      <div class="panel stack">
        <button class="icon" title="Zoom in" aria-label="Zoom in" @click="zoomBy(1)">
          <TrackIcon name="plus" />
        </button>
        <button class="icon" title="Zoom out" aria-label="Zoom out" @click="zoomBy(-1)">
          <TrackIcon name="minus" />
        </button>
        <button class="icon" title="Fit everything" aria-label="Fit everything" @click="show(null)">
          <TrackIcon name="fit" />
        </button>
      </div>
    </div>

    <div
      v-if="tip"
      class="panel tip"
      :class="{ pinned: tip.pinned, below: tipAt.below }"
      :role="tip.pinned ? 'dialog' : 'tooltip'"
      :aria-label="tip.title"
      :style="{ left: `${tipAt.x}px`, top: `${tipAt.y}px`, '--rise': `${tip.rise}px` }"
    >
      <b>{{ tip.title }}</b>
      <button v-if="tip.pinned" class="icon shutter" aria-label="Close" @click="tip = null">
        <TrackIcon name="close" />
      </button>
      <div v-for="(l, k) in tip.lines()" :key="k" class="line">{{ l }}</div>
      <div v-if="tip.pinned && (tip.uuid || tip.time)" class="acts">
        <button v-if="tip.uuid" class="soft strong" @click="copy(tip.uuid)">
          <TrackIcon :name="copyIcon(tip.uuid)" /> {{ copyWord(tip.uuid) }}
        </button>
        <button v-if="tip.time" class="soft" @click="selection = { ...tip.time }">
          Select its time
        </button>
      </div>
    </div>

    <footer ref="bottom">
      <div v-if="streets" class="credit">
        ©
        <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener"
          >OpenStreetMap</a
        >
        contributors
      </div>
      <div v-if="doc.time" class="panel time">
        <div class="said">
          <div class="end-of">
            <small>{{ day(selection.start) }}</small><b>{{ clock(selection.start) }}</b>
          </div>
          <TrackIcon name="to" />
          <div class="end-of">
            <small>{{ day(selection.end) }}</small><b>{{ clock(selection.end) }}</b>
          </div>
          <div class="facts" :title="measured">
            <span>{{ far(held.metres) }}</span><span
              >{{ held.points.toLocaleString() }} points</span
            >
          </div>
          <span class="gap" />
          <div class="acts-of">
            <button class="soft" @click="show(selection)">Show on map</button>
            <button v-if="strip?.zoomedIn" class="soft" @click="strip?.zoomOut()">
              Whole time
            </button>
            <button v-else class="soft" @click="strip?.zoomToSelection()">Zoom timeline</button>
            <button class="soft" @click="selection = { ...doc.time }">Select all</button>
          </div>
        </div>
        <TrackTimes
          ref="strip"
          v-model="selection"
          :doc="doc"
          :colours="colours"
          :cursor="cursor"
          @hover="cursor = $event"
        />
      </div>
      <div v-else-if="doc.count" class="panel time none">
        None of its points has a time, so there is nothing to select by.
      </div>
    </footer>
  </div>
</template>

<style src="maplibre-gl/dist/maplibre-gl.css"></style>
<!-- MapLibre places these, outside the template, so they are not scoped. -->
<style>
.track-dot {
  width: 16px;
  height: 16px;
  border-radius: 50%;
  box-sizing: border-box;
  pointer-events: none;
  box-shadow: 0 1px 4px rgb(0 0 0 / 0.4);
}
.track-dot.from {
  background: var(--datalib-bg);
  border: 4.5px solid var(--datalib-accent);
}
.track-dot.to {
  background: var(--datalib-accent);
  border: 3px solid var(--datalib-bg);
}
.track-dot.here {
  width: 12px;
  height: 12px;
  background: var(--datalib-fg);
  border: 2.5px solid var(--datalib-bg);
}
</style>

<style scoped>
.page {
  position: absolute;
  inset: 0;
  overflow: hidden;
  container-type: inline-size;
  font: 13px/1.35 var(--datalib-font);
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  -webkit-font-smoothing: antialiased;
}
button {
  font: inherit;
  color: inherit;
  background: none;
  border: 0;
  padding: 0;
  cursor: pointer;
}
button:focus-visible {
  outline: 2px solid var(--datalib-accent);
  outline-offset: 1px;
}
button:disabled {
  cursor: default;
}
small {
  font-size: 11px;
  color: var(--datalib-muted);
}
.host {
  position: absolute;
  inset: 0;
}
.panel {
  background: color-mix(in srgb, var(--datalib-bg) 84%, transparent);
  -webkit-backdrop-filter: blur(20px) saturate(1.6);
  backdrop-filter: blur(20px) saturate(1.6);
  border-radius: 14px;
  box-shadow:
    0 0 0 0.5px rgb(0 0 0 / 0.14),
    0 1px 2px rgb(0 0 0 / 0.08),
    0 8px 28px rgb(0 0 0 / 0.14);
}
@media (prefers-color-scheme: dark) {
  .panel {
    box-shadow:
      0 0 0 0.5px rgb(255 255 255 / 0.16),
      0 8px 28px rgb(0 0 0 / 0.45);
  }
}
.icon {
  width: 32px;
  height: 32px;
  display: grid;
  place-items: center;
  border-radius: 9px;
  color: var(--datalib-muted);
  flex: none;
}
.icon:hover {
  background: var(--datalib-hover);
  color: var(--datalib-fg);
}
.soft {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 0 11px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--datalib-fg) 7%, transparent);
  font-weight: 500;
  font-size: 12px;
  white-space: nowrap;
  cursor: pointer;
  transition: background 0.12s;
}
.soft:hover {
  background: color-mix(in srgb, var(--datalib-fg) 13%, transparent);
}
.soft.strong {
  background: var(--datalib-accent);
  color: var(--datalib-on-accent);
}
.soft.strong:hover {
  background: color-mix(in srgb, var(--datalib-accent) 86%, var(--datalib-fg));
}
.gap {
  flex: 1;
}

.side {
  position: absolute;
  z-index: 2;
  top: 12px;
  left: 12px;
  width: 236px;
  max-height: calc(100% - 206px);
  display: flex;
  flex-direction: column;
}
.side header {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 9px 8px 9px 14px;
}
.title {
  flex: 1;
  min-width: 0;
}
.title strong {
  display: block;
  font-size: 14px;
  font-weight: 600;
  letter-spacing: -0.01em;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.list {
  overflow: auto;
  padding: 0 6px 6px;
  min-height: 0;
  scrollbar-width: none;
  mask-image: linear-gradient(#000 calc(100% - 18px), transparent);
}
h2 {
  font-size: 11px;
  font-weight: 600;
  color: var(--datalib-muted);
  margin: 8px 8px 3px;
}
.row {
  display: flex;
  align-items: center;
  border-radius: 9px;
}
.row:hover {
  background: var(--datalib-hover);
}
.row[aria-current] {
  background: color-mix(in srgb, var(--datalib-accent) 16%, transparent);
}
.pick {
  flex: 1;
  min-width: 0;
  display: flex;
  gap: 10px;
  align-items: center;
  text-align: left;
  padding: 5px 0 5px 8px;
}
.pick span {
  min-width: 0;
  font-weight: 500;
  overflow-wrap: anywhere;
}
.pick small {
  display: block;
  font-weight: 400;
  font-variant-numeric: tabular-nums;
}
.anchor {
  flex: none;
  width: 28px;
  height: 28px;
  display: grid;
  place-items: center;
  border-radius: 8px;
  opacity: 0.55;
}
.anchor:hover,
.anchor:focus-visible {
  opacity: 1;
  background: var(--datalib-hover);
}
.row svg {
  color: var(--datalib-muted);
}
.row i {
  flex: none;
  width: 4px;
  height: 28px;
  margin: 0 6px;
  border-radius: 2px;
  background: var(--c);
  transition: opacity 0.15s;
}
.row i.route {
  background: radial-gradient(circle, var(--c) 1.7px, transparent 2px) 0 0 / 4px 7px;
}
.row.quiet i.track {
  opacity: 0.4;
}

.controls {
  position: absolute;
  z-index: 1;
  top: 12px;
  right: 12px;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 10px;
}
.segments {
  display: flex;
  padding: 3px;
  border-radius: 11px;
}
.segments button {
  height: 26px;
  padding: 0 12px;
  border-radius: 8px;
  font-size: 12px;
  font-weight: 500;
  color: var(--datalib-muted);
}
.segments button[aria-pressed="true"] {
  background: var(--datalib-accent);
  color: var(--datalib-on-accent);
}
.stack {
  display: flex;
  flex-direction: column;
  padding: 2px;
  border-radius: 11px;
}

.tip {
  position: absolute;
  z-index: 3;
  transform: translate(-50%, calc(-100% - var(--rise)));
  box-sizing: border-box;
  width: max-content;
  max-width: 300px;
  padding: 10px 14px;
  pointer-events: none;
  border-radius: 12px;
}
.tip.below {
  transform: translate(-50%, 18px);
}
.tip b {
  font-weight: 600;
}
.tip .line {
  margin-top: 2px;
  font-size: 12px;
  color: var(--datalib-muted);
  font-variant-numeric: tabular-nums;
}
.tip.pinned {
  pointer-events: auto;
  user-select: text;
  padding-right: 40px;
}
.shutter {
  position: absolute;
  top: 4px;
  right: 4px;
  width: 28px;
  height: 28px;
}
.acts {
  display: flex;
  gap: 6px;
  align-items: center;
  margin: 10px -26px 2px 0;
}

footer {
  position: absolute;
  z-index: 1;
  left: 12px;
  right: 12px;
  bottom: 12px;
  pointer-events: none;
}
footer > * {
  pointer-events: auto;
}
.credit a {
  color: inherit;
}
.credit {
  width: fit-content;
  margin: 0 0 6px auto;
  padding: 2px 8px;
  border-radius: 7px;
  font-size: 11px;
  background: color-mix(in srgb, var(--datalib-bg) 84%, transparent);
}
.time {
  padding: 10px 0 6px;
}
.time.none {
  padding: 14px 18px;
  color: var(--datalib-muted);
}
.said {
  display: flex;
  align-items: center;
  gap: 6px 14px;
  padding: 0 16px 8px;
  flex-wrap: wrap;
}
.said > svg {
  color: var(--datalib-faint);
}
.end-of small {
  display: block;
}
.end-of b {
  font-size: 17px;
  font-weight: 600;
  letter-spacing: -0.02em;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.facts {
  display: flex;
  flex-direction: column;
  margin-left: 4px;
  padding-left: 16px;
  border-left: 1px solid color-mix(in srgb, var(--datalib-fg) 12%, transparent);
  font-size: 12px;
  color: var(--datalib-muted);
  font-variant-numeric: tabular-nums;
}
.acts-of {
  display: flex;
  gap: 6px;
}
@container (max-width: 640px) {
  .facts {
    display: none;
  }
  .side {
    max-width: calc(100% - 150px);
  }
}
</style>
