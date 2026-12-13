import { describe, expect, it } from "vitest";
import {
  bboxTerm,
  boundsOf,
  cellsTileUrl,
  decodeLine,
  decodeState,
  encodeState,
  isDarkColor,
  outlineCorners,
  outlinesGeoJson,
  shortCount,
  type Outlines,
} from "./placesMap";
import outlinesText from "./basemap/natural_earth.json?raw";

describe("places map", () => {
  /// MapLibre fills in `{z}/{x}/{y}` itself, so they stay as written while
  /// the search is escaped.
  it("asks the applet for a search's cell tiles", () => {
    expect(cellsTileUrl("http://localhost:1", "kind:Photo a&b", 0)).toBe(
      "http://localhost:1/applet/unified_grid_and_search_index/cells/{z}/{x}/{y}?q=kind%3APhoto+a%26b",
    );
    expect(cellsTileUrl("http://h", "", -2)).toMatch(/\/cells\/\{z\}\/\{x\}\/\{y\}\?q=&detail=-2$/);
  });

  it("fits points the short way round the globe", () => {
    expect(boundsOf([])).toBeNull();
    expect(
      boundsOf([
        [-122.4, 37.8],
        [2.3, 48.9],
      ]),
    ).toEqual({ west: -122.4, south: 37.8, east: 2.3, north: 48.9 });
    // Fiji either side of the antimeridian: 4 degrees wide, not 356.
    const fiji = boundsOf([
      [178, -18],
      [-178, -17],
    ])!;
    expect([fiji.west, fiji.east]).toEqual([178, 182]);
  });

  /// A fit to label points zoomed a lone coarse cell's centre to the
  /// 13 cap, out at sea; a fit to its outline holds the whole hexagon.
  it("fits a lone cell to its outline, not its centre", () => {
    const hexagon = [
      [-6, 50],
      [2, 50],
      [4, 54],
      [-2, 58],
      [-8, 55],
      [-6, 50],
    ];
    const b = boundsOf(outlineCorners({ type: "Polygon", coordinates: [hexagon] }))!;
    expect(b).toEqual({ west: -8, south: 50, east: 4, north: 58 });
    expect(outlineCorners({ type: "Point", coordinates: [0, 0] })).toEqual([]);
  });

  /// A tile draws a cell near the antimeridian on its nearest world copy.
  it("reads a longitude past 180 as its place on the globe", () => {
    const b = boundsOf([
      [179, -18],
      [181, -17],
      [-181, -16],
    ])!;
    expect([b.west, b.east]).toEqual([179, 181]);
  });

  it("writes a box as GeoJSON orders it", () => {
    expect(bboxTerm({ west: 2.2, south: 48.8, east: 2.45, north: 48.92 })).toBe(
      "bbox:2.2,48.8,2.45,48.92",
    );
    expect(bboxTerm({ west: 179.5, south: -17, east: 180.5, north: -16 })).toBe(
      "bbox:179.5,-17,-179.5,-16",
    );
    expect(bboxTerm({ west: -200, south: -90, east: 200, north: 90 })).toBe("bbox:-180,-90,180,90");
  });

  it("keeps a moved view and a detail, and nothing for a fresh card", () => {
    expect(encodeState({ q: "", view: null, detail: 0 })).toBe("");
    const st = { q: "source:photos", view: { lat: 37.8, lng: -122.4, zoom: 12.5 }, detail: -1 };
    expect(decodeState(encodeState(st))).toEqual(st);
    expect(decodeState("detail=9").detail).toBe(3);
  });

  it("labels a count shortly", () => {
    expect([shortCount(7), shortCount(12_345), shortCount(2_500_000)]).toEqual([
      "7",
      "12k",
      "2.5M",
    ]);
  });

  it("tells a dark background from a light one", () => {
    expect(isDarkColor("#111111")).toBe(true);
    expect(isDarkColor("#ffffff")).toBe(false);
    expect(isDarkColor("rgba(20, 22, 30, 1)")).toBe(true);
    expect(isDarkColor("rgb(240, 240, 240)")).toBe(false);
  });

  /// The same line `natural_earth_basemap_test.py` encodes, read back.
  it("reads an outline back from its first point and steps", () => {
    expect(decodeLine([-12250, 3775, 10, 5, 10, 0], 100)).toEqual([
      [-122.5, 37.75],
      [-122.4, 37.8],
      [-122.3, 37.8],
    ]);
  });

  /// The outlines the card ships decode to places on the globe, as closed
  /// rings for land and lakes and as lines for borders, and the 1:50m land
  /// holds about as much as Natural Earth's own count.
  it("ships outlines that land on the globe", () => {
    const o = JSON.parse(outlinesText) as Outlines;
    const g = outlinesGeoJson(o);
    const byLayer = (l: string) => g.features.filter((f) => f.properties.layer === l);
    for (const name of Object.keys(o.layers))
      expect(byLayer(name).length, name).toBeGreaterThan(100);
    let land50 = 0;
    for (const f of g.features) {
      const rings =
        f.geometry.type === "Polygon" ? f.geometry.coordinates : [f.geometry.coordinates];
      for (const ring of rings) {
        if (f.geometry.type === "Polygon") expect(ring[0]).toEqual(ring[ring.length - 1]);
        for (const [lng, lat] of ring) {
          expect(Math.abs(lng) <= 180 && Math.abs(lat) <= 90).toBe(true);
        }
        if (f.properties.layer === "land50") land50 += ring.length;
      }
    }
    expect(byLayer("borders50").every((f) => f.geometry.type === "LineString")).toBe(true);
    expect(land50).toBeGreaterThan(50_000);
  });
});
