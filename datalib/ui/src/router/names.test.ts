import { describe, expect, it } from "vitest";
import { linkOfPath, pathOfLink, routeOfLink } from "./names";

const MESSAGE = "0190a5e1-0000-7000-8000-00000000000c";
const NODE = "00000000-0000-8000-a000-000000000003";
const HERE = "9b1d0000-0000-4000-8000-0000000000aa";
const THERE = "9b1d0000-0000-4000-8000-0000000000bb";

describe("the fixed address of a name", () => {
  it("is the link after /name/, query kept", () => {
    const link = `datalib:node/Ten-Forward-${MESSAGE}?library=${HERE}`;
    const path = pathOfLink(link);
    expect(path).toBe(`/name/node/Ten-Forward-${MESSAGE}?library=${HERE}`);
    expect(linkOfPath(path!)).toBe(link);
  });

  it("is no other path", () => {
    expect(linkOfPath("/chat/abc")).toBeNull();
    expect(linkOfPath("/names/node/x")).toBeNull();
    expect(pathOfLink("mailto:riker@enterprise.org")).toBeNull();
  });
});

describe("what a link opens", () => {
  it("opens a message, its page's title before it, in the library it names", () => {
    expect(routeOfLink(`datalib:node/Ten-Forward-${MESSAGE}?library=${HERE}`, HERE)).toEqual({
      open: { kind: "node", id: MESSAGE },
    });
  });

  /// `doc` is no kind of name: a page is named by its node.
  it("refuses a doc link", () => {
    expect(routeOfLink(`datalib:doc/${NODE}`, HERE)).toHaveProperty("refused");
  });

  it("opens a name with no library in this one", () => {
    expect(routeOfLink(`datalib:node/${NODE}`, HERE)).toEqual({
      open: { kind: "node", id: NODE },
    });
  });

  /// The id is compared whatever its case: a hand-typed link may shout.
  it("reads the library's id in either case", () => {
    const link = `datalib:node/${NODE}?library=${HERE.toUpperCase()}`;
    expect(routeOfLink(link, HERE)).toEqual({ open: { kind: "node", id: NODE } });
  });

  it("refuses a link for another library rather than opening it here", () => {
    const route = routeOfLink(`datalib:node/${NODE}?library=${THERE}`, HERE);
    expect(route).toHaveProperty("refused");
  });

  /// Until the server says which library this is, a link that names one
  /// cannot be said to be for it.
  it("refuses a link that names a library while this one is unknown", () => {
    expect(routeOfLink(`datalib:node/${NODE}?library=${HERE}`, null)).toHaveProperty("refused");
  });

  it("opens one of your contacts", () => {
    const id = "4b1d0000-0000-4000-8000-000000000005";
    expect(routeOfLink(`datalib:contact/${id}?library=${HERE}`, HERE)).toEqual({
      open: { kind: "contact", id },
    });
  });

  it("refuses a kind this build does not know", () => {
    expect(routeOfLink("datalib:ship/enterprise", HERE)).toHaveProperty("refused");
    expect(routeOfLink(`datalib:node/${NODE}?x=1`, HERE)).toHaveProperty("refused");
  });
});
