import { describe, expect, it } from "vitest";
import {
  decoratePlaces,
  geoText,
  nearQuery,
  parseGeo,
  placeLook,
  placeMenu,
  placeName,
} from "./placeChip";

describe("parseGeo", () => {
  it("reads a geo: URI's latitude and longitude, and nothing else", () => {
    expect(parseGeo("geo:51.82,-0.09")).toEqual({ lat: 51.82, lon: -0.09 });
    expect(parseGeo("GEO:51.82,-0.09,120;u=50")).toEqual({ lat: 51.82, lon: -0.09 });
    expect(parseGeo("geo:-12.5,130.8;crs=wgs84")).toEqual({ lat: -12.5, lon: 130.8 });
    for (const bad of [
      "geo:95,0",
      "geo:0,181",
      "geo:north,west",
      "geo:51.82",
      "https://example.com/geo:1,2",
      "geo:1,2 onclick",
    ]) {
      expect(parseGeo(bad), bad).toBeNull();
    }
  });
});

describe("a place chip", () => {
  /** A link's text is only what someone called the place: the chip
   *  always says where the href puts it. */
  it("shows the name it was given, and its coordinates on hover", () => {
    const g = { lat: 51.4618, lon: -0.1384 };
    expect(geoText(g)).toBe("51.4618, -0.1384");
    expect(placeName("51.4618, -0.1384", g)).toBe("");
    expect(placeName(" Longbourn ", g)).toBe("Longbourn");
    const named = placeLook("Longbourn", g);
    expect([named.text, named.title]).toEqual(["Longbourn", "Longbourn\n51.4618, -0.1384"]);
    const bare = placeLook("", g);
    expect([bare.text, bare.title]).toEqual(["51.4618, -0.1384", "51.4618, -0.1384"]);
  });

  it("offers the map, the copies and a search near it", () => {
    const g = { lat: 51.82, lon: -0.09 };
    expect(placeMenu("Longbourn", g).map((e) => e.label)).toEqual([
      "Show on the map",
      "Copy 51.82, -0.09",
      "Copy “Longbourn”",
      "Everything within 1 km",
    ]);
    expect(placeMenu("", g).map((e) => e.id)).toEqual(["open", "copy-id", "search"]);
  });

  /** About a kilometre each way, wider in longitude away from the equator. */
  it("searches a box around it", () => {
    const [w, s, e, n] = nearQuery({ lat: 60, lon: 10 }).slice(5).split(",").map(Number);
    expect(n! - s!).toBeCloseTo(2 / 111.32, 4);
    expect(e! - w!).toBeCloseTo((n! - s!) * 2, 3);
  });

  it("draws every geo: link, and leaves one that names no place", () => {
    const p = document.createElement("p");
    p.innerHTML = '<a href="geo:51.82,-0.09">Longbourn</a> <a href="geo:99,0">Nowhere</a>';
    decoratePlaces(p);
    const [ok, bad] = Array.from(p.querySelectorAll<HTMLElement>("a"));
    expect(ok!.classList.contains("chip")).toBe(true);
    expect(ok!.dataset.geo).toBe("51.82,-0.09");
    expect(ok!.textContent).toBe("Longbourn");
    expect(bad!.classList.contains("chip")).toBe(false);
    decoratePlaces(p);
    expect(ok!.dataset.shownAs).toBe("Longbourn");
  });
});
