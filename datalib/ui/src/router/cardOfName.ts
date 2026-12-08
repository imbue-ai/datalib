// The card a `datalib:` name opens: what the router opens for a `/name/…`
// address, what a document card opens beside itself for a name a link in
// its page carries, and what a document chip's double-click opens.

import { fetchLibraryNode, fetchNode } from "@/api";
import {
  contactSubject,
  documentSource,
  librarySource,
  nodeSource,
  personSource,
} from "@/cards/cardSources";
import { ensureFrontend } from "@/cards/frontendRegistry";
import { photoCardSource } from "@/cards/photos";
import type { Named } from "@/router/names";
import { pushToast } from "@/toasts";
import { writeNode } from "@/uri";

/// The card a name opens, as its chip's double-click opens it; null,
/// having said why, when there is none here. A node that is a page opens
/// as the page, and one inside a page as the page scrolled to it.
export async function cardOfName(named: Named): Promise<string | null> {
  switch (named.kind) {
    case "node": {
      const node = await fetchNode(named.id).catch(() => null);
      if (node?.document_uuid) {
        const at = node.document_uuid === node.uuid ? null : node.uuid;
        return documentSource(node.document_uuid, at);
      }
      if (node) return nodeSource({ node: writeNode(node.uuid), name: node.name });
      // A node the index does not hold may be one of the Library's own: a
      // folder or link of Home, or a node Datalib makes, which open as
      // the tree under them.
      const own = await fetchLibraryNode(writeNode(named.id)).catch(() => null);
      if (own) return librarySource({ root: writeNode(named.id), name: own.label });
      pushToast(`This library has no node ${named.id}`);
      return null;
    }
    case "contact":
      return personSource(contactSubject(named.id));
    case "photo": {
      await ensureFrontend();
      const source = photoCardSource(named.id);
      if (!source) pushToast("No applet in this library shows photos");
      return source;
    }
  }
}
