// The places map's decisions, as pure functions over values: where the
// cell tiles are fetched from, the box a set of points fills, the
// outlines the app carries as GeoJSON, how a count is labelled, and the
// searches the card opens. The card (PlacesCard.ce.vue) draws and listens.

import type { MapGeoJSONFeature } from "maplibre-gl";
import { UNIFIED_GRID_AND_SEARCH_INDEX } from "@/api";

export const MAX_LAT = 85.05112878;
export const MAX_ZOOM = 22;

/// Where the map is: its centre in degrees and its zoom, as MapLibre
/// counts it (512-pixel tiles).
export type View = { lng: number; lat: number; zoom: number };

export type Box = { west: number; south: number; east: number; north: number };

export function clampView(v: View): View {
  return {
    lng: Math.abs(v.lng) <= 180 ? v.lng : ((((v.lng + 180) % 360) + 360) % 360) - 180,
    lat: Math.max(-MAX_LAT, Math.min(MAX_LAT, v.lat)),
    zoom: Math.max(0, Math.min(MAX_ZOOM, v.zoom)),
  };
}

/// The cell tiles' URL template for a search, as MapLibre fills it in;
/// MapLibre needs it absolute. With `tracks`, the recorded tracks the search
/// finds are counted too.
export function cellsTileUrl(
  origin: string,
  asked: { q: string; detail: number; tracks: boolean },
): string {
  const params = new URLSearchParams({ q: asked.q });
  if (asked.detail) params.set("detail", String(asked.detail));
  if (asked.tracks) params.set("tracks", "true");
  return `${origin}${UNIFIED_GRID_AND_SEARCH_INDEX}/cells/{z}/{x}/{y}?${params.toString()}`;
}

/// Why the map could not draw a tile, for the person who searched: what the
/// applet answered, where it answered, since MapLibre's own message is the
/// status and the address.
export async function whyNotDrawn(error: unknown): Promise<string> {
  const { body, message } = (error ?? {}) as { body?: unknown; message?: string };
  const answered = body instanceof Blob ? (await body.text()).trim() : "";
  return answered || message || "The map could not load.";
}

/// The smallest box holding every point, `[lng, lat]`, taken the short
/// way round when the points sit on both sides of the antimeridian. A
/// tile draws a cell near ±180° on the copy of the world nearest it, so a
/// longitude may arrive past ±180.
export function boundsOf(points: [number, number][]): Box | null {
  if (points.length === 0) return null;
  const span = (lngs: number[]) => [
    lngs.reduce((a, b) => Math.min(a, b)),
    lngs.reduce((a, b) => Math.max(a, b)),
  ];
  const lngs = points.map(([lng]) => (lng > 180 ? lng - 360 : lng < -180 ? lng + 360 : lng));
  const lats = span(points.map(([, lat]) => lat));
  const plain = span(lngs);
  const turned = span(lngs.map((lng) => (lng < 0 ? lng + 360 : lng)));
  const [west, east] = turned[1] - turned[0] < plain[1] - plain[0] ? turned : plain;
  return { west, south: lats[0], east, north: lats[1] };
}

/// Every corner of a cell outline as the `cells` layer gives it, so a fit
/// holds whole hexagons: a lone coarse cell's centre may be out at sea.
export function outlineCorners(geometry: MapGeoJSONFeature["geometry"]): [number, number][] {
  const rings =
    geometry.type === "Polygon"
      ? geometry.coordinates
      : geometry.type === "MultiPolygon"
        ? geometry.coordinates.flat()
        : [];
  return rings.flat().map(([lng, lat]: number[]) => [lng, lat] as [number, number]);
}

/// The offline basemap as `basemap/natural_earth.json` holds it: each
/// layer's rings or lines, a first point then steps, in `1/scale` degrees
/// (`scripts/natural_earth_basemap.py`).
export type Outlines = {
  scale: number;
  layers: { land110: number[][]; land50: number[][]; lakes50: number[][]; borders50: number[][] };
};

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

type OutlineLayer = keyof Outlines["layers"];

type OutlineFeature = {
  type: "Feature";
  properties: { layer: OutlineLayer };
  geometry:
    | { type: "Polygon"; coordinates: [number, number][][] }
    | { type: "LineString"; coordinates: [number, number][] };
};

export type OutlinesGeoJson = { type: "FeatureCollection"; features: OutlineFeature[] };

/// The outlines as one GeoJSON collection, each feature tagged with the
/// layer it came from: rings as polygons, borders as lines.
export function outlinesGeoJson(o: Outlines): OutlinesGeoJson {
  const features: OutlineFeature[] = [];
  for (const [name, lines] of Object.entries(o.layers) as [OutlineLayer, number[][]][]) {
    for (const enc of lines) {
      const pts = decodeLine(enc, o.scale);
      if (pts.length < 2) continue;
      features.push({
        type: "Feature",
        properties: { layer: name },
        geometry:
          name === "borders50"
            ? { type: "LineString", coordinates: pts }
            : { type: "Polygon", coordinates: [[...pts, pts[0]]] },
      });
    }
  }
  return { type: "FeatureCollection", features };
}

/// A count as a cell shows it: 1,234 then 12k then 1.2M.
export function shortCount(n: number): string {
  if (n < 10_000) return n.toLocaleString();
  if (n < 1_000_000) return `${Math.round(n / 1000)}k`;
  return `${(n / 1_000_000).toFixed(1)}M`;
}

/// How strongly a count is written, from a grey (0.5) for 1 to the text's
/// own colour (1) from 200 up, evenly by how many times more it is.
export function countStrength(n: number): number {
  const share = Math.log(Math.max(1, n)) / Math.log(200);
  return 0.5 + 0.5 * Math.min(1, share);
}

/// `1 row`, `2,000 rows`.
export function countOf(n: number, one: string): string {
  return `${n.toLocaleString()} ${one}${n === 1 ? "" : "s"}`;
}

/// What a hexagon holds, for its tip.
export function heldThere(held: { nodes: number; tracks: number }): string {
  const parts = [];
  if (held.nodes) parts.push(countOf(held.nodes, "row"));
  if (held.tracks) parts.push(countOf(held.tracks, "recorded track"));
  return parts.join(" · ");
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

/// The cell as a search term: the rows H3 puts in it, which are what the
/// map counted in it.
export function cellTerm(cell: string): string {
  return `h3:${cell}`;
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

/// A place the map is opened on, marked with a pin: a place chip's.
export type Pin = { lat: number; lng: number; name: string };

/// The zoom a pinned place opens at: streets, not the county.
export const PIN_ZOOM = 14;

/// The pin a card's arguments name, or null for arguments that name no
/// point on the globe: they came from whoever wrote the card source.
export function readPin(at: unknown, name: unknown): Pin | null {
  const p = at as { lat?: unknown; lng?: unknown } | null | undefined;
  const lat = Number(p?.lat);
  const lng = Number(p?.lng);
  if (typeof p?.lat !== "number" || typeof p?.lng !== "number") return null;
  if (!(Math.abs(lat) <= 90 && Math.abs(lng) <= 180)) return null;
  return { lat, lng, name: typeof name === "string" ? name : "" };
}

/// A pin as the one point of a GeoJSON source.
export function pinGeoJson(pin: Pin | null) {
  return {
    type: "FeatureCollection" as const,
    features: pin
      ? [
          {
            type: "Feature" as const,
            properties: { name: pin.name },
            geometry: { type: "Point" as const, coordinates: [pin.lng, pin.lat] },
          },
        ]
      : [],
  };
}

/// The popup over a clicked spot: how big it wants to be, how far it
/// keeps from the spot (so what was clicked stays in sight) and from the
/// map's edges.
const POPUP = { width: 440, height: 460, gap: 16, margin: 8 };

export type PopupBox = {
  left: number;
  top: number;
  width: number;
  height: number;
  /// Which side of the spot it is on, and how far along it the spot is:
  /// where its tail points from.
  side: "above" | "below";
  tail: number;
};

/// Where the popup goes for a spot in a map `room` wide and high: on the
/// side with more room, above where both will do, and no bigger than fits
/// there.
export function popupBox(
  spot: { x: number; y: number },
  room: { width: number; height: number },
): PopupBox {
  const { gap, margin } = POPUP;
  const above = spot.y - gap - margin;
  const below = room.height - spot.y - gap - margin;
  const side = above >= Math.min(POPUP.height, below) ? "above" : "below";
  const height = Math.max(0, Math.min(POPUP.height, side === "above" ? above : below));
  const width = Math.max(0, Math.min(POPUP.width, room.width - 2 * margin));
  const left = Math.max(margin, Math.min(spot.x - width / 2, room.width - margin - width));
  const top = side === "above" ? spot.y - gap - height : spot.y + gap;
  const tail = Math.max(margin, Math.min(spot.x - left, width - margin));
  return { left, top, width, height, side, tail };
}

/// Whether a spot is still on the map, which a pan or a zoom can end.
export function inRoom(
  spot: { x: number; y: number },
  room: { width: number; height: number },
): boolean {
  return spot.x >= 0 && spot.y >= 0 && spot.x <= room.width && spot.y <= room.height;
}

/// What the card keeps across a re-run: the search, the view, how much
/// finer or coarser than the zoom picks, whether it draws the recorded
/// tracks. Written only once a person
/// changed one, so a pristine card keeps clean state and fits its data.
export type PlacesState = { q: string; view: View | null; detail: number; tracks: boolean };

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
    tracks: p.get("tracks") !== "off",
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
  if (!st.tracks) p.set("tracks", "off");
  return p.toString();
}
