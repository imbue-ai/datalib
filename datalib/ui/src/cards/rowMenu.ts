// The right-click menu of the Search card's results, the same in its list
// and its table. What it offers comes from what the click was about
// (`RowMenuScope`): the row under it, every row it aims at, and the cell
// and chip it landed on. What an entry does is the card's (`RowMenuHost`).
import { isWebUrl } from "@/externalLinks";
import type { SearchRow } from "@/api";
import type { FilterEntry } from "@/grid/query";
import { groupEntries, type GroupActions, type MenuEntry } from "@/grid/menu";
import { asMenuEntries, type Chip, type ChipEntry, type ChipEntryId } from "./chipActions";

export type RowMenuScope<R extends SearchRow = SearchRow> = {
  anchor: R;
  /// The rows selected, when the one clicked is among several; else it.
  targets: R[];
  /// The cell under the click as its row's copy has it; null when empty,
  /// and in the list, which has no cells.
  copy: { header: string; text: string } | null;
  /// Keep or leave out what the cell says, and the Notion page the row is in.
  filter: FilterEntry[];
  notion: FilterEntry[];
  /// The chip under the click, with the entries it offers in a document.
  chip: { chip: Chip; entries: ChipEntry[] } | null;
  /// The files on this machine the rows aimed at are.
  files: string[];
  grouped: boolean;
};

export type RowMenuHost<R extends SearchRow = SearchRow> = {
  open: (row: R) => void;
  openBeside: (row: R) => void;
  openInTabs: (rows: R[]) => void;
  /// Labels, stars and thumbs on the rows aimed at; none where the library
  /// runs no Annotations app.
  annotate: MenuEntry[];
  mute: (rows: R[], muted: boolean) => void;
  chip: (id: ChipEntryId) => void;
  /// The rows that are each a card of an address book, offered to add.
  contacts: R[];
  addContacts: (rows: R[]) => void;
  narrow: (token: string) => void;
  copy: (text: string) => void;
  openSource: (urls: string[]) => void;
  /// What showing a file is called here, and doing it.
  revealLabel: string;
  reveal: (paths: string[]) => void;
  groups: GroupActions;
};

/// More new tabs than this at once is a slip, not a wish.
const MOST_TABS = 20;

const line: MenuEntry = { name: "", separator: true };
const suffix = (n: number) => (n === 1 ? "" : ` (${n})`);
const plural = (n: number) => (n === 1 ? "" : "s");

export function rowMenu<R extends SearchRow>(
  m: RowMenuScope<R>,
  host: RowMenuHost<R>,
): MenuEntry[] {
  const { anchor, targets } = m;
  const n = targets.length;
  const muted = (yes: "yes" | "no") => targets.filter((r) => r.muted === yes);
  const links = targets.map((r) => r.source_url || "").filter(isWebUrl);
  const upstream = targets.map((r) => r.upstream_id ?? "").filter((id) => id !== "");
  const sometimes = (when: boolean, entry: () => MenuEntry) => (when ? [entry()] : []);
  return [
    { name: anchor.document_uuid ? "Open document" : "Open", action: () => host.open(anchor) },
    { name: "Open beside", action: () => host.openBeside(anchor) },
    {
      name: n === 1 ? "Open in a new tab" : `Open ${n} in new tabs`,
      disabled: n > MOST_TABS ? `${MOST_TABS} at a time is the most` : null,
      action: () => host.openInTabs(targets),
    },
    line,
    ...host.annotate,
    line,
    ...sometimes(muted("no").length > 0, () => ({
      name: `Mute${suffix(muted("no").length)}`,
      action: () => host.mute(muted("no"), true),
    })),
    ...sometimes(muted("yes").length > 0, () => ({
      name: `Unmute${suffix(muted("yes").length)}`,
      action: () => host.mute(muted("yes"), false),
    })),
    line,
    ...(m.chip ? asMenuEntries(m.chip.entries, host.chip) : []),
    // One row's chip offers it already.
    ...sometimes(host.contacts.length > 1 || (host.contacts.length === 1 && !m.chip), () => ({
      name: `Add to contacts${suffix(host.contacts.length)}`,
      action: () => host.addContacts(host.contacts),
    })),
    line,
    ...[m.filter, m.notion].flatMap((entries) => [
      ...entries.map((f) => ({ name: f.label, action: () => host.narrow(f.token) })),
      line,
    ]),
    ...sometimes(m.copy !== null, () => ({
      name: `Copy ${m.copy!.header}`,
      action: () => host.copy(m.copy!.text),
    })),
    {
      name: `Copy UUID${plural(n)}`,
      action: () => host.copy(targets.map((r) => r.uuid).join(",")),
    },
    // Offered only when a row carries one: an entry that copies nothing is
    // worse than no entry.
    ...sometimes(upstream.length > 0, () => ({
      name: `Copy upstream ID${plural(n)}`,
      action: () => host.copy(upstream.join(",")),
    })),
    ...sometimes(links.length > 0, () => ({
      name: `Open source${suffix(links.length)}`,
      action: () => host.openSource(links),
    })),
    ...sometimes(m.files.length > 0, () => ({
      name: `${host.revealLabel}${suffix(m.files.length)}`,
      action: () => host.reveal(m.files),
    })),
    ...groupEntries(m.grouped, host.groups),
  ];
}
