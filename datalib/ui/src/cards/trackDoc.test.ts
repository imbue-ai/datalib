import { describe, expect, it } from "vitest";
import type { TrackLineOut } from "@/api";
import { boxOf, buildDoc, focusOn, nearest, mercX, mercY, whereAt, within } from "./trackDoc";

const T0 = Date.UTC(2364, 3, 13, 8);
const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;

/// A segment going east from `lng`, a point every ten seconds from `from`.
function segment(uuid: number, lng: number, from: number | null, points = 3) {
  const steps = Array.from({ length: points }, (_, k) => k);
  return {
    uuid: id(uuid),
    lng: steps.map((k) => lng + k * 0.001),
    lat: steps.map(() => 0),
    at: steps.map((k) => (from === null ? null : T0 + (from + k * 10) * 1000)),
  };
}
const line = (uuid: number, is: "track" | "route", segments: TrackLineOut["segments"]) => ({
  uuid: id(uuid),
  is,
  name: `line ${uuid}`,
  description: "",
  segments,
});

// Riker's walk in two stretches, Worf's an hour later, and a planned route.
const doc = buildDoc(
  "Away team",
  [
    line(1, "route", [segment(11, 5, null)]),
    line(2, "track", [segment(21, 0, 0), segment(22, 1, 100)]),
    line(3, "track", [segment(31, 2, 3600)]),
    line(4, "track", [segment(41, 3, null)]),
  ],
  [{ uuid: id(9), name: "Beam-up point", description: "", lng: 7, lat: 1, at: null }],
);

describe("a recording's times", () => {
  it("run from its first point to its last, whatever has none", () => {
    expect(doc.t0).toBe(T0);
    expect(doc.time).toEqual({ start: 0, end: 3620 });
    expect(doc.tracks.map((t) => t.time)).toEqual([
      null,
      { start: 0, end: 120 },
      { start: 3600, end: 3620 },
      null,
    ]);
  });

  it("say where it was between two points, and nowhere in a gap", () => {
    expect(whereAt(doc, 5)?.lng).toBeCloseTo(0.0005);
    expect(whereAt(doc, 105)?.lng).toBeCloseTo(1.0005);
    expect(whereAt(doc, 60)).toBeNull();
  });

  it("count what a selection holds, without the gap in it", () => {
    const all = within(doc, { start: 0, end: 120 });
    expect(all.points).toBe(6);
    expect(all.metres).toBeCloseTo(4 * 111.2, 0);
    expect(within(doc, { start: 30, end: 90 }).points).toBe(0);
  });
});

describe("what the view opens on", () => {
  it("is a track or one of its segments, with its time", () => {
    expect(focusOn(doc, id(2))).toEqual({ is: "track", n: 1, time: { start: 0, end: 120 } });
    expect(focusOn(doc, id(22))).toEqual({ is: "track", n: 1, time: { start: 100, end: 120 } });
  });

  it("is a route or a track with no time to select", () => {
    expect(focusOn(doc, id(1))).toEqual({ is: "track", n: 0, time: null });
    expect(focusOn(doc, id(41))).toEqual({ is: "track", n: 3, time: null });
  });

  it("is a waypoint, or nothing for what it does not hold", () => {
    expect(focusOn(doc, id(9))).toEqual({ is: "waypoint", n: 0 });
    expect(focusOn(doc, id(404))).toBeNull();
  });
});

describe("the box a map fits", () => {
  it("is of everything, a time, or one track", () => {
    expect(boxOf(doc, null)).toEqual([0, 0, 7.0, 1]);
    expect(boxOf(doc, { start: 3600, end: 3620 })?.[0]).toBe(2);
    expect(boxOf(doc, null, 0)).toEqual([5, 0, 5.002, 0]);
    expect(boxOf(buildDoc("Empty", [], []), null)).toBeNull();
  });
});

describe("the point under the pointer", () => {
  it("is one in the selected time before a nearer one outside it", () => {
    const twice = buildDoc(
      "Lap",
      [line(1, "track", [segment(11, 0, 0)]), line(2, "track", [segment(21, 0.0001, 600)])],
      [],
    );
    const at = [mercX(0), mercY(0)] as const;
    expect(nearest(twice, ...at, 1e-4, null)).toBe(0);
    expect(nearest(twice, ...at, 1e-4, { start: 600, end: 620 })).toBe(3);
    expect(nearest(twice, mercX(90), mercY(0), 1e-4, null)).toBe(-1);
  });
});
