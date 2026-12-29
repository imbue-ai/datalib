// `documentView("md-uuid", "section-uuid", "words quoted")` in card source
// returns a CardRender for the document card (see cards/DocCard.ce.vue),
// which renders that doc with the given section highlighted, open at the
// words quoted of it. A different selection is a different card — the grid
// opens a fresh column.
import DocCard from "../DocCard.ce.vue";
import ChatBody from "../ChatBody.ce.vue";
import ChipMenu from "../ChipMenu.ce.vue";
import DocTitleBar from "../DocTitleBar.ce.vue";
import chipCss from "../chip.css?inline";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";
import { isUuid } from "@/uri";

const STYLES = { styleSources: [ChatBody, ChipMenu, DocTitleBar, chipCss] };

const uuidOrNone = (id: unknown) => id === undefined || id === null || isUuid(id);

export function documentView(
  documentUuid?: string | null,
  sectionUuid?: string | null,
  quote?: string | null,
): CardRender {
  // Both ids go into the request for the document, and card source can
  // come from a link. The quote is only compared with what is drawn.
  if (!uuidOrNone(documentUuid) || !uuidOrNone(sectionUuid)) {
    throw new Error(
      'documentView takes a document\'s uuid and a message\'s, as in documentView("<uuid>", "<uuid>")',
    );
  }
  if (quote !== undefined && quote !== null && typeof quote !== "string") {
    throw new Error("documentView takes the words it opens at as text");
  }
  // The card titles itself in DocCard via ctx.setTitle: "Document"
  // while loading (the uuid means nothing to a human), then the
  // document's actual name once the fetch lands.
  return vueCard(
    DocCard,
    { documentUuid: documentUuid ?? null, sectionUuid: sectionUuid ?? null, quote: quote ?? null },
    STYLES,
  );
}
