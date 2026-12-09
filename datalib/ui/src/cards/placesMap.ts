// The places map's decisions, as pure functions over values: Web
// Mercator in and out, the box the screen shows, whether the cells in
// hand still answer it, how a cell is coloured and labelled, and the
// searches the card opens. The card (PlacesCard.ce.vue) draws and listens.

import type { CellsResponse, MapCell } from "@/api";

/// Pixels across the whole world at zoom 0, as web maps count them.
const TILE = 256;
export const MAX_LAT = 85.05112878;
export const MIN_ZOOM = 0;
export const MAX_ZOOM = 22;

/// Where the map is: its centre in degrees and its zoom.
export type View = { lng: number; lat: number; zoom: number };

export type Box = { west: number; south: number; east: number; north: number };

export function worldSize(zoom: number): number {
  return TILE * 2 ** zoom;
}

/// A point to pixels on the whole world at `zoom`, x from the
/// antimeridian eastward, y from the top.
export function project(lng: number, lat: number, zoom: number): [number, number] {
  const size = worldSize(zoom);
  const phi = (Math.max(-MAX_LAT, Math.min(MAX_LAT, lat)) * Math.PI) / 180;
  const x = ((lng + 180) / 360) * size;
  const y = (0.5 - Math.log(Math.tan(Math.PI / 4 + phi / 2)) / (2 * Math.PI)) * size;
  return [x, y];
}

export function unproject(x: number, y: number, zoom: number): [number, number] {
  const size = worldSize(zoom);
  const lng = (x / size) * 360 - 180;
  const n = Math.PI - (2 * Math.PI * y) / size;
  const lat = (180 / Math.PI) * Math.atan(Math.sinh(n));
  return [lng, lat];
}

/// A point to the screen of a `w`×`h` map at `v`.
export function toScreen(
  v: View,
  w: number,
  h: number,
  lng: number,
  lat: number,
): [number, number] {
  const [cx, cy] = project(v.lng, v.lat, v.zoom);
  const [x, y] = project(lng, lat, v.zoom);
  return [x - cx + w / 2, y - cy + h / 2];
}

export function toLngLat(v: View, w: number, h: number, sx: number, sy: number): [number, number] {
  const [cx, cy] = project(v.lng, v.lat, v.zoom);
  return unproject(cx + sx - w / 2, cy + sy - h / 2, v.zoom);
}

export function clampView(v: View): View {
  const zoom = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, v.zoom));
  const lng = v.lng >= -180 && v.lng <= 180 ? v.lng : ((((v.lng + 180) % 360) + 360) % 360) - 180;
  return { lng, lat: Math.max(-MAX_LAT, Math.min(MAX_LAT, v.lat)), zoom };
}

/// Move the map by a drag of (dx, dy) pixels.
export function panBy(v: View, w: number, h: number, dx: number, dy: number): View {
  const [lng, lat] = toLngLat(v, w, h, w / 2 - dx, h / 2 - dy);
  return clampView({ ...v, lng, lat });
}

/// Zoom by `delta` levels keeping the point under (sx, sy) where it is.
export function zoomAt(v: View, w: number, h: number, sx: number, sy: number, delta: number): View {
  const [lng, lat] = toLngLat(v, w, h, sx, sy);
  const zoomed = clampView({ ...v, zoom: v.zoom + delta });
  // Put (lng, lat) back under the pointer at the new zoom.
  const [px, py] = toScreen(zoomed, w, h, lng, lat);
  return panBy(zoomed, w, h, sx - px, sy - py);
}

/// The box the screen shows. Its west and east are not wrapped: a map
/// panned across the antimeridian has an east past 180.
export function viewBox(v: View, w: number, h: number): Box {
  const [west, north] = toLngLat(v, w, h, 0, 0);
  const [east, south] = toLngLat(v, w, h, w, h);
  if (east - west >= 360) return { west: -180, south, east: 180, north };
  return { west, south, east, north };
}

const EARTH_RADIUS_KM = 6371.007180918475;

/// The box's area on the sphere, as the server measures it to pick a
/// resolution (`datalib_h3::LatLngBox::area_km2`).
export function boxAreaKm2(b: Box): number {
  const width = (Math.min(360, Math.max(0, b.east - b.west)) * Math.PI) / 180;
  const s = (Math.max(-90, b.south) * Math.PI) / 180;
  const n = (Math.min(90, b.north) * Math.PI) / 180;
  return EARTH_RADIUS_KM * EARTH_RADIUS_KM * width * Math.max(0, Math.sin(n) - Math.sin(s));
}

/// Whether `answer`, fetched for the same search and detail, still
/// answers the box the screen shows: the box lies inside what it covered
/// (by any whole turn of the globe) and would pick the same resolution.
export function stillAnswers(answer: CellsResponse, box: Box): boolean {
  const area = boxAreaKm2(box);
  const [lo, hi] = answer.holds_km2;
  if (!(area > lo && area <= hi)) return false;
  const [w, s, e, n] = answer.covered;
  if (box.south < s || box.north > n) return false;
  for (const turn of [-360, 0, 360]) {
    if (box.west + turn >= w && box.east + turn <= e) return true;
  }
  return false;
}

/// The view that shows every cell, or null when there are none.
export function fitCells(cells: MapCell[], w: number, h: number, pad = 32): View | null {
  if (cells.length === 0 || w <= 0 || h <= 0) return null;
  let [west, east, south, north] = [Infinity, -Infinity, Infinity, -Infinity];
  for (const c of cells) {
    for (const [lat, lng] of unwrapped(c)) {
      west = Math.min(west, lng);
      east = Math.max(east, lng);
      south = Math.min(south, lat);
      north = Math.max(north, lat);
    }
  }
  // Fit at zoom 0, then scale up by how much room there is.
  const [x0, y1] = project(west, south, 0);
  const [x1, y0] = project(east, north, 0);
  const spanX = Math.max(x1 - x0, 1e-9);
  const spanY = Math.max(y1 - y0, 1e-9);
  const zoom = Math.log2(Math.min((w - 2 * pad) / spanX, (h - 2 * pad) / spanY));
  const [lng, lat] = unproject((x0 + x1) / 2, (y0 + y1) / 2, 0);
  return clampView({ lng, lat, zoom: Math.min(zoom, 17) });
}

/// A cell's corners as `[lat, lng]`, with longitudes kept within half a
/// turn of its centre, so a cell across the antimeridian is drawn whole.
export function unwrapped(c: MapCell): [number, number][] {
  return c.boundary.map(([lat, lng]) => {
    let l = lng;
    while (l - c.lng > 180) l -= 360;
    while (l - c.lng < -180) l += 360;
    return [lat, l];
  });
}

/// How strongly a cell is filled: by the log of its count against the
/// fullest cell's, never so faint it cannot be seen.
export function fillAlpha(count: number, most: number): number {
  if (most <= 1) return 0.55;
  return 0.18 + 0.62 * (Math.log(count) / Math.log(most));
}

/// A count as a cell shows it: 1,234 then 12k then 1.2M.
export function shortCount(n: number): string {
  if (n < 10_000) return n.toLocaleString();
  if (n < 1_000_000) return `${Math.round(n / 1000)}k`;
  return `${(n / 1_000_000).toFixed(1)}M`;
}

/// The spacing in degrees of the latitude and longitude lines, so they
/// sit at least `minPx` apart on screen.
export function graticuleStep(zoom: number, minPx = 90): number {
  const pxPerDegree = worldSize(zoom) / 360;
  const steps = [30, 10, 5, 2, 1, 0.5, 0.2, 0.1, 0.05, 0.02, 0.01, 0.005, 0.002, 0.001];
  let pick = steps[0];
  for (const s of steps) if (s * pxPerDegree >= minPx) pick = s;
  return pick;
}

/// The finest zoom OpenStreetMap's tiles come in (`http/src/map_tiles.rs`).
export const MAX_TILE_ZOOM = 19;

/// A basemap tile and where it goes: `z/x/y` as the tile server names it
/// (`x` wrapped into the world), at (sx, sy) on screen, `size` pixels
/// square.
export type PlacedTile = { z: number; x: number; y: number; sx: number; sy: number; size: number };

/// The tiles that cover a `w`×`h` map at `v`, at the tile zoom nearest
/// the view's, sharpened by `dpr` so a high-density screen gets tiles
/// drawn at no more than their own size.
export function tilesInView(v: View, w: number, h: number, dpr = 1): PlacedTile[] {
  const z = Math.max(0, Math.min(MAX_TILE_ZOOM, Math.round(v.zoom + Math.log2(dpr))));
  const n = 2 ** z;
  const size = TILE * 2 ** (v.zoom - z);
  const [cx, cy] = project(v.lng, v.lat, v.zoom);
  const left = cx - w / 2;
  const top = cy - h / 2;
  const out: PlacedTile[] = [];
  for (let ty = Math.max(0, Math.floor(top / size)); ty < n && ty * size < top + h; ty++) {
    for (let tx = Math.floor(left / size); tx * size < left + w; tx++) {
      out.push({
        z,
        x: ((tx % n) + n) % n,
        y: ty,
        sx: tx * size - left,
        sy: ty * size - top,
        size,
      });
    }
  }
  return out;
}

/// Where a tile `up` zooms coarser holds `t`'s square: the coarser
/// tile's numbers and the part of it, in its own pixels, to draw. What
/// the map shows while a finer tile is still on its way.
export function coarserPart(
  t: { z: number; x: number; y: number },
  up: number,
): { z: number; x: number; y: number; px: number; py: number; part: number } {
  const k = 2 ** up;
  const part = TILE / k;
  return {
    z: t.z - up,
    x: Math.floor(t.x / k),
    y: Math.floor(t.y / k),
    px: (t.x % k) * part,
    py: (t.y % k) * part,
    part,
  };
}

/// The offline basemap as `basemap/natural_earth.json` holds it: each
/// layer's rings or lines, a first point then steps, in `1/scale` degrees
/// (`scripts/natural_earth_basemap.py`).
export type Outlines = {
  scale: number;
  layers: { land110: number[][]; land50: number[][]; lakes50: number[][]; borders50: number[][] };
};

/// A ring or line in pixels on the whole world at zoom 0, interleaved
/// x and y, with the box it fills there, so a frame only scales it and
/// skips the ones off screen.
export type WorldLine = {
  xy: Float64Array;
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
};

export type WorldOutlines = Record<keyof Outlines["layers"], WorldLine[]>;

export function decodeLine(enc: number[], scale: number): [number, number][] {
  const out: [number, number][] = [];
  let x = 0;
  let y = 0;
  for (let i = 0; i + 1 < enc.length; i += 2) {
    x += enc[i];
    y += enc[i + 1];
    out.push([x / scale, y / scale]);
  }
  return out;
}

export function toWorld(o: Outlines): WorldOutlines {
  const line = (enc: number[]): WorldLine => {
    const pts = decodeLine(enc, o.scale);
    const xy = new Float64Array(pts.length * 2);
    let [minX, minY, maxX, maxY] = [Infinity, Infinity, -Infinity, -Infinity];
    pts.forEach(([lng, lat], i) => {
      const [x, y] = project(lng, lat, 0);
      xy[2 * i] = x;
      xy[2 * i + 1] = y;
      minX = Math.min(minX, x);
      maxX = Math.max(maxX, x);
      minY = Math.min(minY, y);
      maxY = Math.max(maxY, y);
    });
    return { xy, minX, minY, maxX, maxY };
  };
  const l = o.layers;
  return {
    land110: l.land110.map(line),
    land50: l.land50.map(line),
    lakes50: l.lakes50.map(line),
    borders50: l.borders50.map(line),
  };
}

/// Which copies of the world a `w`-wide map at `v` shows, as offsets in
/// zoom-0 pixels: one, or more where the map is wider than the world or
/// straddles the antimeridian.
export function worldCopies(v: View, w: number): number[] {
  const k = 2 ** v.zoom;
  const [cx] = project(v.lng, v.lat, v.zoom);
  const left = (cx - w / 2) / k;
  const right = (cx + w / 2) / k;
  const out: number[] = [];
  for (let c = Math.floor(left / TILE); c * TILE < right; c++) out.push(c * TILE);
  return out;
}

/// Whether a colour as a canvas spells it back (`#rrggbb` or
/// `rgba(r, g, b, a)`) is dark, so the basemap is drawn inverted under it.
export function isDarkColor(c: string): boolean {
  const hex = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(c);
  const rgb = /^rgba?\((\d+),\s*(\d+),\s*(\d+)/i.exec(c);
  const m = hex ?? rgb;
  if (!m) return false;
  const [r, g, b] = m.slice(1, 4).map((v) => (hex ? parseInt(v, 16) : Number(v)));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b < 128;
}

/// `q` and one more term, as the search bar reads them.
export function withTerm(q: string, term: string): string {
  const base = q.trim();
  return base ? `${base} ${term}` : term;
}

/// The cell as a search term: the rows H3 puts in it.
export function placeTerm(cell: string): string {
  return `place:${cell}`;
}

/// The box as a search term, `west,south,east,north` as GeoJSON orders
/// it, to a precision the screen can show (about a metre at 5 places).
export function bboxTerm(b: Box): string {
  const wrap = (lng: number) => ((((lng + 180) % 360) + 360) % 360) - 180;
  const whole = b.east - b.west >= 360;
  const west = whole ? -180 : wrap(b.west);
  const east = whole ? 180 : wrap(b.east);
  const r = (x: number) => String(Number(x.toFixed(5)));
  const south = Math.max(-90, b.south);
  const north = Math.min(90, b.north);
  return `bbox:${r(west)},${r(south)},${r(east)},${r(north)}`;
}

/// What the card keeps across a re-run: the search, the view, how much
/// finer or coarser than the zoom picks. Written only once a person
/// changed one, so a pristine card keeps clean state and fits its data.
export type PlacesState = { q: string; view: View | null; detail: number };

export function decodeState(s: string): PlacesState {
  const p = new URLSearchParams(s);
  const at = (p.get("at") ?? "").split(",").map(Number);
  const view =
    at.length === 3 && at.every(Number.isFinite)
      ? clampView({ lat: at[0], lng: at[1], zoom: at[2] })
      : null;
  const detail = Number(p.get("detail") ?? 0);
  return {
    q: p.get("q") ?? "",
    view,
    detail: Number.isInteger(detail) ? Math.max(-3, Math.min(3, detail)) : 0,
  };
}

export function encodeState(st: PlacesState): string {
  const p = new URLSearchParams();
  if (st.q) p.set("q", st.q);
  if (st.view) {
    const v = st.view;
    p.set("at", `${v.lat.toFixed(5)},${v.lng.toFixed(5)},${v.zoom.toFixed(2)}`);
  }
  if (st.detail) p.set("detail", String(st.detail));
  return p.toString();
}
