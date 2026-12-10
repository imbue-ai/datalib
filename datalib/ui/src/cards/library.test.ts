import { annotationsSource } from "./annotations";
import { describe, expect, it, vi } from "vitest";
import { entries, type EntityView } from "./entities";
import type { LibraryChild } from "@/api";
import { LIBRARY_AREAS } from "@/generated/libraryAreas";
import { parseCardSource } from "./cardCall";
import {
  contactSubject,
  contactsSource,
  nodeSource,
  personSource,
  searchSource,
  sourceSource,
  timeSeriesSource,
} from "./cardSources";
import { SOURCES_CARD } from "./sourcesAsk";
import {
  CONTACTS_APPLET,
  HOME,
  dropOn,
  nodeCardName,
  isTreeName,
  linkTargetOf,
  nameOf,
  nodeCardProps,
  nodeOpts,
  paneSource,
  scopeOf,
  shownAt,
  underOf,
  withinOf,
  treeActionOf,
  treeChip,
  treeMenu,
  treeNameOf,
  treeNode,
} from "./library";

const PLACE = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";
const FOLDER = "5036cc6d-b28b-4aa8-a364-a3c1fdf2cd19";
const LINK = "4400edde-50bb-4c45-966a-499e074b1e73";
const node = (uuid: string) => `datalib:node/${uuid}`;

function child(over: Partial<LibraryChild> & { name: string; label: string }): LibraryChild {
  return { has_children: false, ...over };
}

const place = treeNode(child({ name: node(PLACE), label: "#bridge", kind: "Slack Channel" }));
/** The nodes of the group `slack` and its step `slack/ingest`, as the
 *  server names them. */
const GROUP = "datalib:node/slack-00000000-0000-8472-92f7-c6db09977b76";
const STEP = "datalib:node/slack-ingest-00000000-0000-8f3d-98ae-02f20d38848c";
const source = treeNode(
  child({ name: GROUP, label: "Slack", mark: "slack", has_children: true, group: "slack" }),
);
const step = treeNode(child({ name: STEP, label: "ingest", step: "slack/ingest" }));
const DATA = "00000000-0000-851f-b743-bfa4866ba425";
const data = treeNode(
  child({
    name: node(DATA),
    label: "Slack",
    mark: "slack",
    source: "slack",
    source_node: GROUP,
    has_children: true,
  }),
);
const manage = treeNode(child({ name: LIBRARY_AREAS.manage, label: "Manage", has_children: true }));
const home = treeNode(child({ name: HOME, label: "Home", has_children: true }));
const folder = treeNode(child({ name: node(FOLDER), label: "Away missions", home: true }), home);
const link = treeNode(
  child({ name: node(LINK), label: "#bridge", home: true, target: node(PLACE) }),
  folder,
);
const contacts = treeNode(child({ name: CONTACTS_APPLET, label: "Contacts", has_children: true }));
const CONTACT = "4b1d0000-0000-4000-8000-000000000005";
const contact = `datalib:contact/${CONTACT}`;
const ANNOTATIONS = "datalib:applet/datalib_annotations";
const annotations = treeNode(
  child({ name: ANNOTATIONS, label: "Annotations", has_children: true }),
);
const label = treeNode(
  child({ name: node(FOLDER), label: "Away team", kind: "Label", annotation_label: true }),
  annotations,
);

describe("treeNode", () => {
  /** A row's id is the names from the tree's top down to it, as a file's
   *  path is, so one node shown in two places is two rows. */
  it("ids a row by the names down to it", () => {
    expect(place.id).toBe(node(PLACE));
    expect(folder.id).toBe(`${HOME}>${node(FOLDER)}`);
    expect(link.id).toBe(`${HOME}>${node(FOLDER)}>${node(LINK)}`);
    const under = treeNode(child({ name: node(PLACE), label: "#bridge" }), link);
    expect(under.id).toBe(`${link.id}>${node(PLACE)}`);
    expect(under.viaLink).toBe(true);
    expect(treeNode(child({ name: "x", label: "x" }), under).viaLink).toBe(true);
    expect(folder.viaLink).toBeUndefined();
  });

  it("carries what the route gave, and nothing it left out", () => {
    expect(place).toEqual({
      id: node(PLACE),
      name: node(PLACE),
      label: "#bridge",
      kind: "Slack Channel",
      hasChildren: false,
    });
    expect(label.annotationLabel).toBe(FOLDER);
    expect(label.label).toBe("\u270a Away team");
  });
});

// What `entries` answered for the group and the step by their ids.
const ANSWERED: Record<string, string> = { "group/slack": GROUP, "step/slack/ingest": STEP };
vi.spyOn(entries, "get").mockImplementation((key) =>
  ANSWERED[key] ? ({ row: { node: ANSWERED[key] } } as EntityView) : undefined,
);

describe("treeChip", () => {
  /** A group and a step are their chips, a place its node's; an area, an
   *  applet, a person's label and a folder of Home are their words. */
  it("draws a group, a step and a place as chips, and the rest as text", () => {
    expect(treeChip(source)).toEqual({
      kind: "group",
      uri: GROUP,
      shown: "Slack",
      mark: "slack",
    });
    expect(treeChip(step)).toMatchObject({ kind: "step", uri: STEP });
    expect(treeChip(place)).toEqual({
      kind: "node",
      id: PLACE,
      name: "#bridge",
      nodeKind: "Slack Channel",
      doc: null,
    });
    for (const text of [manage, home, contacts, label, folder]) {
      expect(treeChip(text), text.label).toBeNull();
    }
  });

  /** A source's data is its group's chip, so it shows the group's status
   *  and menu; a link to it is too. */
  it("draws a source's data as its group", () => {
    const group = { kind: "group", uri: GROUP, shown: "Slack" };
    expect(treeChip(data)).toEqual({ ...group, mark: "slack" });
    const toData = {
      ...link,
      target: node(DATA),
      label: "Slack",
      source: "slack",
      sourceNode: GROUP,
    };
    expect(treeChip(toData)).toEqual({ ...group, mark: null });
    expect(treeChip({ ...toData, gone: true })).toBeNull();
  });

  /** A link draws the chip of what it names; a gone one draws as text. */
  it("draws a link as what it names", () => {
    expect(treeChip(link)).toMatchObject({ kind: "node", id: PLACE, name: "#bridge", doc: null });
    expect(treeChip({ ...link, doc: PLACE })).toMatchObject({ kind: "node", doc: PLACE });
    expect(treeChip({ ...link, target: GROUP, group: "slack" })).toMatchObject({
      kind: "group",
      uri: GROUP,
    });
    expect(treeChip({ ...link, target: LIBRARY_AREAS.manage })).toBeNull();
    expect(treeChip({ ...link, gone: true })).toBeNull();
  });
});

describe("what a node shows beside the tree", () => {
  const opens = (n: Parameters<typeof nodeOpts>[0]) => paneSource(nodeOpts(n));

  it("opens a place as its node card, by its uuid and its name", () => {
    expect(parseCardSource(opens(place) ?? "")).toEqual({
      name: "nodeView",
      args: [{ node: node(PLACE), name: "#bridge", doc: null }],
    });
    const page = treeNode(child({ name: node(PLACE), label: "Roster", doc: PLACE }));
    expect(parseCardSource(opens(page) ?? "").args[0]).toMatchObject({ doc: PLACE });
  });

  /** A source's data shows its card on its documents; its group, which
   *  is its config and state, the same card on the Sync tab. */
  it("opens a source's data on its documents, its group and a step on the Sync tab", () => {
    expect(opens(data)).toBe(sourceSource({ group: "slack" }));
    expect(opens({ ...link, target: node(DATA), source: "slack" })).toBe(
      sourceSource({ group: "slack" }),
    );
    expect(opens(source)).toBe(sourceSource({ group: "slack", tab: "sync" }));
    expect(opens(step)).toBe(sourceSource({ group: "slack", step: "slack/ingest", tab: "sync" }));
  });

  it("opens Manage's entries as the Sources table, its packages and the config", () => {
    const at = (key: keyof typeof LIBRARY_AREAS) => paneSource({ node: LIBRARY_AREAS[key] });
    expect(at("manage")).toBe(SOURCES_CARD);
    expect(at("manage/sources")).toBe(SOURCES_CARD);
    expect(at("manage/packages")).toBe("sourcesView({ packages: true })");
    expect(at("manage/config")).toBe("configView()");
    for (const key of ["sources", "applets", "home", "manage/comparisons"] as const) {
      expect(at(key), key).toBeNull();
    }
  });

  it("opens an applet as its screen, a person's label as what is filed under it", () => {
    expect(opens(contacts)).toBe(contactsSource());
    expect(paneSource({ node: "datalib:applet/unified_time_series_index" })).toBe(
      timeSeriesSource(),
    );
    expect(paneSource({ node: "datalib:applet/unified_grid_and_search_index" })).toBeNull();
    expect(opens(annotations)).toBe(annotationsSource());
    expect(opens(label)).toBe(annotationsSource({ label: FOLDER }));
  });

  it("shows a link as what it names, a folder as nothing", () => {
    expect(nodeOpts(link)).toEqual({ node: node(PLACE), name: "#bridge" });
    expect(nodeOpts({ ...link, doc: PLACE })).toEqual({
      node: node(PLACE),
      name: "#bridge",
      doc: PLACE,
    });
    expect(nodeOpts(folder)).toMatchObject({ folder: true });
    expect(opens(folder)).toBeNull();
  });

  /** A contact and a handle are no rows of the tree: a link of Home names
   *  one, or the path route names a contact to show in the contacts app. */
  it("shows a contact or a handle as the person's page", () => {
    expect(paneSource({ node: contact })).toBe(personSource(contactSubject(CONTACT)));
    expect(paneSource({ node: "mailto:riker@enterprise.org" })).toBe(
      personSource("email:riker@enterprise.org"),
    );
    expect(opens({ ...link, target: contact })).toBe(personSource(contactSubject(CONTACT)));
  });

  /** What the path route says to show where the tree stops: a thread as
   *  its place's document, a contact as itself, else the node it reached. */
  it("shows what the tree does not list at its place", () => {
    expect(shownAt(place, node(FOLDER))).toEqual({
      node: node(PLACE),
      name: "#bridge",
      doc: FOLDER,
    });
    expect(shownAt(contacts, contact)).toEqual({ node: contact });
    expect(shownAt(place, undefined)).toEqual(nodeOpts(place));
  });

  it("searches a place or a source", () => {
    expect(scopeOf(node(PLACE))).toBe(`at:${PLACE}`);
  });

  it("searches from a place everything under it, however deep", () => {
    expect(underOf(node(PLACE))).toBe(`node:${PLACE}`);
  });

  it("reads the place a search is held to, and only a name", () => {
    expect(withinOf(searchSource("warp", { node: node(PLACE), name: "bridge" }))).toBe(node(PLACE));
    expect(withinOf(searchSource("warp"))).toBeNull();
    expect(withinOf('searchView({ q: "warp", within: "at:x" })')).toBeNull();
    expect(withinOf(nodeSource({ node: node(PLACE) }))).toBeNull();
  });
});

describe("a node card's arguments", () => {
  /** A node card takes a node by its name; a layout saved by Datalib 0.56
   *  to 0.58 named it as a bare uuid, and that tab still opens, read as
   *  the name; nothing that could leave the search does. */
  it("takes a name, and reads what an older build saved", () => {
    expect(nodeCardName(node(PLACE))).toBe(node(PLACE));
    expect(nodeCardName(GROUP)).toBe(GROUP);
    expect(nodeCardName(PLACE)).toBe(node(PLACE));
    for (const nothing of ["source:slack", "source:..", "..", "datalib:group/slack", 3]) {
      expect(nodeCardName(nothing), String(nothing)).toBeNull();
    }
    expect(nodeCardProps({ node: PLACE }).node).toBe(node(PLACE));
    expect(() => nodeCardProps({ node: PLACE, doc: "../x" })).toThrow(/uuid/);
  });
});

describe("Home", () => {
  /** A drop on Home or a folder of it moves Home's own entries in and
   *  links anything else; nothing else takes a drop. */
  it("moves Home's own and links the rest", () => {
    expect(dropOn(home, [folder, link])).toEqual([
      { op: "move", uuid: FOLDER, parent: null },
      { op: "move", uuid: LINK, parent: null },
    ]);
    expect(dropOn(folder, [source, step])).toEqual([
      { op: "link", target: GROUP, name: "Slack", parent: FOLDER },
      { op: "link", target: STEP, name: "ingest", parent: FOLDER },
    ]);
    expect(dropOn(folder, [folder])).toBeNull();
    expect(dropOn(link, [source])).toBeNull();
    expect(dropOn(source, [folder])).toBeNull();
    expect(dropOn(home, [manage])).toEqual([
      { op: "link", target: LIBRARY_AREAS.manage, name: "Manage", parent: null },
    ]);
    const seen = treeNode(child({ name: node(FOLDER), label: "x", home: true }), link);
    expect(dropOn(seen, [source]), "a folder seen through a link").toBeNull();
  });

  it("names what a link points at, and reads one a drag carried", () => {
    expect(nameOf(source)).toBe(GROUP);
    expect(nameOf(link)).toBe(node(PLACE));
    expect(nameOf(folder)).toBe(node(FOLDER));
    expect(linkTargetOf(`# a comment\r\n${node(PLACE)}\r\n`)).toBe(node(PLACE));
    expect(linkTargetOf("datalib:applet/datalib_contacts")).toBe("datalib:applet/datalib_contacts");
    expect(linkTargetOf("datalib:group/slack"), "a retired name").toBeNull();
    expect(linkTargetOf("https://example.com")).toBeNull();
    expect(linkTargetOf(contact)).toBe(contact);
    expect(
      linkTargetOf("mailto:riker@enterprise.org"),
      "a handle lives nowhere, but a link may name it",
    ).toBe("mailto:riker@enterprise.org");
  });

  it("adds Home's entries to a row's menu", () => {
    const ids = (n: typeof home) => treeMenu(n).map((e) => treeActionOf(e.id));
    expect(ids(home), "a folder opens nothing").toEqual(["new-folder"]);
    expect(ids(folder)).toEqual(["new-folder", "rename", "remove"]);
    expect(ids(link)).toEqual(["rename", "remove"]);
    expect(ids(source)).toEqual(["add-to-home"]);
    expect(ids(step)).toEqual(["add-to-home"]);
    expect(ids(manage)).toEqual(["add-to-home"]);
    expect(treeActionOf("open")).toBeNull();
  });
});

describe("a thing's canonical location", () => {
  /** What the tree route takes to find where a thing lives: anything with
   *  a place in the tree, a page by its node, whatever title it carries. */
  it("takes a name of the tree", () => {
    for (const name of [
      GROUP,
      STEP,
      CONTACTS_APPLET,
      node(PLACE),
      `datalib:node/Ten-Forward-${PLACE}`,
      contact,
    ]) {
      expect(isTreeName(name), name).toBe(true);
    }
    for (const name of [
      `datalib:doc/${PLACE}`,
      "datalib:group/slack",
      "datalib:contact/riker",
      "source:slack",
      "mailto:riker@enterprise.org",
    ]) {
      expect(isTreeName(name), name).toBe(false);
    }
  });
});

describe("the tree name of a card", () => {
  /** The breadcrumbs above the view, and the list column beside it, come
   *  from where the tree says the view's card lives. */
  it("names what a card shows, and nothing for a card of no one thing", () => {
    expect(treeNameOf(`documentView("${PLACE}", null)`)).toBe(node(PLACE));
    expect(treeNameOf(`nodeView({"node":"${node(PLACE)}"})`)).toBe(node(PLACE));
    expect(treeNameOf(sourceSource({ group: "slack" }))).toBe(GROUP);
    expect(treeNameOf(sourceSource({ group: "slack", step: "slack/ingest" }))).toBe(STEP);
    expect(treeNameOf(sourceSource({ group: "nowhere" })), "not yet answered").toBeNull();
    expect(treeNameOf(personSource(contactSubject("riker")))).toBe("datalib:contact/riker");
    expect(treeNameOf(SOURCES_CARD)).toBe(LIBRARY_AREAS["manage/sources"]);
    expect(treeNameOf('searchView({"q":"warp"})')).toBeNull();
    expect(treeNameOf("logView()")).toBeNull();
    expect(treeNameOf("not a card")).toBeNull();
  });
});
