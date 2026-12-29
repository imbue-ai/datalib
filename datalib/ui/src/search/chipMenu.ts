// What a chip in the search field does beyond what it does everywhere:
// its right-click menu is the field's entries followed by the chip's own
// (`chipMenuOf`), and the edits the field's entries make to the query.
import type { ChipEntryId } from "@/cards/chipActions";
import type { Word } from "./queryText";

export type FieldMenuId = "edit-text" | "toggle-negate" | "toggle-under" | ChipEntryId;
export type FieldMenuEntry = {
  id: FieldMenuId;
  label: string;
  separator?: boolean;
  disabled?: string | null;
  danger?: boolean;
};

/** The menu on a chip in the field: edit it as text, exclude or include
 *  what it names, for a place (`under:`, `at:`) everything under it or
 *  only what is directly in it, then `own`, everything the chip offers
 *  anywhere. */
export function fieldChipMenu(
  name: string,
  word: Pick<Word, "key" | "negate">,
  own: FieldMenuEntry[],
): FieldMenuEntry[] {
  const field: FieldMenuEntry[] = [
    { id: "edit-text", label: "Edit as text" },
    { id: "toggle-negate", label: word.negate ? `Include ${name} instead` : `Exclude ${name}` },
  ];
  if (word.key === "under")
    field.push({ id: "toggle-under", label: `Only what is directly in ${name}` });
  if (word.key === "at") field.push({ id: "toggle-under", label: `Everything under ${name}` });
  const chip = own.map((e, i) => (i === 0 ? { ...e, separator: true } : e));
  return [...field, ...chip];
}

/** The change that turns a place's term from everything under it
 *  (`under:`) to only what is directly in it (`at:`), or back: its key. */
export function toggleUnder(word: Word): { from: number; to: number; insert: string } {
  const from = word.from + (word.negate ? 1 : 0);
  return { from, to: word.valueFrom - 1, insert: word.key === "under" ? "at" : "under" };
}

/** The change that excludes what a term matches, or includes it again:
 *  its leading `-`. */
export function toggleNegate(word: Word): { from: number; to: number; insert: string } {
  return word.negate
    ? { from: word.from, to: word.from + 1, insert: "" }
    : { from: word.from, to: word.from, insert: "-" };
}
