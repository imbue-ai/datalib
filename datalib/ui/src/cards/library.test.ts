import { describe, expect, it } from "vitest";
import type { LibraryChild } from "@/api";
import { parseCardSource } from "./cardCall";
import {
  contactsSource,
  libraryReveal,
  librarySource,
  revealSource,
  sameCard,
  sourceSource,
  timeSeriesSource,
} from "./cardSources";
import { SOURCES_CARD } from "./sourcesAsk";
import {
  CONTACTS_NODE,
  HOME_NODE,
  contactsNodeOf,
  dropOn,
  libraryCardProps,
  nodeOfName,
  pinOf,
  rootNodeOf,
  treeActionOf,
  treeMenu,
  linkTargetOf,
  nameOf,
  isNodeId,
  nodeCardProps,
  nodeOpts,
  paneSource,
  treeChip,
  treeNode,
  scopeOf,
} from "./library";

function child(over: Partial<LibraryChild> & { id: string; label: string }): LibraryChild {
  return { has_children: false, ...over };
}

describe("treeChip", () => {
  /** Every node of the tree is a chip: a place by its own uuid, carrying
   *  the document it is, and nothing that is neither a uuid nor a source. */
  it("draws a place as its node's chip, and nothing for any other id", () => {
    const id = "00000000-0000-8570-90c4-e54c531f3fff";
    const page = treeNode(child({ id, label: "Shift Roster", kind: "Notion page", doc: id }));
    expect(treeChip(page)).toEqual({
      kind: "node",
      id,
      name: "Shift Roster",
      nodeKind: "Notion page",
      doc: id,
    });
    expect(treeChip({ id: "..", label: "x", hasChildren: false })).toBeNull();
    expect(treeChip({ id: "source:..", label: "x", hasChildren: false })).toBeNull();
    expect(treeChip({ id: "step:a/../b", label: "x", hasChildren: false })).toBeNull();
  });

  /** A group is its group's chip and a step its step's, each named by its
   *  `datalib:` link; an area or a Manage entry is only its words. */
  it("draws a group and a step as their chips, and an area as text", () => {
    expect(
      treeChip({ id: "source:slack", label: "Slack", mark: "slack", hasChildren: true }),
    ).toEqual({ kind: "group", uri: "datalib:group/slack", shown: "Slack", mark: "slack" });
    expect(treeChip({ id: "step:slack/ingest", label: "ingest", hasChildren: false })).toEqual({
      kind: "step",
      uri: "datalib:step/slack/ingest",
      shown: "ingest",
      mark: null,
    });
    for (const id of ["sources:", "manage:", "manage:config", "applet:x", "manage:applet:x"]) {
      expect(treeChip({ id, label: "x", hasChildren: false }), id).toBeNull();
    }
  });
});

describe("treeNode", () => {
  /** What the route leaves out is not there: a channel carries no
   *  document and no count. A source carries its mark for its chip. */
  it("carries what the route gave, and nothing it left out", () => {
    expect(treeNode(child({ id: "c", label: "#bridge", kind: "Slack Channel" }))).toEqual({
      id: "c",
      label: "#bridge",
      kind: "Slack Channel",
      hasChildren: false,
    });
    expect(
      treeNode(child({ id: "source:slack", label: "Slack", mark: "slack", has_children: true })),
    ).toEqual({ id: "source:slack", label: "Slack", mark: "slack", hasChildren: true });
  });
});

describe("a place that is a document", () => {
  /** A Notion page is a place and a document: the tree carries the
   *  document to the node card, which leads with it. A channel is no
   *  document and carries none. */
  it("carries its document from the tree", () => {
    const page = treeNode(child({ id: "p", label: "Shift Roster", kind: "Notion page", doc: "p" }));
    const channel = treeNode(child({ id: "c", label: "#bridge", kind: "Slack Channel" }));
    expect(nodeOpts(page)).toEqual({ node: "p", name: "Shift Roster", doc: "p" });
    expect(nodeOpts(channel)).toEqual({ node: "c", name: "#bridge" });
  });

  /** Card source comes from any link: `doc` names a document to read, so
   *  only a uuid is taken. */
  it("takes a document only by its uuid", () => {
    const node = "00000000-0000-8570-90c4-e54c531f3fff";
    expect(nodeCardProps({ node, name: "Roster", doc: node })).toEqual({
      node,
      name: "Roster",
      doc: node,
    });
    expect(nodeCardProps({ node })).toEqual({ node, name: null, doc: null });
    for (const doc of ["..", "source:notion", "x/y", 7]) {
      expect(() => nodeCardProps({ node, doc: doc as string }), String(doc)).toThrow(/uuid/);
    }
    expect(() => nodeCardProps({ node: ".." })).toThrow(/needs the node/);
  });
});

describe("what a node opens", () => {
  const opens = (node: string, name = "x") => paneSource({ node, name });

  it("opens a place as its node card, by its id and its name", () => {
    const node = "00000000-0000-8570-90c4-e54c531f3fff";
    expect(parseCardSource(opens(node, "#bridge") ?? "")).toEqual({
      name: "nodeView",
      args: [{ node, name: "#bridge" }],
    });
  });

  /** Picking a group shows its card, and a step that card's Sync tab at
   *  its section (docs/dev/plans/library_tree.md §2). */
  it("opens a group as its source card, and a step at its section of the Sync tab", () => {
    expect(opens("source:slack")).toBe(sourceSource({ group: "slack" }));
    expect(opens("source:slack-diff")).toBe(sourceSource({ group: "slack-diff" }));
    expect(opens("step:work/slack/render_markdown")).toBe(
      sourceSource({ group: "work", step: "work/slack/render_markdown", tab: "sync" }),
    );
  });

  it("opens Manage's entries as the Sources table, its packages and the config", () => {
    expect(opens("manage:sources")).toBe(SOURCES_CARD);
    expect(parseCardSource(opens("manage:packages") ?? "")).toEqual({
      name: "sourcesView",
      args: [{ packages: true }],
    });
    expect(opens("manage:config")).toBe("configView()");
  });

  /** An applet shows its screen, from Applets or from Manage; one that
   *  serves only other screens, and a node that only holds others, show
   *  nothing of their own. */
  it("opens an applet as its screen, and an area as nothing", () => {
    expect(opens("applet:unified_time_series_index")).toBe(timeSeriesSource());
    expect(opens("manage:applet:datalib_contacts")).toBe(contactsSource());
    expect(opens(CONTACTS_NODE)).toBe(contactsSource());
    expect(opens("manage:applet:unified_grid_and_search_index")).toBeNull();
    for (const node of ["sources:", "applets:", "home:", "manage:comparisons", "manage:indexes"]) {
      expect(opens(node), node).toBeNull();
    }
  });

  /** A place holds its card's search to what is directly in it; a source,
   *  to all of it. */
  it("searches a place or a source", () => {
    const node = "00000000-0000-8570-90c4-e54c531f3fff";
    expect(scopeOf(node)).toBe(`at:${node}`);
    expect(scopeOf("source:work/slack-2.0")).toBe("source:work/slack-2.0");
  });
});

describe("isNodeId", () => {
  it("takes a uuid or a source's top, and nothing that could leave the path", () => {
    expect(isNodeId("00000000-0000-8570-90c4-e54c531f3fff")).toBe(true);
    expect(isNodeId("source:tng_email")).toBe(true);
    expect(isNodeId("source:work/slack-2.0")).toBe(true);
    for (const bad of ["..", ".", "source:..", "source:a/../b", "source:", "x?y", "", 7]) {
      expect(isNodeId(bad), String(bad)).toBe(false);
    }
  });
});

/// Your contacts sit in the tree as an address book's groups do: one node,
/// the labels under it by name, and each label naming what it lists.
describe("the contacts' nodes", () => {
  it("opens Contacts as every contact, and a label as those carrying it", () => {
    const family = treeNode(child({ id: "contacts:label:family", label: "family", kind: "Label" }));
    expect(contactsNodeOf(CONTACTS_NODE)).toEqual({ label: null });
    expect(contactsNodeOf(family.id)).toEqual({ label: "family" });
    expect(contactsNodeOf("00000000-0000-8011-8429-37952155b9dc")).toBeNull();
    expect(treeChip(family)).toBeNull();
  });

  it("opens a label as the contacts card held to it", () => {
    expect(contactsSource("senior-staff")).toBe('contactsView({"label":"senior-staff"})');
    expect(parseCardSource(contactsSource("senior-staff"))).toMatchObject({
      name: "contactsView",
      args: [{ label: "senior-staff" }],
    });
  });
});

describe("Home", () => {
  const PLACE = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";
  const FOLDER = "5036cc6d-b28b-4aa8-a364-a3c1fdf2cd19";
  const LINK = "4400edde-50bb-4c45-966a-499e074b1e73";
  const home = treeNode(child({ id: HOME_NODE, label: "Home", has_children: true }));
  const folder = treeNode(
    child({ id: FOLDER, label: "Away missions", home: true, name: `datalib:node/${FOLDER}` }),
  );
  const link = treeNode(
    child({
      id: LINK,
      label: "#bridge",
      home: true,
      target: `datalib:node/${PLACE}`,
      name: `datalib:node/${LINK}`,
    }),
  );
  const source = treeNode(
    child({ id: "source:slack", label: "Slack", has_children: true, name: "datalib:group/slack" }),
  );
  const step = treeNode(
    child({ id: "step:slack/ingest", label: "ingest", name: "datalib:step/slack/ingest" }),
  );

  /** What a link names is in the tree where it lives too, so a node seen
   *  through a link takes an id of its own, led by the link's, and is
   *  still asked for by its own. */
  it("gives what is under a link an id no other node has", () => {
    const under = treeNode(child({ id: PLACE, label: "#bridge" }), link);
    expect(under).toMatchObject({ id: `${LINK}>${PLACE}`, node: PLACE });
    const deeper = treeNode(child({ id: "c", label: "c" }), under);
    expect(deeper).toMatchObject({ id: `${LINK}>${PLACE}>c`, node: "c" });
    expect(treeNode(child({ id: FOLDER, label: "x" }), home).id).toBe(FOLDER);
    expect(treeChip(under)).toMatchObject({ kind: "node", id: PLACE });
  });

  /** A link draws the chip of what it names, a folder and a gone link
   *  draw as text, and a link shows beside the tree what it names. */
  it("draws and shows a link as what it names", () => {
    expect(treeChip(link)).toMatchObject({ kind: "node", id: PLACE, name: "#bridge" });
    const toSource = { ...link, target: "datalib:group/slack" };
    expect(treeChip(toSource)).toEqual({
      kind: "group",
      uri: "datalib:group/slack",
      shown: "#bridge",
      mark: null,
    });
    expect(treeChip(folder)).toBeNull();
    expect(treeChip({ ...link, gone: true })).toBeNull();
    expect(nodeOpts(link)).toEqual({ node: PLACE, name: "#bridge" });
    expect(nodeOpts(toSource)).toEqual({ node: "source:slack", name: "#bridge" });
    expect(nodeOpts(folder)).toEqual({ node: FOLDER, name: "Away missions", folder: true });
    expect(paneSource(nodeOpts(folder))).toBeNull();
  });

  /** A drop on Home or a folder of it moves Home's own entries in and
   *  links anything else with a name; nothing else takes a drop. */
  it("moves Home's own and links the rest", () => {
    expect(dropOn(home, [folder, link])).toEqual([
      { op: "move", uuid: FOLDER, parent: null },
      { op: "move", uuid: LINK, parent: null },
    ]);
    expect(dropOn(folder, [source, step])).toEqual([
      { op: "link", target: "datalib:group/slack", name: "Slack", parent: FOLDER },
      { op: "link", target: "datalib:step/slack/ingest", name: "ingest", parent: FOLDER },
    ]);
    expect(dropOn(folder, [folder])).toBeNull();
    expect(dropOn(link, [source])).toBeNull();
    expect(dropOn(source, [folder])).toBeNull();
    const area = treeNode(child({ id: "manage:", label: "Manage" }));
    expect(dropOn(home, [area])).toBeNull();
    const seen = treeNode(child({ id: FOLDER, label: "x", home: true }), link);
    expect(dropOn(seen, [source]), "a folder seen through a link").toBeNull();
  });

  it("names what a link may point at, and reads one a drag carried", () => {
    expect(nameOf(source)).toBe("datalib:group/slack");
    expect(nameOf(step)).toBe("datalib:step/slack/ingest");
    const place = treeNode(child({ id: PLACE, label: "#bridge", name: `datalib:node/${PLACE}` }));
    expect(nameOf(place)).toBe(`datalib:node/${PLACE}`);
    expect(nameOf(link)).toBe(`datalib:node/${PLACE}`);
    expect(nameOf(treeNode(child({ id: "applets:", label: "Applets" })))).toBeNull();
    expect(linkTargetOf(`# a comment\r\ndatalib:node/${PLACE}\r\n`)).toBe(`datalib:node/${PLACE}`);
    expect(linkTargetOf("datalib:group/slack")).toBe("datalib:group/slack");
    expect(linkTargetOf("datalib:group/../x")).toBeNull();
    expect(linkTargetOf("https://example.com")).toBeNull();
    expect(linkTargetOf("datalib:contact/riker")).toBeNull();
  });

  it("adds Home's entries to a row's menu", () => {
    const ids = (n: typeof home) => treeMenu(n).map((e) => treeActionOf(e.id));
    expect(ids(home)).toEqual(["new-folder"]);
    expect(ids(folder)).toEqual(["new-folder", "rename", "remove", "pin"]);
    expect(ids(link)).toEqual(["rename", "remove", "pin"]);
    expect(ids(source)).toEqual(["add-to-home", "pin"]);
    expect(ids(step), "a step has no tree under it").toEqual(["add-to-home"]);
    expect(ids(treeNode(child({ id: "manage:", label: "Manage" })))).toEqual([]);
    expect(treeActionOf("open")).toBeNull();
  });
});

describe("a pinned node", () => {
  const PLACE = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";

  /** A Library card is rooted at a source or a node, by its name, and
   *  refuses anything else: what it is given goes into a request. */
  it("roots the tree at a source or a node, by name", () => {
    expect(rootNodeOf("datalib:group/slack")).toBe("source:slack");
    expect(rootNodeOf(`datalib:node/${PLACE}`)).toBe(PLACE);
    expect(rootNodeOf("datalib:group/../x")).toBeNull();
    expect(rootNodeOf("datalib:step/slack/ingest")).toBeNull();
    expect(rootNodeOf("manage:")).toBeNull();
    expect(libraryCardProps(undefined)).toEqual({ root: null, name: null, reveal: null });
    expect(libraryCardProps({ root: "datalib:group/slack", name: "Slack" })).toEqual({
      root: "datalib:group/slack",
      name: "Slack",
      reveal: null,
    });
    expect(() => libraryCardProps({ root: "../config.toml" })).toThrow(/libraryTreeView/);
  });

  /** A pin is the Library rooted at the node, called what it is called;
   *  a link's pin roots it at what the link names. */
  it("pins the tree under a node", () => {
    const manage = treeNode(
      child({ id: "manage:", label: "Manage", has_children: true, name: `datalib:node/${PLACE}` }),
    );
    const pin = pinOf(manage)!;
    expect(pin.name).toBe("Manage");
    expect(parseCardSource(pin.source)).toMatchObject({
      name: "libraryTreeView",
      args: [{ root: `datalib:node/${PLACE}`, name: "Manage" }],
    });
    const link = treeNode(
      child({ id: "l", label: "Slack", home: true, target: "datalib:group/slack", name: "x" }),
    );
    expect(parseCardSource(pinOf(link)!.source)).toMatchObject({
      args: [{ root: "datalib:group/slack" }],
    });
    expect(pinOf(treeNode(child({ id: "applets:", label: "Applets" })))).toBeNull();
    expect(paneSource({ node: "manage:", name: "Manage" })).toBe(SOURCES_CARD);
  });
});

describe("a thing's canonical location", () => {
  const PLACE = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";

  /** What a name is asked of the tree route as, to find where it lives:
   *  anything with a place in the tree, a document by its page. */
  it("reads a name as the node to find", () => {
    expect(nodeOfName("datalib:group/slack")).toBe("source:slack");
    expect(nodeOfName("datalib:step/slack/ingest")).toBe("step:slack/ingest");
    expect(nodeOfName(`datalib:node/${PLACE}`)).toBe(PLACE);
    expect(nodeOfName(`datalib:doc/Ten-Forward-${PLACE}`)).toBe(PLACE);
    expect(nodeOfName("datalib:group/../x")).toBeNull();
    expect(nodeOfName("datalib:contact/riker")).toBeNull();
    expect(libraryCardProps({ reveal: "datalib:group/slack" }).reveal).toBe("datalib:group/slack");
    expect(() => libraryCardProps({ reveal: "../x" })).toThrow(/reveal/);
  });

  /** The whole Library is one card per window, so a request to show
   *  something lands on the one already open; a rooted one is not it. */
  it("shows it in the one whole Library", () => {
    const reveal = revealSource("datalib:group/slack");
    expect(sameCard(reveal)).toEqual({ key: "library", anywhere: true });
    expect(sameCard(librarySource())).toEqual({ key: "library", anywhere: true });
    expect(sameCard(librarySource({ root: "datalib:group/slack" })).anywhere).toBe(false);
    expect(libraryReveal(reveal)).toBe("datalib:group/slack");
    expect(libraryReveal(librarySource())).toBeNull();
  });
});
