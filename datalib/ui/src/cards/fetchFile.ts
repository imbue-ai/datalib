// A file a document names by its key but its source does not hold is
// drawn as `span.file-missing` naming the key (`sanitize.ts`), and the
// document's right-click menu offers to fetch it: that writes a `record`
// allow row, which the source's ingest step reads as a file to fetch
// despite its size limit, and opens a sync from that step. The key's
// address names both the step and the file, so nothing else is asked.
import { allowRemote, openRequest } from "@/api";
import { keyAt, type FileKey } from "./blob_address";

export type MissingFile = { key: FileKey; name: string };

/** The missing file at or around `el`, or null. Its name is the span's
 *  text up to the " — " drawn before "not downloaded". */
export function missingFileAt(el: Element | null): MissingFile | null {
  const span = el?.closest("span.file-missing[data-key]");
  const key = keyAt(span?.getAttribute("data-key") ?? "");
  if (!span || !key) return null;
  const name = (span.textContent ?? "").split(" — ")[0].trim();
  return { key, name: name || key.ref };
}

/** A `record` row's key, as `app_schema::remote_media::record_key`
 *  writes it. */
export function recordKey(source: string, ref: string): string {
  return `${source}/${ref}`;
}

export async function fetchMissingFile(key: FileKey): Promise<void> {
  await allowRemote("record", recordKey(key.group, key.ref));
  await fetchKeys([key.address]);
}

/** Opens one sync of the steps whose blob stores `addresses` name, so
 *  each step's download fetches what an allow row now lets it. */
export async function fetchKeys(addresses: string[]): Promise<void> {
  const steps = new Set<string>();
  for (const address of addresses) {
    const key = keyAt(address);
    if (key) steps.add(`${key.group}/${key.function}`);
  }
  if (steps.size > 0) await openRequest([...steps]);
}
