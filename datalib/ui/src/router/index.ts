import { fetchHealth, healthSnapshot } from "@/api";
import { documentSource } from "@/cards/cardSources";
import { cardOfName } from "@/router/cardOfName";
import { encodeColumns } from "@/router/columns";
import { linkOfPath, routeOfLink } from "@/router/names";
import { pushToast } from "@/toasts";
import { createRouter, createWebHistory } from "vue-router";

// History-mode routing. A path naming cards — one segment per card,
// `code:state` (see `router/columns.ts`) — is a link: the card layout
// opens those cards as a tab and puts the address back to `/`, since
// what is open is kept in the library, not the URL. The routed
// component is `CardsView`.
//
// A `/name/<kind>/<id>` address (`router/names.ts`) opens the card what
// it names opens, before any route is matched.
//
// The catchall MUST come after the explicit routes (the
// `/data_sources` redirect); Vue Router does prefer specific over param routes by
// path-rank, but order is the simpler invariant.
/// The card stack `/data_sources` opens, and where a just-initialized
/// library lands: the sources tree alone, at 1.6× the default column
/// width. The config editor is a click away from that card, not open
/// beside it — the first thing to do on the screen is add a source.
export const MANAGE_STACK = encodeColumns([{ code: "sourcesView()", size: 1.6, state: "" }]);

const router = createRouter({
  history: createWebHistory(),
  routes: [
    // The sources card on the card surface. The path stays so links,
    // muscle memory and the launch URL keep working.
    { path: "/data_sources", redirect: MANAGE_STACK },
    {
      path: "/:stack(.*)*",
      name: "cards",
      component: () => import("@/views/CardsView.vue"),
    },
  ],
});

// The address a document had before it had a name, `/chat/<uuid>` (with
// or without a `#/` in front), which a person may have bookmarked or
// pasted: the document alone. A page links another by its name now.
const OLD_DOCUMENT_PATH = /^\/(?:#\/)?chat\/([^/?#]+)/;

function documentStack(documentUuid: string): string {
  return stackOf(documentSource(documentUuid));
}

function stackOf(code: string): string {
  return encodeColumns([{ code, size: null, state: "" }]);
}

/// A `/name/…` address opens what it names as a tab, and the address goes
/// back to `/` as a card path's does; one that opens nothing lands on `/`.
async function stackOfName(link: string): Promise<string> {
  const here = (healthSnapshot() ?? (await fetchHealth().catch(() => null)))?.library_id ?? null;
  const route = routeOfLink(link, here);
  if ("refused" in route) {
    pushToast(route.refused);
    return "/";
  }
  const card = await cardOfName(route.open);
  return card ? stackOf(card) : "/";
}

router.beforeEach((to) => {
  const link = linkOfPath(to.fullPath);
  if (link) return stackOfName(link);
  const uuid = OLD_DOCUMENT_PATH.exec(to.fullPath)?.[1];
  return uuid ? documentStack(uuid) : true;
});

export default router;
