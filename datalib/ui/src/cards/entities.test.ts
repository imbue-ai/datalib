// The rules for a group or step chip: what it shows, what its hover and
// copy say, and what its menu and double-click open.

import { afterEach, describe, expect, it, vi } from "vitest";
import type { ManageRow } from "@/api";

import {
  browseQuery,
  entities,
  entityCardSource,
  entityCell,
  entityCopyText,
  entityLogSource,
  entityLook,
  entityMenu,
  entityTitle,
  movesEntities,
  type EntityView,
} from "./entities";
import { countsOf, setCounts } from "./problems";

/** The nodes of the group `slack` and its step `slack/ingest`, as the
 *  server names them. */
const SLACK = "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76";
const INGEST = "datalib:node/slack-ingest-00000000-0000-8f3d-98ae-02f20d38848c";
const ROWS: Record<string, ManageRow> = {
  [SLACK]: { kind: "group", id: "slack", node: SLACK } as ManageRow,
  [INGEST]: { kind: "step", id: "slack/ingest", node: INGEST } as ManageRow,
};
/** What `/api/entities` answers for `uri`. */
const view = (
  uri: string,
  label: string,
  icon: string,
  key: string,
  detail: string | null = null,
): EntityView => ({
  label,
  icon,
  row: ROWS[uri],
  detail: "Slack",
  status: {
    key,
    label: key === "failed" ? "Failed" : "Succeeded",
    at: null,
    detail,
  } as EntityView["status"],
});

/** The problems the index found in the source `slack`. */
const count = (...found: [number, string][]) =>
  setCounts(
    countsOf(
      found.map(([count, severity]) => ({
        count,
        sample: { source_id: "slack", step_id: null, severity },
      })),
      [],
    ),
  );
afterEach(() => setCounts(new Map()));

// Each chip's answer has landed: what `entryOf` reads.
vi.spyOn(entities, "get").mockImplementation((uri) =>
  ROWS[uri] ? view(uri, ROWS[uri].id, "", "succeeded") : undefined,
);

describe("entityLook", () => {
  /** Until the answer lands the chip draws what the producer sent; then
   *  the name the config gives it now, which a rename changes. */
  it("draws the producer's name and mark until the answer, then the answer's", () => {
    const before = entityLook(SLACK, "Slack", undefined, "slack");
    expect(before.text).toBe("Slack");
    expect(before.icon).toBe("slack");
    expect(before.classes).toEqual(["handle-chip", "entity-chip"]);
    const after = entityLook(
      SLACK,
      "Slack",
      view(SLACK, "Work Slack", "slack", "succeeded"),
      "slack",
    );
    expect(after.text).toBe("Work Slack");
    expect(after.ariaLabel).toBe("Work Slack, Slack source, Succeeded");
  });

  /** Every source and step chip carries its status as the Status column
   *  draws it, in the colour every other screen gives that state: a
   *  chip's waiting was blue and its blocked red, against yellow and
   *  amber everywhere else. */
  it("marks every status in the tone the other screens give it", () => {
    const look = (key: string) =>
      entityLook(INGEST, "", view(INGEST, "Work Slack · Ingest", "step:ingest", key), null);
    expect(look("failed").classes).toContain("entity-failed");
    expect(look("failed").status).toEqual({ key: "failed", label: "Failed", tone: "error" });
    expect(look("succeeded").classes).toContain("entity-succeeded");
    expect(look("succeeded").status?.tone).toBe("ok");
    expect(look("waiting").status?.tone).toBe("wait");
    expect(look("queued").status?.tone).toBe("wait");
    expect(look("blocked").status?.tone).toBe("warn");
    expect(look("interrupted").status?.tone).toBe("warn");
    expect(look("running").status?.tone).toBe("run");
    // Beside a status of its own, the chip leaves the status to it.
    const quiet = entityLook(
      INGEST,
      "",
      view(INGEST, "Work Slack · Ingest", "step:ingest", "failed"),
      null,
      {
        quiet: true,
      },
    );
    expect(quiet.classes).not.toContain("entity-failed");
    expect(quiet.status).toBeUndefined();
    // Before any answer, with no name sent, it says the node's name.
    expect(entityLook(INGEST, "", undefined, null).text).toBe(INGEST);
  });

  /** The Sources card's red and amber numbers follow the source onto its
   *  chip, so the Library tree and a document say what the table does. */
  it("carries the error and warning counts, and says them", () => {
    const v: EntityView = {
      ...view(SLACK, "Work Slack", "slack", "succeeded"),
      row: {
        kind: "group",
        id: "slack",
        problems: [{ kind: "metric", text: "2", title: "2 passes failed" }],
      } as unknown as EntityView["row"],
    };
    count([1, "error"], [6, "warning"]);
    const look = entityLook(SLACK, "", v, null);
    expect(look.counts).toEqual([
      { kind: "error", text: "1" },
      { kind: "warning", text: "6" },
    ]);
    expect(look.ariaLabel).toBe("Work Slack, Slack source, Succeeded, 1 error, 6 warnings");
    expect(look.title.split("\n")).toContain("Problems: 1 error, 6 warnings");
    expect(entityLook(SLACK, "", v, null, { quiet: true }).counts).toBeUndefined();
  });

  it("draws the mark after the name, then the counts, and hides both from a reader", () => {
    const running = entityCell(
      INGEST,
      "",
      view(INGEST, "Work Slack · Ingest", "step:ingest", "running"),
      null,
    );
    const mark = running.querySelector(".chip-status")!;
    expect(mark.classList).toContain("tone-run");
    expect(mark.querySelector(".chip-spinner")).not.toBeNull();
    expect(mark.getAttribute("aria-hidden")).toBe("true");
    expect(running.querySelector(".chip-text")?.nextElementSibling).toBe(mark);

    count([3, "error"]);
    const failed = entityCell(
      SLACK,
      "",
      {
        ...view(SLACK, "Work Slack", "slack", "failed"),
        row: { kind: "group", id: "slack" } as EntityView["row"],
      },
      null,
    );
    expect(failed.querySelector(".chip-status.tone-error svg")).not.toBeNull();
    const pill = failed.querySelector(".chip-count-error")!;
    expect(pill.textContent).toBe("3");
    expect(pill.previousElementSibling).toBe(failed.querySelector(".chip-status"));
    expect(failed.textContent).toBe("Work Slack3");
  });

  /** A step under its group in the Sources table or its group's
   *  dashboard: the row's short name stays, the whole name is the hover. */
  it("keeps a short name its context gives it, and hovers the whole one", () => {
    const v = view(INGEST, "Work Slack · Download", "step:ingest", "succeeded");
    const look = entityLook(INGEST, "Download", v, null, { keepShown: true });
    expect(look.text).toBe("Download");
    expect(look.title.split("\n")[0]).toBe("Work Slack · Download (slack/ingest)");
    expect(entityLook(INGEST, "Download", v, null).text).toBe("Work Slack · Download");
  });
});

describe("a group or step chip's hover, copy, menu and card", () => {
  it("says what it is and where it stands", () => {
    const v = view(INGEST, "Work Slack · Ingest", "step:ingest", "failed", "token expired");
    const look = entityLook(INGEST, "", v, null);
    expect(entityTitle(INGEST, look, v)).toBe(
      "Work Slack · Ingest (slack/ingest)\nSlack\nFailed: token expired",
    );
  });

  it("copies its name with its URI", () => {
    expect(entityCopyText(SLACK, "Work Slack")).toBe(`Work Slack (${SLACK})`);
  });

  it("opens a group's card, and a step's group's card at its section", () => {
    expect(entityCardSource(SLACK)).toBe('sourceView({"group":"slack"})');
    expect(entityCardSource(INGEST)).toBe('sourceView({"group":"slack","step":"slack/ingest"})');
    expect(entityLogSource(INGEST)).toBe('logView({"step":"slack/ingest","jumpToEnd":true})');
    expect(entityLogSource(SLACK)).toBeNull();
    expect(entityCardSource("mailto:riker@enterprise.org")).toBeNull();
  });

  it("offers browse for a group, not for a step", () => {
    expect(entityMenu(SLACK, "Work Slack").map((e) => e.id)).toEqual([
      "open",
      "copy-id",
      "copy-name",
      "copy-both",
      "browse",
    ]);
    expect(entityMenu(INGEST, "Work Slack · Ingest").map((e) => e.label)).toEqual([
      "Show it in its sync dashboard",
      "Show its log",
      "Copy slack/ingest",
      "Copy “Work Slack · Ingest”",
      `Copy “Work Slack · Ingest (${INGEST})”`,
    ]);
    // Named only by its id, it offers that once.
    expect(entityMenu(SLACK, "slack").map((e) => e.id)).toEqual(["open", "copy-id", "browse"]);
    expect(browseQuery(SLACK)).toBe("source:slack is:document");
    expect(browseQuery(INGEST)).toBeNull();
  });
});

describe("movesEntities", () => {
  it("asks again on the frames that can move a status or a name, and on no other", () => {
    expect(movesEntities({ kind: "table_changed", table: "manage.rows" })).toBe(true);
    expect(movesEntities({ kind: "config_changed" })).toBe(true);
    expect(movesEntities({ kind: "table_changed", table: "log" })).toBe(false);
    expect(movesEntities({ kind: "index_changed" })).toBe(false);
  });
});
