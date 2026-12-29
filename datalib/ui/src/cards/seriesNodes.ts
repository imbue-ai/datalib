// Which sources and nodes have time series, read once from the time-series
// index and the Library's tree, so a node's views can say whether Time
// series is one of them: a source by its id, a node when a time series is
// about it or about a node under it.
import { ref } from "vue";
import { UNIFIED_GRID_AND_SEARCH_INDEX } from "@/api";
import { fetchTimeSeries } from "./timeSeriesApi";

const sources = ref<ReadonlySet<string>>(new Set());
/// Each node a time series is about, with every node it is at or under.
const above = ref<ReadonlyMap<string, ReadonlySet<string>>>(new Map());

async function fetchAbove(uuids: string[]): Promise<Record<string, string[]>> {
  const r = await fetch(`${UNIFIED_GRID_AND_SEARCH_INDEX}/library/above`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ uuids }),
  });
  if (!r.ok) throw new Error(`nodes above → ${r.status}: ${await r.text()}`);
  return ((await r.json()) as { above: Record<string, string[]> }).above;
}

export async function loadSeriesNodes(): Promise<void> {
  const listed = (await fetchTimeSeries()) ?? [];
  sources.value = new Set(listed.map((s) => s.source_id));
  const abouts = [...new Set(listed.flatMap((s) => (s.about_uuid ? [s.about_uuid] : [])))];
  const found = abouts.length ? await fetchAbove(abouts) : {};
  above.value = new Map(abouts.map((a) => [a, new Set([a, ...(found[a] ?? [])])]));
}

export function sourceHasSeries(source: string): boolean {
  return sources.value.has(source);
}

/// Whether a time series is about the node `at` or one under it.
export function isAtOrUnder(about: string, at: string): boolean {
  return above.value.get(about)?.has(at) ?? false;
}

export function nodeHasSeries(uuid: string): boolean {
  for (const nodes of above.value.values()) if (nodes.has(uuid)) return true;
  return false;
}
