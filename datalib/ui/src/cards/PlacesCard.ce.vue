<script setup lang="ts">
// The places map as a card: a search's located rows counted in H3 cells,
// at a resolution that keeps a few hundred cells on screen. Panning and
// zooming redraw the cells in hand at once; new counts are fetched only
// when the view leaves what they cover or wants another resolution.
// Double-clicking a cell opens the search narrowed to it. What the card
// decides is in `placesMap.ts`; this file draws and listens.
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue";
import type { CellsResponse, MapCell } from "@/api";
import { subscribeLive } from "@/live";
import { basemapOn, loadBasemap, loadOutlines, setBasemap } from "./basemap";
import { useApi } from "./cardApi";
import { isBrowserClick } from "./chatLink";
import {
  bboxTerm,
  clampView,
  coarserPart,
  decodeState,
  encodeState,
  fillAlpha,
  fitCells,
  graticuleStep,
  isDarkColor,
  panBy,
  placeTerm,
  project,
  shortCount,
  stillAnswers,
  tilesInView,
  toScreen,
  unwrapped,
  viewBox,
  withTerm,
  worldCopies,
  worldSize,
  zoomAt,
  type View,
  type WorldLine,
  type WorldOutlines,
} from "./placesMap";
import type { CardCtx } from "./types";

const props = defineProps<{ ctx: CardCtx; opts: { q?: string } }>();
const api = useApi();

const saved = decodeState(props.ctx.initialState);
const query = ref(props.ctx.initialState ? saved.q : (props.opts.q ?? ""));
const applied = ref(query.value);
const detail = ref(saved.detail);

const answer = shallowRef<CellsResponse | null>(null);
/// What the cells in hand were fetched for, so a new search or detail
/// never reuses them.
let answerKey = "";
const loading = ref(false);
const loadError = ref<string | null>(null);
const hovered = shallowRef<MapCell | null>(null);
const tip = ref<{ x: number; y: number } | null>(null);
const samples = new Map<string, string[] | null>();
const sample = ref<string[] | null>(null);

const wrap = ref<HTMLElement | null>(null);
const canvas = ref<HTMLCanvasElement | null>(null);
let view: View = saved.view ?? { lng: 0, lat: 20, zoom: 1 };
// The view follows the data until a person pans or zooms; then it is
// theirs, until they press Fit.
let autoFit = saved.view === null;
let fitsLeft = 4;
const dark = window.matchMedia("(prefers-color-scheme: dark)");

function size(): [number, number] {
  const c = canvas.value;
  const dpr = window.devicePixelRatio || 1;
  return c ? [c.width / dpr, c.height / dpr] : [0, 0];
}

// --- the title, the help, the state -----------------------------------
function retitle() {
  props.ctx.setTitle(applied.value ? `Places: ${applied.value}` : "Places");
}
retitle();
props.ctx.setHelp(`
<p>Where a search's rows are, on a map: every row with a location (a
geotagged photo, for one) counted in the <a href="https://h3geo.org">H3</a>
hexagon it falls in. The hexagons are as small as keeps a few hundred of
them on screen, and get smaller as you zoom in; <b>Finer</b> and
<b>Coarser</b> move that by a step.</p>
<p>The search bar takes the search's grammar. Free text places its best
matches, not every mention.</p>
<p>The land, lakes and borders come with the app, from Natural Earth, and
need no network.</p>
<p>With <b>OpenStreetMap</b> on, the map underneath is OpenStreetMap's:
the app fetches the tiles for what you look at from tile.openstreetmap.org,
which sees that area, and keeps them a week. Turn it off and the app
fetches nothing; the switch holds for every map in this library.</p>
<p>Drag to pan, scroll or pinch to zoom, <b>Fit</b> to see everything.
Hover a hexagon to see what is in it; double-click it to open the search
narrowed to it (<code>place:&lt;cell&gt;</code>), with a modifier key in a
new tab. <b>Search this area</b> opens the search narrowed to what the map
shows (<code>bbox:west,south,east,north</code>).</p>
`);

function saveState() {
  props.ctx.host.setState(
    encodeState({ q: applied.value, view: autoFit ? null : view, detail: detail.value }),
  );
}

// --- loading -------------------------------------------------------------
let inflight: AbortController | null = null;
let fetchTimer: ReturnType<typeof setTimeout> | null = null;

function keyNow(): string {
  return JSON.stringify([applied.value, detail.value]);
}

/// Fetch new counts if the cells in hand do not answer the view, after
/// the view has held still a moment.
function want(now = false) {
  const [w, h] = size();
  if (w <= 0 || h <= 0) return;
  const box = viewBox(view, w, h);
  const a = answer.value;
  if (a && answerKey === keyNow() && stillAnswers(a, box)) {
    if (fetchTimer) clearTimeout(fetchTimer);
    return;
  }
  if (fetchTimer) clearTimeout(fetchTimer);
  fetchTimer = setTimeout(() => void load(), now ? 0 : 120);
}

async function load() {
  const [w, h] = size();
  if (w <= 0 || h <= 0) return;
  inflight?.abort();
  const abort = new AbortController();
  inflight = abort;
  loading.value = true;
  const key = keyNow();
  try {
    const got = await api.fetchCells(
      applied.value,
      viewBox(view, w, h),
      detail.value,
      abort.signal,
    );
    if (abort.signal.aborted) return;
    answer.value = got;
    answerKey = key;
    loadError.value = null;
    if (autoFit && fitsLeft > 0) {
      fitsLeft--;
      const fit = fitCells(got.cells, w, h);
      if (fit && Math.abs(fit.zoom - view.zoom) > 0.25) {
        view = fit;
        want(true);
      } else if (fit) {
        view = fit;
      }
    }
    hovered.value = null;
    tip.value = null;
    schedule();
  } catch (e) {
    if ((e as { name?: string }).name === "AbortError") return;
    loadError.value = (e as Error).message;
  } finally {
    if (inflight === abort) loading.value = false;
  }
}

let debounce: ReturnType<typeof setTimeout> | null = null;
watch(query, (q) => {
  if (debounce) clearTimeout(debounce);
  debounce = setTimeout(() => apply(q), 350);
});

function apply(q: string) {
  if (debounce) clearTimeout(debounce);
  if (q === applied.value) return;
  applied.value = q;
  samples.clear();
  retitle();
  saveState();
  want(true);
}

function setDetail(d: number) {
  detail.value = Math.max(-3, Math.min(3, d));
  saveState();
  want(true);
}

function refit() {
  autoFit = true;
  fitsLeft = 4;
  const [w, h] = size();
  const fit = answer.value ? fitCells(answer.value.cells, w, h) : null;
  view = fit ?? { lng: 0, lat: 20, zoom: 1 };
  saveState();
  schedule();
  want(true);
}

function openSearch(q: string, ev?: MouseEvent) {
  const source = `searchView(${JSON.stringify({ q })})`;
  if (ev && isBrowserClick(ev)) {
    window.open(props.ctx.host.hrefFor(source), "_blank", "noopener");
    return;
  }
  props.ctx.host.openCards(source);
}

function searchThisArea(ev: MouseEvent) {
  const [w, h] = size();
  openSearch(withTerm(applied.value, bboxTerm(viewBox(view, w, h))), ev);
}

// --- drawing -------------------------------------------------------------
let frame = 0;
function schedule() {
  if (frame) return;
  frame = requestAnimationFrame(() => {
    frame = 0;
    draw();
  });
}

function css(name: string, fallback: string): string {
  const v = wrap.value ? getComputedStyle(wrap.value).getPropertyValue(name).trim() : "";
  return v || fallback;
}

/// Each cell's corners on screen, at the copy of the world nearest the
/// view's centre.
function screenCorners(c: MapCell, w: number, h: number): [number, number][] {
  const world = worldSize(view.zoom);
  const [cx] = toScreen(view, w, h, c.lng, c.lat);
  const shift = Math.round((w / 2 - cx) / world) * world;
  return unwrapped(c).map(([lat, lng]) => {
    const [x, y] = toScreen(view, w, h, lng, lat);
    return [x + shift, y];
  });
}

function draw() {
  const c = canvas.value;
  if (!c) return;
  const g = c.getContext("2d");
  if (!g) return;
  const dpr = window.devicePixelRatio || 1;
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  const [w, h] = size();
  g.clearRect(0, 0, w, h);
  drawOutlines(g, w, h);
  drawTiles(g, w, h);
  drawGraticule(g, w, h);
  const cells = answer.value?.cells ?? [];
  if (cells.length === 0) return;
  const accent = css("--datalib-accent", "#2563eb");
  const fg = css("--datalib-fg", dark.matches ? "#eee" : "#1a1a1a");
  const bg = css("--datalib-bg", dark.matches ? "#111" : "#fff");
  const most = cells.reduce((m, x) => Math.max(m, x.count), 1);
  g.lineJoin = "round";
  for (const cell of cells) {
    const pts = screenCorners(cell, w, h);
    if (pts.every(([x]) => x < 0) || pts.every(([x]) => x > w)) continue;
    if (pts.every(([, y]) => y < 0) || pts.every(([, y]) => y > h)) continue;
    g.beginPath();
    pts.forEach(([x, y], i) => (i ? g.lineTo(x, y) : g.moveTo(x, y)));
    g.closePath();
    g.globalAlpha = fillAlpha(cell.count, most);
    g.fillStyle = accent;
    g.fill();
    g.globalAlpha = 0.9;
    g.lineWidth = cell === hovered.value ? 2.5 : 1;
    g.strokeStyle = cell === hovered.value ? fg : accent;
    g.stroke();
  }
  g.globalAlpha = 1;
  // A count goes where the cell is wide enough to hold it.
  g.font = `600 12px ${css("--datalib-font", "system-ui, sans-serif")}`;
  g.textAlign = "center";
  g.textBaseline = "middle";
  for (const cell of cells) {
    const pts = screenCorners(cell, w, h);
    const xs = pts.map(([x]) => x);
    const width = Math.max(...xs) - Math.min(...xs);
    const label = shortCount(cell.count);
    if (width < g.measureText(label).width + 10) continue;
    const cx = xs.reduce((a, b) => a + b, 0) / xs.length;
    const cy = pts.reduce((a, [, y]) => a + y, 0) / pts.length;
    if (cx < 0 || cx > w || cy < 0 || cy > h) continue;
    g.lineWidth = 3;
    g.strokeStyle = bg;
    g.strokeText(label, cx, cy);
    g.fillStyle = fg;
    g.fillText(label, cx, cy);
  }
}

// --- the basemap ----------------------------------------------------------
const basemapError = ref<string | null>(null);
const world = shallowRef<WorldOutlines | null>(null);

/// The outlines the app carries: land, then lakes and the borders between
/// countries once there is room for them. Under the tiles, so they show
/// wherever a tile is off, missing or still on its way.
function drawOutlines(g: CanvasRenderingContext2D, w: number, h: number) {
  const o = world.value;
  if (!o) return;
  const k = 2 ** view.zoom;
  const [cx, cy] = project(view.lng, view.lat, view.zoom);
  const ox = w / 2 - cx;
  const oy = h / 2 - cy;
  const copies = worldCopies(view, w);
  const trace = (lines: WorldLine[], close: boolean) => {
    g.beginPath();
    for (const c of copies) {
      for (const l of lines) {
        if ((l.maxX + c) * k + ox < 0 || (l.minX + c) * k + ox > w) continue;
        if (l.maxY * k + oy < 0 || l.minY * k + oy > h) continue;
        const xy = l.xy;
        g.moveTo((xy[0] + c) * k + ox, xy[1] * k + oy);
        for (let i = 2; i < xy.length; i += 2) g.lineTo((xy[i] + c) * k + ox, xy[i + 1] * k + oy);
        if (close) g.closePath();
      }
    }
  };
  const fg = css("--datalib-fg", dark.matches ? "#eee" : "#1a1a1a");
  const bg = css("--datalib-bg", dark.matches ? "#111" : "#fff");
  g.save();
  g.lineJoin = "round";
  g.strokeStyle = fg;
  g.lineWidth = 0.75;
  trace(view.zoom < 3 ? o.land110 : o.land50, true);
  g.fillStyle = fg;
  g.globalAlpha = 0.1;
  g.fill("evenodd");
  g.globalAlpha = 0.35;
  g.stroke();
  if (view.zoom >= 2) {
    trace(o.lakes50, true);
    g.fillStyle = bg;
    g.globalAlpha = 1;
    g.fill("evenodd");
    g.globalAlpha = 0.25;
    g.stroke();
    trace(o.borders50, false);
    g.globalAlpha = 0.3;
    g.setLineDash([4, 3]);
    g.stroke();
  }
  g.restore();
}

async function toggleBasemap() {
  try {
    await setBasemap(!basemapOn.value);
    basemapError.value = null;
  } catch (e) {
    basemapError.value = (e as Error).message;
  }
}

// A tile the server refused while the switch was off is asked for again
// once it is back on.
watch(basemapOn, (on) => {
  if (on) tiles.clear();
  schedule();
});

/// The tiles this card has asked for, oldest use first; `null` is one the
/// server could not give, not asked for again.
const tiles = new Map<string, HTMLImageElement | null>();
const MOST_TILES = 600;
const TILE_COARSER = 4;
let tileTimer: ReturnType<typeof setTimeout> | null = null;

/// The tile if it has arrived, marked as just used; when `ask`, asked
/// for if it has not been.
function tile(z: number, x: number, y: number, ask: boolean): HTMLImageElement | null {
  const key = `${z}/${x}/${y}`;
  const got = tiles.get(key);
  if (got !== undefined) {
    tiles.delete(key);
    tiles.set(key, got);
    return got && got.complete && got.naturalWidth > 0 ? got : null;
  }
  if (!ask) return null;
  const img = new Image();
  img.decoding = "async";
  img.onload = () => schedule();
  img.onerror = () => tiles.set(key, null);
  img.src = `/api/map_tiles/${key}`;
  tiles.set(key, img);
  while (tiles.size > MOST_TILES) tiles.delete(tiles.keys().next().value!);
  return null;
}

/// Ask for the view's tiles once it has held still a moment, so a zoom
/// through many levels fetches only where it stops.
function askTiles() {
  if (tileTimer) clearTimeout(tileTimer);
  tileTimer = setTimeout(() => {
    const [w, h] = size();
    for (const t of tilesInView(view, w, h, window.devicePixelRatio || 1))
      tile(t.z, t.x, t.y, true);
  }, 150);
}

function drawTiles(g: CanvasRenderingContext2D, w: number, h: number) {
  if (basemapOn.value !== true) return;
  g.save();
  g.fillStyle = css("--datalib-bg", dark.matches ? "#111" : "#fff");
  g.filter = isDarkColor(String(g.fillStyle))
    ? "invert(1) hue-rotate(180deg) brightness(0.75) contrast(0.85)"
    : "saturate(0.6)";
  for (const t of tilesInView(view, w, h, window.devicePixelRatio || 1)) {
    // A hair over, so neighbours meet without a seam.
    const size = t.size + 0.5;
    const img = tile(t.z, t.x, t.y, false);
    if (img) {
      g.drawImage(img, t.sx, t.sy, size, size);
      continue;
    }
    for (let up = 1; up <= Math.min(TILE_COARSER, t.z); up++) {
      const c = coarserPart(t, up);
      const coarse = tile(c.z, c.x, c.y, false);
      if (coarse) {
        g.drawImage(coarse, c.px, c.py, c.part, c.part, t.sx, t.sy, size, size);
        break;
      }
    }
  }
  g.restore();
  askTiles();
}

function drawGraticule(g: CanvasRenderingContext2D, w: number, h: number) {
  const step = graticuleStep(view.zoom);
  const box = viewBox(view, w, h);
  g.strokeStyle = css("--datalib-border", "#8884");
  g.fillStyle = css("--datalib-muted", "#888");
  g.lineWidth = 1;
  g.globalAlpha = 0.8;
  g.font = `10px ${css("--datalib-font", "system-ui, sans-serif")}`;
  g.textAlign = "left";
  g.textBaseline = "top";
  const decimals = Math.max(0, -Math.floor(Math.log10(step)));
  g.beginPath();
  for (let lng = Math.ceil(box.west / step) * step; lng <= box.east; lng += step) {
    const [x] = toScreen(view, w, h, lng, view.lat);
    g.moveTo(Math.round(x) + 0.5, 0);
    g.lineTo(Math.round(x) + 0.5, h);
    const shown = ((((lng + 180) % 360) + 360) % 360) - 180;
    g.fillText(`${shown.toFixed(decimals)}°`, x + 3, 3);
  }
  for (let lat = Math.ceil(box.south / step) * step; lat <= box.north; lat += step) {
    const [, y] = toScreen(view, w, h, view.lng, lat);
    g.moveTo(0, Math.round(y) + 0.5);
    g.lineTo(w, Math.round(y) + 0.5);
    g.fillText(`${lat.toFixed(decimals)}°`, 3, y + 3);
  }
  g.stroke();
  g.globalAlpha = 1;
}

function resize() {
  const c = canvas.value;
  const box = wrap.value;
  if (!c || !box) return;
  const dpr = window.devicePixelRatio || 1;
  const { width, height } = box.getBoundingClientRect();
  c.width = Math.max(1, Math.round(width * dpr));
  c.height = Math.max(1, Math.round(height * dpr));
  c.style.width = `${width}px`;
  c.style.height = `${height}px`;
  schedule();
  want();
}

/// A person moved the map: from now on the view is theirs.
function moved(next: View) {
  view = next;
  autoFit = false;
  schedule();
  want();
  saveSoon();
}

let saveTimer: ReturnType<typeof setTimeout> | null = null;
function saveSoon() {
  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(saveState, 400);
}

// --- pointer -------------------------------------------------------------
let drag: { x: number; y: number; view: View; moved: boolean } | null = null;

function local(ev: MouseEvent): [number, number] {
  const rect = canvas.value!.getBoundingClientRect();
  return [ev.clientX - rect.left, ev.clientY - rect.top];
}

function onPointerDown(ev: PointerEvent) {
  if (ev.button !== 0) return;
  const [x, y] = local(ev);
  drag = { x, y, view, moved: false };
  canvas.value?.setPointerCapture(ev.pointerId);
}

function onPointerMove(ev: PointerEvent) {
  const [x, y] = local(ev);
  if (drag) {
    const dx = x - drag.x;
    const dy = y - drag.y;
    if (Math.abs(dx) + Math.abs(dy) > 3) drag.moved = true;
    if (drag.moved) {
      const [w, h] = size();
      hovered.value = null;
      tip.value = null;
      moved(panBy(drag.view, w, h, dx, dy));
      return;
    }
  }
  hover(x, y);
}

function onPointerUp(ev: PointerEvent) {
  drag = null;
  canvas.value?.releasePointerCapture(ev.pointerId);
}

function onDblClick(ev: MouseEvent) {
  const [x, y] = local(ev);
  const cell = cellAt(x, y);
  if (cell) {
    openSearch(withTerm(applied.value, placeTerm(cell.cell)), ev);
    return;
  }
  const [w, h] = size();
  moved(zoomAt(view, w, h, x, y, 1));
}

function onLeave() {
  if (drag) return;
  hovered.value = null;
  tip.value = null;
  schedule();
}

function onWheel(ev: WheelEvent) {
  ev.preventDefault();
  const [x, y] = local(ev);
  const [w, h] = size();
  // A pinch arrives as a wheel with ctrl held and small deltas.
  const rate = ev.ctrlKey ? 0.01 : 0.002;
  const lines = ev.deltaMode === 1 ? 16 : 1;
  moved(zoomAt(view, w, h, x, y, -ev.deltaY * lines * rate));
  hover(x, y);
}

function inside(pts: [number, number][], x: number, y: number): boolean {
  let hit = false;
  for (let i = 0, j = pts.length - 1; i < pts.length; j = i++) {
    const [xi, yi] = pts[i];
    const [xj, yj] = pts[j];
    if (yi > y !== yj > y && x < ((xj - xi) * (y - yi)) / (yj - yi) + xi) hit = !hit;
  }
  return hit;
}

function cellAt(x: number, y: number): MapCell | null {
  const [w, h] = size();
  for (const cell of answer.value?.cells ?? []) {
    if (inside(screenCorners(cell, w, h), x, y)) return cell;
  }
  return null;
}

function hover(x: number, y: number) {
  const cell = cellAt(x, y);
  if (cell !== hovered.value) {
    hovered.value = cell;
    schedule();
    if (cell) loadSample(cell.cell);
  }
  tip.value = cell ? { x, y } : null;
}

let sampleTimer: ReturnType<typeof setTimeout> | null = null;
function loadSample(cell: string) {
  if (sampleTimer) clearTimeout(sampleTimer);
  const key = `${applied.value}\n${cell}`;
  sample.value = samples.get(key) ?? null;
  if (samples.has(key)) return;
  sampleTimer = setTimeout(async () => {
    try {
      const r = await api.fetchSearch(withTerm(applied.value, placeTerm(cell)), 4, undefined, {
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
  const a = answer.value;
  if (!a) return "";
  const parts = [
    `${a.total.toLocaleString()} located ${a.total === 1 ? "row" : "rows"}`,
    `${a.cells.length.toLocaleString()} cells`,
    `resolution ${a.resolution}`,
  ];
  if (a.ranked) parts.push("free text: best matches only");
  return parts.join(" · ");
});

// --- lifecycle -----------------------------------------------------------
let observer: ResizeObserver | null = null;
let unsubscribeLive: (() => void) | null = null;
const onScheme = () => schedule();
onMounted(() => {
  observer = new ResizeObserver(resize);
  if (wrap.value) observer.observe(wrap.value);
  resize();
  view = clampView(view);
  dark.addEventListener("change", onScheme);
  want(true);
  loadBasemap().catch((e: unknown) => {
    basemapError.value = (e as Error).message;
  });
  loadOutlines().then(
    (o) => {
      world.value = o;
      schedule();
    },
    (e: unknown) => {
      basemapError.value = (e as Error).message;
    },
  );
  unsubscribeLive = subscribeLive(
    {
      root: (e) => {
        if (e.kind === "index_changed") {
          answerKey = "";
          samples.clear();
          want(true);
        }
      },
      resync: () => {
        answerKey = "";
        want(true);
      },
    },
    { onScreen: wrap.value ?? undefined },
  );
});
onBeforeUnmount(() => {
  observer?.disconnect();
  unsubscribeLive?.();
  dark.removeEventListener("change", onScheme);
  inflight?.abort();
  if (frame) cancelAnimationFrame(frame);
  for (const t of [debounce, fetchTimer, sampleTimer, saveTimer, tileTimer]) if (t) clearTimeout(t);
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
    <div ref="wrap" class="places-canvas-wrap">
      <canvas
        ref="canvas"
        :class="{ 'places-pointer': hovered }"
        @pointerdown="onPointerDown"
        @pointermove="onPointerMove"
        @pointerup="onPointerUp"
        @dblclick="onDblClick"
        @pointerleave="onLeave"
        @wheel="onWheel"
      />
      <div v-if="hovered && tip" class="places-tip" :style="tipStyle">
        <div class="places-tip-title">
          {{ hovered.count.toLocaleString() }} {{ hovered.count === 1 ? "row" : "rows" }}
        </div>
        <ul v-if="sample && sample.length" class="places-tip-list">
          <li v-for="(t, i) in sample" :key="i">{{ t }}</li>
        </ul>
        <div v-else-if="sample === null" class="places-muted">loading…</div>
        <div class="places-tip-meta">
          {{ hovered.cell }} · {{ hovered.lat.toFixed(4) }}, {{ hovered.lng.toFixed(4) }} ·
          double-click to search it
        </div>
      </div>
      <div v-if="answer && answer.total === 0 && !loading" class="places-empty">
        <p>Nothing this search holds has a location here.</p>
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
.places-canvas-wrap canvas {
  display: block;
  touch-action: none;
  cursor: grab;
}
.places-canvas-wrap canvas.places-pointer {
  cursor: pointer;
}
.places-tip {
  position: absolute;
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
