// The card a `datalib:` name opens: what the router opens for a `/name/…`
// address, what a document card opens beside itself for a name a link in
// its page carries, and what a node chip's double-click opens.

import { contactSubject, personSource } from "@/cards/cardSources";
import { entities } from "@/cards/entities";
import { nodeCardOf, nodes, titleOfNode } from "@/cards/nodeChip";
import type { Named } from "@/router/names";
import { pushToast } from "@/toasts";
import { locate } from "@/surface";
import { writeNode } from "@/uri";

/// The card a name opens, as its chip's double-click opens it; null,
/// having said why or shown where it lives, when there is none here. A
/// node that is a page opens as the page, one inside a page as the page
/// scrolled to it, a group or a step as its card; a node the Library
/// makes (a folder of Home, a person's label) is shown where it is.
export async function cardOfName(named: Named): Promise<string | null> {
  switch (named.kind) {
    // A photo's id is its node's: its document card draws its picture.
    case "node":
    case "photo": {
      const name = writeNode(named.id);
      await Promise.all([nodes.ask([name]), entities.ask([name])]);
      const facts = nodes.get(name);
      if (!facts) {
        pushToast(`This library has no node ${named.id}`);
        return null;
      }
      const source = nodeCardOf(name, facts, titleOfNode(name, facts.label, facts));
      if (source) return source;
      locate(name);
      return null;
    }
    case "contact":
      return personSource(contactSubject(named.id));
  }
}
