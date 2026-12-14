import { describe, expect, it, vi } from "vitest";
import {
  documentSource,
  logSource,
  nodeSource,
  personSource,
  searchSource,
  sourceSource,
} from "./cardSources";
import type { ManageRow, TreeNodeAbout } from "@/api";
import {
  CHIP_ACTIONS,
  annotationTarget,
  entityChipMenu,
  chipCardSource,
  chipDragQuery,
  chipElAt,
  chipMenuOf,
  chipOf,
  everythingWith,
  justOpened,
  locatedName,
  runChipAction,
  type Chip,
  type ChipAction,
  type ChipHost,
} from "./chipActions";
import { people, type NormalizedContact } from "./contacts";
import { entities, type EntityView } from "./entities";
import { timeView } from "@/config/timeView";
import { copyRichToClipboard, copyToClipboard } from "@/clipboard";
import { decorateLabels } from "./labelChip";
import { decoratePlaces } from "./placeChip";

vi.mock("@/clipboard", () => ({
  copyToClipboard: vi.fn(async () => true),
  copyRichToClipboard: vi.fn(async () => true),
}));

/** What the index says each node is: a page, a message on it, a channel. */
vi.mock("@/api", async (importOriginal) => {
  const page = "6c8f2f43-1d3c-4a5e-9b5e-0d3f6a1b2c3d";
  const message = "0190a5e1-0000-7000-8000-00000000000c";
  const channel = "0b75b842-ba60-88dd-b090-baf44d88db59";
  const nodes: Record<string, TreeNodeAbout> = {
    [page]: {
      uuid: page,
      source_id: "log",
      kind: "Note",
      name: "Captain's log",
      document_uuid: page,
    },
    [message]: { uuid: message, source_id: "log", kind: "Entry", name: null, document_uuid: page },
    [channel]: {
      uuid: channel,
      source_id: "slack",
      kind: "Slack Channel",
      name: "#bridge",
      document_uuid: null,
    },
  };
  return {
    ...(await importOriginal<typeof import("@/api")>()),
    fetchNode: vi.fn(async (uuid: string) => {
      const node = nodes[uuid];
      if (!node) throw new Error(`no node ${uuid}`);
      return node;
    }),
  };
});

/** The nodes of the group `slack` and its step `slack/ingest`, as the
 *  server names them; `entities` answers which entry each is. */
const SLACK_NODE = "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76";
const INGEST_NODE = "datalib:node/slack-ingest-00000000-0000-8f3d-98ae-02f20d38848c";
const answer = (kind: "group" | "step", id: string, node: string): EntityView => ({
  label: id,
  icon: null,
  detail: null,
  status: {} as EntityView["status"],
  row: manageRow({ kind, id, node }),
});
const ANSWERS = new Map([
  [SLACK_NODE, answer("group", "slack", SLACK_NODE)],
  [INGEST_NODE, answer("step", "slack/ingest", INGEST_NODE)],
]);
vi.spyOn(entities, "get").mockImplementation((uri) => ANSWERS.get(uri));
vi.spyOn(entities, "ask").mockResolvedValue();

const SLACK: Chip = { ref: { kind: "entity", uri: SLACK_NODE }, shownAs: "slack" };
const INGEST: Chip = {
  ref: { kind: "entity", uri: INGEST_NODE },
  shownAs: "ingest",
};
const RIKER: Chip = {
  ref: { kind: "person", handle: "email:riker@enterprise.org" },
  shownAs: "Will Riker",
};
const CONTACT: Chip = { ref: { kind: "contact", id: "c1" }, shownAs: "Will Riker" };
/** A card with no handle, named by its page. */
const CARD: Chip = { ref: { kind: "page", page: "p-1" }, shownAs: "Sonya Gomez" };
const LOG_PAGE = "6c8f2f43-1d3c-4a5e-9b5e-0d3f6a1b2c3d";
const LOG: Chip = {
  ref: { kind: "document", uri: `datalib:node/${LOG_PAGE}` },
  shownAs: "Captain's log",
};

const AWAY: Chip = { ref: { kind: "label", name: "Away team" }, shownAs: "" };
const FARPOINT: Chip = {
  ref: { kind: "place", name: "Farpoint Station", lat: -12.5, lon: 130.8 },
  shownAs: "Farpoint Station",
};
const BRIDGE_ID = "0b75b842-ba60-88dd-b090-baf44d88db59";
const BRIDGE: Chip = {
  ref: { kind: "node", uri: `datalib:node/${BRIDGE_ID}`, doc: null },
  shownAs: "#bridge",
};
const ROSTER: Chip = {
  ref: { kind: "node", uri: `datalib:node/${BRIDGE_ID}`, doc: BRIDGE_ID },
  shownAs: "Shift Roster",
};

function host(extra: Omit<Partial<ChipHost>, "openCard"> = {}) {
  return { ...extra, openCard: vi.fn<(source: string) => void>() };
}

describe("chipMenuOf", () => {
  /** The grid draws a chip's entries in fixed slots of `CHIP_ACTIONS`, so
   *  a menu out of that order would lose entries there. */
  it("lists every kind's entries in the one order", () => {
    for (const chip of [SLACK, INGEST, RIKER, CONTACT, CARD, LOG, AWAY, FARPOINT, BRIDGE]) {
      // A group's or step's Sources row entries sit between its own.
      const ids = chipMenuOf(chip)
        .map((e) => e.id)
        .filter((id) => !id.startsWith("row:"));
      const order = ids.map((id) => CHIP_ACTIONS.indexOf(id as ChipAction));
      expect(order).toEqual([...order].sort((a, b) => a - b));
      expect(new Set(ids).size).toBe(ids.length);
    }
  });

  /** What a person can say something about ends its menu in Annotate…,
   *  which opens the Annotations card on its name; a label a source drew is
   *  the source's, and has none. */
  /** One page is one target, whichever chip it was annotated from, so it
   *  cannot collect two ratings. */
  it("annotates a page by its node from its document chip and its node chip", () => {
    const asNode = { kind: "node", uri: `datalib:node/${LOG_PAGE}`, doc: LOG_PAGE } as const;
    expect(annotationTarget(LOG.ref)).toBe(annotationTarget(asNode));
  });

  it("offers Annotate… on what can be annotated", () => {
    const last = (chip: Chip) => chipMenuOf(chip).at(-1)?.id;
    for (const chip of [SLACK, INGEST, RIKER, LOG, BRIDGE]) expect(last(chip)).toBe("annotate");
    expect(chipMenuOf(AWAY).some((e) => e.id === "annotate")).toBe(false);
    expect(annotationTarget(RIKER.ref)).toMatch(/^mailto:/);
    expect(annotationTarget(SLACK.ref)).toBe(SLACK_NODE);
    expect(annotationTarget(LOG.ref)).toBe(`datalib:node/${LOG_PAGE}`);
    const h = host();
    void runChipAction("annotate", SLACK, h);
    expect(h.openCard).toHaveBeenCalledWith(
      `annotationsView({"target":"${SLACK_NODE}","name":"slack"})`,
    );
  });

  it("opens first wherever the chip has a card", () => {
    expect(chipMenuOf(SLACK)[0].id).toBe("open");
    expect(chipMenuOf(INGEST)[0].id).toBe("open");
    expect(chipMenuOf(RIKER)[0].id).toBe("open");
    expect(chipMenuOf(LOG)[0].id).toBe("open");
  });
});

describe("Show in canonical location", () => {
  const ID = "4b1d0000-0000-4000-8000-000000000005";

  /** A contact lives in the contacts app, and a contact's page where its
   *  document does; a handle can be on several contacts, so it has no
   *  place, and an id of another shape names none. */
  it("is offered for what has a place in the tree", () => {
    const has = (chip: Chip) => chipMenuOf(chip).some((e) => e.id === "locate");
    const contact: Chip = { ref: { kind: "contact", id: ID }, shownAs: "Will Riker" };
    const page: Chip = { ref: { kind: "page", page: LOG_PAGE }, shownAs: "Sonya Gomez" };
    expect(locatedName(contact.ref)).toBe(`datalib:contact/${ID}`);
    expect(locatedName(page.ref)).toBe(`datalib:node/${LOG_PAGE}`);
    expect(has(contact)).toBe(true);
    expect(has(page)).toBe(true);
    expect(has(LOG)).toBe(true);
    expect(has(RIKER)).toBe(false);
    expect(has(CONTACT), "an id that is no uuid").toBe(false);
    expect(locatedName(RIKER.ref)).toBeNull();
  });
});

describe("chipOf", () => {
  it("reads what an element names, from inside it too", () => {
    const a = document.createElement("a");
    a.className = "chip";
    a.dataset.entity = SLACK_NODE;
    a.dataset.shownAs = "slack";
    const inner = document.createElement("span");
    a.append(inner);
    expect(chipElAt(inner)).toBe(a);
    expect(chipOf(a)).toEqual(SLACK);
    expect(chipElAt(document.createElement("span"))).toBeNull();
  });

  it("reads a document chip", () => {
    const a = document.createElement("a");
    a.className = "chip";
    a.dataset.doc = `datalib:node/${LOG_PAGE}`;
    a.dataset.shownAs = "Captain's log";
    expect(chipElAt(a)).toBe(a);
    expect(chipOf(a)).toEqual(LOG);
  });

  /** A node chip carries the document it is, so its card opens on it. */
  it("reads a node chip, and the document it is", () => {
    const a = document.createElement("a");
    a.className = "chip";
    a.dataset.node = `datalib:node/${BRIDGE_ID}`;
    a.dataset.shownAs = "#bridge";
    expect(chipElAt(a)).toBe(a);
    expect(chipOf(a)).toEqual(BRIDGE);
    a.dataset.nodeDoc = BRIDGE_ID;
    a.dataset.shownAs = "Shift Roster";
    expect(chipOf(a)).toEqual(ROSTER);
  });
});

describe("a label chip", () => {
  /** A label a render wrote beside a header is a chip the viewer reads
   *  back by its name, which is all it names. */
  it("is read from the span a render wrote", () => {
    const h2 = document.createElement("h2");
    h2.innerHTML = '<span class="msg-labels"><span class="msg-label">Away team</span></span>';
    decorateLabels(h2);
    const el = h2.querySelector<HTMLElement>(".msg-label")!;
    expect(chipElAt(el)).toBe(el);
    expect(chipOf(el)).toEqual(AWAY);
  });

  it("searches, drags and copies as its label", async () => {
    const search = vi.fn();
    await runChipAction("search", AWAY, host({ search }));
    expect(search.mock.calls).toEqual([['label:"Away team"', "narrow"]]);
    expect(chipDragQuery({ kind: "label", name: "Inbox" })).toBe("label:Inbox");
    expect(chipCardSource({ kind: "label", name: "Away team" }, null)).toBe(
      searchSource('label:"Away team"'),
    );
    await runChipAction("copy-name", AWAY, host());
    expect(vi.mocked(copyToClipboard)).toHaveBeenCalledWith("Away team");
  });
});

describe("a place chip", () => {
  /** A `geo:` link a render wrote is a chip the viewer reads back by its
   *  coordinates, under the name the link gave. */
  it("is read from the link a render wrote", () => {
    const p = document.createElement("p");
    p.innerHTML =
      'Location: <a href="geo:-12.5,130.8" title="-12.5, 130.8">Farpoint Station</a> and ' +
      '<a href="geo:-12.5,130.8">-12.5, 130.8</a>';
    decoratePlaces(p);
    const [named, bare] = Array.from(p.querySelectorAll<HTMLElement>("a"));
    expect(chipElAt(named!.querySelector(".chip-text"))).toBe(named);
    expect(chipOf(named!)).toEqual(FARPOINT);
    expect(chipOf(bare!)).toEqual({
      ref: { kind: "place", name: "", lat: -12.5, lon: 130.8 },
      shownAs: "",
    });
    expect(annotationTarget(FARPOINT.ref)).toBeNull();
  });

  it("opens the map there, searches near it, and copies its coordinates", async () => {
    const search = vi.fn();
    const h = host({ search });
    await runChipAction("open", FARPOINT, h);
    expect(h.openCard.mock.calls).toEqual([
      ['placesView({"at":{"lat":-12.5,"lng":130.8},"name":"Farpoint Station"})'],
    ]);
    await runChipAction("search", FARPOINT, h);
    expect(search.mock.calls).toEqual([[chipDragQuery(FARPOINT.ref), "narrow"]]);
    expect(chipDragQuery(FARPOINT.ref)).toMatch(
      /^bbox:130\.79\d*,-12\.50\d*,130\.80\d*,-12\.49\d*$/,
    );
    await runChipAction("copy-id", FARPOINT, host());
    expect(vi.mocked(copyToClipboard)).toHaveBeenCalledWith("-12.5, 130.8");
    await runChipAction("copy-name", FARPOINT, host());
    expect(vi.mocked(copyToClipboard)).toHaveBeenCalledWith("Farpoint Station");
  });
});

describe("runChipAction", () => {
  it("opens the double-click's card, and a step's log", async () => {
    const h = host({ seenIn: "work_slack" });
    await runChipAction("open", SLACK, h);
    await runChipAction("open", RIKER, h);
    await runChipAction("open", INGEST, h);
    await runChipAction("log", INGEST, h);
    expect(h.openCard.mock.calls).toEqual([
      [sourceSource({ group: "slack" })],
      [personSource("email:riker@enterprise.org", { seenIn: "work_slack" })],
      [sourceSource({ group: "slack", step: "slack/ingest" })],
      [logSource({ step: "slack/ingest", jumpToEnd: true })],
    ]);
    expect(chipCardSource({ kind: "contact", id: "c1" }, null)).toBe(
      'personView("contact:c1", {"seenIn":null})',
    );
    expect(chipCardSource({ kind: "page", page: "p-1" }, "book")).toBe(
      'personView("page:p-1", {"seenIn":"book"})',
    );
    const node = host();
    await runChipAction("open", BRIDGE, node);
    await runChipAction("open", ROSTER, node);
    expect(node.openCard.mock.calls).toEqual([
      [nodeSource({ node: `datalib:node/${BRIDGE_ID}`, name: "#bridge" })],
      [nodeSource({ node: `datalib:node/${BRIDGE_ID}`, name: "Shift Roster", doc: BRIDGE_ID })],
    ]);
  });

  /** A document chip opens what the index says its node is: a page, the
   *  page at a message on it, else the node's own card. */
  it("opens a document chip as what its node is", async () => {
    const doc = host();
    const MESSAGE = "0190a5e1-0000-7000-8000-00000000000c";
    const named = (id: string, shownAs: string): Chip => ({
      ref: { kind: "document", uri: `datalib:node/${id}` },
      shownAs,
    });
    await runChipAction("open", LOG, doc);
    await vi.waitFor(() => expect(doc.openCard).toHaveBeenCalledTimes(1));
    await runChipAction("open", named(MESSAGE, "Stardate 41153.7"), doc);
    await vi.waitFor(() => expect(doc.openCard).toHaveBeenCalledTimes(2));
    await runChipAction("open", named(BRIDGE_ID, "#bridge"), doc);
    await vi.waitFor(() => expect(doc.openCard).toHaveBeenCalledTimes(3));
    expect(doc.openCard.mock.calls).toEqual([
      [documentSource(LOG_PAGE)],
      [documentSource(LOG_PAGE, MESSAGE)],
      [nodeSource({ node: `datalib:node/${BRIDGE_ID}`, name: "#bridge" })],
    ]);
  });

  /** A document chip's "Copy title and link" pastes as a link where
   *  rich text is taken, and as the title and its name elsewhere. */
  it("copies a document as a link by its title", async () => {
    await runChipAction("copy-both", LOG, host());
    expect(vi.mocked(copyRichToClipboard)).toHaveBeenCalledWith(
      `Captain's log (datalib:node/${LOG_PAGE})`,
      `<a href="datalib:node/${LOG_PAGE}">Captain&#39;s log</a>`,
    );
  });

  it("searches in the surface's own search where it has one, else beside it", async () => {
    const search = vi.fn();
    await runChipAction("browse", SLACK, host({ search }));
    await runChipAction("search", RIKER, host({ search }));
    expect(search.mock.calls).toEqual([
      ["source:slack is:document", "replace"],
      ["with:email:riker@enterprise.org", "narrow"],
    ]);

    const h = host();
    await runChipAction("browse", SLACK, h);
    expect(h.openCard).toHaveBeenCalledWith(searchSource("source:slack is:document"));
  });

  /** "Everything with" on a linked handle searched that one handle, so it
   *  missed everything the contact's other handles were in. */
  it("searches everything with the contact a handle is linked to", async () => {
    const mine: NormalizedContact = {
      source_id: "datalib_contacts",
      key: "c1",
      kind: "person",
      names: ["Will Riker"],
      handles: [],
      org: null,
      title: null,
      seen: null,
    };
    const get = vi.spyOn(people, "get").mockReturnValue({ mine: [mine], sourceContacts: [] });
    const search = vi.fn();
    await runChipAction("search", RIKER, host({ search }));
    get.mockRestore();
    expect(search.mock.calls).toEqual([["with:contact:c1", "narrow"]]);
    expect(everythingWith("email:riker@enterprise.org", [mine])).toBe("with:contact:c1");
    expect(everythingWith("email:riker@enterprise.org", [])).toBe(
      "with:email:riker@enterprise.org",
    );
  });

  /** Adding is the page's to do, so the entry adds nobody: it opens the
   *  page, which takes the keyboard. */
  it("opens a person's page to add them, and says which page takes the keyboard", async () => {
    const h = host();
    await runChipAction("add", RIKER, h);
    expect(h.openCard.mock.calls).toEqual([
      [personSource("email:riker@enterprise.org", { seenIn: null })],
    ]);
    expect(justOpened.value).toEqual({ subject: "email:riker@enterprise.org" });
    await runChipAction("open", SLACK, host());
    expect(justOpened.value).toBeNull();
  });
});

/** A Sources row as the server sends it, for what a chip's menu reads. */
function manageRow(over: Partial<ManageRow> & { id: string; kind: ManageRow["kind"] }): ManageRow {
  return {
    name: { id: over.id, label: over.id },
    type: { id: "slack", label: "Slack" },
    group: over.kind === "step" ? over.id.split("/")[0] : null,
    function: over.kind === "step" ? over.id.split("/")[1] : null,
    actions: [
      { id: "browse", label: "Browse", enabled: true, hint: "", disabled_reason: null },
      { id: "sync", label: "Sync now", enabled: true, hint: "", disabled_reason: null },
    ],
    stop_request_ids: [],
    turned_off_by: null,
    status_from: over.kind === "group" ? `${over.id}/ingest` : null,
    reveal_blocked: null,
    reveal_path: `/root/${over.id}`,
    raw_store_path: null,
    params: {},
    ...over,
  } as ManageRow;
}

describe("entityChipMenu", () => {
  /** The Library tree's menu on a source lacked Edit settings, Rename,
   *  Compare, Show sync dashboard and Remove, which its Sources row had:
   *  every group chip's menu is now the row's whole menu. */
  it("is Open, then the group's whole Sources row, then the copies", () => {
    const labels = entityChipMenu(
      SLACK_NODE,
      "Work Slack",
      manageRow({ id: "slack", kind: "group" }),
    ).map((e) => e.label);
    expect(labels[0]).toBe("Open this source");
    for (const kept of [
      "Sync now",
      "Turn off",
      "Edit settings…",
      "Rename…",
      "Show commit history",
      "Compare two versions…",
      "Show sync dashboard",
      "Reset…",
      "Remove from config, with everything under it",
    ]) {
      expect(labels).toContain(kept);
    }
    // Its id is the chip's own Copy.
    expect(labels).not.toContain("Copy id");
    expect(labels.slice(-3)).toEqual([
      "Copy slack",
      "Copy “Work Slack”",
      `Copy “Work Slack (${SLACK_NODE})”`,
    ]);
  });

  it("leaves a step chip the step's entries, its dashboard being the chip's Open", () => {
    const entries = entityChipMenu(
      INGEST_NODE,
      "Work Slack · Ingest",
      manageRow({ id: "slack/ingest", kind: "step" }),
    );
    const labels = entries.map((e) => e.label);
    expect(labels).toContain("Edit settings…");
    expect(labels).toContain("Remove from config");
    expect(labels).not.toContain("Rename…");
    expect(labels).not.toContain("Show sync dashboard");
    expect(entries.find((e) => e.id === "row:remove")?.danger).toBe(true);
  });

  it("offers Stop while a sync has work in it, and marks what stops or empties", () => {
    const entries = entityChipMenu(
      SLACK_NODE,
      "Work Slack",
      manageRow({ id: "slack", kind: "group", stop_request_ids: ["r1"] }),
    );
    const stop = entries.find((e) => e.id === "row:stop");
    expect(stop?.danger).toBe(true);
    expect(entries.some((e) => e.id === "row:sync")).toBe(false);
    // A reset waits for the sync to stop, and says so.
    expect(entries.find((e) => e.id === "row:reset")?.disabled).toBe("Busy — stop the sync first");
  });

  it("takes the row's Browse and step log over the chip's own", () => {
    const ids = entityChipMenu(
      INGEST_NODE,
      "Work Slack · Ingest",
      manageRow({ id: "slack/ingest", kind: "step" }),
    ).map((e) => e.id);
    expect(ids).toContain("row:log");
    expect(ids).not.toContain("log");
    expect(ids).not.toContain("browse");
  });

  it("is the chip's own menu until the row is known", () => {
    expect(entityChipMenu(SLACK_NODE, "Work Slack", undefined).map((e) => e.id)).toEqual([
      "open",
      "copy-id",
      "copy-name",
      "copy-both",
      "browse",
    ]);
  });
});

describe("T0 from a date chip", () => {
  /** "Use as T0" on a chip draws every date from that instant, to the
   *  millisecond, until "Clear T0". */
  it("sets T0 to the chip's instant and clears it", async () => {
    const at = "2026-04-15T10:05:00.250+02:00";
    const chip: Chip = { ref: { kind: "date", datetime: at }, shownAs: "" };
    await runChipAction("use-t0", chip, host());
    expect(timeView.value.t0).toEqual({ ms: Date.parse(at), offsetMin: 120 });
    expect(chipMenuOf(chip).map((e) => e.id)).toContain("clear-t0");
    await runChipAction("clear-t0", chip, host());
    expect(timeView.value.t0).toBeNull();
  });
});
