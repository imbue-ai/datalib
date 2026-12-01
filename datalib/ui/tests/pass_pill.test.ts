import { describe, expect, it } from "vitest";
import type { FreeSpace, ManageRow, PassRow, PassState, Upgrade } from "@/api";
import {
  freeSpaceView,
  keepsItsName,
  reRunRows,
  rerenderSources,
  sourceRows,
  upgradeView,
  upgrading,
  upgradingView,
} from "@/pass";

const step = (
  step: string,
  state: PassState,
  error: string | null = null,
  store_bytes?: { before: number; after: number },
): PassRow => ({ step, state, error, ...(store_bytes ? { store_bytes } : {}) });

describe("upgradeView", () => {
  /// A source counts once however many steps it has, and is finished
  /// only when every one of them is.
  it("counts sources, not steps, while the pass runs", () => {
    const view = upgradeView(
      {
        upgrading: true,
        migrating: true,
        settled: false,
        steps: [
          step("enterprise-mail/ingest", "done"),
          step("enterprise-mail/render_markdown", "done"),
          step("holodeck-slack/ingest", "done"),
          step("holodeck-slack/render_markdown", "running"),
          step("ten-forward/ingest", "waiting"),
        ],
        rerender: [],
        request: null,
      },
      false,
    );
    expect(view).toMatchObject({ tone: "updating", label: "Updating data · 1 of 3" });
    expect(view?.rows.map((r) => r.said)).toEqual(["Done", "Updating…", "Waiting"]);
  });

  it("turns red after the pass for a source it could not update, until dismissed", () => {
    const upgrade: Upgrade = {
      upgrading: false,
      migrating: false,
      settled: true,
      steps: [step("enterprise-mail/ingest", "done"), step("holodeck-slack/ingest", "failed", "x")],
      rerender: [],
      request: null,
    };
    const view = upgradeView(upgrade, false);
    expect(view).toMatchObject({ tone: "failed", label: "1 source could not be updated" });
    expect(view?.rows.map((r) => r.group)).toEqual(["holodeck-slack"]);
    expect(upgradeView(upgrade, true)).toBeNull();
  });

  /// Once the gate is lifted, a step the launch found in another shape
  /// and that has not run again keeps the offer to run it.
  it("offers to re-run what the launch found in another shape", () => {
    const steps = [
      "slack/render_markdown",
      "unified_grid_and_search_index/unified_grid_and_search_index",
    ];
    const view = upgradeView(
      {
        upgrading: true,
        migrating: false,
        settled: true,
        steps: [],
        rerender: steps,
        request: null,
      },
      false,
    );
    expect(view?.action).toEqual({ label: "Re-run now", steps });
    expect(view?.rows.map((r) => r.group)).toEqual(["slack", "unified_grid_and_search_index"]);
  });

  /// A source that could not be updated is the louder news.
  it("reports a failed update before a re-run", () => {
    const view = upgradeView(
      {
        upgrading: true,
        migrating: false,
        settled: true,
        steps: [step("mail/ingest", "failed", "refused")],
        rerender: ["slack/render_markdown"],
        request: null,
      },
      false,
    );
    expect(view?.tone).toBe("failed");
    expect(view?.action).toBeUndefined();
  });

  it("is gone once a pass is over with nothing failed, or when there was none", () => {
    expect(
      upgradeView(
        {
          upgrading: false,
          migrating: false,
          settled: true,
          steps: [step("a/ingest", "done")],
          rerender: [],
          request: null,
        },
        false,
      ),
    ).toBeNull();
    expect(
      upgradeView(
        {
          upgrading: false,
          migrating: false,
          settled: true,
          steps: [],
          rerender: [],
          request: null,
        },
        false,
      ),
    ).toBeNull();
  });
});

describe("freeSpaceView", () => {
  const pass = (over: Partial<FreeSpace>): FreeSpace => ({
    id: "w1",
    kind: "collect",
    running: true,
    error: null,
    steps: [],
    ...over,
  });

  /// Guards the free-space pass that said nothing for minutes: while it
  /// runs the pill counts sources done and adds up what they gave back.
  it("counts sources and the bytes freed so far while it runs", () => {
    const view = freeSpaceView(
      pass({
        steps: [
          step("enterprise-mail/ingest", "done", null, {
            before: 6_600_000_000,
            after: 3_100_000_000,
          }),
          step("enterprise-mail/render_markdown", "done", null, {
            before: 1_200_000_000,
            after: 1_000_000_000,
          }),
          step("holodeck-slack/ingest", "running"),
          step("ten-forward/ingest", "waiting"),
        ],
      }),
      false,
    );
    expect(view).toMatchObject({
      tone: "updating",
      label: "Freeing space · 1 of 3 · 3.7 GB freed",
    });
    expect(view?.rows.map((r) => r.said)).toEqual(["Done · 3.7 GB", "Freeing…", "Waiting"]);
  });

  it("says it is freeing space before the loop has taken it up", () => {
    expect(freeSpaceView(pass({}), false)).toMatchObject({
      tone: "updating",
      label: "Freeing space",
    });
  });

  /// A step with no store to shrink reports no size: done, and nothing freed.
  it("says what it gave back once over, until dismissed", () => {
    const over = pass({
      running: false,
      steps: [
        step("a/ingest", "done", null, { before: 3000, after: 1000 }),
        step("a/embed", "done"),
      ],
    });
    expect(freeSpaceView(over, false)).toMatchObject({ tone: "done", label: "Freed 2.0 kB" });
    expect(freeSpaceView(over, true)).toBeNull();
    expect(freeSpaceView(null, false)).toBeNull();
  });

  it("turns red for a source it could not shrink, or a pass refused whole", () => {
    expect(
      freeSpaceView(
        pass({
          running: false,
          error: "could not free up disk in a/ingest",
          steps: [step("a/ingest", "failed", "needs about its size again")],
        }),
        false,
      ),
    ).toMatchObject({ tone: "failed", label: "1 source could not free space" });
    expect(
      freeSpaceView(pass({ running: false, error: 'no step "borg/ingest"' }), false),
    ).toMatchObject({ tone: "failed", label: "Could not free up disk space" });
  });
});

describe("the sources of a pass", () => {
  /// The list named each source by its raw id; each row now carries the
  /// group, so it is drawn as the source's chip under its configured name.
  it("carry their group, and the search index its plain name", () => {
    const upgrade: Upgrade = {
      upgrading: true,
      migrating: false,
      settled: true,
      steps: [
        step("enterprise-mail/ingest", "done"),
        step("enterprise-mail/render_markdown", "failed", "no datalib-step"),
        step("unified_grid_and_search_index/unified_grid_and_search_index", "done"),
      ],
      rerender: [
        "ten-forward/render_markdown",
        "ten-forward/embed",
        "unified_grid_and_search_index/unified_grid_and_search_index",
      ],
      request: null,
    };
    expect(sourceRows(upgrade.steps)).toEqual([
      {
        group: "enterprise-mail",
        source: "enterprise-mail",
        state: "failed",
        error: "no datalib-step",
        freed: null,
      },
      {
        group: "unified_grid_and_search_index",
        source: "Search index",
        state: "done",
        error: null,
        freed: null,
      },
    ]);
    expect(rerenderSources(upgrade)).toEqual([
      { group: "ten-forward", source: "ten-forward" },
      { group: "unified_grid_and_search_index", source: "Search index" },
    ]);
    expect(keepsItsName("unified_grid_and_search_index")).toBe(true);
    expect(keepsItsName("enterprise-mail")).toBe(false);
  });
});

describe("upgrading", () => {
  /// The library waits on the server's one field, which it keeps true
  /// while the pass runs, while anything the pass found in another shape
  /// has not run again, and while the request re-running them is open. The
  /// page pieced that together from three fields read apart, and saw a
  /// re-run as stuck in the moment between the pass and its request.
  it("waits on the upgrade's one field", () => {
    const base: Upgrade = {
      upgrading: false,
      migrating: false,
      settled: true,
      steps: [],
      rerender: [],
      request: null,
    };
    expect(upgrading({ ...base, upgrading: true, migrating: true, settled: false })).toBe(true);
    // The pass is over and nothing is re-running yet: still upgrading.
    expect(upgrading({ ...base, upgrading: true, rerender: ["a/render_markdown"] })).toBe(true);
    // Every re-run is done and the index below them is still being built:
    // until it is, it answers from part of the library.
    expect(upgrading({ ...base, upgrading: true, request: "r1" })).toBe(true);
    expect(upgrading(base)).toBe(false);
    expect(upgrading({ ...base, steps: [step("a/ingest", "failed", "x")] })).toBe(false);
  });

  it("says how each source stands, in the pass and then in its re-run", () => {
    const passing = upgradingView(
      {
        upgrading: true,
        migrating: true,
        settled: false,
        steps: [step("a/ingest", "done"), step("b/ingest", "running")],
        rerender: [],
        request: null,
      },
      null,
    );
    expect(passing.rows.map((r) => r.said)).toEqual(["Done", "Updating…"]);
    const rerunning = upgradingView(
      {
        upgrading: true,
        migrating: false,
        settled: true,
        steps: [],
        rerender: ["a/render_markdown", "a/render_time_series", "b/render_markdown"],
        request: null,
      },
      null,
    );
    expect(rerunning.rows.map((r) => [r.group, r.said])).toEqual([
      ["a", "Re-running…"],
      ["b", "Re-running…"],
    ]);
    expect(rerunning.blurb).toContain("Nothing is downloaded");
  });
});

describe("the upgrade's re-run, as the Sources card's rows say it", () => {
  const row = (r: Partial<ManageRow> & Pick<ManageRow, "id" | "kind">): ManageRow =>
    ({
      group: null,
      status: { key: "idle", label: "Idle", at: null, detail: null },
      queue: { value: null, unit: "count" },
      eta: { value: null, unit: "seconds" },
      stop_request_ids: [],
      ...r,
    }) as ManageRow;
  const rows = [
    row({
      id: "slack",
      kind: "group",
      stop_request_ids: ["up"],
      eta: { value: 1740, unit: "seconds" },
    }),
    row({
      id: "slack/render_markdown",
      kind: "step",
      group: "slack",
      function: "render_markdown",
      stop_request_ids: ["up"],
      status: { key: "running", label: "Running", at: null, detail: "2,000 of 12,446 threads" },
      queue: { value: 10446, unit: "count" },
    }),
    row({ id: "unified_grid_and_search_index", kind: "group", stop_request_ids: ["up"] }),
    row({
      id: "unified_grid_and_search_index/unified_grid_and_search_index",
      kind: "step",
      group: "unified_grid_and_search_index",
      function: "unified_grid_and_search_index",
      stop_request_ids: ["up"],
      status: {
        key: "queued",
        label: "Queued",
        at: null,
        detail: "waiting for slack/render_markdown",
      },
    }),
    // Done with the upgrade, so no longer listed.
    row({ id: "gmail", kind: "group" }),
    // A sync held for the upgrade is not the upgrade's.
    row({ id: "fastmail", kind: "group", stop_request_ids: ["held"] }),
  ];

  /// The screen said only "Re-running…" for each source, and lifted once
  /// the renders were done though the index was still being built. Then it
  /// said "Re-running" and "Waiting" without saying which step, doing
  /// what, or waiting for what.
  it("lists what is left: which step, what it says, how much is queued and when it is done", () => {
    expect(reRunRows("up", rows).map((r) => [r.source, r.state, r.said])).toEqual([
      ["slack", "running", "Rendering: 2,000 of 12,446 threads · 10,446 to go · 29 min left"],
      ["Search index", "waiting", "Indexing: waiting for slack/render_markdown"],
    ]);
    const view = upgradingView(
      { upgrading: true, migrating: false, settled: true, steps: [], rerender: [], request: "up" },
      rows,
    );
    expect(view.label).toBe("Re-running 2 sources");
    expect(view.blurb).toContain("syncs wait");
  });

  /// The index's queue is in bytes of text while it runs.
  it("says a queue in bytes as a size", () => {
    const indexing = rows.map((r) =>
      r.kind === "step" && r.group === "unified_grid_and_search_index"
        ? {
            ...r,
            status: {
              key: "running",
              label: "Running",
              at: null,
              detail: "slack: writing search terms, 30,000 of 584,885 rows",
            },
            queue: { value: 1_400_000_000, unit: "bytes" },
          }
        : r,
    );
    expect(reRunRows("up", indexing)[1].said).toBe(
      "Indexing: slack: writing search terms, 30,000 of 584,885 rows · 1.4 GB to go",
    );
  });
});
