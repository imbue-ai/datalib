import { describe, expect, it } from "vitest";
import {
  filterToken,
  quoteValue,
  replaceToken,
  sameSearch,
  tokenValue,
  withToken,
} from "../src/grid/query";

describe("replaceToken", () => {
  it("puts the token where the key's word was, and keeps the rest", () => {
    expect(
      replaceToken("process:http min_level:info thread:main", "min_level", "min_level:warn"),
    ).toBe("process:http min_level:warn thread:main");
  });

  it("appends when the key was absent, and drops every one of it when the token is null", () => {
    expect(replaceToken("process:http", "min_level", "min_level:warn")).toBe(
      "process:http min_level:warn",
    );
    expect(replaceToken("min_level:info a min_level:warn b", "min_level", null)).toBe("a b");
    expect(replaceToken("", "min_level", null)).toBe("");
  });

  it("leaves a negated word alone: that is a different filter", () => {
    expect(replaceToken("-min_level:warn", "min_level", "min_level:info")).toBe(
      "-min_level:warn min_level:info",
    );
  });
});

describe("tokenValue", () => {
  it("reads the first word with the key, or nothing", () => {
    expect(tokenValue("process:http min_level:warn", "min_level")).toBe("warn");
    expect(tokenValue("process:http", "min_level")).toBeNull();
  });
});

describe("withToken", () => {
  it("adds a word once", () => {
    expect(withToken("a", "b:c")).toBe("a b:c");
    expect(withToken("a b:c", "b:c")).toBe("a b:c");
  });
});

describe("sameSearch", () => {
  /// Typing the space before the next word ran the whole search again,
  /// every tab of it, for the same words.
  it("is blind to spaces at either end, and only there", () => {
    expect(sameSearch("warp core ", "warp core")).toBe(true);
    expect(sameSearch(" warp core", "warp core")).toBe(true);
    expect(sameSearch("warp core b", "warp core")).toBe(false);
    expect(sameSearch('subject:"a  b"', 'subject:"a b"')).toBe(false);
  });
});

/// Mirrors `datalib_query::term_round_trips_through_parse`: a term's value
/// may hold a colon, a free word may not.
describe("filterToken", () => {
  it("quotes a value only where the grammar needs it", () => {
    expect(filterToken("k", "plain", false)).toBe("k:plain");
    expect(filterToken("k", "a:b", false)).toBe("k:a:b");
    expect(filterToken("k", "two words", true)).toBe('-k:"two words"');
    expect(filterToken("k", "-leading", false)).toBe('k:"-leading"');
    expect(quoteValue("a:b")).toBe('"a:b"');
    expect(filterToken("from", "Data", false, true)).toBe('from:"Data"');
  });

  /// JS `\s` lacks U+0085 (NEXT LINE), which the server's tokenizer
  /// (Rust's `char::is_whitespace`) splits on: "Keep only" on a cell
  /// holding `a\u0085-source:gmail` sent two terms under a one-term label.
  it("quotes a value holding any character the server splits on", () => {
    // Every Unicode White_Space character, which is what Rust's
    // `char::is_whitespace` tests for.
    const splitters = [
      ..."\t\n\v\f\r \u0085      　",
      ...Array.from({ length: 11 }, (_, i) => String.fromCharCode(0x2000 + i)),
    ];
    for (const ch of splitters) {
      const value = `a${ch}-source:gmail`;
      const hex = ch.codePointAt(0)!.toString(16);
      expect(filterToken("k", value, false), hex).toBe(`k:"${value}"`);
      expect(filterToken("k", value, true), hex).toBe(`-k:"${value}"`);
      expect(quoteValue(value), hex).toBe(`"${value}"`);
    }
    // A character that only looks like a gap is not one to the server,
    // and stays bare: quoting it would change what a bare value matches.
    expect(filterToken("k", "a​b", false)).toBe("k:a​b");
  });
});
