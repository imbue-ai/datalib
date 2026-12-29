import { describe, expect, it } from "vitest";
import { clickInList, keyInList, onlyPick, type ListPicks } from "./listSelection";

const ORDER = ["a", "b", "c", "d", "e"];
const keys = (key: string, more = {}) => ({
  key,
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  ...more,
});
const PLAIN = keys("");
const CMD = keys("", { metaKey: true });
const SHIFT = keys("", { shiftKey: true });
const ids = (p: ListPicks | null) => [...(p?.ids ?? [])].sort().join("");

describe("a click in a list", () => {
  it("picks one row alone", () => {
    const p = clickInList({ ...onlyPick("a"), ids: new Set(["a", "b"]) }, ORDER, "c", PLAIN);
    expect(p).toEqual(onlyPick("c"));
  });

  it("adds a row with ⌘, and takes one out again", () => {
    const two = clickInList(onlyPick("a"), ORDER, "c", CMD);
    expect([ids(two), two.current]).toEqual(["ac", "c"]);
    const one = clickInList(two, ORDER, "c", CMD);
    expect([ids(one), one.current]).toEqual(["a", "a"]);
    expect(ids(clickInList(one, ORDER, "a", CMD))).toBe("");
  });

  /** A run grows and shrinks from where it started, not from its last end. */
  it("picks a run with Shift, from the row picked before it", () => {
    const run = clickInList(onlyPick("b"), ORDER, "d", SHIFT);
    expect([ids(run), run.current, run.anchor]).toEqual(["bcd", "d", "b"]);
    expect(ids(clickInList(run, ORDER, "a", SHIFT))).toBe("ab");
  });

  it("adds a run with ⌘ and Shift", () => {
    const two = clickInList(onlyPick("a"), ORDER, "c", CMD);
    const p = clickInList(two, ORDER, "e", { ...SHIFT, metaKey: true });
    expect(ids(p)).toBe("acde");
  });

  it("keeps rows not loaded yet when adding, and forgets them on a plain click", () => {
    const was = { ids: new Set(["a", "far"]), current: "a", anchor: "a" };
    expect(clickInList(was, ORDER, "b", CMD).ids.has("far")).toBe(true);
    expect(clickInList(was, ORDER, "b", PLAIN).ids.has("far")).toBe(false);
  });

  it("starts a run at the row picked when the one it began at is gone", () => {
    const was = { ids: new Set(["b"]), current: "b", anchor: "gone" };
    expect(ids(clickInList(was, ORDER, "d", SHIFT))).toBe("bcd");
  });
});

describe("a key in a list", () => {
  it("moves the pick", () => {
    expect(keyInList(onlyPick("b"), ORDER, keys("ArrowDown"))).toEqual(onlyPick("c"));
    expect(keyInList(onlyPick("a"), ORDER, keys("End"))).toEqual(onlyPick("e"));
    expect(keyInList(onlyPick("a"), ORDER, keys("x"))).toBeNull();
  });

  it("grows and shrinks a run with Shift", () => {
    const down = keys("ArrowDown", { shiftKey: true });
    const three = keyInList(keyInList(onlyPick("b"), ORDER, down)!, ORDER, down)!;
    expect(ids(three)).toBe("bcd");
    expect(ids(keyInList(three, ORDER, keys("ArrowUp", { shiftKey: true })))).toBe("bc");
    expect(ids(keyInList(three, ORDER, keys("End", { shiftKey: true })))).toBe("bcde");
  });

  it("moves among several picked and keeps them, as the table does", () => {
    const two = clickInList(onlyPick("a"), ORDER, "d", CMD);
    const up = keyInList(two, ORDER, keys("ArrowUp"))!;
    expect([ids(up), up.current]).toEqual(["ad", "a"]);
  });

  it("takes every row with ⌘A, and stays where it was", () => {
    const all = keyInList(onlyPick("c"), ORDER, keys("a", { metaKey: true }))!;
    expect([ids(all), all.current]).toEqual(["abcde", "c"]);
    expect(keyInList(onlyPick("c"), [], keys("a", { metaKey: true }))).toBeNull();
  });
});
