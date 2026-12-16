// Saying one thing about many: the menu entries that file, rate and pick
// every thing aimed at, and what each writes and takes back. Values only;
// `annotating.ts` asks the Annotations app and writes.
import type { MenuEntry } from "@/grid/menu";
import { held, labelText, MARK, type Annotation, type Label } from "./annotations";

/** A thing to say something about: its `datalib:` name, and what it is
 *  called. */
export type Subject = { target: string; name: string | null };

export type Change =
  | { kind: "file"; label: Label; applies: boolean | null }
  | { kind: "rate"; stars: number | null }
  | { kind: "pick"; pick: 1 | -1 | null };

export type Write = { change: Change; subjects: Subject[] };

type SaidOf = (target: string) => Annotation[] | undefined;

const filedAs = (said: Annotation[] | undefined, label: Label): boolean | null => {
  const h = held(said ?? []);
  const isLabel = (a: Annotation) => a.label_uuid === label.label_uuid;
  if (h.labels.some(isLabel)) return true;
  return h.notUnder.some(isLabel) ? false : null;
};

/** The one value every item has; undefined when they differ. */
function shared<T>(all: T[]): T | undefined {
  return all.every((v) => v === all[0]) ? all[0] : undefined;
}

/** The stars, the thumbs and the labels, each shown as what the things
 *  aimed at already have. What all of them have comes off when picked
 *  again; what only some have goes on the rest. */
export function annotateEntries(
  subjects: Subject[],
  saidOf: SaidOf,
  labels: Label[],
  on: { change: (c: Change) => void; newLabel: () => void },
): MenuEntry[] {
  if (subjects.length === 0) return [];
  const said = subjects.map((s) => saidOf(s.target));
  const holds = said.map((s) => held(s ?? []));
  const stars = shared(holds.map((h) => h.stars)) ?? null;
  const pick = shared(holds.map((h) => h.pick)) ?? null;
  const thumb = (v: 1 | -1, glyph: string, label: string) => ({
    glyph,
    label: pick === v ? `Take the ${label.toLowerCase()} off` : label,
    on: pick === v,
    action: () => on.change({ kind: "pick", pick: pick === v ? null : v }),
  });
  return [
    {
      name: "Stars and thumbs",
      choices: [
        ...[1, 2, 3, 4, 5].map((n) => ({
          glyph: (stars ?? 0) >= n ? "★" : "☆",
          label: stars === n ? "Clear the stars" : `${n} star${n === 1 ? "" : "s"}`,
          on: (stars ?? 0) >= n,
          action: () => on.change({ kind: "rate", stars: stars === n ? null : n }),
        })),
        thumb(1, "👍", "Thumbs up"),
        thumb(-1, "👎", "Thumbs down"),
      ],
    },
    {
      name: `Label ${MARK}`,
      submenu: [
        ...labels
          .filter((l) => l.role === null)
          .map((label): MenuEntry => {
            const n = said.filter((s) => filedAs(s, label) === true).length;
            const all = n === subjects.length;
            return {
              name: label.path.join(" › "),
              checked: all ? true : n > 0 ? "mixed" : false,
              action: () => on.change({ kind: "file", label, applies: all ? null : true }),
            };
          }),
        { name: "", separator: true },
        { name: "New label…", action: on.newLabel },
      ],
    },
  ];
}

/** What puts each thing back as it was before `write`. An agent's
 *  suggestion the write settled comes back as nothing said. */
export function undoing(write: Write, before: Record<string, Annotation[]>): Write[] {
  const { change } = write;
  const groups = new Map<string, Write>();
  for (const s of write.subjects) {
    const was = before[s.target] ?? [];
    const back: Change =
      change.kind === "file"
        ? { ...change, applies: filedAs(was, change.label) }
        : change.kind === "rate"
          ? { kind: "rate", stars: held(was).stars }
          : { kind: "pick", pick: held(was).pick };
    const key = JSON.stringify(back);
    const group = groups.get(key) ?? { change: back, subjects: [] };
    group.subjects.push(s);
    groups.set(key, group);
  }
  return [...groups.values()];
}

/** What a write did, in a line. */
export function saidWhat({ change, subjects }: Write): string {
  const [only] = subjects;
  const what =
    subjects.length === 1
      ? only!.name
        ? `“${only!.name}”`
        : "1 thing"
      : `${subjects.length} things`;
  switch (change.kind) {
    case "file":
      return change.applies
        ? `Filed ${what} under ${labelText(change.label.path)}`
        : `Took ${what} out of ${labelText(change.label.path)}`;
    case "rate":
      return change.stars === null
        ? `Cleared the stars of ${what}`
        : `Gave ${what} ${"★".repeat(change.stars)}`;
    case "pick":
      return change.pick === null
        ? `Took the thumb off ${what}`
        : `${change.pick === 1 ? "👍" : "👎"} on ${what}`;
  }
}

/** What a person said about a thing, as a list's row shows it. */
export function saidInShort(said: Annotation[] | undefined): string {
  if (!said) return "";
  const h = held(said);
  const labels = h.labels.filter((a) => !a.label_role).map((a) => (a.label_path ?? []).join(" › "));
  const parts = [
    ...labels,
    ...(h.stars ? ["★".repeat(h.stars)] : []),
    ...(h.pick ? [h.pick === 1 ? "👍" : "👎"] : []),
  ];
  return parts.length ? `${MARK} ${parts.join(" · ")}` : "";
}
