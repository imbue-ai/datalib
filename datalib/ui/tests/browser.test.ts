import { describe, expect, it } from "vitest";
import {
  activeTab,
  cardsOf,
  closeTab,
  go,
  makeBrowser,
  crumbPane,
  makeCard,
  makeTab,
  open,
  listOfPlace,
  listOnceFound,
  parseBrowser,
  readAddress,
  trailOf,
  partOf,
  reopenTab,
  setList,
  shownCard,
  step,
  updateCard,
  MAX_STEPS,
  type Browser,
} from "@/views/browser";
import { parseCardSource } from "@/cards/cardCall";
import { documentSource, nodeSource } from "@/cards/cardSources";

const PLACE = 'nodeView({"node":"datalib:node/bridge"})';
const SEARCH = 'searchView({"q":"warbird"})';
const DOC_A = 'documentView("a")';
const DOC_B = 'documentView("b")';
const PERSON = 'personView("contact:picard")';

let n = 0;
const fresh = () => `id${++n}`;
const card = (source: string) => makeCard(fresh(), source);

function start(source: string): Browser {
  return makeBrowser(makeTab("t1", card(source)), card("libraryTreeView()"));
}

function tab(b: Browser) {
  return activeTab(b);
}

describe("where an open lands", () => {
  it("puts a place or a search in the list column, with nothing in the view yet", () => {
    const b = start(PLACE);
    expect(step(tab(b)).list?.source).toBe(PLACE);
    expect(step(tab(b)).view).toBeNull();
  });

  /// A line picked in a log opened in the view and took the log's place, so
  /// the log was gone while its line was read.
  it("puts a log in the list column, so a line picked in it opens beside it", () => {
    let b = start("logView()");
    b = open(b, "t1", "list", card('logLineView({"id":1})'), "here", fresh);
    expect(step(tab(b)).list?.source).toBe("logView()");
    expect(step(tab(b)).view?.source).toBe('logLineView({"id":1})');
  });

  it("keeps the list when a row of it is picked, and the first pick is a step of history", () => {
    let b = start(PLACE);
    const list = step(tab(b)).list!;
    b = open(b, "t1", "list", card(DOC_A), "here", fresh);
    expect(tab(b).steps).toHaveLength(2);
    expect(step(tab(b)).list?.id).toBe(list.id);
    expect(step(tab(b)).view?.source).toBe(DOC_A);
  });

  it("replaces the step on a second pick from the same list, so Back leaves the list", () => {
    let b = start(PLACE);
    b = open(b, "t1", "list", card(DOC_A), "here", fresh);
    b = open(b, "t1", "list", card(DOC_B), "here", fresh);
    expect(tab(b).steps).toHaveLength(2);
    expect(step(tab(b)).view?.source).toBe(DOC_B);
    b = go(b, "t1", -1);
    expect(step(tab(b)).view).toBeNull();
  });

  it("makes a step of a link followed from the view, keeping the list until a better one is found", () => {
    let b = start(PLACE);
    b = open(b, "t1", "list", card(DOC_A), "here", fresh);
    const list = step(tab(b)).list!;
    b = open(b, "t1", "view", card(PERSON), "here", fresh);
    expect(tab(b).steps).toHaveLength(3);
    expect(step(tab(b)).pickedBy).toBeNull();
    expect(step(tab(b)).list?.id).toBe(list.id);
    const contacts = card('nodeView({"node":"datalib:applet/datalib_contacts"})');
    b = setList(b, step(tab(b)).view!.id, contacts);
    expect(step(tab(b)).list?.id).toBe(contacts.id);
    b = go(b, "t1", -1);
    expect(step(tab(b)).list?.id).toBe(list.id);
  });

  it("opens a place that is a document with the document in the view", () => {
    let b = start(DOC_A);
    const lead = card(DOC_B);
    b = open(b, "t1", "tree", card(PLACE), "here", fresh, lead);
    expect(step(tab(b)).list?.source).toBe(PLACE);
    expect(step(tab(b)).view?.id).toBe(lead.id);
  });

  it("starts a new list when a search is opened from the view", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "view", card(SEARCH), "here", fresh);
    expect(step(tab(b)).list?.source).toBe(SEARCH);
    expect(step(tab(b)).view).toBeNull();
  });

  it("replaces a pick from the tree with the next pick from the tree, as arrowing down it does", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "tree", card(PLACE), "here", fresh);
    b = open(b, "t1", "tree", card(SEARCH), "here", fresh);
    expect(tab(b).steps.map((s) => s.list?.source ?? null)).toEqual([null, SEARCH]);
    b = open(b, "t1", "list", card(DOC_B), "here", fresh);
    b = open(b, "t1", "tree", card(PLACE), "here", fresh);
    expect(tab(b).steps).toHaveLength(4);
  });

  it("steps into a place opened from the list, after a pick from it", () => {
    let b = start(PLACE);
    b = open(b, "t1", "list", card(DOC_A), "here", fresh);
    b = open(b, "t1", "list", card('nodeView({"node":"datalib:node/deck"})'), "here", fresh);
    expect(tab(b).steps).toHaveLength(3);
    expect(step(tab(b)).view).toBeNull();
  });

  it("drops what was ahead of the step it opens from", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "view", card(DOC_B), "here", fresh);
    b = go(b, "t1", -1);
    b = open(b, "t1", "view", card(PERSON), "here", fresh);
    expect(tab(b).steps.map((s) => s.view?.source)).toEqual([DOC_A, PERSON]);
  });

  it("keeps no more than MAX_STEPS steps", () => {
    let b = start(DOC_A);
    for (let i = 0; i < MAX_STEPS + 5; i++) b = open(b, "t1", "view", card(DOC_B), "here", fresh);
    expect(tab(b).steps).toHaveLength(MAX_STEPS);
    expect(tab(b).at).toBe(MAX_STEPS - 1);
  });

  it("opens a tab after this one, shown only when asked to come to the front", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "view", card(DOC_B), "tab", () => "t2");
    expect(b.tabs.map((t) => t.id)).toEqual(["t1", "t2"]);
    expect(b.active).toBe("t1");
    b = open(b, "t1", "view", card(PERSON), "front", () => "t3");
    expect(b.tabs.map((t) => t.id)).toEqual(["t1", "t3", "t2"]);
    expect(b.active).toBe("t3");
  });

  it("puts a card beside the view, and what that card opens stays beside", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "view", card(DOC_B), "beside", fresh);
    const beside = tab(b).beside!;
    expect(beside.source).toBe(DOC_B);
    expect(partOf(tab(b), beside.id)).toBe("beside");
    b = open(b, "t1", "beside", card(PERSON), "here", fresh);
    expect(tab(b).beside?.source).toBe(PERSON);
    expect(tab(b).steps).toHaveLength(1);
  });
});

describe("tabs", () => {
  it("closes to the next tab, and a closed last tab leaves a fresh one", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "view", card(DOC_B), "front", () => "t2");
    b = closeTab(b, "t2", () => makeTab("t9", card(DOC_A)));
    expect(b.active).toBe("t1");
    b = closeTab(b, "t1", () => makeTab("t9", card(DOC_A)));
    expect(b.tabs.map((t) => t.id)).toEqual(["t9"]);
  });

  it("reopens a closed tab where it was", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "view", card(DOC_B), "front", () => "t2");
    const closed = tab(b);
    b = closeTab(b, "t2", () => makeTab("t9", card(DOC_A)));
    b = reopenTab(b, closed, 1);
    expect(b.tabs.map((t) => t.id)).toEqual(["t1", "t2"]);
    expect(b.active).toBe("t2");
  });

  it("is named for its view, else its list", () => {
    let b = start(PLACE);
    expect(shownCard(tab(b)).source).toBe(PLACE);
    b = open(b, "t1", "list", card(DOC_A), "here", fresh);
    expect(shownCard(tab(b)).source).toBe(DOC_A);
  });
});

describe("cards", () => {
  it("changes a list kept across steps in every step", () => {
    let b = start(PLACE);
    const list = step(tab(b)).list!;
    b = open(b, "t1", "list", card(DOC_A), "here", fresh);
    b = updateCard(b, list.id, (c) => ({ ...c, state: "q=warp" }));
    expect(tab(b).steps.map((s) => s.list?.state)).toEqual(["q=warp", "q=warp"]);
    expect(cardsOf(b).get(list.id)?.state).toBe("q=warp");
  });
});

describe("parseBrowser", () => {
  const tree = card("libraryTreeView()");

  it("reads back what it kept", () => {
    let b = start(PLACE);
    b = open(b, "t1", "list", card(DOC_A), "here", fresh);
    expect(parseBrowser(JSON.parse(JSON.stringify(b)), tree)).toEqual({ browser: b, dropped: 0 });
  });

  it("refuses another shape, such as the retired containers layout", () => {
    expect(parseBrowser({ kind: "box", layout: "tabs", children: [] }, tree).browser).toBeNull();
    expect(parseBrowser(null, tree)).toEqual({ browser: null, dropped: 0 });
  });

  /** One tab in another shape cost every tab, and said nothing. */
  it("drops only a tab in another shape, and counts it", () => {
    let b = start(DOC_A);
    b = open(b, "t1", "elsewhere", card(SEARCH), "tab", () => "t2");
    const kept = parseBrowser({ ...b, tabs: [{ ...b.tabs[0], at: 3 }, b.tabs[1]] }, tree);
    expect(kept.dropped).toBe(1);
    expect(kept.browser?.tabs.map((t) => t.id)).toEqual(["t2"]);
    expect(kept.browser?.active).toBe("t2");
    expect(parseBrowser({ ...b, tabs: [{ ...b.tabs[0], at: 3 }] }, tree)).toEqual({
      browser: null,
      dropped: 1,
    });
  });

  it("keeps the tabs when the tree's card is in another shape", () => {
    const b = start(DOC_A);
    expect(parseBrowser({ ...b, tree: { id: 1 } }, tree).browser?.tree).toBe(tree);
  });
});

describe("where a card lives", () => {
  const BRIDGE = "datalib:node/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";
  const place = { name: BRIDGE, label: "bridge" };

  it("lists the place the tree says a card lives in", () => {
    expect(parseCardSource(listOfPlace(place)!)).toMatchObject({
      name: "nodeView",
      args: [{ node: BRIDGE, name: "bridge" }],
    });
    expect(listOfPlace(null)).toBeNull();
    expect(listOfPlace({ name: "datalib:area/manage", label: "Manage" })).toBeNull();
  });

  it("opens a heading's crumb as its document, and a document's as what is under it", () => {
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
    expect(parseCardSource(at(doc)!).name).toBe("nodeView");
  });

  it("keeps a list that already shows the place", () => {
    const list = listOfPlace(place)!;
    expect(listOnceFound(card(list), list)).toBeUndefined();
    expect(listOnceFound(card(SEARCH), list)).toBe(list);
    expect(listOnceFound(card(list), null)).toBeNull();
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
    expect(trailOf(crumbs, { source: nodeSource({ node: BRIDGE }), title: "bridge" })).toEqual([
      { ...crumbs[0], here: false },
      { ...place, here: true },
    ]);
    expect(trailOf(crumbs, { source: DOC_A, title: "Shields up" }).at(-1)).toEqual({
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
