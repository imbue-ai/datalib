import { afterEach, describe, expect, it, vi } from "vitest";
import {
  annotationsSource,
  held,
  labelText,
  MARK,
  muteProblems,
  NO_APP,
  suggestionText,
  type Annotation,
} from "./annotations";

const THREAD = "datalib:node/7d000000-0000-4000-8000-000000000001";

function said(over: Partial<Annotation>): Annotation {
  return {
    annotation_uuid: Math.random().toString(),
    name: "datalib:annotation/x",
    kind: "filing",
    target: THREAD,
    shown_as: null,
    label_uuid: null,
    value: null,
    text: null,
    decided_how: "manual",
    agent: null,
    reason: null,
    confidence: null,
    run: null,
    decided_at_utc: "2026-12-01T00:00:00+00:00",
    reviewed_at_utc: "2026-12-01T00:00:00+00:00",
    edited_at_utc: null,
    awaiting: false,
    ...over,
  };
}

describe("muting problems", () => {
  afterEach(() => vi.unstubAllGlobals());
  const answers = (status: number, body: unknown) => {
    const fetched = vi.fn(async (_url: string, _init: RequestInit) => {
      return new Response(JSON.stringify(body), { status });
    });
    vi.stubGlobal("fetch", fetched);
    return fetched;
  };
  const PROBLEM = { uuid: "7d000000-0000-4000-8000-000000000001", name: "a missing photo" };

  it("files each problem, by its name, in the label the app made for it", async () => {
    const fetched = answers(200, { changed: 1 });
    await muteProblems([PROBLEM], true);
    await muteProblems([PROBLEM], false);
    const sent = fetched.mock.calls.map(([, init]) => JSON.parse(init.body as string));
    const filing = { targets: [THREAD], role: "muted", shown_as: ["a missing photo"] };
    expect(sent).toEqual([
      { ...filing, in: true },
      { ...filing, in: null },
    ]);
  });

  it("says how to turn the app on where a library has none", async () => {
    answers(502, { error: 'no applet "datalib_annotations"' });
    await expect(muteProblems([PROBLEM], true)).rejects.toThrow(NO_APP);
  });
});

describe("what a thing holds", () => {
  /** A suggestion counts for nothing until Yes: it is only waiting. An out
   *  filing is no label, but is kept apart so it can be taken back. */
  it("reads labels, stars, a pick and comments, and leaves suggestions waiting", () => {
    const now = held([
      said({ label_uuid: "w", label_path: ["Work", "Clients"], value: 1 }),
      said({ label_uuid: "s", label_path: ["Spam"], value: 0 }),
      said({ kind: "rating", value: 4 }),
      said({ kind: "pick", value: -1 }),
      said({ kind: "comment", text: "Engage" }),
      said({ kind: "rating", value: 2, decided_how: "agent", awaiting: true }),
    ]);
    expect(now.labels.map((a) => a.label_uuid)).toEqual(["w"]);
    expect(now.notUnder.map((a) => a.label_uuid)).toEqual(["s"]);
    expect([now.stars, now.pick]).toEqual([4, -1]);
    expect(now.comments.map((c) => c.text)).toEqual(["Engage"]);
    expect(now.waiting.map((a) => a.value)).toEqual([2]);
  });

  it("draws a person's label with the mark and its path", () => {
    expect(labelText(["Work", "Clients"])).toBe(`${MARK} Work › Clients`);
    expect(MARK).toBe("✊");
  });

  it("says what an agent suggests in words", () => {
    expect(suggestionText(said({ label_path: ["Work"], value: 1 }))).toBe("under “Work”");
    expect(suggestionText(said({ label_path: ["Work"], value: 0 }))).toBe("not under “Work”");
    expect(suggestionText(said({ kind: "pick", value: 1 }))).toBe("thumbs up");
    expect(suggestionText(said({ kind: "rating", value: 3 }))).toContain("3 of 5");
  });

  it("names the card for the app, a label, or one thing", () => {
    expect(annotationsSource()).toBe("annotationsView()");
    expect(annotationsSource({ label: "l" })).toBe('annotationsView({"label":"l"})');
    expect(annotationsSource({ target: THREAD, name: null })).toBe(
      `annotationsView({"target":"${THREAD}"})`,
    );
  });
});
