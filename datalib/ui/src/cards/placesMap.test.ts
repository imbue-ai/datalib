import { describe, expect, it } from "vitest";
import type { CellsResponse } from "@/api";
import {
  bboxTerm,
  boxAreaKm2,
  coarserPart,
  decodeLine,
  decodeState,
  encodeState,
  isDarkColor,
  project,
  stillAnswers,
  tilesInView,
  toWorld,
  toLngLat,
  toScreen,
  unproject,
  viewBox,
  worldCopies,
  zoomAt,
  type Outlines,
} from "./placesMap";
import outlinesText from "./basemap/natural_earth.json?raw";

describe("places map", () => {
  it("projects and back", () => {
    const [x, y] = project(-122.4783, 37.8199, 11);
    const [lng, lat] = unproject(x, y, 11);
    expect(lng).toBeCloseTo(-122.4783, 9);
    expect(lat).toBeCloseTo(37.8199, 9);
  });

  /// Zooming at the pointer keeps the place under it where it was.
  it("zooms about the pointer", () => {
    const v = { lng: 2.35, lat: 48.86, zoom: 10 };
    const [lng, lat] = toLngLat(v, 800, 600, 600, 150);
    const z = zoomAt(v, 800, 600, 600, 150, 1.7);
    const [sx, sy] = toScreen(z, 800, 600, lng, lat);
    expect(sx).toBeCloseTo(600, 6);
    expect(sy).toBeCloseTo(150, 6);
    expect(z.zoom).toBeCloseTo(11.7);
  });

  /// The cells in hand answer a pan inside what they covered at the same
  /// resolution, and nothing past it.
  it("reuses an answer only while it covers the view", () => {
    const v = { lng: 2.35, lat: 48.86, zoom: 11 };
    const box = viewBox(v, 800, 600);
    const area = boxAreaKm2(box);
    const dx = box.east - box.west;
    const dy = box.north - box.south;
    const answer: CellsResponse = {
      resolution: 8,
      covered: [box.west - dx / 2, box.south - dy / 2, box.east + dx / 2, box.north + dy / 2],
      holds_km2: [area / 2, area * 2],
      cells: [],
      total: 0,
      ranked: false,
    };
    expect(stillAnswers(answer, box)).toBe(true);
    expect(stillAnswers(answer, viewBox({ ...v, lng: v.lng + dx / 3 }, 800, 600))).toBe(true);
    expect(stillAnswers(answer, viewBox({ ...v, lng: v.lng + dx }, 800, 600))).toBe(false);
    expect(stillAnswers(answer, viewBox({ ...v, zoom: 9 }, 800, 600))).toBe(false);
    // A covered box one turn of the globe over answers the same place.
    const turned = { ...answer, covered: answer.covered.map((c, i) => (i % 2 ? c : c + 360)) };
    expect(stillAnswers(turned as CellsResponse, box)).toBe(true);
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

  /// The tiles laid out cover the whole screen, each where the projection
  /// puts its corner, and wrap across the antimeridian.
  it("lays tiles over the screen where the projection puts them", () => {
    const v = { lng: 179.9, lat: 0, zoom: 3.4 };
    const tiles = tilesInView(v, 800, 600);
    expect(tiles.every((t) => t.z === 3)).toBe(true);
    for (const [x, y] of [
      [0, 0],
      [799, 599],
      [400, 300],
    ]) {
      expect(
        tiles.some((t) => x >= t.sx && x < t.sx + t.size && y >= t.sy && y < t.sy + t.size),
      ).toBe(true);
    }
    for (const t of tiles) {
      expect(t.x).toBeGreaterThanOrEqual(0);
      expect(t.x).toBeLessThan(8);
      // A tile's top-left corner is where its west edge and north edge are.
      const west = (t.x / 8) * 360 - 180;
      const [, north] = unproject(0, t.y * 256, 3);
      const [sx, sy] = toScreen(v, 800, 600, west, north);
      const off = (((sx - t.sx) % (256 * 2 ** 3.4)) + 256 * 2 ** 3.4) % (256 * 2 ** 3.4);
      expect(Math.min(off, 256 * 2 ** 3.4 - off)).toBeCloseTo(0, 6);
      expect(sy).toBeCloseTo(t.sy, 6);
    }
    expect(tilesInView({ lng: 0, lat: 0, zoom: 3.4 }, 800, 600, 2)[0].z).toBe(4);
    expect(tilesInView({ lng: 0, lat: 0, zoom: 21 }, 800, 600)[0].z).toBe(19);
  });

  it("finds a finer tile's square in a coarser one", () => {
    expect(coarserPart({ z: 5, x: 13, y: 6 }, 2)).toEqual({
      z: 3,
      x: 3,
      y: 1,
      px: 64,
      py: 128,
      part: 64,
    });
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

  /// The outlines the card ships decode to places on the globe, and the
  /// 1:50m land holds about as much as Natural Earth's own count.
  it("ships outlines that land on the globe", () => {
    const o = JSON.parse(outlinesText) as Outlines;
    for (const [name, lines] of Object.entries(o.layers)) {
      expect(lines.length, name).toBeGreaterThan(100);
      for (const enc of lines) {
        for (const [lng, lat] of decodeLine(enc, o.scale)) {
          expect(Math.abs(lng) <= 180 && Math.abs(lat) <= 90, `${name}: ${lng},${lat}`).toBe(true);
        }
      }
    }
    const world = toWorld(o);
    const points = world.land50.reduce((n, l) => n + l.xy.length / 2, 0);
    expect(points).toBeGreaterThan(50_000);
    expect(world.land50.every((l) => l.minX >= 0 && l.maxX <= 256)).toBe(true);
  });

  it("draws as many copies of the world as the map shows", () => {
    expect(worldCopies({ lng: 0, lat: 0, zoom: 3 }, 800)).toEqual([0]);
    expect(worldCopies({ lng: 179, lat: 0, zoom: 3 }, 800)).toEqual([0, 256]);
    expect(worldCopies({ lng: 0, lat: 0, zoom: 0 }, 800)).toEqual([-512, -256, 0, 256, 512]);
  });
});
