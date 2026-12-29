// One recording's points in flat arrays, as `TrackMap.ce.vue` draws them.
// Everything it draws or finds is a function of this.

import type { TrackLineOut, TrackWaypointOut } from "@/api";
import type { Range } from "./trackTime";

/// The points `from` up to `to`, and when; NaN where none has a time.
export type Segment = {
  uuid: string | null;
  from: number;
  to: number;
  start: number;
  end: number;
};

export type Track = {
  uuid: string | null;
  is: "track" | "route";
  name: string;
  description: string;
  segments: Segment[];
  /// Seconds from `t0`; null where no point has a time.
  time: Range | null;
  distance: number;
};

export type Waypoint = {
  uuid: string | null;
  name: string;
  description: string;
  lng: number;
  lat: number;
  t: number | null;
};

export type TrackDoc = {
  title: string;
  /// Unix milliseconds of the first point with a time.
  t0: number;
  time: Range | null;
  count: number;
  lng: Float64Array;
  lat: Float64Array;
  /// Web Mercator, 0 to 1 across the world.
  x: Float64Array;
  y: Float64Array;
  /// Seconds from `t0`; NaN where there is none.
  t: Float64Array;
  /// Metres from the start of the point's segment.
  along: Float64Array;
  trackOf: Uint16Array;
  tracks: Track[];
  waypoints: Waypoint[];
};

const RAD = Math.PI / 180;
export const mercX = (lng: number) => (lng + 180) / 360;
export const mercY = (lat: number) =>
  0.5 -
  Math.log(Math.tan(Math.PI / 4 + (Math.max(-85.05, Math.min(85.05, lat)) * RAD) / 2)) /
    (2 * Math.PI);

export function metres(lng1: number, lat1: number, lng2: number, lat2: number): number {
  const dx = (lng2 - lng1) * RAD * Math.cos(((lat1 + lat2) / 2) * RAD);
  const dy = (lat2 - lat1) * RAD;
  return 6371008.8 * Math.hypot(dx, dy);
}

export function buildDoc(
  title: string,
  lines: TrackLineOut[],
  points: TrackWaypointOut[],
): TrackDoc {
  let count = 0;
  let t0 = Infinity;
  for (const line of lines)
    for (const seg of line.segments) {
      count += seg.lng.length;
      for (const at of seg.at) if (at !== null && at < t0) t0 = at;
    }
  for (const w of points) if (w.at !== null && w.at < t0) t0 = w.at;
  if (!Number.isFinite(t0)) t0 = 0;
  const f64 = () => new Float64Array(count);
  const doc: TrackDoc = {
    title,
    t0,
    count,
    time: null,
    lng: f64(),
    lat: f64(),
    x: f64(),
    y: f64(),
    t: f64(),
    along: f64(),
    trackOf: new Uint16Array(count),
    tracks: [],
    waypoints: points.map(({ at, ...w }) => ({ ...w, t: at === null ? null : (at - t0) / 1000 })),
  };
  let i = 0;
  lines.forEach((line, n) => {
    const segments: Segment[] = [];
    let distance = 0;
    for (const seg of line.segments) {
      if (!seg.lng.length) continue;
      const from = i;
      let run = 0;
      let start = NaN;
      let end = NaN;
      for (let k = 0; k < seg.lng.length; k++) {
        const [lng, lat, at] = [seg.lng[k], seg.lat[k], seg.at[k]];
        doc.lng[i] = lng;
        doc.lat[i] = lat;
        doc.x[i] = mercX(lng);
        doc.y[i] = mercY(lat);
        doc.t[i] = at === null ? NaN : (at - t0) / 1000;
        doc.trackOf[i] = n;
        if (i > from) run += metres(doc.lng[i - 1], doc.lat[i - 1], lng, lat);
        doc.along[i] = run;
        if (!Number.isNaN(doc.t[i])) {
          if (Number.isNaN(start)) start = doc.t[i];
          end = doc.t[i];
        }
        i++;
      }
      distance += run;
      segments.push({ uuid: seg.uuid, from, to: i, start, end });
    }
    const dated = segments.filter((s) => !Number.isNaN(s.start));
    const time = dated.length
      ? {
          start: Math.min(...dated.map((s) => s.start)),
          end: Math.max(...dated.map((s) => s.end)),
        }
      : null;
    doc.tracks.push({
      uuid: line.uuid,
      is: line.is,
      name: line.name,
      description: line.description,
      segments,
      time,
      distance,
    });
  });
  const times = doc.tracks.flatMap((tr) => tr.time ?? []);
  if (times.length)
    doc.time = {
      start: Math.min(...times.map((r) => r.start)),
      end: Math.max(...times.map((r) => r.end)),
    };
  return doc;
}

/// The first point of `seg` at or after `t`.
export function firstAt(doc: TrackDoc, seg: Segment, t: number): number {
  let lo = seg.from;
  let hi = seg.to;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (doc.t[mid] < t) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export type Spot = { lng: number; lat: number; track: number; index: number };

/// Where the recording was at `t`, between points if need be; null in a gap.
export function whereAt(doc: TrackDoc, t: number): Spot | null {
  for (let n = 0; n < doc.tracks.length; n++)
    for (const seg of doc.tracks[n].segments) {
      if (!(t >= seg.start && t <= seg.end)) continue;
      const b = Math.min(seg.to - 1, firstAt(doc, seg, t));
      const a = Math.max(seg.from, b - 1);
      const gap = doc.t[b] - doc.t[a];
      const f = gap > 0 ? (t - doc.t[a]) / gap : 0;
      return {
        lng: doc.lng[a] + (doc.lng[b] - doc.lng[a]) * f,
        lat: doc.lat[a] + (doc.lat[b] - doc.lat[a]) * f,
        track: n,
        index: b,
      };
    }
  return null;
}

/// What a stretch of time holds. A few binary searches, so it can be asked
/// for on every frame of a drag.
export function within(
  doc: TrackDoc,
  r: Range,
): { points: number; metres: number; moving: number } {
  let points = 0;
  let far = 0;
  let recorded = 0;
  for (const tr of doc.tracks)
    for (const seg of tr.segments) {
      if (!(seg.end >= r.start && seg.start <= r.end)) continue;
      const a = firstAt(doc, seg, r.start);
      const b = Math.min(seg.to, firstAt(doc, seg, r.end + 1e-6)) - 1;
      if (b < a) continue;
      points += b - a + 1;
      far += doc.along[b] - doc.along[a];
      recorded += doc.t[b] - doc.t[a];
    }
  return { points, metres: far, moving: recorded };
}

/// Metres a second between two times of a segment.
export function meanSpeed(doc: TrackDoc, seg: Segment, from: number, to: number): number {
  const b = Math.min(seg.to - 1, firstAt(doc, seg, to));
  // Between two points far apart in time, the speed is that of the pair.
  const a = Math.max(seg.from, Math.min(b - 1, firstAt(doc, seg, from)));
  const dt = doc.t[b] - doc.t[a];
  return dt > 0 ? (doc.along[b] - doc.along[a]) / dt : 0;
}

/// The point nearest a place on the map, no further than `reach` (Mercator
/// units); one inside `sel` wins over a nearer one outside it.
export function nearest(doc: TrackDoc, x: number, y: number, reach: number, sel: Range | null) {
  let best = -1;
  let bestD = reach * reach;
  let bestIn = false;
  const { x: xs, y: ys, t } = doc;
  for (let i = 0; i < doc.count; i++) {
    const dx = xs[i] - x;
    if (dx > reach || dx < -reach) continue;
    const dy = ys[i] - y;
    const d = dx * dx + dy * dy;
    if (d > reach * reach) continue;
    const inside = sel !== null && t[i] >= sel.start && t[i] <= sel.end;
    if ((inside && !bestIn) || (inside === bestIn && d < bestD)) {
      best = i;
      bestD = d;
      bestIn = inside;
    }
  }
  return best;
}

export type Box = [west: number, south: number, east: number, north: number];

/// What `r` holds, or with none, everything; only of `track` where it is one.
export function boxOf(doc: TrackDoc, r: Range | null, track: number | null = null): Box | null {
  let [w, s, e, n] = [Infinity, Infinity, -Infinity, -Infinity];
  const take = (lng: number, lat: number) => {
    w = Math.min(w, lng);
    e = Math.max(e, lng);
    s = Math.min(s, lat);
    n = Math.max(n, lat);
  };
  for (let i = 0; i < doc.count; i++) {
    if (track !== null && doc.trackOf[i] !== track) continue;
    if (!r || (doc.t[i] >= r.start && doc.t[i] <= r.end)) take(doc.lng[i], doc.lat[i]);
  }
  if (!r && track === null) for (const p of doc.waypoints) take(p.lng, p.lat);
  return w === Infinity ? null : [w, s, e, n];
}

/// What of a recording to show first: a track with the time to select, its
/// own or its segment's (none where it has no times), or a waypoint.
export type Focus = { is: "track"; n: number; time: Range | null } | { is: "waypoint"; n: number };

/// The thing in `doc` whose node is `uuid`; null for one it does not hold.
export function focusOn(doc: TrackDoc, uuid: string): Focus | null {
  const waypoint = doc.waypoints.findIndex((w) => w.uuid === uuid);
  if (waypoint >= 0) return { is: "waypoint", n: waypoint };
  for (const [n, track] of doc.tracks.entries()) {
    if (track.uuid === uuid) return { is: "track", n, time: track.time };
    const seg = track.segments.find((s) => s.uuid === uuid);
    if (seg) {
      const time = Number.isNaN(seg.start) ? null : { start: seg.start, end: seg.end };
      return { is: "track", n, time };
    }
  }
  return null;
}
