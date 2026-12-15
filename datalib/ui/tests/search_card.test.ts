import { describe, expect, it } from "vitest";
import { freeText, markWords, pickedSource, searchTitle, setSource } from "../src/cards/search";

describe("the picked source, as the query says it", () => {
  it("is the one source filter, typed or clicked", () => {
    expect(pickedSource("risa source:slack")).toBe("slack");
    expect(pickedSource('source:"tng email"')).toBe("tng email");
    expect(pickedSource("risa")).toBeNull();
  });

  it("is none when the query names several, or only excludes one", () => {
    expect(pickedSource("source:slack source:tng_email")).toBeNull();
    expect(pickedSource("-source:slack")).toBeNull();
  });

  it("replaces every source filter and leaves the rest of the query", () => {
    expect(setSource("source:slack risa source:tng_email", "notion")).toBe("risa source:notion");
    expect(setSource("risa source:slack -source:garmin", null)).toBe("risa -source:garmin");
    expect(setSource("", "slack")).toBe("source:slack");
  });
});

describe("markWords", () => {
  it("marks whole words of the free text, case-blind", () => {
    expect(markWords("Off to Risa, not Risan", "author:x risa")).toEqual([
      { text: "Off to ", hit: false },
      { text: "Risa", hit: true },
      { text: ", not Risan", hit: false },
    ]);
  });
  it("marks nothing when only filters were typed", () => {
    expect(markWords("anything", "kind:chat")).toEqual([{ text: "anything", hit: false }]);
  });
  it("marks the words of a quoted phrase", () => {
    expect(markWords("warp core", '"warp core"').filter((p) => p.hit)).toHaveLength(2);
  });
  it("finds free text among filter words", () => {
    expect(freeText("kind:chat  warp   -author:q core")).toBe("warp core");
  });
});

describe("a search's tab name", () => {
  const names: Record<string, string> = {
    "contact:c1": "William T. Riker",
    "email:riker@enterprise.starfleet": "Will Riker",
  };
  const nameOf = (value: string) => names[value] ?? null;

  /** "Everything with" titled its tab `Search: with:contact:6277af2c-…`. */
  it("calls a person by their name, and everything with one of them so", () => {
    expect(searchTitle("with:contact:c1", nameOf)).toBe("Everything with William T. Riker");
    expect(searchTitle("from:email:riker@enterprise.starfleet is:document", nameOf)).toBe(
      "Search: from:Will Riker is:document",
    );
    expect(searchTitle("with:contact:c2", nameOf)).toBe("Search: with:contact:c2");
    expect(searchTitle("warp core", nameOf)).toBe("Search: warp core");
    const day = (v: string) => (v === "2369-04-15" ? "Tue, Apr 15, 2369" : null);
    expect(searchTitle("after:2369-04-15 risa", day)).toBe("Search: after:Tue, Apr 15, 2369 risa");
  });

  /** `under:` and `at:` titled the tab by the uuid a place is searched
   *  by: `Search: under:00000000-0000-8eda-…`. A value is named under its
   *  key, so an `id:` that happens to be a uuid stays as written. */
  it("calls a place by its name, under its key", () => {
    const FOLDER = "00000000-0000-8eda-9d79-3ae51e3223b0";
    const place = (value: string, key: string) =>
      (key === "under" || key === "at") && value.endsWith(FOLDER) ? "Off duty" : null;
    expect(searchTitle(`-under:${FOLDER} at:Off-Duty-${FOLDER} id:${FOLDER}`, place)).toBe(
      `Search: -under:Off duty at:Off duty id:${FOLDER}`,
    );
  });

  /** A pick in the Library writes the place into the query, and the tab
   *  is still called the place, as a folder is in a file browser. */
  it("calls a search held to one place the place, after what else it asks", () => {
    const FOLDER = "00000000-0000-8eda-9d79-3ae51e3223b0";
    const place = (value: string, key: string) =>
      (key === "under" && value === FOLDER) || (key === "source" && value === "tng_photos")
        ? "Off duty"
        : null;
    expect(searchTitle(`under:${FOLDER} is:document`, place)).toBe("Off duty");
    expect(searchTitle(`under:${FOLDER} tactical`, place)).toBe("Search: tactical in Off duty");
    expect(searchTitle("source:tng_photos is:document", place)).toBe("Off duty");
    expect(searchTitle(`under:${FOLDER} source:tng_photos`, place)).toBe(
      "Search: under:Off duty source:Off duty",
    );
    expect(searchTitle("source:slack warp", place)).toBe("Search: source:slack warp");
  });
});
