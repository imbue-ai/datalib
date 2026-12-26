// How far into search the wizard puts a source: out of the `unified_grid_and_search_index` step's
// `not_searched` for its words, an `embed` step for its meaning. A
// time-series source never gets an embed step, whichever caller asks for
// one; any other source still can.

import { describe, expect, it } from "vitest";

import {
  embedsPicturesOf,
  listSteps,
  resolveNamesOf,
  searchIndexingOf,
  setPictureSteps,
  setResolveNames,
  setSearchSteps,
} from "./sourceSteps";

const config = (type: string) => `[[groups]]
id = "away-team"
type = "${type}"

[[steps]]
id = "away-team/ingest"

[[steps]]
id = "away-team/render_markdown"
inputs = ["away-team/ingest"]

[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
inputs = ["*/render_markdown"]

[[steps]]
id = "unified_grid_and_search_index/embedding_map"
inputs = ["*/embed"]
`;

const embeds = (text: string) =>
  listSteps(text)
    .filter((s) => s.function === "embed")
    .map((s) => s.id);

const notSearched = (text: string) =>
  listSteps(text).find((s) => s.function === "unified_grid_and_search_index")?.params?.not_searched;

describe("setSearchSteps", () => {
  it("gives a garmin source its words and no embed step", () => {
    const out = setSearchSteps(config("garmin"), "away-team", "keyword_and_embed");
    expect(embeds(out)).toEqual([]);
    expect(notSearched(out)).toBeUndefined();
    expect(searchIndexingOf(listSteps(out), "away-team")).toBe("keyword");
  });

  it("still embeds a source of any other type, reading the `unified_grid_and_search_index` step", () => {
    const out = setSearchSteps(config("email"), "away-team", "keyword_and_embed");
    expect(embeds(out)).toEqual(["away-team/embed"]);
    expect(listSteps(out).find((s) => s.id === "away-team/embed")?.inputs).toEqual([
      "unified_grid_and_search_index/unified_grid_and_search_index",
    ]);
    expect(searchIndexingOf(listSteps(out), "away-team")).toBe("keyword_and_embed");
  });

  /// Out of search is said on the `unified_grid_and_search_index` step, and in again takes it back
  /// off the list, leaving no empty one behind.
  it("lists a source kept out of search in not_searched, and takes it off again", () => {
    const embedded = setSearchSteps(config("email"), "away-team", "keyword_and_embed");
    const out = setSearchSteps(embedded, "away-team", "none");
    expect(notSearched(out)).toEqual(["away-team"]);
    expect(embeds(out)).toEqual([]);
    expect(searchIndexingOf(listSteps(out), "away-team")).toBe("none");
    const back = setSearchSteps(out, "away-team", "keyword");
    expect(notSearched(back)).toBeUndefined();
    expect(back).not.toContain("not_searched");
    expect(searchIndexingOf(listSteps(back), "away-team")).toBe("keyword");
  });
});

describe("setPictureSteps", () => {
  /// A Lightroom source's pictures get a step of their own, reading the
  /// index, under the one embedder lock; a source of another type gets
  /// none, and leaving search takes the step away.
  it("embeds a Lightroom source's pictures while it is searched", () => {
    const out = setPictureSteps(config("lightroom"), "away-team", true);
    const step = listSteps(out).find((s) => s.id === "away-team/embed_images");
    expect(step?.inputs).toEqual(["unified_grid_and_search_index/unified_grid_and_search_index"]);
    expect(out).toContain('command = "datalib-step run embed_images lightroom"');
    expect(out).toMatch(/id = "away-team\/embed_images"(?:(?!\[\[)[\s\S])*locks = \["embedder"\]/);
    expect(embedsPicturesOf(listSteps(out), "away-team")).toBe(true);
    expect(setPictureSteps(out, "away-team", true)).toBe(out);

    const off = setPictureSteps(out, "away-team", false);
    expect(embedsPicturesOf(listSteps(off), "away-team")).toBe(false);

    const unsearched = setSearchSteps(out, "away-team", "none");
    expect(embedsPicturesOf(listSteps(unsearched), "away-team")).toBe(false);
    expect(setPictureSteps(unsearched, "away-team", true)).toBe(unsearched);
  });

  /// The images a chat's messages, a folder's notes or a mailbox's
  /// emails carry are its pictures too.
  it("embeds the images a Markdown, a Slack or a mail source carries", () => {
    for (const type of ["markdown", "slack", "email"]) {
      const out = setPictureSteps(config(type), "away-team", true);
      expect(out).toContain(`command = "datalib-step run embed_images ${type}"`);
    }
  });

  /// Photos keeps a JPEG of each photo in its library, which the step
  /// reads as it reads a Lightroom preview.
  it("embeds an Apple Photos library's pictures", () => {
    const out = setPictureSteps(config("apple_photos"), "away-team", true);
    expect(out).toContain('command = "datalib-step run embed_images apple_photos"');
  });

  it("gives a source of any other type no picture step", () => {
    const text = config("garmin");
    expect(setPictureSteps(text, "away-team", true)).toBe(text);
  });
});

describe("setResolveNames", () => {
  const said = (text: string) => resolveNamesOf(listSteps(text));

  it("says it on the index step, beside what the step already holds", () => {
    const text = setSearchSteps(config("slack"), "away-team", "none");
    expect(said(text)).toBeNull();
    const next = setResolveNames(text, "contact_or_source");
    expect(said(next)).toBe("contact_or_source");
    expect(searchIndexingOf(listSteps(next), "away-team")).toBe("none");
  });

  /// Left out, the next source added would turn names back on.
  it("writes off rather than leaving the key out", () => {
    const off = setResolveNames(setResolveNames(config("slack"), "contact_or_source"), "off");
    expect(said(off)).toBe("off");
    expect(off.match(/resolve_names/g)).toHaveLength(1);
  });

  it("leaves a config that already says so, or has no index step, as written", () => {
    const text = setResolveNames(config("slack"), "source");
    expect(setResolveNames(text, "source")).toBe(text);
    const noIndex = '[[groups]]\nid = "away-team"\ntype = "slack"\n';
    expect(setResolveNames(noIndex, "contact_or_source")).toBe(noIndex);
  });
});
