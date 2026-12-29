import { describe, expect, it } from "vitest";
import {
  bboxTerm,
  boundsOf,
  cellsTileUrl,
  countStrength,
  decodeLine,
  decodeState,
  encodeState,
  heldThere,
  inRoom,
  isDarkColor,
  outlineCorners,
  outlinesGeoJson,
  popupBox,
  shortCount,
  whyNotDrawn,
  type Outlines,
} from "./placesMap";
import outlinesText from "./basemap/natural_earth.json?raw";

describe("places map", () => {
  /// MapLibre fills in `{z}/{x}/{y}` itself, so they stay as written while
  /// the search is escaped.
  it("asks the applet for a search's cell tiles", () => {
    expect(
      cellsTileUrl("http://localhost:1", { q: "kind:Photo a&b", detail: 0, tracks: false }),
    ).toBe(
      "http://localhost:1/applet/unified_grid_and_search_index/cells/{z}/{x}/{y}?q=kind%3APhoto+a%26b",
    );
    expect(cellsTileUrl("http://h", { q: "", detail: -2, tracks: true })).toMatch(
      /\/cells\/\{z\}\/\{x\}\/\{y\}\?q=&detail=-2&tracks=true$/,
    );
  });

  /// The map drew MapLibre's own message, "AJAXError: Internal Server Error
  /// (500): http://127.0.0.1:…", where the applet had said what was wrong.
  it("says why the applet drew no tile in the applet's words", async () => {
    const refused = Object.assign(new Error("AJAXError: Bad Request (400): http://h/cells"), {
      body: new Blob(["`kind:` holds no `Bogus`\n"]),
    });
    expect(await whyNotDrawn(refused)).toBe("`kind:` holds no `Bogus`");
    expect(await whyNotDrawn(new Error("Failed to fetch"))).toBe("Failed to fetch");
    expect(await whyNotDrawn(undefined)).toBe("The map could not load.");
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
    expect(encodeState({ q: "", view: null, detail: 0, tracks: true })).toBe("");
    const st = {
      q: "source:photos",
      view: { lat: 37.8, lng: -122.4, zoom: 12.5 },
      detail: -1,
      tracks: false,
    };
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

  it("writes a bigger count more strongly, up to the text's own colour", () => {
    const [one, some, many, more] = [1, 14, 200, 5000].map(countStrength);
    expect(one).toBe(0.5);
    expect(some).toBeCloseTo(0.75, 1);
    expect([many, more]).toEqual([1, 1]);
  });

  it("says what a hexagon holds, and nothing of what it does not", () => {
    expect(heldThere({ nodes: 1, tracks: 0 })).toBe("1 row");
    expect(heldThere({ nodes: 0, tracks: 1 })).toBe("1 recorded track");
    expect(heldThere({ nodes: 2, tracks: 1200 })).toBe("2 rows · 1,200 recorded tracks");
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

  describe("the popup over a clicked spot", () => {
    const room = { width: 1000, height: 1000 };

    it("goes above the spot, centred on it, where there is room", () => {
      const b = popupBox({ x: 500, y: 600 }, room);
      expect(b.side).toBe("above");
      expect(b.left + b.width / 2).toBe(500);
      expect(b.tail).toBe(b.width / 2);
      expect(b.top + b.height).toBeLessThan(600);
    });

    it("goes to the side with more room, no bigger than fits there", () => {
      const low = popupBox({ x: 500, y: 100 }, room);
      expect(low.side).toBe("below");
      expect(low.top).toBeGreaterThan(100);

      const short = popupBox({ x: 500, y: 250 }, { width: 1000, height: 400 });
      expect(short.side).toBe("above");
      expect(short.top).toBeGreaterThanOrEqual(0);
      expect(short.top + short.height).toBeLessThan(250);
    });

    it("stays on the map beside an edge, its tail still at the spot", () => {
      for (const x of [20, 980]) {
        const b = popupBox({ x, y: 600 }, room);
        expect(b.left).toBeGreaterThanOrEqual(0);
        expect(b.left + b.width).toBeLessThanOrEqual(1000);
        expect(b.left + b.tail).toBe(x);
      }
      const narrow = popupBox({ x: 100, y: 600 }, { width: 200, height: 1000 });
      expect(narrow.left + narrow.width).toBeLessThanOrEqual(200);
    });

    it("has nowhere to go once its spot is off the map", () => {
      expect(inRoom({ x: 0, y: 1000 }, room)).toBe(true);
      expect(inRoom({ x: -1, y: 500 }, room)).toBe(false);
      expect(inRoom({ x: 500, y: 1001 }, room)).toBe(false);
    });
  });
});
