import { describe, expect, it } from "vitest";
import type { SearchKeySpec } from "@/api";
import { chipWords, completingAt, dateWords, termValue, words } from "./queryText";

const KEYS: SearchKeySpec[] = [
  { key: "source", aliases: ["source_id"], values: { kind: "source" }, partial: false },
  { key: "channel", aliases: [], values: { kind: "text" }, partial: false },
  { key: "step", aliases: [], values: { kind: "step" }, partial: false },
  { key: "author_handle", aliases: ["handle"], values: { kind: "text" }, partial: false },
  { key: "from", aliases: ["author"], values: { kind: "person" }, partial: true },
  { key: "after", aliases: [], values: { kind: "stamp" }, partial: false },
  { key: "at", aliases: [], values: { kind: "node" }, partial: false },
  { key: "under", aliases: [], values: { kind: "node" }, partial: false },
];

/** `|` marks the cursor. */
function at(typed: string) {
  const pos = typed.indexOf("|");
  return completingAt(typed.slice(0, pos) + typed.slice(pos + 1), pos);
}

describe("words", () => {
  it("splits as datalib_query does, with each word's place", () => {
    const q = 'level:warn hello -target:sqlx "two words" k:"a b"';
    expect(words(q).map((w) => [q.slice(w.from, w.to), w.key, w.value, w.negate])).toEqual([
      ["level:warn", "level", "warn", false],
      ["hello", null, "hello", false],
      ["-target:sqlx", "target", "sqlx", true],
      ['"two words"', null, '"two words"', false],
      ['k:"a b"', "k", "a b", false],
    ]);
    const neg = words(q)[2];
    expect(q.slice(neg.valueFrom, neg.to)).toBe("sqlx");
  });

  /** A lone `-`, an empty key or an empty value is not a term. */
  it("leaves malformed terms as free text", () => {
    expect(words("- :x key: -foo").map((w) => w.key)).toEqual([null, null, null, null]);
  });

  it("splits a term at its first colon, so a value may hold more", () => {
    const [w] = words("from:email:ann@example.com");
    expect([w.key, w.value]).toEqual(["from", "email:ann@example.com"]);
  });
});

describe("completingAt", () => {
  it("is a key while the word has no colon before the cursor", () => {
    expect(at("budget chan|")).toEqual({ kind: "key", from: 7, to: 11, typed: "chan" });
    expect(at("-chan|")).toEqual({ kind: "key", from: 1, to: 5, typed: "chan" });
    expect(at("cha|nnel:bridge")).toEqual({ kind: "key", from: 0, to: 7, typed: "cha" });
  });

  it("is a value past the colon, with the rest of the query to narrow it", () => {
    expect(at("is:document channel:br| budget")).toEqual({
      kind: "value",
      key: "channel",
      from: 20,
      to: 22,
      typed: "br",
      rest: "is:document budget",
    });
    expect(at('channel:"two w|')).toMatchObject({ kind: "value", typed: "two w" });
    expect(at("channel:|")).toMatchObject({ kind: "value", key: "channel", typed: "" });
  });

  /** `@` at the start of a word picks a person in any role. */
  it("reads @ as a person for with:", () => {
    expect(at("budget @rik|")).toEqual({
      kind: "value",
      key: "with",
      from: 7,
      to: 11,
      typed: "rik",
      rest: "budget",
      prefix: "with:",
    });
    expect(at("-@|")).toMatchObject({ kind: "value", from: 1, typed: "", prefix: "with:" });
    expect(at("ann@x.c|")).toBeNull();
  });

  it("offers nothing between words or for what cannot start a key", () => {
    expect(at("a | b")).toBeNull();
    expect(at("|")).toBeNull();
    expect(at('"phr|')).toBeNull();
    expect(at("3d|")).toBeNull();
  });
});

describe("termValue", () => {
  it("mirrors datalib_query::term", () => {
    expect(termValue("plain")).toBe("plain");
    expect(termValue("a:b")).toBe("a:b");
    expect(termValue("two words")).toBe('"two words"');
    expect(termValue("-leading")).toBe('"-leading"');
    expect(termValue('say "hi" \\ done')).toBe('"say \\"hi\\" \\\\ done"');
    expect(termValue("Data", true)).toBe('"Data"');
  });
});

describe("chipWords", () => {
  it("draws a source, a group or a step as its chip, by key or alias", () => {
    const q = "source:slack channel:bridge -step:slack/ingest";
    expect(
      chipWords(q, KEYS).map(({ word, chip }) => [q.slice(word.valueFrom, word.to), chip]),
    ).toEqual([
      ["slack", { kind: "entry", entry: { kind: "group", id: "slack" } }],
      ["slack/ingest", { kind: "entry", entry: { kind: "step", id: "slack/ingest" } }],
    ]);
    expect(chipWords("nope:slack", KEYS)).toEqual([]);
  });

  it("draws one of your contacts as its chip", () => {
    expect(chipWords("from:contact:c-1", KEYS).map(({ chip }) => chip)).toEqual([
      { kind: "contact", id: "c-1" },
    ]);
  });

  /** A person is a chip only by a handle: a name matches in part. */
  it("draws a person's handle as their chip, and leaves a name as text", () => {
    const q = "from:email:riker@enterprise.org author:Riker author:tel:+12025550101";
    expect(chipWords(q, KEYS).map(({ chip }) => chip)).toEqual([
      { kind: "person", handle: "email:riker@enterprise.org" },
      { kind: "person", handle: "tel:+12025550101" },
    ]);
  });

  /** A node is a chip by the uuid its value ends in, however written; a
   *  value with none is text, which the search refuses. */
  it("draws an at: or under: value ending in a uuid as the node's chip", () => {
    const id = "1701d000-abcd-4e00-a000-0000000000ef";
    const q = `under:Off-Duty-1701D000ABCD4E00A0000000000000EF -at:${id} under:riker`;
    expect(chipWords(q, KEYS).map(({ chip }) => chip)).toEqual([
      { kind: "node", uri: `datalib:node/${id}` },
      { kind: "node", uri: `datalib:node/${id}` },
    ]);
  });
});

describe("dateWords", () => {
  /** A date menu searched `after:2369-05-28 before:2369-05-29`, drawn as
   *  plain text where every other date in the app is a chip. */
  it("draws a date key's value as a date when it reads as one", () => {
    const q = "after:2369-05-28 after:2026-04-15T10:05:00Z after:yesterday channel:2026-01-01";
    expect(dateWords(q, KEYS).map((w) => q.slice(w.valueFrom, w.to))).toEqual([
      "2369-05-28",
      "2026-04-15T10:05:00Z",
    ]);
  });
});
