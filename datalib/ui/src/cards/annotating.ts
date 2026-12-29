// Saying something about many things at once, for any card with a
// selection: what is known of them and the labels there are, kept for the
// whole page and read again when the Annotations app's store moves, and
// the write itself, which can be undone.
import { shallowRef } from "vue";
import { changed, subscribeLive } from "@/live";
import type { MenuEntry } from "@/grid/menu";
import { pushToast } from "@/toasts";
import { offerUndo } from "@/undo";
import {
  about,
  AnnotationsError,
  file,
  labels as readLabels,
  makeLabel,
  pick,
  rate,
  type Annotation,
  type Label,
} from "./annotations";
import {
  annotateEntries,
  saidWhat,
  undoing,
  type Change,
  type Subject,
  type Write,
} from "./annotateMany";
import { Resolver } from "./resolver";

/** What is said about each thing anyone asked about, by its name. */
export const said = new Resolver<Annotation[]>(
  async (targets) => {
    const answer = await about(targets);
    return new Map(targets.map((t) => [t, answer[t] ?? []]));
  },
  (e) => {
    if (!isAbsent(e)) console.warn("could not read what is said about these", e);
  },
);

const isAbsent = (e: unknown) => e instanceof AnnotationsError && e.absent;

/// Every label; null until read, and where the library runs no
/// Annotations app.
const labels = shallowRef<Label[] | null>(null);
async function loadLabels(): Promise<void> {
  try {
    labels.value = await readLabels();
  } catch (e) {
    if (isAbsent(e)) labels.value = null;
    else console.warn("could not read the labels", e);
  }
}

let reading: Promise<void> | null = null;
/** Reads the labels once, and keeps them and what is said current.
 *  Resolves once it is known whether there is an app to ask. */
export function ensureAnnotations(): Promise<void> {
  if (reading) return reading;
  const again = () => {
    void loadLabels();
    if (labels.value) said.revalidate();
  };
  subscribeLive({ root: (e) => changed(e, "curated") && again(), resync: again });
  return (reading = loadLabels());
}

/** Whether there is an Annotations app, as far as is known now; reactive. */
export const canAnnotate = (): boolean => labels.value !== null;

/** Resolves once everything the menu on `subjects` shows is known. */
export async function knownAbout(subjects: Subject[]): Promise<void> {
  await ensureAnnotations();
  if (canAnnotate()) await said.ask(subjects.map((s) => s.target));
}

/** The annotating entries of a menu on `subjects`, from what is known now
 *  (`knownAbout`). `askName` asks what to call a new label; `onSaid` runs
 *  once something was said. */
export function annotating(
  subjects: Subject[],
  askName: (title: string) => Promise<string | null>,
  onSaid: () => void = () => {},
): MenuEntry[] {
  const all = labels.value;
  if (!all) return [];
  return annotateEntries(subjects, (t) => said.get(t), all, {
    change: (change) => void annotate({ change, subjects }).then(onSaid),
    newLabel: () => void fileUnderNew(subjects, askName).then(onSaid),
  });
}

async function fileUnderNew(
  subjects: Subject[],
  askName: (title: string) => Promise<string | null>,
) {
  const name = await askName("New label");
  if (!name) return;
  try {
    const uuid = await makeLabel(name);
    await loadLabels();
    await fileUnder(uuid, subjects);
  } catch (e) {
    pushToast(`Could not make the label: ${(e as Error).message}`);
  }
}

/** Gives each of `subjects` `stars`, or none for null, as the number keys
 *  do. Nothing where the library runs no Annotations app. */
export async function rateAll(subjects: Subject[], stars: number | null): Promise<void> {
  if (subjects.length === 0 || !canAnnotate()) return;
  await annotate({ change: { kind: "rate", stars }, subjects });
}

/** Files `subjects` under the label `uuid`, as a drop on it does. */
export async function fileUnder(uuid: string, subjects: Subject[]): Promise<void> {
  await ensureAnnotations();
  const label = labels.value?.find((l) => l.label_uuid === uuid);
  if (!label) return void pushToast("That label is no longer there.");
  await annotate({ change: { kind: "file", label, applies: true }, subjects });
}

/** Says it, and offers to take it back. */
export async function annotate(write: Write): Promise<void> {
  try {
    const before = await about(write.subjects.map((s) => s.target));
    await send(write);
    offerUndo(saidWhat(write), async () => {
      for (const back of undoing(write, before)) await send(back);
    });
  } catch (e) {
    pushToast(`Could not annotate: ${(e as Error).message}`);
  }
}

async function send({ change, subjects }: Write): Promise<void> {
  const targets = subjects.map((s) => s.target);
  const names = subjects.map((s) => s.name);
  await SEND[change.kind](change as never, targets, names);
  said.revalidate();
}
type Names = (string | null)[];
type Of<K extends Change["kind"]> = Extract<Change, { kind: K }>;
const SEND: { [K in Change["kind"]]: (c: Of<K>, t: string[], n: Names) => Promise<unknown> } = {
  file: (c, t, n) => file(t, { label_uuid: c.label.label_uuid }, c.applies, n),
  rate: (c, t, n) => rate(t, c.stars, n),
  pick: (c, t, n) => pick(t, c.pick, n),
};
