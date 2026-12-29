import { describe, expect, it } from "vitest";
import { documentSource, trackSource } from "./cardSources";
import { cardOfRow, documentOfRow, nodeOfRow } from "./rowCard";

const ROW = "00000000-0000-4000-8000-000000000001";
const DOC = "00000000-0000-4000-8000-000000000002";
const PLACE = "00000000-0000-4000-8000-000000000003";

describe("what a search's row opens", () => {
  it("is its document, at the row where it is a part of one", () => {
    expect(documentOfRow({ uuid: DOC, document_uuid: DOC, is_document: true })).toBe(
      documentSource(DOC),
    );
    expect(documentOfRow({ uuid: ROW, document_uuid: DOC, is_document: false })).toBe(
      documentSource(DOC, ROW),
    );
  });

  /** The card's source is kept in the address, the saved tabs and the run
   *  log, so it says where the quote is and not what it says. */
  it("is its document at the place quoted from further into the row", () => {
    const row = { uuid: ROW, document_uuid: DOC, is_document: false, snippet: "He raged." };
    expect(documentOfRow(row)).toBe(documentSource(DOC, ROW));
    const quoted_at = { node: ROW, from: 812, hash: "0b5e7f3a91c2d4e6" };
    const at = JSON.stringify(quoted_at);
    expect(documentOfRow({ ...row, quoted_at })).toBe(`documentView("${DOC}", "${ROW}", ${at})`);
    expect(documentOfRow({ ...row, uuid: DOC, is_document: true, quoted_at })).toBe(
      `documentView("${DOC}", null, ${at})`,
    );
  });

  it("is the track view for a recording, on what the row is in it", () => {
    const waypoint = { uuid: ROW, document_uuid: DOC, is_document: false, kind: "GPX Waypoint" };
    expect(cardOfRow(waypoint)).toBe(trackSource(DOC, ROW));
    expect(cardOfRow({ ...waypoint, kind: "Slack Message" })).toBe(documentSource(DOC, ROW));
    const file = { uuid: DOC, document_uuid: DOC, is_document: true, kind: "GPX File" };
    expect(cardOfRow(file)).toBe(trackSource(DOC));
  });

  /** A problem about a whole channel or store is in no document; it opened
   *  a document card on the problem's own id, which held nothing. */
  it("is what a problem is about, for a problem in no document", () => {
    const problem = { uuid: ROW, document_uuid: null, above_uuid: PLACE, severity: "error" };
    expect(documentOfRow(problem)).toBeNull();
    expect(nodeOfRow(problem)).toBe(PLACE);
    expect(nodeOfRow({ ...problem, document_uuid: DOC })).toBeNull();
  });

  it("is itself, for a place", () => {
    expect(nodeOfRow({ uuid: PLACE, document_uuid: null, above_uuid: ROW, severity: null })).toBe(
      PLACE,
    );
  });
});
