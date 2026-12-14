// A place drawn as a chip (docs/dev/chips.md § "A place"): every link to
// a `geo:` URI (RFC 5870) a render writes. Like a date, its href is the
// whole of where it is, so there is no resolver; its text is only what
// someone called the place, and the coordinates are always on hover. The
// rules are pure; `decoratePlaces` is the one function that touches the
// DOM.
import { placesSource } from "./cardSources";
import { drawChip, type ChipLook } from "./contacts";
import { bboxTerm } from "./placesMap";

/** Where a `geo:` URI says, in degrees. */
export type Geo = { lat: number; lon: number };

const NUM = String.raw`[+-]?\d+(?:\.\d+)?`;
const GEO = new RegExp(String.raw`^geo:(${NUM}),(${NUM})(?:,${NUM})?(?:;.*)?$`, "i");

/** The latitude and longitude of a `geo:` URI, an altitude and `;`
 *  parameters ignored; null for anything else, or a point off the globe. */
export function parseGeo(href: string): Geo | null {
  const m = GEO.exec(href.trim());
  if (!m) return null;
  const [lat, lon] = [Number(m[1]), Number(m[2])];
  if (Math.abs(lat) > 90 || Math.abs(lon) > 180) return null;
  return { lat, lon };
}

/** `51.82, -0.09`: the coordinates as a person reads and pastes them. */
export function geoText(g: Geo): string {
  return `${g.lat}, ${g.lon}`;
}

/** The name a place link gave, or none where its text is only its
 *  coordinates again. */
export function placeName(text: string, g: Geo): string {
  const t = text.trim();
  return t === geoText(g) ? "" : t;
}

/** How a place chip looks: its name, or its coordinates where it has
 *  none, led by a pin; the coordinates on hover either way. */
export function placeLook(name: string, g: Geo): ChipLook {
  const coords = geoText(g);
  const text = name || coords;
  return {
    text,
    ariaLabel: name ? `${name}, ${coords}` : coords,
    classes: ["handle-chip", "place-chip"],
    initial: null,
    icon: "place",
    photo: null,
    title: name ? `${name}\n${coords}` : coords,
  };
}

/** How far "near" a place reaches, each way, in kilometres. */
export const NEAR_KM = 1;

/** The search for everything within `km` of the place: a box of
 *  longitude and latitude, as the places map's "Search this area"
 *  writes one. The UI has no H3 to write a `near:` cell with. */
export function nearQuery(g: Geo, km = NEAR_KM): string {
  const dLat = km / 111.32;
  const dLon = km / (111.32 * Math.max(Math.cos((g.lat * Math.PI) / 180), 0.01));
  return bboxTerm({
    west: g.lon - dLon,
    south: g.lat - dLat,
    east: g.lon + dLon,
    north: g.lat + dLat,
  });
}

/** The places map, centred on the place and marking it. */
export function placeMapSource(name: string, g: Geo): string {
  return placesSource({ at: { lat: g.lat, lng: g.lon }, ...(name ? { name } : {}) });
}

export type PlaceMenuEntry = {
  id: "open" | "copy-name" | "copy-id" | "search";
  label: string;
  separator?: boolean;
};

/** A place chip's menu: show it on the map, copy its coordinates and
 *  its name, and everything near it. */
export function placeMenu(name: string, g: Geo): PlaceMenuEntry[] {
  return [
    { id: "open", label: "Show on the map" },
    { id: "copy-id", label: `Copy ${geoText(g)}`, separator: true },
    ...(name ? [{ id: "copy-name" as const, label: `Copy “${name}”` }] : []),
    { id: "search", label: `Everything within ${NEAR_KM} km`, separator: true },
  ];
}

/** Draw every `geo:` link under `root` as a place chip. A link whose
 *  href is no place stays a link that goes nowhere. */
export function decoratePlaces(root: ParentNode): void {
  for (const el of Array.from(root.querySelectorAll<HTMLAnchorElement>('a[href^="geo:" i]'))) {
    const g = parseGeo(el.getAttribute("href") ?? "");
    if (!g) continue;
    el.dataset.shownAs ??= placeName(el.textContent ?? "", g);
    el.dataset.geo = `${g.lat},${g.lon}`;
    el.classList.add("chip");
    el.draggable = true;
    drawChip(el, placeLook(el.dataset.shownAs, g));
  }
}
