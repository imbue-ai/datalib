import { afterEach, describe, expect, it } from "vitest";
import type { ManageRow } from "@/api";
import { parseCardSource } from "./cardCall";
import { runChipAction, type Chip } from "./chipActions";
import { entities } from "./entities";
import {
  countsOf,
  problemChips,
  problemsQuery,
  problemsSource,
  setCounts,
  severityWord,
  shownProblems,
  withProblems,
} from "./problems";

const SLACK = { kind: "group", id: "slack" } as const;
const RENDER = { kind: "step", id: "slack/render_markdown" } as const;
const INDEX = { kind: "step", id: "unified_grid_and_search_index" } as const;

/// What the index answers: groups of problems, each with one of its rows.
const found = (count: number, source_id: string, step_id: string, severity: string) => ({
  count,
  sample: { source_id, step_id, severity },
});

afterEach(() => setCounts(new Map()));

describe("the count on a source or a step", () => {
  it("adds up its errors and warnings, less the muted ones, which the hover says", () => {
    setCounts(
      countsOf(
        [
          found(2, SLACK.id, RENDER.id, "error"),
          found(5, SLACK.id, "slack/ingest", "warning"),
          found(1, SLACK.id, INDEX.id, "warning"),
          found(7, "gmail", "gmail/ingest", "warning"),
        ],
        [found(3, SLACK.id, RENDER.id, "error"), found(4, SLACK.id, RENDER.id, "warning")],
      ),
    );
    const texts = (row: typeof SLACK | typeof RENDER | typeof INDEX) =>
      problemChips(row).map((c) => [c.kind, c.text]);
    expect(texts(SLACK)).toEqual([
      ["error", "2"],
      ["warning", "6"],
    ]);
    // Every warning its render found is muted: no yellow number at all.
    expect(texts(RENDER)).toEqual([["error", "2"]]);
    expect(texts(INDEX)).toEqual([["warning", "1"]]);
    expect(problemChips(SLACK)[0].title).toBe(
      "2 errors, and 3 more you muted. Double-click for the list.",
    );
  });

  it("comes before what the server says of the row, which stays", () => {
    setCounts(countsOf([found(1, SLACK.id, RENDER.id, "error")], []));
    const grey = { kind: "metric" as const, text: "1", title: "1 pass failed" };
    const row = { ...SLACK, problems: [grey] } as unknown as ManageRow;
    expect(withProblems(row).problems.map((c) => c.kind)).toEqual(["error", "metric"]);
    const system = { ...row, kind: "system", id: "system" } as ManageRow;
    expect(withProblems(system).problems).toEqual([grey]);
  });

  /** The count and the list are one search: a list of something else, or
   *  a count that opened nothing, is what this replaced. */
  it("opens the search that counts it, as a table", () => {
    setCounts(countsOf([found(1, SLACK.id, RENDER.id, "error")], []));
    expect(problemsQuery(SLACK)).toBe("kind:Problem source:slack muted:no");
    expect(problemsQuery(RENDER)).toBe("kind:Problem step:slack/render_markdown muted:no");
    const { args } = parseCardSource(problemsSource(RENDER, "Work Slack")!);
    expect(args[0]).toMatchObject({
      q: problemsQuery(RENDER),
      name: "Problems: Work Slack",
      view: "table",
    });
    expect(problemsSource(INDEX, "Index")).toBeNull();
  });
});

describe("a count drawn inside a chip", () => {
  const uri = "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76";
  const chip: Chip = { ref: { kind: "entity", uri }, shownAs: "Slack" };
  const opened = async (press: Chip) => {
    const sources: string[] = [];
    await runChipAction("open", press, { openCard: (source) => sources.push(source) });
    await entities.ask([uri]);
    await Promise.resolve();
    return sources;
  };

  /** The Library's and a document's source chips carry the same numbers
   *  as the Sources table; a double-click on one opened the source. */
  it("opens its list, where the chip's name opens the source", async () => {
    const view = { label: "Work Slack", row: { ...SLACK, node: uri } as ManageRow };
    (entities as unknown as { known: Map<string, unknown> }).known.set(uri, view);
    setCounts(countsOf([found(1, SLACK.id, RENDER.id, "error")], []));
    expect(await opened({ ...chip, onCount: true })).toEqual([problemsSource(SLACK, "Work Slack")]);
    expect(await opened(chip)).toEqual(['sourceView({"group":"slack"})']);
  });
});

describe("severityWord", () => {
  it("writes a severity as a log level does, and one it does not know as it is", () => {
    expect(["error", "warning"].map(severityWord)).toEqual(["ERROR", "WARN"]);
    expect(severityWord("catastrophic")).toBe("catastrophic");
  });
});

describe("shownProblems", () => {
  /** Eighteen "not in the export" lines pushed a group chat's body off the pane. */
  it("folds away all but the first few lines, errors first", () => {
    const warnings = Array.from({ length: 18 }, (_, i) => i);
    expect(shownProblems([], warnings, false)).toEqual({
      errors: [],
      problems: [0, 1, 2],
      hidden: 15,
    });
    expect(shownProblems(["e"], warnings, false)).toEqual({
      errors: ["e"],
      problems: [0, 1],
      hidden: 16,
    });
    expect(shownProblems(["e"], warnings, true)).toEqual({
      errors: ["e"],
      problems: warnings,
      hidden: 0,
    });
    expect(shownProblems([], [0, 1, 2], false).hidden).toBe(0);
  });
});
