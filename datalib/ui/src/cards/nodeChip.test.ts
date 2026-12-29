import { afterEach, describe, expect, it, vi } from "vitest";
import { documentSource, nodeSource, trackSource } from "./cardSources";
import { NOBODY, people, type NormalizedContact, type Who } from "./contacts";
import {
  decoratePageTitle,
  nodeCardOf,
  nodeCell,
  nodeLook,
  nodeMenu,
  nodeTitle,
  nodes,
  titleOfNode,
} from "./nodeChip";

/** jsdom has no `EventSource`; nothing here follows the live stream. */
vi.mock("@/live", async (actual) => ({
  ...(await actual<typeof import("@/live")>()),
  subscribeLive: () => () => {},
}));

/** The index knows nothing here, so a chip draws what its producer said
 *  until a test says otherwise. */
vi.mock("@/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/api")>()),
  fetchLibraryNodes: vi.fn(async () => new Map()),
}));

const ID = "0b75b842-ba60-88dd-b090-baf44d88db59";
const URI = `datalib:node/${ID}`;
const PAGE = "6c8f2f43-1d3c-4a5e-9b5e-0d3f6a1b2c3d";
const JANE = "tel:+447700900102";
const RIKER = "email:riker@enterprise.org";

function card(source_id: string, name: string, handle: string): NormalizedContact {
  return {
    source_id,
    key: `${source_id}:${name}`,
    kind: "person",
    names: [name],
    handles: [
      { medium: "phone", label: null, value: handle.slice(4), handle, stopped_working_by: null },
    ],
    org: null,
    title: null,
    seen: null,
  };
}

/** What the contacts app says of each handle, for the length of a test. */
function contactsSay(said: Record<string, Who>) {
  vi.spyOn(people, "lookup").mockImplementation((handle) => said[handle]);
}

afterEach(() => vi.restoreAllMocks());

describe("a node chip", () => {
  it("is its name, with its kind and its link on hover", () => {
    const look = nodeLook(URI, { label: "#bridge", kind: "Slack Channel" });
    expect(look.text).toBe("#bridge");
    expect(look.ariaLabel).toBe("#bridge, Slack Channel");
    expect(look.title).toBe(`#bridge\nSlack Channel\n${URI}`);
  });

  /** A producer's own line (the source a page is from) says more than the
   *  kind; the source's mark leads where nobody does. */
  it("takes a producer's detail and mark, the index's mark first", () => {
    const said = { icon: "notion", detail: "Notion" };
    expect(nodeLook(URI, { label: "Roster", kind: "Page" }, said).ariaLabel).toBe("Roster, Notion");
    expect(nodeLook(URI, { label: "Roster" }, said).icon).toBe("notion");
    expect(nodeLook(URI, { label: "Roster", mark: "slack" }, said).icon).toBe("slack");
  });

  /** A message has no name of its own; it is led by whoever wrote it. */
  it("is led by its author, named on hover", () => {
    contactsSay({
      [RIKER]: { mine: [card("datalib_contacts", "Will Riker", RIKER)], sourceContacts: [] },
    });
    const look = nodeLook(URI, {
      label: "Number One",
      kind: "Entry",
      author: RIKER,
      mark: "slack",
    });
    expect(look.text).toBe("Number One");
    expect(look.initial).toBe("W");
    expect(look.title).toBe(`Number One\nEntry\nBy Will Riker\n${URI}`);
  });

  /** A page opens as itself, one of its rows as the page at that row, a
   *  page with pages below it as itself too, a place of a source's tree as
   *  its node card; a node only the Library makes opens
   *  nothing. */
  it("opens what its node is", () => {
    const at = (id: string) => `datalib:node/${id}`;
    expect(nodeCardOf(at(PAGE), { label: "Log", doc: PAGE, has_children: false }, "Log")).toBe(
      documentSource(PAGE),
    );
    expect(nodeCardOf(URI, { label: "Entry", doc: PAGE }, "Entry")).toBe(documentSource(PAGE, ID));
    expect(nodeCardOf(URI, { label: "Roster", doc: ID, has_children: true }, "Roster")).toBe(
      documentSource(ID),
    );
    expect(nodeCardOf(URI, { label: "#bridge", indexed: true }, "#bridge")).toBe(
      nodeSource({ node: URI, name: "#bridge" }),
    );
    const waypoint = { label: "Beam-up point", kind: "GPX Waypoint", doc: PAGE };
    expect(nodeCardOf(URI, waypoint, "Beam-up point")).toBe(trackSource(PAGE, ID));
    expect(nodeCardOf(URI, { label: "Away team" }, "Away team")).toBeNull();
    expect(nodeCardOf("datalib:applet/slack", { label: "x", indexed: true }, "x")).toBeNull();
  });

  it("offers to open it, then its copies; nothing for a link that is no node", () => {
    expect(nodeMenu(URI, "#bridge").map((e) => e.id)).toEqual([
      "open",
      "copy-id",
      "copy-name",
      "copy-both",
    ]);
    expect(nodeMenu("datalib:node/..", "x")).toEqual([]);
  });

  /** The id goes into a card's source: anything but a node's name draws
   *  no chip, and a document is kept only when it is a uuid. */
  it("draws a chip only for a node, and keeps a document only when it is one", () => {
    const a = nodeCell(URI, "#bridge", { known: { label: "#bridge", doc: "not-a-uuid" } });
    expect(a?.dataset.node).toBe(URI);
    expect(a?.dataset.nodeDoc).toBeUndefined();
    expect(a?.getAttribute("href")).toBe(URI);
    expect(a?.textContent).toBe("#bridge");
    expect(nodeCell(URI, "Roster", { known: { label: "Roster", doc: ID } })?.dataset.nodeDoc).toBe(
      ID,
    );
    expect(nodeCell("source:slack", "Slack")).toBeNull();
    expect(nodeCell(ID, "bare uuid")).toBeNull();
  });

  /** A chip drawn before the index answers shows its producer's name, and
   *  once it answers, the node's own title. */
  it("draws the producer's name until the index answers", () => {
    expect(nodeCell(URI, "+447700900102")?.textContent).toBe("+447700900102");
    vi.spyOn(nodes, "lookup").mockReturnValue({
      name: URI,
      label: "+447700900102",
      has_children: false,
      people: [{ handle: JANE, shown: "Jane" }],
    });
    contactsSay({});
    expect(nodeCell(URI, "+447700900102")?.dataset.shownAs).toBe("Jane");
    expect(titleOfNode(URI, "+447700900102")).toBe("Jane");
  });

  /** An id no node of this library has (one deleted since, a link from
   *  another library, a mistyped id) is marked once the index has said so,
   *  where a chip still waiting on it draws its producer's name. */
  it("is marked as naming nothing here once the index answers with nothing", async () => {
    const id = "00000000-0000-8000-a000-0000000000ff";
    const gone = `datalib:node/${id}`;
    const waiting = nodeCell(gone, id)!;
    expect(waiting.classList.contains("node-chip-absent")).toBe(false);
    await nodes.ask([gone]);
    const marked = nodeCell(gone, id)!;
    expect(marked.classList.contains("node-chip-absent")).toBe(true);
    expect(marked.textContent).toBe(id);
    expect(marked.title.split("\n")).toEqual([id, "Not in this library", gone]);
    expect(marked.getAttribute("aria-label")).toBe(`${id}, not in this library`);
  });

  /** A Messages chat with no name of its own is stored under the number it
   *  is with; its chip says who that is, by the name your contact gives
   *  them, else the name a source knows them by. */
  it("titles a conversation by the people it is named after, as they are called now", () => {
    const shown = { handle: JANE, shown: "+447700900102" };
    expect(nodeTitle("+447700900102", [])).toBe("+447700900102");
    expect(nodeTitle("+447700900102", [{ person: shown, who: null }])).toBe("+447700900102");
    contactsSay({
      [JANE]: { mine: [card("datalib_contacts", "Jane Bennet", JANE)], sourceContacts: [] },
    });
    const look = nodeLook(URI, { label: "+447700900102", kind: "Messages Chat", people: [shown] });
    expect(look.text).toBe("Jane Bennet");
    expect(look.initial).toBe("J");
    expect(look.title).toBe(`Jane Bennet\n+447700900102\nMessages Chat\n${URI}`);
    const known = { mine: [], sourceContacts: [card("address_book", "Jane Bennet", JANE)] };
    expect(nodeTitle("+447700900102", [{ person: shown, who: known }])).toBe("Jane Bennet");
  });

  it("names several people in its order, one with no handle by the name shown", () => {
    contactsSay({ [JANE]: NOBODY });
    const look = nodeLook(URI, {
      label: "Jane, Mr. Collins",
      kind: "Messages Chat",
      people: [{ handle: JANE, shown: "Jane" }, { shown: "Mr. Collins" }],
    });
    expect(look.text).toBe("Jane, Mr. Collins");
    expect(look.photo).toBeNull();
    expect(look.initial).toBeNull();
  });
});

describe("a page's heading", () => {
  function page(): HTMLElement {
    const root = document.createElement("div");
    root.innerHTML = `<h1 class="page-title" data-page-title-uuid="${PAGE}">+447700900102<a class="source-link" href="#">↗</a></h1>`;
    return root;
  }

  /** A conversation named after its people is headed by their chips; the
   *  render's text stays in the page, hidden, and the source link stays
   *  where it was. */
  it("is drawn as the people a conversation is named after", () => {
    contactsSay({
      [JANE]: { mine: [card("datalib_contacts", "Jane Bennet", JANE)], sourceContacts: [] },
    });
    const root = page();
    decoratePageTitle(root, PAGE, [{ handle: JANE, shown: "+447700900102" }]);
    const h1 = root.querySelector("h1")!;
    expect(h1.querySelector<HTMLElement>(".page-title-text")?.hidden).toBe(true);
    expect(h1.querySelector(".page-title-people a.chip")?.textContent).toContain("Jane Bennet");
    expect(h1.querySelector(":scope > .source-link")).not.toBeNull();

    decoratePageTitle(root, PAGE, []);
    expect(h1.querySelector<HTMLElement>(".page-title-text")?.hidden).toBe(false);
    expect(h1.querySelector(".page-title-people")?.childNodes.length).toBe(0);
  });

  it("leaves another document's heading alone", () => {
    const root = page();
    decoratePageTitle(root, ID, [{ handle: JANE, shown: "Jane" }]);
    expect(root.querySelector(".page-title-people")).toBeNull();
  });
});
