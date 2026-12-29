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

  it("is its document at the words quoted from further into the row", () => {
    const row = { uuid: ROW, document_uuid: DOC, is_document: false, snippet: "He raged." };
    expect(documentOfRow(row)).toBe(documentSource(DOC, ROW));
    expect(documentOfRow({ ...row, quoted_inside: true })).toBe(
      `documentView("${DOC}", "${ROW}", "He raged.")`,
    );
    expect(documentOfRow({ ...row, uuid: DOC, is_document: true, quoted_inside: true })).toBe(
      `documentView("${DOC}", null, "He raged.")`,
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
