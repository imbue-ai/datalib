// The Photos library a person picks is written to both steps: the
// download copies its database, and the render names where the photos
// applet finds each photo's pictures.
import { describe, expect, it } from "vitest";
import { CATALOG } from "../src/config/catalog";
import {
  buildSource,
  listSteps,
  paramsAreRepresentable,
  seedFieldValues,
} from "../src/config/sourceSteps";

const PHOTOS = CATALOG.find((e) => e.type === "apple_photos")!;
const LIBRARY = "~/Pictures/Enterprise.photoslibrary";

describe("the Apple Photos form", () => {
  it("writes the library to the download and to the render", () => {
    const { stepsBody } = buildSource({
      entry: PHOTOS,
      group: "photos",
      name: "Photos",
      values: { ...seedFieldValues(PHOTOS), "library.path": LIBRARY },
      withGroup: false,
    });
    const steps = listSteps(`data_root = "~/datalib"\n\n${stepsBody}`);
    const ingest = steps.find((s) => s.id === "photos/ingest")!;
    const render = steps.find((s) => s.id === "photos/render_markdown")!;
    expect(ingest.params.library).toEqual({ path: LIBRARY });
    expect(render.params).toEqual({ library_path: LIBRARY });
    for (const s of [ingest, render]) {
      expect(paramsAreRepresentable(s, PHOTOS), s.id).toEqual({ ok: true });
    }
  });

  it("opens in the photos applet", () => {
    expect(PHOTOS.applet).toBe("photos");
  });
});
