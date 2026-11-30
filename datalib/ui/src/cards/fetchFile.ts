// A file a source knows of but does not hold is drawn as `span.file-missing`
// (chat-common's render). Where its source fetches one file on request,
// the span names the file by `data-ref`, and the document's right-click
// menu offers to fetch it: that writes a `record` allow row, which the
// source's ingest step reads as a file to fetch despite its size limit,
// and opens a sync from that step.
import { allowRemote, openRequest } from "@/api";

export type MissingFile = { ref: string; name: string };

/** The fetchable missing file at or around `el`, or null. Its name is
 *  the span's text up to the " — " the render writes before the size. */
export function missingFileAt(el: Element | null): MissingFile | null {
  const span = el?.closest("span.file-missing[data-ref]");
  const ref = span?.getAttribute("data-ref");
  if (!span || !ref) return null;
  const name = (span.textContent ?? "").split(" — ")[0].trim();
  return { ref, name: name || ref };
}

/** A `record` row's key, as `app_schema::remote_media::record_key`
 *  writes it. */
export function recordKey(source: string, ref: string): string {
  return `${source}/${ref}`;
}

export async function fetchMissingFile(source: string, ref: string): Promise<void> {
  await allowRemote("record", recordKey(source, ref));
  await openRequest([`${source}/ingest`]);
}
