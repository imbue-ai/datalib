import { describe, expect, it } from "vitest";
import type { BodyPiece as Piece } from "../src/api";
import { sectionEl } from "../src/cards/chatSections.js";
import { renderDocument } from "../src/cards/renderDocument";

/// A Google Doc as the route sends it: the Doc's own opening, a heading's
/// part in its box, a comment thread in its box, and the text after the
/// thread, which is a node of its own (a `Part`) that the renderer draws in
/// no box. A search can answer with that Part, and its link must open the
/// Doc there.
const DOC = "d1";
const pieces: Piece[] = [
  { uuid: DOC, md: "# Away team report\n\nCaptain's log.\n\n" },
  {
    uuid: "h1",
    class: "msg msg--google_drive msg--page",
    md: "## Away team\n\nPhaser on stun.\n\n",
  },
  {
    uuid: "c1",
    class: "msg msg--google_drive",
    md: "**Worf:** Set phasers to kill.\n\n",
  },
  { uuid: "p1", md: "Beam down at dawn.\n\nRendezvous at the shuttle.\n\n" },
];

function page(of: string): HTMLElement {
  const root = document.createElement("div");
  root.innerHTML = renderDocument(pieces, { document: of }).html;
  return root;
}

describe("a link to a node with no box of its own", () => {
  it("finds the node's piece and nothing else", () => {
    const el = sectionEl(page(DOC), "p1");
    expect(el?.textContent?.replace(/\s+/g, " ").trim()).toBe(
      "Beam down at dawn. Rendezvous at the shuttle.",
    );
  });

  it("draws the node's piece in a box with no class, so it looks as it did", () => {
    const el = sectionEl(page(DOC), "p1");
    expect(el?.tagName).toBe("DIV");
    expect(el?.getAttribute("class")).toBeNull();
    expect(el?.id).toBe("m-p1");
  });

  it("leaves the document's own pieces as they come", () => {
    const root = page(DOC);
    expect(sectionEl(root, DOC)).toBeNull();
    expect(root.firstElementChild?.tagName).toBe("H1");
  });

  it("keeps the boxes the renderer drew", () => {
    const root = page(DOC);
    expect(sectionEl(root, "h1")?.className).toBe("msg msg--google_drive msg--page");
    expect(sectionEl(root, "c1")?.className).toBe("msg msg--google_drive");
  });
});
