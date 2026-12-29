import type { TrackLineOut, TrackWaypointOut } from "@/api";
import { buildDoc, type TrackDoc } from "@/cards/trackDoc";

/// A dropped file. The real viewer gets its points from Datalib's Rust
/// reader; this is enough to try a file of your own on the prototype.
export function parseGpx(text: string, fileName: string): TrackDoc {
  const xml = new DOMParser().parseFromString(text, "application/xml");
  const root = xml.documentElement;
  // A browser hands back what it read before the mistake, with a note in it.
  if (xml.getElementsByTagName("parsererror").length)
    throw new Error("it is not whole XML; it may be cut off partway");
  if (root.localName !== "gpx")
    throw new Error(`not GPX: its first element is <${root.localName}>`);
  const said = (el: Element, tag: string) => {
    for (let c = el.firstElementChild; c; c = c.nextElementSibling)
      if (c.localName === tag) return c.textContent?.trim() ?? "";
    return "";
  };
  const point = (el: Element) => {
    const at = Date.parse(said(el, "time"));
    return {
      lng: Number(el.getAttribute("lon")),
      lat: Number(el.getAttribute("lat")),
      at: Number.isNaN(at) ? null : at,
    };
  };
  const segment = (of: Element, tag: string) => {
    const points = [...of.children].filter((c) => c.localName === tag).map(point);
    return {
      uuid: null,
      lng: points.map((p) => p.lng),
      lat: points.map((p) => p.lat),
      at: points.map((p) => p.at),
    };
  };
  const tracks: TrackLineOut[] = [];
  const waypoints: TrackWaypointOut[] = [];
  let title = "";
  for (const el of root.children) {
    const words = () => ({
      name: said(el, "name"),
      description: [said(el, "cmt"), said(el, "desc")].filter(Boolean).join("\n"),
      uuid: null,
    });
    if (el.localName === "metadata") title = said(el, "name");
    if (el.localName === "wpt") {
      const w = words();
      waypoints.push({ ...w, ...point(el), name: w.name || "Waypoint" });
    }
    if (el.localName === "rte")
      tracks.push({
        ...words(),
        is: "route",
        segments: [segment(el, "rtept")],
      });
    if (el.localName === "trk")
      tracks.push({
        ...words(),
        is: "track",
        segments: [...el.children]
          .filter((c) => c.localName === "trkseg")
          .map((s) => segment(s, "trkpt")),
      });
  }
  tracks.forEach((tr, n) => (tr.name ||= `${tr.is === "route" ? "Route" : "Track"} ${n + 1}`));
  return buildDoc(title || fileName.replace(/\.gpx$/i, ""), tracks, waypoints);
}
