import { describe, expect, it } from "vitest";
import type { Compaction, ManageRow, PassRow, PassState, Upgrade } from "@/api";
import {
  compactionView,
  keepsItsName,
  missingData,
  reRunRows,
  rerenderSources,
  sourceRows,
  upgradeView,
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
      null,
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
    const view = upgradeView(upgrade, null, false);
    expect(view).toMatchObject({ tone: "failed", label: "1 source could not be updated" });
    expect(view?.rows.map((r) => r.group)).toEqual(["holodeck-slack"]);
    expect(upgradeView(upgrade, null, true)).toBeNull();
  });

  /// Once nothing re-runs a step the launch found in another shape (its
  /// re-run failed or was stopped), the pill offers to run it.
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
      null,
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
      null,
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
        null,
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
        null,
        false,
      ),
    ).toBeNull();
  });
});

describe("compactionView", () => {
  const pass = (over: Partial<Compaction>): Compaction => ({
    id: "w1",
    kind: "collect",
    running: true,
    error: null,
    steps: [],
    ...over,
  });

  /// Guards the compaction that said nothing for minutes: while it
  /// runs the pill counts sources done and adds up what they gave back.
  it("counts sources and the bytes freed so far while it runs", () => {
    const view = compactionView(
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
      label: "Compacting · 1 of 3 · 3.7 GB freed",
    });
    expect(view?.rows.map((r) => r.said)).toEqual(["Done · 3.7 GB", "Compacting…", "Waiting"]);
  });

  it("says it is compacting before the loop has taken it up", () => {
    expect(compactionView(pass({}), false)).toMatchObject({
      tone: "updating",
      label: "Compacting",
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
    expect(compactionView(over, false)).toMatchObject({
      tone: "done",
      label: "Compacted · 2.0 kB freed",
    });
    expect(compactionView(over, true)).toBeNull();
    expect(compactionView(null, false)).toBeNull();
  });

  it("turns red for a source it could not shrink, or a pass refused whole", () => {
    expect(
      compactionView(
        pass({
          running: false,
          error: "could not free up disk in a/ingest",
          steps: [step("a/ingest", "failed", "needs about its size again")],
        }),
        false,
      ),
    ).toMatchObject({ tone: "failed", label: "1 source could not be compacted" });
    expect(
      compactionView(pass({ running: false, error: 'no step "borg/ingest"' }), false),
    ).toMatchObject({ tone: "failed", label: "Could not compact the library" });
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

describe("the upgrade, while the app stays open", () => {
  const base: Upgrade = {
    upgrading: true,
    migrating: false,
    settled: true,
    steps: [],
    rerender: [],
    request: null,
  };

  /// The app no longer closes for an upgrade, so the pill is where it
  /// is seen, and it says what may be missing meanwhile.
  it("says what may be incomplete, in the pass and in its re-run", () => {
    const passing = upgradeView(
      {
        ...base,
        migrating: true,
        settled: false,
        steps: [step("a/ingest", "done"), step("b/ingest", "running")],
      },
      null,
      false,
    );
    expect(passing?.rows.map((r) => r.said)).toEqual(["Done", "Updating…"]);
    expect(passing?.blurb).toContain("may be incomplete");
    const rerunning = upgradeView(
      {
        ...base,
        rerender: ["a/render_markdown", "a/render_time_series", "b/render_markdown"],
        request: "up",
      },
      null,
      false,
    );
    expect(rerunning?.rows.map((r) => [r.group, r.said])).toEqual([
      ["a", "Re-running…"],
      ["b", "Re-running…"],
    ]);
    expect(rerunning).toMatchObject({ tone: "updating", running: true });
    expect(rerunning?.blurb).toContain("search may be incomplete");
    expect(rerunning?.blurb).toContain("Nothing is downloaded");
  });

  /// Every launch runs a pass, mostly finding nothing to do, so the
  /// warning waits for the pass to find a step to run again, and stays
  /// until the upgrade is over, a re-run left owed included.
  it("warns of missing data once the pass has found a step to run again", () => {
    expect(missingData({ ...base, migrating: true, settled: false })).toBe(false);
    expect(missingData({ ...base, request: "up" })).toBe(true);
    expect(missingData({ ...base, rerender: ["a/render_markdown"] })).toBe(true);
    expect(missingData({ ...base, upgrading: false })).toBe(false);
  });

  /// Dismissing the pill hides a finished upgrade's news, never one
  /// still running.
  it("cannot be dismissed while it runs", () => {
    expect(upgradeView({ ...base, migrating: true }, null, true)).not.toBeNull();
    expect(upgradeView({ ...base, request: "up" }, null, true)).not.toBeNull();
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

  /// The upgrade screen said only "Re-running…" for each source, and
  /// lifted once the renders were done though the index was still being
  /// built. Then each source said "Re-running" or "Waiting" without
  /// saying which step, doing what, or waiting for what.
  it("lists what is left: which step, what it says, how much is queued and when it is done", () => {
    expect(reRunRows("up", rows).map((r) => [r.source, r.state, r.said])).toEqual([
      ["slack", "running", "Rendering: 2,000 of 12,446 threads · 10,446 to go · 29 min left"],
      ["Search index", "waiting", "Indexing: waiting for slack/render_markdown"],
    ]);
    const view = upgradeView(
      { upgrading: true, migrating: false, settled: true, steps: [], rerender: [], request: "up" },
      rows,
      false,
    );
    expect(view?.label).toBe("Updating · re-running 2 sources");
    expect(view?.blurb).toContain("syncs wait");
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
