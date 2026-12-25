// What the Library says about the card a pane shows: the node it is about,
// where that node sits, and what its views need of it.
import { fetchLibraryChildren, fetchLibraryNode, fetchLibraryPath } from "@/api";
import { areaName, knowTreeName, treeNameOf, withinOf } from "@/cards/library";
import { viewedOf, wholeSource, type ViewedNode } from "@/cards/nodeViews";
import { hasIndex } from "@/indexApplet";
import type { Crumb } from "@/views/browser";

export type Where = {
  /// The node the card is about, which ☆ keeps; null for one about none
  /// (a search, the logs).
  name: string | null;
  crumbs: Crumb[];
  /// That node, when there are several ways to look at it.
  viewed: ViewedNode | null;
};

/// What is said of a card that is about no node, and of every card where
/// there is no Library to ask.
export const NOWHERE: Where = { name: null, crumbs: [], viewed: null };

const crumbOf = new Map<string, Promise<Crumb>>();
/// Drops what was read of every node, for when one may have been renamed
/// or moved.
export function forgetNodes() {
  crumbOf.clear();
}
function crumbNamed(name: string): Promise<Crumb> {
  let crumb = crumbOf.get(name);
  if (!crumb) {
    crumb = fetchLibraryNode(name).then(
      (n) => ({
        name,
        label: n.label,
        ...(n.group ? { group: n.group } : {}),
        ...(n.step ? { step: n.step } : {}),
        child: n,
      }),
      () => {
        crumbOf.delete(name);
        return { name, label: name };
      },
    );
    crumbOf.set(name, crumb);
  }
  return crumb;
}

async function crumbsTo(name: string): Promise<Crumb[]> {
  try {
    const { path } = await fetchLibraryPath(name);
    return await Promise.all(path.map(crumbNamed));
  } catch {
    return [];
  }
}

/// The node of a source's data, whose sync the source's card is one view
/// of; null for a source that has brought nothing in.
async function dataOf(source: string): Promise<string | null> {
  const group = wholeSource(source);
  if (group === null) return null;
  const data = await fetchLibraryChildren(areaName("sources"));
  return data.find((n) => n.source === group)?.name ?? null;
}

export async function whereIs(source: string): Promise<Where> {
  if (!hasIndex.value) return NOWHERE;
  await knowTreeName(source);
  const name = (await dataOf(source).catch(() => null)) ?? treeNameOf(source);
  // A search held to a place is under it, as a document is.
  const under = name ?? withinOf(source);
  if (!under) return { name, crumbs: [], viewed: null };
  const [crumbs, node] = await Promise.all([crumbsTo(under), crumbNamed(under)]);
  return { name, crumbs, viewed: name && node.child ? viewedOf(node.child) : null };
}
