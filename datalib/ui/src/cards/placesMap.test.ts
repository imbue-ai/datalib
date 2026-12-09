import { describe, expect, it } from "vitest";
import type { CellsResponse } from "@/api";
import {
  bboxTerm,
  boxAreaKm2,
  decodeState,
  encodeState,
  project,
  stillAnswers,
  toLngLat,
  toScreen,
  unproject,
  viewBox,
  zoomAt,
} from "./placesMap";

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
});
