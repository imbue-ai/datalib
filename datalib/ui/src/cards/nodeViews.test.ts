import { beforeEach, describe, expect, it, vi } from "vitest";

const series = vi.hoisted(() => ({ sources: new Set<string>(), nodes: new Set<string>() }));
vi.mock("./seriesNodes", () => ({
  sourceHasSeries: (id: string) => series.sources.has(id),
  nodeHasSeries: (uuid: string) => series.nodes.has(uuid),
}));
vi.mock("@/api", () => ({
  fetchUiState: () => Promise.resolve(null),
  putUiState: () => Promise.resolve(),
}));

import { LIBRARY_AREAS } from "@/generated/libraryAreas";
import {
  DASHBOARD,
  DATA,
  queryNow,
  searchOf,
  searchViews,
  viewedOf,
  viewIdOf,
  openingView,
  viewsOf,
  wholeSource,
} from "./nodeViews";

const BRIDGE = "00000000-0000-8f60-ba32-16c7cfd5d914";
const LOG = "00000000-0000-8119-8c96-61dfdcca24d4";
const node = (uuid: string) => `datalib:node/${uuid}`;
const ids = (views: { id: string }[]) => views.map((v) => v.id);

beforeEach(() => {
  series.sources = new Set();
  series.nodes = new Set();
});

describe("the views of a node", () => {
  it("are the dashboard first for Data, then what it holds and its time series", () => {
    const views = viewsOf({ node: DATA, name: "Data" });
    expect(ids(views)).toEqual(["overview", "list", "table", "map", "series"]);
    expect(views[0].source).toBe(DASHBOARD);
    expect(views.at(-1)!.source).toBe("timeSeriesView()");
  });

  it("end with how it syncs for a source, with its time series where it has any", () => {
    const slack = { node: node(BRIDGE), name: "slack", source: "slack" };
    expect(ids(viewsOf(slack))).toEqual(["list", "table", "map", "sync"]);
    expect(viewsOf(slack).at(-1)!.source).toBe('sourceView({"group":"slack"})');
    series.sources.add("slack");
    const withSeries = viewsOf(slack);
    expect(ids(withSeries)).toEqual(["list", "table", "map", "series", "sync"]);
    expect(withSeries[3].source).toBe(
      `timeSeriesView(${JSON.stringify({ node: node(BRIDGE), name: "slack", source: "slack" })})`,
    );
  });

  it("are the page alone for a document that holds nothing", () => {
    const views = viewsOf({ node: node(LOG), name: "Captain's log", doc: LOG });
    expect(views).toEqual([{ id: "page", source: `documentView("${LOG}")` }]);
  });

  it("are the page and what it holds for a document that holds others", () => {
    const views = viewsOf({ node: node(LOG), name: "Handbook", doc: LOG, hasChildren: true });
    expect(ids(views)).toEqual(["page", "list", "table", "map"]);
  });

  it("are the track first for a recording and what is in one, at that thing", () => {
    const file = { node: node(LOG), name: "Away team", kind: "GPX File", doc: LOG };
    expect(viewsOf(file).map((v) => v.source)).toEqual([
      `trackView("${LOG}")`,
      `documentView("${LOG}")`,
    ]);
    expect(ids(viewsOf({ ...file, hasChildren: true }))).toEqual([
      "track",
      "page",
      "list",
      "table",
      "map",
    ]);
    const waypoint = { ...file, node: node(BRIDGE), kind: "GPX Waypoint" };
    expect(openingView(waypoint).source).toBe(`trackView("${LOG}", "${BRIDGE}")`);
    expect(viewIdOf(openingView(waypoint).source)).toBe("track");
  });

  it("open on the page at a thing in a document, whatever is first for the whole", () => {
    const heading = { node: node(BRIDGE), name: "Duties", doc: LOG, hasChildren: true };
    const views = viewsOf(heading).reverse();
    expect(openingView(heading, views).source).toBe(`documentView("${LOG}", "${BRIDGE}")`);
    const whole = { ...heading, node: node(LOG) };
    expect(openingView(whole, viewsOf(whole).reverse()).id).toBe("map");
  });

  it("carry the search held to the node into its list, table and map", () => {
    const [list, table, map] = viewsOf({ node: node(BRIDGE), name: "bridge" }, "warbird");
    expect(list.source).toContain('"q":"warbird"');
    expect(table.source).toContain('"view":"table"');
    expect(map.source).toBe(
      `placesView(${JSON.stringify({ node: node(BRIDGE), name: "bridge", q: "warbird" })})`,
    );
  });

  it("have time series for a place one is about, or about something under it", () => {
    const bridge = { node: node(BRIDGE), name: "bridge" };
    expect(ids(viewsOf(bridge))).toEqual(["list", "table", "map"]);
    series.nodes.add(BRIDGE);
    expect(ids(viewsOf(bridge))).toEqual(["list", "table", "map", "series"]);
  });
});

describe("the views of a search of no one place", () => {
  it("keep what the search was opened with, but for the view", () => {
    const [list, table, map] = searchViews("warbird", { name: "Sightings", view: "table" });
    expect(list.source).toBe('searchView({"name":"Sightings","q":"warbird"})');
    expect(table.source).toBe('searchView({"name":"Sightings","q":"warbird","view":"table"})');
    expect(map.source).toBe('placesView({"q":"warbird"})');
  });
});

describe("what a card's source says of it", () => {
  it("names the view it is", () => {
    expect(viewIdOf('nodeView({"node":"datalib:node/x"})')).toBe("list");
    expect(viewIdOf('nodeView({"node":"datalib:node/x","view":"table"})')).toBe("table");
    expect(viewIdOf('searchView({"q":"a","view":"table"})')).toBe("table");
    expect(viewIdOf('placesView({"q":"a"})')).toBe("map");
    expect(viewIdOf("dashboardView()")).toBe("overview");
    expect(viewIdOf('documentView("a")')).toBe("page");
    expect(viewIdOf('sourceView({"group":"slack"})')).toBe("sync");
    expect(viewIdOf("timeSeriesView()")).toBe("series");
    expect(viewIdOf("contactsView()")).toBeNull();
    expect(viewIdOf("not a card")).toBeNull();
  });

  it("is a search of no one place only without a node or a spot", () => {
    expect(searchOf('searchView({"q":"a","name":"A"})')).toEqual({ q: "a", name: "A" });
    expect(searchOf('placesView({"q":"a"})')).toEqual({});
    expect(searchOf('placesView({"node":"datalib:node/x"})')).toBeNull();
    expect(searchOf('placesView({"at":{"lat":1,"lng":2}})')).toBeNull();
    expect(searchOf('nodeView({"node":"datalib:node/x"})')).toBeNull();
  });

  it("is searching for what was typed since, else what it opened with", () => {
    expect(queryNow('searchView({"q":"a"})', "")).toBe("a");
    expect(queryNow('searchView({"q":"a"})', "q=b")).toBe("b");
    expect(queryNow("dashboardView()", "")).toBeUndefined();
  });

  it("shows a whole source only without a step", () => {
    expect(wholeSource('sourceView({"group":"slack"})')).toBe("slack");
    expect(wholeSource('sourceView({"group":"slack","step":"slack/ingest"})')).toBeNull();
    expect(wholeSource('documentView("a")')).toBeNull();
  });
});

describe("which rows of the tree have views", () => {
  const row = (over: object) => ({
    name: node(BRIDGE),
    label: "bridge",
    has_children: true,
    ...over,
  });

  it("is a place, a source's data, a document and Data", () => {
    expect(viewedOf(row({}))).toEqual({
      node: node(BRIDGE),
      name: "bridge",
      doc: undefined,
      source: undefined,
      hasChildren: true,
    });
    expect(viewedOf(row({ name: DATA, label: "Data" }))?.node).toBe(DATA);
  });

  it("is none with one card of its own", () => {
    expect(viewedOf(row({ group: "slack" }))).toBeNull();
    expect(viewedOf(row({ step: "slack/ingest" }))).toBeNull();
    expect(viewedOf(row({ annotation_label: true }))).toBeNull();
    expect(viewedOf(row({ name: "datalib:applet/datalib_contacts" }))).toBeNull();
    expect(viewedOf(row({ name: LIBRARY_AREAS["manage/packages"] }))).toBeNull();
    expect(viewedOf(row({ name: LIBRARY_AREAS.manage }))).toBeNull();
  });
});
