import { describe, expect, it } from "vitest";
import { carriesNames, droppedNames, namedIn } from "./nodeDrag";

const NODE = "datalib:node/7d000000-0000-4000-8000-000000000001";

/** Only what a drop reads: jsdom has no `DataTransfer`. */
const carrying = (data: Record<string, string>) =>
  ({ types: Object.keys(data), getData: (t: string) => data[t] ?? "" }) as unknown as DataTransfer;

describe("the names a drop carries", () => {
  it("are every link of a list, its comments left out", () => {
    const links = `# a comment\r\n${NODE}\r\nmailto:riker@enterprise.org\r\n`;
    expect(droppedNames(carrying({ "text/uri-list": links }))).toEqual([
      { target: NODE, name: null },
      { target: "mailto:riker@enterprise.org", name: null },
    ]);
  });

  it("leave out what no link may point at", () => {
    const dropped = (l: string) => droppedNames(carrying({ "text/uri-list": l }));
    expect(dropped("https://example.com")).toEqual([]);
    expect(dropped("datalib:group/slack"), "a retired name").toEqual([]);
    expect(dropped("datalib:applet/datalib_contacts")).toHaveLength(1);
  });

  /** Another app can put anything under our type. */
  it("are checked when the drag names them too", () => {
    expect(namedIn(JSON.stringify([{ target: NODE, name: "Log" }]))).toEqual([
      { target: NODE, name: "Log" },
    ]);
    expect(namedIn(JSON.stringify([{ target: "javascript:alert(1)" }, null, 3]))).toEqual([]);
    expect(namedIn("not json")).toEqual([]);
    expect(namedIn("{}")).toEqual([]);
  });

  it("are offered for a list of links and for our own type", () => {
    expect(carriesNames(carrying({ "text/uri-list": "" }))).toBe(true);
    expect(carriesNames(carrying({ "text/plain": "" }))).toBe(false);
    expect(carriesNames(null)).toBe(false);
  });
});
