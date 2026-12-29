import { describe, expect, it } from "vitest";
import { UTC, type TimeView } from "@/config/timeView";
import { lasting, moveTo, span, ticks, timeText, withEnd, withStart, zoomed } from "./trackTime";

const WEEK = { start: 0, end: 7 * 86400 };
const T0 = Date.UTC(2364, 3, 13);
const UTC_VIEW: TimeView = { zone: UTC, days: "iso", hours: "h23" };
const HOUR = { start: 1000, end: 4600 };

describe("dragging the time selector", () => {
  it("moves both ends together and stops at the ends of the recording", () => {
    for (const to of [-1e9, -1, 5000, WEEK.end - 10, 1e9]) {
      const moved = moveTo(HOUR, to, WEEK);
      expect(span(moved)).toBe(3600);
      expect(moved.start).toBeGreaterThanOrEqual(0);
      expect(moved.end).toBeLessThanOrEqual(WEEK.end);
    }
    expect(moveTo(HOUR, 1e9, WEEK).end).toBe(WEEK.end);
  });

  it("stops one end at the other", () => {
    expect(withStart(HOUR, 9999, WEEK, 1)).toEqual({ start: 4599, end: 4600 });
    expect(withEnd(HOUR, 0, WEEK, 1)).toEqual({ start: 1000, end: 1001 });
  });

  it("zooms about the time under the pointer, and out to the whole", () => {
    const noon = 3.5 * 86400;
    const near = zoomed(WEEK, noon, 0.1, WEEK);
    expect((noon - near.start) / span(near)).toBeCloseTo(0.5);
    expect(zoomed(near, near.start, 1e9, WEEK)).toEqual(WEEK);
  });
});

describe("the timeline's ticks", () => {
  it("are neither crowded nor missing at any zoom", () => {
    for (const seconds of [60, 600, 7200, 86400, 7 * 86400]) {
      const count = ticks({ start: 0, end: seconds }, 1000, T0, UTC_VIEW).length;
      expect(count).toBeGreaterThan(1);
      expect(count).toBeLessThanOrEqual(14);
    }
  });
});

/** They followed the computer's clock, whatever the status bar's said. */
describe("the timeline's labels", () => {
  const labels = (zone: TimeView["zone"]) =>
    ticks({ start: 0, end: 7200 }, 200, T0, { ...UTC_VIEW, zone }).map((k) => k.label);

  it("are round times of the clock that was chosen", () => {
    expect(labels(UTC)).toEqual(["04-13", "01:00", "02:00"]);
    expect(labels({ kind: "named", name: "Asia/Kolkata" })).toEqual(["06:00", "07:00"]);
  });
});

describe("times while a T0 is set", () => {
  const view: TimeView = { ...UTC_VIEW, t0: { ms: T0 + 1_800_000, offsetMin: null } };

  it("are counted from it, on the axis and wherever one is written", () => {
    const axis = ticks({ start: 0, end: 7200 }, 600, T0, view);
    expect(axis.map((k) => [k.t, k.label])).toEqual([
      [0, "-30m"],
      [1800, "T0"],
      [3600, "+30m"],
      [5400, "+1h"],
      [7200, "+1h 30m"],
    ]);
    expect(timeText(T0, view, { clock: true })).toBe("-30:00.000");
    expect(timeText(T0, UTC_VIEW, { clock: true })).toBe("00:00");
  });
});

describe("how long a selection lasts", () => {
  it("is two units at most, and none that is zero", () => {
    expect([45, 725, 11460, 126000, 0].map(lasting)).toEqual([
      "45 s",
      "12 min 5 s",
      "3 h 11 min",
      "1 d 11 h",
      "0 s",
    ]);
  });
});
