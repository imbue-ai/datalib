// `documentView("md-uuid", "section-uuid")` in card source returns a
// CardRender for the document card (see cards/DocCard.ce.vue), which
// renders that doc with the given section highlighted. A different
// selection is a different card — the grid opens a fresh column.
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
): CardRender {
  // Both go into the request for the document, and card source can come
  // from a link.
  if (!uuidOrNone(documentUuid) || !uuidOrNone(sectionUuid)) {
    throw new Error(
      'documentView takes a document\'s uuid and a message\'s, as in documentView("<uuid>", "<uuid>")',
    );
  }
  // The card titles itself in DocCard via ctx.setTitle: "Document"
  // while loading (the uuid means nothing to a human), then the
  // document's actual name once the fetch lands.
  return vueCard(
    DocCard,
    { documentUuid: documentUuid ?? null, sectionUuid: sectionUuid ?? null },
    STYLES,
  );
}

/** The document read beside a list (the Search card's preview): its
 *  title bar offers to open it as a card, and titles it by `people`
 *  when the list does. Not a card source: nothing but a list makes one. */
export function documentPreview(
  documentUuid: string,
  sectionUuid: string | null,
  people: { handle: string; shownAs: string }[],
): CardRender {
  return vueCard(DocCard, { documentUuid, sectionUuid, preview: true, people }, STYLES);
}
