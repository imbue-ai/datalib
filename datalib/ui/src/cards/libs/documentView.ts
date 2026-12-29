// `documentView("md-uuid", "section-uuid", { …quoted at })` in card source
// returns a CardRender for the document card (see cards/DocCard.ce.vue),
// which renders that doc with the given section highlighted, open at the
// words a search quoted of it. A different selection is a different card — the grid
// opens a fresh column.
import DocCard from "../DocCard.ce.vue";
import ChatBody from "../ChatBody.ce.vue";
import ChipMenu from "../ChipMenu.ce.vue";
import DocTitleBar from "../DocTitleBar.ce.vue";
import chipCss from "../chip.css?inline";
import { vueCard } from "../vueCard";
import type { QuotedAt } from "@/api";
import type { CardRender } from "../types";
import { isUuid } from "@/uri";

const STYLES = { styleSources: [ChatBody, ChipMenu, DocTitleBar, chipCss] };

/// The server reads it whole and refuses what it does not know.
function isQuotedAt(at: unknown): at is QuotedAt {
  const { node, from, hash } = Object(at) as Record<string, unknown>;
  return isUuid(node) && Number.isInteger(from) && typeof hash === "string";
}

const uuidOrNone = (id: unknown) => id === undefined || id === null || isUuid(id);

export function documentView(
  documentUuid?: string | null,
  sectionUuid?: string | null,
  quotedAt?: QuotedAt | null,
): CardRender {
  // Each goes into a request for the document, and card source can come
  // from a link.
  if (!uuidOrNone(documentUuid) || !uuidOrNone(sectionUuid)) {
    throw new Error(
      'documentView takes a document\'s uuid and a message\'s, as in documentView("<uuid>", "<uuid>")',
    );
  }
  if (quotedAt !== undefined && quotedAt !== null && !isQuotedAt(quotedAt)) {
    throw new Error("documentView takes where a quote is as a search result's `quoted_at`");
  }
  // The card titles itself in DocCard via ctx.setTitle: "Document"
  // while loading (the uuid means nothing to a human), then the
  // document's actual name once the fetch lands.
  return vueCard(
    DocCard,
    {
      documentUuid: documentUuid ?? null,
      sectionUuid: sectionUuid ?? null,
      quotedAt: quotedAt ?? null,
    },
    STYLES,
  );
}
