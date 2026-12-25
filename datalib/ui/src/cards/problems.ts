// The problems in this library, counted and listed in one way: each is a
// node, and a search finds it (docs/dev/search.md). The count on a source
// or a step is how many its search finds, and double-clicking the count
// opens that same search, so the two cannot differ.
import { effectScope, shallowRef, watch } from "vue";
import { fetchGroups, type Chip, type ManageRow } from "@/api";
import { filterToken } from "@/grid/query";
import { changed, oneAtATime, subscribeLive } from "@/live";
import { hasIndex } from "@/indexApplet";
import { countOf } from "./dashboard";

/// A source, or a step of one, as a Manage row names it.
type Counted = Pick<ManageRow, "kind" | "id">;

/** The search that finds the problems of a source or a step: those filed
 *  under the source, or those the step found. The muted ones are left out,
 *  as they are from its count. Null for a row that has none to find. */
export function problemsQuery(row: Counted): string | null {
  const key = row.kind === "group" ? "source" : row.kind === "step" ? "step" : null;
  return key && `kind:Problem ${filterToken(key, row.id, false)} muted:no`;
}

/// What the table of problems shows, less any column that says the same
/// on every row.
const PROBLEM_COLUMNS = [
  "severity",
  "snippet",
  "code",
  "above_ref",
  "source_ref",
  "step_id",
  "created_at",
];

/** The card listing the problems `row`'s count counts, or null when it
 *  counts none. `name` is what the row is called. */
export function problemsSource(row: Counted, name: string): string | null {
  const q = problemsQuery(row);
  if (!q || !hasProblems(row)) return null;
  const opts = { q, name: `Problems: ${name}`, columns: PROBLEM_COLUMNS, view: "table" };
  return `searchView(${JSON.stringify(opts)})`;
}

type Severity = "error" | "warning";
type Count = Record<Severity, { open: number; muted: number }>;
/// By a source's or a step's id, as `keyOf` writes it.
type Counts = ReadonlyMap<string, Count>;

const keyOf = (row: Counted) => `${row.kind}:${row.id}`;

/// The last answer, kept while a newer one is on its way or refused.
const counts = shallowRef<Counts>(new Map());

/** The groups of the open problems and of the muted ones, added up for
 *  each source and each step. */
export function countsOf(
  open: { count: number; sample: Found }[],
  muted: { count: number; sample: Found }[],
): Counts {
  const out = new Map<string, Count>();
  const add = (groups: typeof open, how: "open" | "muted") => {
    for (const { count, sample } of groups) {
      const severity = sample.severity;
      if (severity !== "error" && severity !== "warning") continue;
      for (const [kind, id] of [
        ["group", sample.source_id],
        ["step", sample.step_id],
      ] as const) {
        if (!id) continue;
        const key = keyOf({ kind, id });
        const held = out.get(key) ?? {
          error: { open: 0, muted: 0 },
          warning: { open: 0, muted: 0 },
        };
        held[severity][how] += count;
        out.set(key, held);
      }
    }
  };
  add(open, "open");
  add(muted, "muted");
  return out;
}

type Found = { source_id: string; step_id: string | null; severity: string | null };

/** The counts of a source or a step as the chips beside its name: red for
 *  errors, yellow for warnings, each only where there are any. */
export function problemChips(row: Counted): Chip[] {
  const count = counts.value.get(keyOf(row));
  if (!count) return [];
  return (["error", "warning"] as const).flatMap((severity) => {
    const { open, muted } = count[severity];
    if (open === 0) return [];
    const chip = { kind: severity, text: String(open), title: "" };
    const more = muted ? `, and ${muted} more you muted` : "";
    return [{ ...chip, title: `${countOf(chip)}${more}. Double-click for the list.` }];
  });
}

export function hasProblems(row: Counted): boolean {
  return problemChips(row).length > 0;
}

/** `row` with its counts ahead of what the server said of it. */
export function withProblems<R extends ManageRow>(row: R): R {
  return { ...row, problems: [...problemChips(row), ...row.problems] };
}

const listeners = new Set<() => void>();

/** Be told when a count changed: for what is not drawn from a Vue
 *  template, which reads `counts` as it draws. */
export function onProblemsCounted(listener: () => void): void {
  listeners.add(listener);
}

export function setCounts(next: Counts): void {
  if (JSON.stringify([...next]) === JSON.stringify([...counts.value])) return;
  counts.value = next;
  for (const listener of listeners) listener();
}

async function count(): Promise<void> {
  if (!hasIndex.value) return setCounts(new Map());
  const ask = (muted: "yes" | "no") =>
    fetchGroups(`kind:Problem muted:${muted}`, "source_ref,step_id,severity", undefined, {
      quiet: true,
    });
  try {
    const [open, muted] = await Promise.all([ask("no"), ask("yes")]);
    const why = [open, muted].flatMap((r) => [...r.errors, ...(r.refused ?? [])]);
    if (why.length > 0) return console.warn("could not count the problems:", why.join("; "));
    setCounts(countsOf(open.groups, muted.groups));
  } catch (e) {
    console.warn("could not count the problems:", e);
  }
}

let following = false;

/** Count the problems, and again whenever the index or a mute changes
 *  them. Asked for by whatever first shows a count, for the life of the
 *  page: the toolbar keeps the one live connection open regardless. */
export function followProblems(): void {
  if (following) return;
  following = true;
  const recount = oneAtATime(count);
  recount();
  // Detached: the card that asked first may close, and the counts go on.
  effectScope(true).run(() => watch(hasIndex, recount));
  subscribeLive({
    root: (e) => {
      if (e.kind === "index_changed" || changed(e, "curated")) recount();
    },
    resync: recount,
  });
}

/** How a severity reads on its chip: short and loud, as a log level does. */
export function severityWord(severity: string): string {
  switch (severity) {
    case "error":
      return "ERROR";
    case "warning":
      return "WARN";
    default:
      return severity;
  }
}

/** How many lines the banner shows before it folds the rest away. */
export const PROBLEMS_SHOWN = 3;

/** The lines the banner shows: all of them when opened, else the first
 *  `PROBLEMS_SHOWN`, errors first. */
export function shownProblems<E, P>(
  errors: E[],
  problems: P[],
  open: boolean,
): { errors: E[]; problems: P[]; hidden: number } {
  if (open) return { errors, problems, hidden: 0 };
  const shownErrors = errors.slice(0, PROBLEMS_SHOWN);
  const shown = problems.slice(0, PROBLEMS_SHOWN - shownErrors.length);
  return {
    errors: shownErrors,
    problems: shown,
    hidden: errors.length + problems.length - shownErrors.length - shown.length,
  };
}
