import { describe, expect, it } from "vitest";
import { nodeSource } from "./cardSources";
import { NOBODY, type NormalizedContact } from "./contacts";
import { nodeCardSource, nodeCell, nodeLook, nodeMenu, nodeTitle } from "./nodeChip";

const ID = "0b75b842-ba60-88dd-b090-baf44d88db59";
const URI = `datalib:node/${ID}`;
const JANE = "tel:+447700900102";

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

describe("a node chip", () => {
  it("is its name, with its kind and its link on hover", () => {
    const look = nodeLook(URI, "#bridge", "Slack Channel");
    expect(look.text).toBe("#bridge");
    expect(look.ariaLabel).toBe("#bridge, Slack Channel");
    expect(look.title).toBe(`#bridge\nSlack Channel\n${URI}`);
  });

  /** A node that is a document (a Notion page) opens on it. */
  it("opens the node's card, on the document it is when it is one", () => {
    expect(nodeCardSource(URI, "#bridge", null)).toBe(nodeSource({ node: URI, name: "#bridge" }));
    expect(nodeCardSource(URI, "Shift Roster", ID)).toBe(
      nodeSource({ node: URI, name: "Shift Roster", doc: ID }),
    );
    expect(nodeCardSource("datalib:applet/slack", "x", null)).toBeNull();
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

  /** The id goes into a card's source: anything but a uuid draws no chip. */
  it("draws a chip only for a uuid, and keeps a document only when it is one", () => {
    const a = nodeCell(ID, "#bridge", "Slack Channel", "not-a-uuid");
    expect(a?.dataset.node).toBe(URI);
    expect(a?.dataset.nodeDoc).toBeUndefined();
    expect(a?.getAttribute("href")).toBe(URI);
    expect(a?.textContent).toBe("#bridge");
    expect(nodeCell(ID, "Roster", "Notion page", ID)?.dataset.nodeDoc).toBe(ID);
    expect(nodeCell("source:slack", "Slack", "Source", null)).toBeNull();
  });

  /** A Messages chat with no name of its own is stored under the number it
   *  is with; its chip says who that is, by the name your contact gives
   *  them, else the name a source knows them by. */
  it("titles a conversation by the people it is named after, as they are called now", () => {
    const shown = { handle: JANE, shown: "+447700900102" };
    expect(nodeTitle("+447700900102", [])).toBe("+447700900102");
    expect(nodeTitle("+447700900102", [{ person: shown, who: null }])).toBe("+447700900102");
    const mine = { mine: [card("datalib_contacts", "Jane Bennet", JANE)], sourceContacts: [] };
    const look = nodeLook(URI, "+447700900102", "Messages Chat", [{ person: shown, who: mine }]);
    expect(look.text).toBe("Jane Bennet");
    expect(look.initial).toBe("J");
    expect(look.title).toBe(`Jane Bennet\n+447700900102\nMessages Chat\n${URI}`);
    const known = { mine: [], sourceContacts: [card("address_book", "Jane Bennet", JANE)] };
    expect(nodeTitle("+447700900102", [{ person: shown, who: known }])).toBe("Jane Bennet");
  });

  it("names several people in its order, one with no handle by the name shown", () => {
    const named = [
      { person: { handle: JANE, shown: "Jane" }, who: NOBODY },
      { person: { shown: "Mr. Collins" }, who: null },
    ];
    const look = nodeLook(URI, "Jane, Mr. Collins", "Messages Chat", named);
    expect(look.text).toBe("Jane, Mr. Collins");
    expect(look.photo).toBeNull();
    expect(look.initial).toBeNull();
  });

  /** What a chip copies and searches for is what it shows. */
  it("is drawn under its title, and copies it", () => {
    const a = nodeCell(ID, "+447700900102", "Messages Chat", ID, [{ handle: JANE, shown: "Jane" }]);
    expect(a?.dataset.shownAs).toBe("Jane");
  });
});
