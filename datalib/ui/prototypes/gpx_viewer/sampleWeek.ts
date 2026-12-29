// A made-up week in San Francisco, one point a second: 604,800 seconds less
// the gaps where the recorder was off.

import type { TrackLineOut, TrackWaypointOut } from "@/api";
import { buildDoc, metres, type TrackDoc } from "@/cards/trackDoc";

function random(seed: number) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

type LngLat = [number, number];
const HOME: LngLat = [-122.4376, 37.7609];
const HQ: LngLat = [-122.4662, 37.7989];
const CAFE: LngLat = [-122.4212, 37.7599];
const DOCK: LngLat = [-122.3937, 37.7955];
const PARK: LngLat = [-122.4862, 37.7694];
const BEACH: LngLat = [-122.5107, 37.7594];
const HALL: LngLat = [-122.4192, 37.7793];
const HILL: LngLat = [-122.4477, 37.7544];
const HEADLAND: LngLat = [-122.4994, 37.8324];
const LIGHT: LngLat = [-122.5296, 37.8157];

const [WALK, RIDE, DRIVE] = [1.4, 5.2, 11];
type Stop = [leaveAt: number, to: LngLat, speed: number];

const DAYS: { name: string; stops: Stop[]; off?: [number, number] }[] = [
  {
    name: "Monday: Headquarters",
    stops: [
      [7.8, HQ, RIDE],
      [12.2, HALL, DRIVE],
      [14, HQ, DRIVE],
      [18.1, HOME, RIDE],
    ],
  },
  {
    name: "Tuesday: Spacedock",
    stops: [
      [8.2, DOCK, DRIVE],
      [12.5, CAFE, WALK],
      [13.6, DOCK, WALK],
      [19, HOME, DRIVE],
    ],
  },
  {
    name: "Wednesday: run before work",
    stops: [
      [6.4, HILL, 2.8],
      [7, HOME, 2.8],
      [8.4, HQ, RIDE],
      [17.5, CAFE, RIDE],
      [21.2, HOME, WALK],
    ],
    off: [21.9, 23.2],
  },
  {
    name: "Thursday: Headquarters",
    stops: [
      [7.9, HQ, RIDE],
      [13, PARK, WALK],
      [15.5, HQ, WALK],
      [18.4, HOME, RIDE],
    ],
  },
  {
    name: "Friday: concert",
    stops: [
      [8.1, HQ, DRIVE],
      [17, HALL, DRIVE],
      [22.4, HOME, WALK],
    ],
  },
  {
    name: "Saturday: Headlands hike",
    stops: [
      [8.8, HEADLAND, DRIVE],
      [10, LIGHT, 1.1],
      [13.2, HEADLAND, 1.2],
      [15.6, HOME, DRIVE],
    ],
    off: [16.6, 18.1],
  },
  {
    name: "Sunday: along the park",
    stops: [
      [10.1, PARK, WALK],
      [12.4, BEACH, WALK],
      [15.7, CAFE, RIDE],
      [18, HOME, WALK],
    ],
  },
];

/// A way between two places that turns like streets do.
function streets(a: LngLat, b: LngLat, rnd: () => number): LngLat[] {
  const turn = 0.15;
  const [c, s] = [Math.cos(turn), Math.sin(turn)];
  const dx = (b[0] - a[0]) * 0.79;
  const dy = b[1] - a[1];
  const u = dx * c + dy * s;
  const v = -dx * s + dy * c;
  const blocks = Math.max(2, Math.round((Math.abs(u) + Math.abs(v)) / 0.004));
  const way: LngLat[] = [a];
  let [pu, pv] = [0, 0];
  for (let k = 1; k <= blocks; k++) {
    const f = Math.min(1, k / blocks);
    const [nu, nv] = [u * f, v * f];
    const at = (gu: number, gv: number): LngLat => [
      a[0] + (gu * c - gv * s) / 0.79,
      a[1] + gu * s + gv * c,
    ];
    if (rnd() < 0.5) way.push(at(nu, pv));
    else way.push(at(pu, nv));
    way.push(at(nu, nv));
    [pu, pv] = [nu, nv];
  }
  way.push(b);
  return way;
}

const uuid = (rnd: () => number) =>
  "xxxxxxxx-xxxx-5xxx-8xxx-xxxxxxxxxxxx".replace(/x/g, () => Math.floor(rnd() * 16).toString(16));

const segment = (): TrackLineOut["segments"][number] => ({ uuid: null, lng: [], lat: [], at: [] });

export function sampleWeek(): TrackDoc {
  const rnd = random(1701);
  const monday = new Date(2368, 5, 10).getTime();
  const tracks: TrackLineOut[] = [];
  const waypoints: TrackWaypointOut[] = [];
  let here = HOME;
  DAYS.forEach((day, d) => {
    const midnight = monday + d * 86400_000;
    const segments = [segment()];
    let way: LngLat[] | null = null;
    let leg = 0;
    let into = 0;
    let speed = 0;
    let next = 0;
    let [jx, jy] = [0, 0];
    for (let s = 0; s < 86400; s++) {
      const hour = s / 3600;
      if (!way && next < day.stops.length && hour >= day.stops[next][0]) {
        way = streets(here, day.stops[next][1], rnd);
        speed = day.stops[next][2];
        [leg, into] = [0, 0];
        next++;
      }
      if (way) {
        into += speed * (0.75 + 0.35 * Math.sin(s / 41) + 0.25 * rnd());
        while (leg < way.length - 1) {
          const far = metres(...way[leg], ...way[leg + 1]);
          if (into < far) break;
          into -= far;
          leg++;
        }
        if (leg >= way.length - 1) {
          here = way[way.length - 1];
          way = null;
        } else {
          const f = into / metres(...way[leg], ...way[leg + 1]);
          here = [
            way[leg][0] + (way[leg + 1][0] - way[leg][0]) * f,
            way[leg][1] + (way[leg + 1][1] - way[leg][1]) * f,
          ];
        }
      }
      // The receiver's error: it drifts, further when still and indoors.
      const err = way ? 0.0000015 : 0.0000006;
      jx = jx * 0.97 + (rnd() - 0.5) * err * 2;
      jy = jy * 0.97 + (rnd() - 0.5) * err * 2;
      if (day.off && hour >= day.off[0] && hour < day.off[1]) {
        if (segments[segments.length - 1].at.length) segments.push(segment());
        continue;
      }
      const now = segments[segments.length - 1];
      now.lng.push(here[0] + jx);
      now.lat.push(here[1] + jy);
      now.at.push(midnight + s * 1000);
    }
    tracks.push({
      is: "track",
      name: day.name,
      description: "Recorded by a tricorder, one point a second.",
      uuid: uuid(rnd),
      segments,
    });
  });
  const mark = (name: string, description: string, [lng, lat]: LngLat, day: number, hour: number) =>
    waypoints.push({
      name,
      description,
      lng,
      lat,
      uuid: uuid(rnd),
      at: monday + (day * 24 + hour) * 3600_000,
    });
  mark("Starfleet Headquarters", "Main gate. Bikes go round the back.", HQ, 0, 8.6);
  mark("Ten Forward (San Francisco)", "Guinan's other place. Closed on Mondays.", CAFE, 1, 13);
  mark("Spacedock shuttle pier", "Board at gate 4.", DOCK, 1, 8.6);
  mark("Twin Peaks lookout", "Best view of the bay before sunrise.", HILL, 2, 6.8);
  mark("Boothby's garden", "He says the roses are early this year.", PARK, 3, 14.1);
  mark("Concert hall", "Data on violin, 7:30 pm.", HALL, 4, 17.4);
  mark("Trailhead", "Parking is free after 3 pm.", HEADLAND, 5, 9.8);
  mark("Lighthouse", "Closed in fog.\nTunnel opens at 12:30.", LIGHT, 5, 12);
  mark("Ocean Beach", "Cold.", BEACH, 6, 14);
  const way: LngLat[] = [
    HEADLAND,
    [-122.5102, 37.8389],
    [-122.5251, 37.8341],
    [-122.5353, 37.8246],
    LIGHT,
  ];
  tracks.push({
    is: "route",
    name: "Planned: round the headlands",
    description: "A route has places and no times, so it is never highlighted.",
    uuid: uuid(rnd),
    segments: [
      { uuid: null, lng: way.map((p) => p[0]), lat: way.map((p) => p[1]), at: way.map(() => null) },
    ],
  });
  return buildDoc("A week in San Francisco (sample)", tracks, waypoints);
}
