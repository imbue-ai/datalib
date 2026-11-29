import { describe, expect, it } from "vitest";
import type { LibraryChild } from "@/api";
import { parseCardSource } from "./cardCall";
import { contactsSource, sourceSource, timeSeriesSource } from "./cardSources";
import { SOURCES_CARD } from "./sourcesAsk";
import {
  CONTACTS_NODE,
  contactsNodeOf,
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
    for (const node of [
      "sources:",
      "applets:",
      "manage:",
      "manage:comparisons",
      "manage:indexes",
    ]) {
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
