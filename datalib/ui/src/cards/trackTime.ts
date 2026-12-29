// What dragging the time selector does, as functions over values. Times are
// seconds from the document's first point.

import {
  formatAt,
  offsetAt,
  sinceT0,
  wallClock,
  type Shape,
  type TimeView,
} from "@/config/timeView";
import { t0Ticks, t0TickTexts } from "./plot/t0Axis";

export type Range = { start: number; end: number };

export const span = (r: Range) => r.end - r.start;

const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));

/// Both ends pushed together: the length never changes, so at either end of
/// the data the range stops instead of shrinking.
export function moveTo(r: Range, start: number, within: Range): Range {
  const length = Math.min(span(r), span(within));
  const s = clamp(start, within.start, within.end - length);
  return { start: s, end: s + length };
}

/// One end moved; it stops at the other rather than passing it.
export function withStart(r: Range, t: number, within: Range, least: number): Range {
  return { start: clamp(t, within.start, Math.max(within.start, r.end - least)), end: r.end };
}
export function withEnd(r: Range, t: number, within: Range, least: number): Range {
  return { start: r.start, end: clamp(t, Math.min(within.end, r.start + least), within.end) };
}

/// The view after zooming by `factor` with the time at `anchor` kept still.
export function zoomed(view: Range, anchor: number, factor: number, within: Range): Range {
  const length = clamp(span(view) * factor, Math.min(60, span(within)), span(within));
  const share = (anchor - view.start) / span(view);
  return moveTo({ start: 0, end: length }, anchor - share * length, within);
}

const MIN = 60;
const HOUR = 3600;
const DAY = 86400;
const STEPS = [
  1,
  5,
  15,
  30,
  MIN,
  5 * MIN,
  15 * MIN,
  30 * MIN,
  HOUR,
  3 * HOUR,
  6 * HOUR,
  12 * HOUR,
  DAY,
  2 * DAY,
  7 * DAY,
  14 * DAY,
  30 * DAY,
  90 * DAY,
  365 * DAY,
];

/// An instant as the status bar's clock says to write it: in its zone, or
/// as the distance from T0 while one is set.
export function timeText(ms: number, view: TimeView, shape: Shape): string {
  return view.t0 ? sinceT0(ms, view.t0.ms) : formatAt({ ms, offsetMin: null }, view, shape);
}

/// The room a label counted from T0 needs, `-2y 123d 14h 35m`.
const APART_FROM_T0 = 130;

function ticksFromT0(view: Range, width: number, t0: number, from: number): Tick[] {
  const [min, max] = [t0 + view.start * 1000, t0 + view.end * 1000];
  const at = t0Ticks(min, max, from, Math.max(1, width / APART_FROM_T0));
  const labels = t0TickTexts(at, from, max - min);
  return at.map((ms, i) => ({ t: (ms - t0) / 1000, label: labels[i]!, day: false }));
}

export type Tick = { t: number; label: string; day: boolean };

/// Ticks no closer than `apart` pixels, on round times of `clock`, or on
/// whole steps from its T0.
export function ticks(view: Range, width: number, t0: number, clock: TimeView, apart = 74): Tick[] {
  if (clock.t0) return ticksFromT0(view, width, t0, clock.t0.ms);
  const step = STEPS.find((s) => (s / span(view)) * width >= apart) ?? STEPS[STEPS.length - 1];
  const instant = (t: number) => ({ ms: t0 + t * 1000, offsetMin: null });
  const local = t0 / 1000 + offsetAt(instant(view.start), clock.zone) * MIN;
  const out: Tick[] = [];
  for (let k = Math.ceil((view.start + local) / step); ; k++) {
    const t = k * step - local;
    if (t > view.end) return out;
    const w = wallClock(instant(t), clock.zone);
    const day = w.hour === 0 && w.minute === 0 && w.second === 0;
    const shape: Shape = day ? { day: "noYear" } : { clock: true, seconds: step < MIN };
    out.push({ t, day, label: formatAt(instant(t), clock, shape) });
  }
}

/// `45 s`, `12 min 5 s`, `3 h 11 min`, `1 d 11 h`: two units at most, and none
/// that is zero.
export function lasting(seconds: number): string {
  const s = seconds < HOUR ? Math.round(seconds) : Math.round(seconds / MIN) * MIN;
  const parts: [number, string][] = [
    [Math.floor(s / DAY), "d"],
    [Math.floor((s % DAY) / HOUR), "h"],
    [Math.floor((s % HOUR) / MIN), "min"],
    [s % MIN, "s"],
  ];
  const from = parts.findIndex(([n]) => n > 0);
  if (from < 0) return "0 s";
  return parts
    .slice(from, from + 2)
    .filter(([n]) => n > 0)
    .map(([n, unit]) => `${n} ${unit}`)
    .join(" ");
}
