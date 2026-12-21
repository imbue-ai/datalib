// The one resolver's rules: a draw pass is one request, an answer is
// kept, an edit drops the answer and redraws, and an answer from before
// an edit is dropped.

import { describe, expect, it } from "vitest";

import { Resolver } from "./resolver";

function fake() {
  const calls: string[][] = [];
  const pending: { keys: string[]; resolve: (m: Map<string, string>) => void }[] = [];
  const errors: string[] = [];
  const r = new Resolver<string>(
    (keys) => {
      calls.push([...keys]);
      return new Promise((resolve) => pending.push({ keys, resolve }));
    },
    (e) => errors.push(e.message),
  );
  const answer = (i = pending.length - 1) =>
    pending[i].resolve(new Map(pending[i].keys.map((k) => [k, `who:${k}`])));
  return { r, calls, pending, errors, answer };
}

const tick = () => new Promise((r) => setTimeout(r, 0));

describe("Resolver", () => {
  it("sends every question drawn in one pass as one request, and keeps the answers", async () => {
    const { r, calls, answer } = fake();
    expect(r.lookup("a")).toBeUndefined();
    expect(r.lookup("b")).toBeUndefined();
    expect(r.lookup("a")).toBeUndefined();
    await tick();
    expect(calls).toEqual([["a", "b"]]);
    answer();
    await r.ask(["a", "b"]);
    expect(r.get("a")).toBe("who:a");
    r.lookup("a");
    await tick();
    expect(calls).toHaveLength(1);
  });

  it("tells subscribers which keys landed, and ask waits for them", async () => {
    const { r, answer } = fake();
    const told: string[][] = [];
    r.subscribe((keys) => told.push([...keys]));
    const asked = r.ask(["x"]);
    await tick();
    answer();
    await asked;
    expect(r.get("x")).toBe("who:x");
    expect(told).toEqual([["x"]]);
  });

  /** A link made in one document has to redraw a grid already showing
   *  the old answer: `dropAnswers` tells every surface, and its next draw
   *  asks again. */
  it("forgets a key on an edit, tells subscribers, and asks again on the next draw", async () => {
    const { r, calls, answer } = fake();
    await (async () => {
      const a = r.ask(["a"]);
      await tick();
      answer();
      await a;
    })();
    const told: string[][] = [];
    r.subscribe((keys) => told.push([...keys]));
    r.dropAnswers(["a"]);
    expect(told).toEqual([["a"]]);
    expect(r.lookup("a")).toBeUndefined();
    await tick();
    expect(calls).toEqual([["a"], ["a"]]);
  });

  it("drops an answer to a question asked before the edit", async () => {
    const { r, pending, answer } = fake();
    r.lookup("a");
    await tick();
    r.dropAnswers(["a"]);
    pending[0].resolve(new Map([["a", "before the edit"]]));
    await tick();
    expect(r.get("a")).toBeUndefined();
    r.lookup("a");
    await tick();
    answer(1);
    await r.ask(["a"]);
    expect(r.get("a")).toBe("who:a");
  });

  it("reports a failed question, keeps the key unknown, and asks again later", async () => {
    const errors: string[] = [];
    let fail = true;
    const r = new Resolver<string>(
      async (keys) => {
        if (fail) throw new Error("index down");
        return new Map(keys.map((k) => [k, `who:${k}`]));
      },
      (e) => errors.push(e.message),
    );
    await r.ask(["a"]);
    expect(errors).toEqual(["index down"]);
    expect(r.get("a")).toBeUndefined();
    fail = false;
    await r.ask(["a"]);
    expect(r.get("a")).toBe("who:a");
  });

  /** A name of nothing in this library: the server has answered, so the key
   *  is not asked about again on every draw, and a surface is told once so
   *  it can say so. A revalidate asks again. */
  it("keeps a key the answer named nothing for absent until revalidated", async () => {
    const calls: string[][] = [];
    const held = new Set<string>();
    const r = new Resolver<string>(
      async (keys) => {
        calls.push([...keys]);
        return new Map(keys.filter((k) => held.has(k)).map((k) => [k, `who:${k}`]));
      },
      () => {},
    );
    const told: string[][] = [];
    r.subscribe((keys) => told.push([...keys]));
    expect(r.isAbsent("a")).toBe(false);
    await r.ask(["a"]);
    expect(r.isAbsent("a")).toBe(true);
    expect(told).toEqual([["a"]]);
    expect(r.lookup("a")).toBeUndefined();
    await tick();
    expect(calls).toEqual([["a"]]);
    r.revalidate();
    await r.ask(["a"]);
    expect(calls).toHaveLength(2);
    expect(told).toEqual([["a"]]);
    held.add("a");
    r.revalidate();
    await r.ask(["a"]);
    expect(r.get("a")).toBe("who:a");
    expect(r.isAbsent("a")).toBe(false);
    expect(told).toEqual([["a"], ["a"]]);
  });

  /** A step's status moves while a sync runs: the chip keeps its answer
   *  on screen while it is asked again, and is redrawn only if it moved. */
  it("revalidates without dropping an answer, and tells only of changes", async () => {
    const answers = new Map([
      ["a", "running"],
      ["b", "succeeded"],
    ]);
    const r = new Resolver<string>(
      async (keys) => new Map(keys.filter((k) => answers.has(k)).map((k) => [k, answers.get(k)!])),
      () => {},
    );
    await r.ask(["a", "b"]);
    const told: string[][] = [];
    r.subscribe((keys) => told.push([...keys].sort()));

    answers.set("a", "succeeded");
    r.revalidate();
    expect(r.get("a")).toBe("running");
    await r.ask(["a", "b"]);
    expect(r.get("a")).toBe("succeeded");
    expect(told).toEqual([["a"]]);

    // Nothing moved: nobody is told.
    r.revalidate();
    await r.ask(["a", "b"]);
    expect(told).toEqual([["a"]]);

    // A key that names nothing any more is dropped, and that is a change.
    answers.delete("b");
    r.revalidate();
    await r.ask(["a"]);
    await tick();
    expect(r.get("b")).toBeUndefined();
    expect(told).toEqual([["a"], ["b"]]);
  });

  /** A contact's photo changed while a question about it was out. That
   *  question's answer may be from before the change, so skipping it left
   *  the old photo on screen until something else moved. */
  it("asks again after a question out when revalidate was called", async () => {
    const { r, calls, pending } = fake();
    const first = r.ask(["a"]);
    await tick();
    pending[0].resolve(new Map([["a", "first photo"]]));
    await first;

    r.revalidate();
    await tick();
    expect(calls).toHaveLength(2);

    // The edit lands while that question is out, and asks for a look.
    r.revalidate();
    await tick();
    expect(calls).toHaveLength(2);

    pending[1].resolve(new Map([["a", "first photo"]]));
    await tick();
    await tick();
    expect(calls).toEqual([["a"], ["a"], ["a"]]);
    expect(r.get("a")).toBe("first photo");

    pending[2].resolve(new Map([["a", "second photo"]]));
    await tick();
    expect(r.get("a")).toBe("second photo");
  });

  /** Asked again once, however many times it was asked for meanwhile: a
   *  sync's frames arrive in bursts. */
  it("folds revalidates made during one question into one more question", async () => {
    const { r, calls, pending } = fake();
    const first = r.ask(["a"]);
    await tick();
    pending[0].resolve(new Map([["a", "x"]]));
    await first;

    r.revalidate();
    await tick();
    r.revalidate();
    r.revalidate();
    r.revalidate();
    pending[1].resolve(new Map([["a", "x"]]));
    await tick();
    await tick();
    expect(calls).toHaveLength(3);

    pending[2].resolve(new Map([["a", "x"]]));
    await tick();
    await tick();
    expect(calls).toHaveLength(3);
  });

  /** `ask` waits for the answer it can rely on, not one already known to
   *  be possibly out of date. */
  it("an ask during a revalidated question waits for the newest answer", async () => {
    const { r, pending } = fake();
    const first = r.ask(["a"]);
    await tick();
    pending[0].resolve(new Map([["a", "old"]]));
    await first;

    r.revalidate();
    await tick();
    r.revalidate();
    let waited = false;
    const asked = r.ask(["a"]).then(() => (waited = true));
    pending[1].resolve(new Map([["a", "old"]]));
    await tick();
    await tick();
    expect(waited).toBe(false);
    pending[2].resolve(new Map([["a", "new"]]));
    await asked;
    expect(r.get("a")).toBe("new");
  });

  /** The first question about a key can predate an edit as well. */
  it("asks again after a first question that was out when revalidate was called", async () => {
    const { r, calls, pending } = fake();
    r.lookup("a");
    await tick();
    r.revalidate();
    pending[0].resolve(new Map([["a", "from before"]]));
    await tick();
    await tick();
    expect(calls).toEqual([["a"], ["a"]]);
    pending[1].resolve(new Map([["a", "now"]]));
    await tick();
    expect(r.get("a")).toBe("now");
  });

  /** A question still waiting for its draw pass to end has not gone out,
   *  so what it hears cannot predate anything. */
  it("does not ask twice for a question that has not gone out yet", async () => {
    const { r, calls, pending } = fake();
    r.lookup("a");
    r.revalidate();
    await tick();
    expect(calls).toEqual([["a"]]);
    pending[0].resolve(new Map([["a", "x"]]));
    await tick();
    await tick();
    expect(calls).toEqual([["a"]]);
  });

  /** An edit drops the key: a look wanted before it is not owed any more,
   *  since the next draw asks afresh. */
  it("forget cancels a look owed for that key", async () => {
    const { r, calls, pending } = fake();
    const first = r.ask(["a"]);
    await tick();
    pending[0].resolve(new Map([["a", "x"]]));
    await first;

    r.revalidate();
    await tick();
    r.revalidate();
    r.dropAnswers(["a"]);
    pending[1].resolve(new Map([["a", "stale"]]));
    await tick();
    await tick();
    expect(calls).toHaveLength(2);
    expect(r.get("a")).toBeUndefined();
  });
});
