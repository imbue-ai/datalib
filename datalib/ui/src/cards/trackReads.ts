// The recording read last, kept so that going from one of its waypoints to
// the next in the Library, each a card of its own, reads its points once.
import type { TracksResponse } from "@/api";

let last: { document: string; read: Promise<TracksResponse> } | null = null;

export function readTracks(
  document: string,
  fetchTracks: (document: string) => Promise<TracksResponse>,
): Promise<TracksResponse> {
  if (last?.document === document) return last.read;
  const mine = { document, read: fetchTracks(document) };
  last = mine;
  mine.read.catch(() => {
    if (last === mine) last = null;
  });
  return mine.read;
}

export function forgetTracks(): void {
  last = null;
}
