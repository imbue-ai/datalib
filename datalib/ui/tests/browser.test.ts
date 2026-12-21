import { describe, expect, it } from "vitest";
import {
  activeTab,
  closePane,
  crumbPane,
  expandPane,
  go,
  makeBrowser,
  makeCard,
  makeTab,
  open,
  parseBrowser,
  readAddress,
  shownCard,
  step,
  switchView,
  toggleFeed,
  trailOf,
  type Browser,
  type How,
} from "@/views/browser";
import { documentSource } from "@/cards/cardSources";

const PLACE = 'nodeView({"node":"datalib:node/bridge"})';
const SEARCH = 'searchView({"q":"warbird"})';
const DOC_A = 'documentView("a")';
const DOC_B = 'documentView("b")';
const DOC_C = 'documentView("c")';

let n = 0;
const fresh = () => `id${++n}`;
const card = (source: string) => makeCard(fresh(), source);

function start(source: string): Browser {
  return makeBrowser(makeTab("t1", card(source)), card("libraryTreeView()"));
}

const panesOf = (b: Browser) => step(activeTab(b)).panes;
const shows = (b: Browser) => panesOf(b).map((p) => p.card.source);

/// `source` opened from the pane at `at`, or from the tree.
function pick(b: Browser, at: number | "tree", source: string, how: How = "here"): Browser {
  const from = at === "tree" ? at : { pane: panesOf(b)[at].id };
  return open(b, "t1", from, card(source), how, fresh);
}

describe("where an open lands", () => {
  it("takes the place of the pane it was asked from, when that feeds none", () => {
    const b = pick(start(PLACE), 0, DOC_A);
    expect(shows(b)).toEqual([DOC_A]);
    expect(shows(go(b, "t1", -1))).toEqual([PLACE]);
  });

  it("goes to the pane a list feeds once one was opened beside it", () => {
    let b = pick(start(PLACE), 0, DOC_A, "beside");
    expect(shows(b)).toEqual([PLACE, DOC_A]);
    b = pick(b, 0, DOC_B);
    expect(shows(b)).toEqual([PLACE, DOC_B]);
    expect(activeTab(b).steps).toHaveLength(2);
    expect(shownCard(activeTab(b)).source).toBe(DOC_B);
  });

  it("links nothing beside a document, and leaves the others where they are", () => {
    let b = pick(start(DOC_A), 0, DOC_B, "beside");
    b = pick(b, 0, DOC_C);
    expect(shows(b)).toEqual([DOC_C, DOC_B]);
  });

  it("closes what a pane fed when the pane itself shows something else", () => {
    let b = pick(start(PLACE), 0, SEARCH, "beside");
    b = pick(b, 1, DOC_A, "beside");
    expect(shows(b)).toEqual([PLACE, SEARCH, DOC_A]);
    expect(shows(pick(b, 0, SEARCH))).toEqual([PLACE, SEARCH]);
    expect(shows(pick(b, 0, SEARCH, "self"))).toEqual([SEARCH]);
  });

  it("replaces the whole chain in use from the tree, and nothing beside it", () => {
    let b = pick(start(PLACE), 0, DOC_A, "beside");
    b = pick(b, 1, DOC_B, "beside");
    expect(shows(pick(b, "tree", SEARCH))).toEqual([SEARCH, DOC_B]);
  });
});

describe("another view of what a pane shows", () => {
  const TABLE = 'nodeView({"node":"datalib:node/bridge","view":"table"})';
  const SYNC = 'sourceView({"group":"slack"})';
  const viewed = (b: Browser, source: string) =>
    switchView(b, "t1", panesOf(b)[0].id, card(source));

  it("keeps the pane a list feeds when the other view lists the same things", () => {
    const b = viewed(pick(start(PLACE), 0, DOC_A, "beside"), TABLE);
    expect(shows(b)).toEqual([TABLE, DOC_A]);
    expect(shows(pick(b, 0, DOC_B))).toEqual([TABLE, DOC_B]);
  });

  it("closes what the pane fed when the other view is no list, and Back restores it", () => {
    const b = viewed(pick(start(PLACE), 0, DOC_A, "beside"), SYNC);
    expect(shows(b)).toEqual([SYNC]);
    expect(shows(go(b, "t1", -1))).toEqual([PLACE, DOC_A]);
  });
});

describe("closing and linking", () => {
  it("closes one pane, unlinks what fed it, and comes back with Back", () => {
    const b = pick(start(PLACE), 0, DOC_A, "beside");
    const closed = closePane(b, "t1", panesOf(b)[1].id);
    expect(shows(closed)).toEqual([PLACE]);
    expect(panesOf(closed)[0].feeds).toBeNull();
    expect(shows(go(closed, "t1", -1))).toEqual([PLACE, DOC_A]);
    expect(closePane(closed, "t1", panesOf(closed)[0].id)).toEqual(closed);
  });

  it("opens in the list's own pane once unlinked", () => {
    const b = pick(start(PLACE), 0, DOC_A, "beside");
    const off = toggleFeed(b, "t1", panesOf(b)[0].id);
    expect(shows(pick(off, 0, DOC_B))).toEqual([DOC_B, DOC_A]);
    expect(panesOf(toggleFeed(off, "t1", panesOf(off)[0].id))[0].feeds).toBe(panesOf(b)[1].id);
  });

  it("shows one pane alone", () => {
    const b = pick(start(PLACE), 0, DOC_A, "beside");
    expect(shows(expandPane(b, "t1", panesOf(b)[1].id))).toEqual([DOC_A]);
  });
});

describe("parseBrowser", () => {
  const tree = card("libraryTreeView()");

  it("reads back what it kept", () => {
    const b = pick(start(PLACE), 0, DOC_A, "beside");
    expect(parseBrowser(JSON.parse(JSON.stringify(b)), tree)).toEqual({ browser: b, dropped: 0 });
  });

  it("gives a tab kept with a list column its panes", () => {
    const [list, view, beside] = [card(PLACE), card(DOC_A), card(DOC_B)];
    const old = {
      id: "t1",
      steps: [{ view, list, pickedBy: null }],
      at: 0,
      beside,
      listShown: true,
    };
    const { browser, dropped } = parseBrowser({ tabs: [old], active: "t1", tree }, tree);
    expect(dropped).toBe(0);
    expect(shows(browser!)).toEqual([PLACE, DOC_A, DOC_B]);
    expect(panesOf(browser!)[0].feeds).toBe(view.id);
  });

  it("drops only a tab in another shape, and counts it", () => {
    const b = open(start(DOC_A), "t1", "elsewhere", card(SEARCH), "tab", () => "t2");
    const kept = parseBrowser({ ...b, tabs: [{ ...b.tabs[0], at: 3 }, b.tabs[1]] }, tree);
    expect(kept.dropped).toBe(1);
    expect(kept.browser?.active).toBe("t2");
  });
});

describe("where a card lives", () => {
  const BRIDGE = "datalib:node/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";
  const place = { name: BRIDGE, label: "bridge" };

  it("opens a heading's crumb and a document's as the page", () => {
    const doc = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b11";
    const at = (id: string) => {
      const name = `datalib:node/${id}`;
      return crumbPane({
        name,
        label: "it",
        child: { name, label: "it", has_children: true, doc },
      });
    };
    const heading = BRIDGE.slice("datalib:node/".length);
    expect(at(heading)).toBe(documentSource(doc, heading));
    expect(at(doc)).toBe(documentSource(doc));
  });

  it("ends the crumbs at what is shown, or its title where the tree lists none", () => {
    const crumbs = [
      {
        name: "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76",
        label: "slack",
        group: "slack",
      },
      place,
    ];
    expect(trailOf(crumbs, { name: BRIDGE, title: "bridge" })).toEqual([
      { ...crumbs[0], here: false },
      { ...place, here: true },
    ]);
    expect(trailOf(crumbs, { name: null, title: "Shields up" }).at(-1)).toEqual({
      name: "",
      label: "Shields up",
      here: true,
    });
  });
});

describe("an address typed over the view", () => {
  it("is a datalib: link, card source, or why it is neither", () => {
    expect(readAddress("  ", null)).toBeNull();
    expect(readAddress(`datalib:node/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10`, null)).toEqual({
      open: { kind: "node", id: "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10" },
    });
    expect(readAddress(` ${SEARCH} `, null)).toEqual({ source: SEARCH });
    expect(readAddress("searchView(", null)).toHaveProperty("refused");
  });
});
