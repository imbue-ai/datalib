// Who a handle in a document is. A renderer writes a person as a chip
// link, `[Name](mailto:…)`, which `chipLinks.js` marks as it renders
// (`a.chip[data-handle]`); this asks the index (`unified_grid_and_search_index`'s
// `/people`: each source's record of the person) and the contacts app
// (`datalib_contacts`: the contact a person made, ranked first) and
// draws the link as a chip. The contacts app is an app of its own
// (docs/dev/contacts.md): without it chips still say what the
// sources know, but offer nothing to link. The rules are pure and
// unit-tested; only `decorateHandles` touches a DOM.

import { iconUrl } from "@/config/icons";
import { PLACE_GLYPH, STATUS_GLYPHS, STEP_GLYPHS, glyphSvg } from "@/config/glyphs";
import { filterToken } from "@/grid/query";
import { handleNamedBy, uriFromHandle } from "./chipLinks";
import { Resolver, type Listener } from "./resolver";
import { throttled } from "./throttled";
import { pushToast } from "@/toasts";
import { UNIFIED_GRID_AND_SEARCH_INDEX, appletAbsent, type ColumnSpec } from "@/api";
import { changed, subscribeLive, type RootEvent } from "@/live";
import type { ContactEdit, DraftView, Saved } from "./contactEdit";
import type { UnfiledRow, Wrote } from "./contactsTable";

export const CONTACTS_APPLET = "/applet/datalib_contacts";

/** `datalib_contact_schema::NormalizedContact`, hand-kept: a person as one
 *  source describes them. */
export type NormalizedContact = {
  source_id: string;
  key: string;
  kind: "person" | "group";
  names: string[];
  handles: {
    medium: "email" | "phone" | "other";
    label: string | null;
    value: string;
    handle: string | null;
    stopped_working_by: string | null;
  }[];
  org: string | null;
  title: string | null;
  note?: string | null;
  /** Anything else the source says, in its order: an address, a birthday. */
  details?: { label: string; value: string }[];
  /** The person's own page at the source, where it has one. */
  source_url?: string | null;
  /** How much of this source they wrote: its rows by their handles,
   *  what `from:` finds there. Only the index's answer has it. */
  seen?: { items: number; last_at: string | null } | null;
  /** A photo the app serves, app-relative, where the source has one and
   *  the server can serve it; absent or null otherwise. The chip's lead. */
  photo_url?: string | null;
  /** The person whose library this is: a source's signed-in account, or
   *  your contact you marked as you. `from:me` finds its handles. */
  account?: boolean;
};

export type ContactSummary = { contact_id: string; name: string };

/** Each number written with no country code, as its record writes it, with
 *  the full numbers a source knows that it may be. */
export type FullNumbers = Record<string, string[]>;

/** For one handle: the contacts a person made that have it, by name, and
 *  every source's record of whoever holds it, ranked. Most handles are on
 *  one contact at most; an address two people share is on both. */
export type Who = {
  mine: NormalizedContact[];
  sourceContacts: NormalizedContact[];
  /** For a number: the records that write it with no country code, so are
   *  theirs only by its digits. Absent when there are none. */
  sameDigits?: NormalizedContact[];
  /** The numbers the records above write with no country code. */
  fullNumbers?: FullNumbers;
};

// ── Pure rules ─────────────────────────────────────────────────────────

/** The one contact of yours a handle is on; null when it is on none, or
 *  shared by several. */
export function onlyMine(who: Who | undefined): NormalizedContact | null {
  return who?.mine.length === 1 ? who.mine[0]! : null;
}

/** What a chip for an address several contacts share is called: "Robert
 *  Picard & Marie Picard", or "Robert Picard & 2 others". */
export function sharedName(contacts: NormalizedContact[]): string {
  const [first, second] = contacts.map(nameOf);
  if (contacts.length === 2) return `${first} & ${second}`;
  return `${first} & ${contacts.length - 1} others`;
}

export type HandleKind =
  | "email"
  | "tel"
  | "slack"
  | "discord"
  | "signal_aci"
  | "facebook"
  | "linkedin"
  | "google"
  | "github"
  | "gitlab"
  | "notion"
  | "whatsapp"
  | "apple_photos"
  | "lightroom"
  | "me"
  | "ai_model";

export function handleKind(handle: string): HandleKind | null {
  const kind = handle.slice(0, handle.indexOf(":"));
  return kind === "email" ||
    kind === "tel" ||
    kind === "slack" ||
    kind === "discord" ||
    kind === "signal_aci" ||
    kind === "facebook" ||
    kind === "linkedin" ||
    kind === "google" ||
    kind === "github" ||
    kind === "gitlab" ||
    kind === "notion" ||
    kind === "whatsapp" ||
    kind === "apple_photos" ||
    kind === "lightroom" ||
    kind === "me" ||
    kind === "ai_model"
    ? kind
    : null;
}

export function handleValue(handle: string): string {
  return handle.slice(handle.indexOf(":") + 1);
}

const KIND_ICON: Record<HandleKind, string> = {
  email: "email",
  tel: "sms",
  slack: "slack",
  discord: "discord",
  signal_aci: "signal",
  facebook: "facebook",
  linkedin: "linkedin",
  google: "google",
  github: "github",
  gitlab: "gitlab",
  notion: "notion",
  whatsapp: "whatsapp",
  apple_photos: "apple_photos",
  lightroom: "lightroom",
  me: "contacts",
  ai_model: "system",
};

export function handleIcon(handle: string): string | null {
  const kind = handleKind(handle);
  return kind ? KIND_ICON[kind] : null;
}

/** A name to offer for a new contact, from what the source showed:
 *  `Will Riker <riker@enterprise.org>` → `Will Riker`. Nothing when the
 *  source showed only the identifier itself. */
export function suggestedName(shownAs: string, handle: string): string {
  const name = shownAs
    .replace(/\s*<[^>]*>\s*$/, "")
    .replace(/^"(.*)"$/, "$1")
    .trim();
  return name === handleValue(handle) || name.includes("@") ? "" : name;
}

export function todayPartialDate(now: Date = new Date()): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

/** What the source called the handle, without the identifier it may
 *  have carried: `Will Riker <riker@enterprise.org>` → `Will Riker`. The
 *  identifier itself when that is all the source showed. */
export function sourceLabel(shownAs: string, handle: string, who: Who = NOBODY): string {
  const name = suggestedName(shownAs, handle) || shownAs.trim();
  return name && !namesSomeoneElse(name, handle, who) ? name : handleValue(handle);
}

export function nameOf(c: NormalizedContact): string {
  return c.names[0] ?? c.key;
}

/** Whether `name` spells out a handle that is neither `handle` nor one
 *  the records of who holds it list: `"picard@enterprise.org"
 *  <q@continuum.test>` must not draw Q as Picard. */
function namesSomeoneElse(name: string, handle: string, who: Who): boolean {
  const named = handleNamedBy(name);
  if (!named || named === handle) return false;
  return ![...who.mine, ...who.sourceContacts].some((c) =>
    c.handles.some((h) => h.handle === named),
  );
}

/** What a source calls the person behind `handle`: its first name that is
 *  not someone else's handle, else the identifier. */
function sourceName(c: NormalizedContact, handle: string, who: Who): string {
  return c.names.find((n) => !namesSomeoneElse(n, handle, who)) ?? handleValue(handle);
}

/** The name a chip goes by when no contact of yours names the person:
 *  the name its document showed; where it showed none, only the address
 *  or nothing at all (the search field, a suggestion), the best-ranked
 *  source's; else the identifier. */
function unlinkedName(handle: string, shownAs: string, who: Who): string {
  const value = handleValue(handle);
  const shown = sourceLabel(shownAs, handle, who);
  const best = who.sourceContacts[0];
  const name = shown !== value ? shown : best ? sourceName(best, handle, who) : value;
  return namedFor(name, handle);
}

/** The name a chip goes by, without the identifier its text may carry:
 *  your contacts' (all of them, for an address several share), else
 *  `unlinkedName`. What its menu copies and searches for. */
export function personName(handle: string, shownAs: string, who: Who): string {
  if (who.mine.length > 1) return sharedName(who.mine);
  const mine = onlyMine(who);
  return mine ? nameOf(mine) : unlinkedName(handle, shownAs, who);
}

/** Kinds whose chip shows its name alone even when no contact of yours
 *  holds it: an id a service minted, which no reader checks by eye, the
 *  account's own `me`, and an AI model. */
function nameAlone(handle: string): boolean {
  const kind = handleKind(handle);
  return isMinted(handle) || kind === "me" || kind === "ai_model";
}

/** An unlinked chip's text: the name with the address or number it was
 *  shown for beside it, as a mail client writes a sender
 *  (`Will Riker <riker@enterprise.org>`), so a name a document chose can
 *  never pass for someone else's. The identifier alone when that is the
 *  name. */
function withIdentifier(name: string, handle: string): string {
  const value = handleValue(handle);
  if (nameAlone(handle) || name.toLowerCase() === value.toLowerCase()) return name;
  return handleKind(handle) === "email" ? `${name} <${value}>` : `${name} (${value})`;
}

/** A partial date by which `handle` had stopped working, as `c` records it. */
export function stoppedBy(c: NormalizedContact | null, handle: string): string | null {
  return c?.handles.find((h) => h.handle === handle)?.stopped_working_by ?? null;
}

export type ChipLook = {
  text: string;
  ariaLabel: string;
  classes: string[];
  /** A contact's initial, drawn in a small disc; null for an
   *  unresolved handle, which shows its kind's mark instead. */
  initial: string | null;
  icon: string | null;
  /** The person's photo, which leads in place of the initial or the
   *  mark: your contact's, else the best a source gave. */
  photo: string | null;
  /** The tooltip: who, the identifier, and what each source knows. */
  title: string;
  /** The contact is you (*This is me*): a small "me" after the name,
   *  which is decoration, not part of the name or a copy. */
  me?: boolean;
  /** Which end of the text gives way to "…" when the chip has less room
   *  than it needs: the right, unless its end is what tells it apart (a
   *  log's stamp, a distance from T0). */
  elide?: "left" | "right";
  /** A source's or step's status after the name: the Status column's
   *  mark for `key` (the spinner for running) in `tone`'s colour. */
  status?: { key: string; label: string; tone: string };
  /** Its problem counts after that, as the Sources card's pills. */
  counts?: { kind: string; text: string }[];
};

/** The photo to lead with: your contact's, else the first source's. None
 *  for an address several contacts share: no one face is right. */
function photoOf(who: Who): string | null {
  if (who.mine.length > 1) return null;
  return who.mine[0]?.photo_url ?? who.sourceContacts.find((a) => a.photo_url)?.photo_url ?? null;
}

export function chipLook(handle: string, shownAs: string, who: Who): ChipLook {
  if (who.mine.length > 1) {
    const text = sharedName(who.mine);
    const stale = who.mine.every((c) => stoppedBy(c, handle));
    const me = who.mine.some((c) => c.account);
    return {
      text,
      me,
      ariaLabel: `${text}${me ? ", you among them" : ""}, ${handleValue(handle)}, shared`,
      classes: ["handle-chip", "handle-resolved", ...(stale ? ["handle-stale"] : [])],
      initial: null,
      icon: handleIcon(handle),
      photo: null,
      title: chipTooltip(handle, shownAs, who),
    };
  }
  const mine = onlyMine(who);
  if (!mine) {
    const name = unlinkedName(handle, shownAs, who);
    return {
      text: withIdentifier(name, handle),
      ariaLabel: `${name}, ${handleValue(handle)}, not in your contacts`,
      classes: ["handle-chip", "handle-unresolved"],
      initial: null,
      icon: handleIcon(handle),
      photo: photoOf(who),
      title: chipTooltip(handle, shownAs, who),
    };
  }
  const name = nameOf(mine);
  return {
    text: name,
    me: mine.account,
    ariaLabel: `${name}${mine.account ? ", you" : ""}, ${handleValue(handle)}`,
    classes: [
      "handle-chip",
      "handle-resolved",
      ...(stoppedBy(mine, handle) ? ["handle-stale"] : []),
    ],
    initial: [...name.trim()][0]?.toUpperCase() ?? "?",
    icon: null,
    photo: photoOf(who),
    title: chipTooltip(handle, shownAs, who),
  };
}

/** What a right-click on a person's chip offers, as ids `chipActions`
 *  acts on, in its `CHIP_ACTIONS` order (docs/dev/chips.md § Clicks). */
export type ChipMenuId =
  "open" | "compose" | "copy-id" | "copy-name" | "copy-both" | "search" | "add";
export type ChipMenuEntry = { id: ChipMenuId; label: string; separator?: boolean };

/** The menu for one chip: open the person's card, the double-click's
 *  card; write to an email address; copy the identifier, the name, or
 *  both; find everything with this person; and, where they are not in
 *  your contacts, add them. `canAdd` is whether a contacts app is there
 *  to add them to. */
export function chipMenu(
  handle: string,
  shownAs: string,
  who: Who,
  canAdd: boolean,
): ChipMenuEntry[] {
  const name = personName(handle, shownAs, who);
  const value = handleValue(handle);
  const named = name !== value;
  const one = who.mine.length === 1;
  const out: ChipMenuEntry[] = [{ id: "open", label: one ? "Open contact" : "Open" }];
  if (composeUri(handle)) {
    out.push({ id: "compose", label: `Compose mail to ${value}`, separator: true });
  }
  out.push({ id: "copy-id", label: `Copy ${value}`, separator: out.length === 1 });
  if (named) out.push({ id: "copy-name", label: `Copy “${name}”` });
  if (named) out.push({ id: "copy-both", label: `Copy “${copyText(handle, name)}”` });
  out.push({ id: "search", label: `Everything with ${name}`, separator: true });
  if (canAdd && who.mine.length === 0) {
    out.push({ id: "add", label: "Add to contacts…", separator: true });
  }
  return out;
}

/** The `mailto:` a chip's Compose entry hands to the mail app; null for a
 *  handle that is not an email address. */
export function composeUri(handle: string): string | null {
  return handleKind(handle) === "email" ? uriFromHandle(handle) : null;
}

/** The search that finds everything this person took part in: their
 *  handle, in the search terms' `with:` (any role, and the cards about
 *  them), which the search bar draws as their chip. */
export function searchQueryFor(handle: string): string {
  return filterToken("with", handle, false);
}

const MAX_SOURCE_CONTACTS = 4;
const MAX_OTHER_HANDLES = 4;

export function chipTooltip(handle: string, shownAs: string, who: Who): string {
  const { sourceContacts } = who;
  const mine = onlyMine(who);
  const shared = who.mine.length > 1;
  const name = personName(handle, shownAs, who);
  const value = handleValue(handle);
  const lines: string[] = value === name ? [name] : [name, value];
  if (shared) lines.push(`Shared by ${who.mine.map(nameOf).join(", ")}`);
  if (who.mine.some((c) => c.account)) lines.push(shared ? "One of them is you" : "This is you");
  const stopped = stoppedBy(mine, handle);
  if (stopped) lines.push(`Stopped working by ${stopped}`);
  if (shownAs.trim() && shownAs.trim() !== name) lines.push(`Shown here as “${shownAs.trim()}”`);
  for (const a of sourceContacts.slice(0, MAX_SOURCE_CONTACTS)) {
    const items = a.seen ? ` · ${a.seen.items} ${a.seen.items === 1 ? "item" : "items"}` : "";
    lines.push(`${sourceName(a, handle, who)} in ${a.source_id}${items}`);
  }
  const others = [
    ...new Set(
      [mine, ...sourceContacts]
        .flatMap((c) => c?.handles ?? [])
        .filter((h) => h.handle !== handle)
        // An address or a number reads as itself; a Slack user's
        // `T…/U…` needs its kind beside it.
        .map((h) => (h.medium === "other" && h.handle ? h.handle : h.value)),
    ),
  ];
  if (others.length) lines.push(`Also ${others.slice(0, MAX_OTHER_HANDLES).join(", ")}`);
  lines.push("Double-click to open");
  return lines.join("\n");
}

/** A chip as copied text: the name it shows and the identifier behind
 *  it, so a paste loses neither. */
export function copyText(handle: string, label: string): string {
  const value = handleValue(handle);
  if (!label || label === value) return value;
  const kind = handleKind(handle);
  const beside = kind === "email" ? `<${value}>` : kind === "tel" ? `(${value})` : `(${handle})`;
  // An email's sender is shown as its `From:` reads, address and all.
  if (label.toLowerCase().endsWith(beside.toLowerCase())) return label;
  return `${label} ${beside}`;
}

/** Replace every chip in a copied fragment with the link it was written
 *  as — `Name <identifier>` as text, the handle's URI as href, the
 *  description as title — so a paste keeps a working link and a paste
 *  back into the app chips it again. Mutates `fragment`; returns whether
 *  it held any chip. */
export function rewriteChipsForCopy(fragment: DocumentFragment | Element): boolean {
  // A group or step chip copies as its name and its URI, the link it was.
  const named = Array.from(fragment.querySelectorAll<HTMLElement>("a.chip[data-entity]"));
  for (const chip of named) {
    const uri = chip.dataset.entity ?? "";
    const text = `${chip.dataset.label ?? chip.textContent ?? ""} (${uri})`;
    const a = chip.ownerDocument.createElement("a");
    a.href = uri;
    a.dataset.entity = uri;
    a.title = text;
    a.textContent = text;
    chip.replaceWith(a);
  }
  // A chip by a contact's page copies as its name, linked to the page.
  const paged = Array.from(fragment.querySelectorAll<HTMLElement>("a.chip[data-contact-page]"));
  for (const chip of paged) {
    const a = chip.ownerDocument.createElement("a");
    a.href = chip.getAttribute("href") ?? "";
    a.dataset.contactPage = chip.dataset.contactPage;
    a.textContent = chip.dataset.label ?? chip.textContent ?? "";
    chip.replaceWith(a);
  }
  const chips = Array.from(fragment.querySelectorAll<HTMLElement>(".handle-chip[data-handle]"));
  for (const chip of chips) {
    const handle = chip.dataset.handle ?? "";
    const text = copyText(handle, chip.dataset.label ?? "");
    const a = chip.ownerDocument.createElement("a");
    a.dataset.handle = handle;
    const uri = uriFromHandle(handle);
    if (uri) a.href = uri;
    a.title = text;
    a.textContent = text;
    chip.replaceWith(a);
  }
  return chips.length + named.length + paged.length > 0;
}

/** Every chip link under `root`: the links `chipLinks.js` marked because
 *  their href names a handle. Anywhere in the body counts, a mention as
 *  much as the header: a chip not on your contacts shows the name its
 *  link gave beside the address it points at, so a link a sender wrote
 *  cannot pass one person off as another (docs/dev/chips.md § Trust). */
export function chipAnchors(root: ParentNode): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>("a.chip[data-handle]"));
}

// ── The applet ────────────────────────────────────────────────────────

/** Whether a failed call means the app is simply not configured: the
 *  gateway's 502 names the applet it has no entry for. */
export function isAbsent(status: number, body: string): boolean {
  return appletAbsent("datalib_contacts", status, body);
}

async function call<T>(path: string, init?: RequestInit): Promise<T> {
  const r = await fetch(`${CONTACTS_APPLET}${path}`, {
    ...init,
    headers: init?.headers ?? (init?.body ? { "content-type": "application/json" } : undefined),
  });
  const text = await r.text();
  if (!r.ok) {
    let msg = text;
    try {
      msg = (JSON.parse(text) as { error?: string }).error ?? text;
    } catch {
      // not JSON: the text itself is the message
    }
    throw new Error(msg);
  }
  return JSON.parse(text) as T;
}

const post = <T>(path: string, body: unknown) =>
  call<T>(path, { method: "POST", body: JSON.stringify(body) });

/** Your contacts that have each handle, by name; `null` when no contacts
 *  app is configured. */
export async function resolveHandles(
  handles: string[],
): Promise<Record<string, NormalizedContact[]> | null> {
  const r = await fetch(`${CONTACTS_APPLET}/resolve`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ handles }),
  });
  const text = await r.text();
  if (isAbsent(r.status, text)) return null;
  if (!r.ok) throw new Error(`resolve → ${r.status}: ${text}`);
  return (JSON.parse(text) as { resolved: Record<string, NormalizedContact[]> }).resolved;
}

/** What the index says about some handles and some contacts' pages
 *  (`unified_grid_and_search_index::people::People`, hand-kept). */
export type PeopleAnswer = {
  people: Record<string, NormalizedContact[]>;
  same_digits: Record<string, NormalizedContact[]>;
  pages: Record<string, NormalizedContact>;
  full_numbers: FullNumbers;
};

/** Every source's record of whoever holds each handle, ranked, and of who
 *  each contact's page is about; one no source mentions is absent. */
export async function peopleFor(handles: string[], pages: string[] = []): Promise<PeopleAnswer> {
  const r = await fetch(`${UNIFIED_GRID_AND_SEARCH_INDEX}/people`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ handles, pages }),
  });
  if (!r.ok) throw new Error(`people → ${r.status}: ${await r.text()}`);
  return (await r.json()) as PeopleAnswer;
}

/** How much each contact's handles wrote, by contact id, from the
 *  grid's rows: what `from:contact:` finds. */
export async function contactCounts(): Promise<Record<string, Wrote>> {
  const r = await fetch(`${UNIFIED_GRID_AND_SEARCH_INDEX}/people/contacts`);
  if (!r.ok) throw new Error(`counts → ${r.status}: ${await r.text()}`);
  return ((await r.json()) as { counts: Record<string, Wrote> }).counts;
}

/** Everyone who wrote and is on no contact, most first, as a typed table;
 *  with `notReal`, the senders marked not real too. */
export async function unfiledPeople(
  notReal: boolean,
): Promise<{ columns: ColumnSpec[]; rows: UnfiledRow[] }> {
  const r = await fetch(
    `${UNIFIED_GRID_AND_SEARCH_INDEX}/people/unfiled${notReal ? "?not_real=true" : ""}`,
  );
  if (!r.ok) throw new Error(`unfiled → ${r.status}: ${await r.text()}`);
  return (await r.json()) as { columns: ColumnSpec[]; rows: UnfiledRow[] };
}

export async function searchContacts(q: string): Promise<ContactSummary[]> {
  const r = await call<{ contacts: ContactSummary[] }>(`/search?q=${encodeURIComponent(q)}`);
  return r.contacts;
}

// Every edit drops from `people`'s cache the handles it touched, and the
// other handles of a contact it changed, so every document, grid and card
// showing them draws them again from the next answer.

export async function createContact(name: string, handles: string[]): Promise<string> {
  const id = (await post<{ contact_id: string }>("/contacts", { name, handles })).contact_id;
  people.dropAnswers(handles);
  return id;
}

/** `handle` and every handle held so far of each contact in `contactIds`:
 *  each one's answer carries the contacts, and with them their handles. */
function withItsContacts(handle: string, contactIds: string[]): string[] {
  const ids = new Set(contactIds);
  return [handle, ...people.onContactsWhere((c) => ids.has(c.key))];
}

/** The contacts `handle` is on, as answered so far. */
function holderIds(handle: string): string[] {
  return (people.get(handle)?.mine ?? []).map((c) => c.key);
}

/** What to do with a handle other contacts have (`datalib_contacts::WhenHeld`,
 *  hand-kept): both have it, or it comes off them as not theirs. Without
 *  one, linking such a handle is refused. */
export type WhenHeld = "share" | "move";

/** What the card a handle came from said of it, which the contact keeps:
 *  its label, and the card (`datalib_contacts::HandleFrom`, hand-kept). */
export type HandleFrom = {
  label?: string | null;
  copied_from?: { source_id: string; key: string } | null;
};

export async function linkHandle(
  handle: string,
  contactId: string,
  held?: WhenHeld,
  from: HandleFrom = {},
): Promise<void> {
  const before = holderIds(handle);
  await post("/link", { handle, contact_id: contactId, ...(held ? { held } : {}), ...from });
  people.dropAnswers(withItsContacts(handle, [contactId, ...before]));
  contactsById.revalidate();
}

/** Your contact's label for one of its handles ("work"); null clears it. */
export async function setHandleLabel(
  handle: string,
  contactId: string,
  label: string | null,
): Promise<void> {
  await post("/handle_label", { handle, contact_id: contactId, label: label?.trim() || null });
  people.dropAnswers(withItsContacts(handle, holderIds(handle)));
  contactsById.revalidate();
}

export type NewPerson = {
  name: string;
  handles: string[];
  held?: Record<string, WhenHeld>;
  /** What the card each handle came from said of it, by handle. */
  said?: Record<string, HandleFrom>;
};

/** What adding many people came to (`datalib_contacts::AddedPeople`). */
export type AddedPeople = {
  created: number;
  added_to: number;
  already: number;
  skipped: { what: string; why: string }[];
};

/** Add each person to your contacts, in one commit. */
export async function addPeople(added: NewPerson[]): Promise<AddedPeople> {
  const r = await post<AddedPeople>("/contacts/add", { people: added });
  people.revalidate();
  contactsById.revalidate();
  return r;
}

/** What adding many people came to, in words. */
export function addedSummary(r: AddedPeople): string {
  const count = (n: number) => `${n} ${n === 1 ? "person" : "people"}`;
  const parts = [
    r.created || !r.added_to ? `Added ${count(r.created)} to contacts` : "",
    r.added_to
      ? `added handles to ${r.added_to === 1 ? "1 contact" : `${r.added_to} contacts`}`
      : "",
    r.already ? `${r.already} already there` : "",
    ...r.skipped.map((s) => `${s.what || "One"} skipped: ${s.why}`),
  ].filter(Boolean);
  const text = parts.join("; ");
  return text[0].toUpperCase() + text.slice(1);
}

/** The handles you took off `contactId` as not theirs. */
export async function notTheirs(contactId: string): Promise<Set<string>> {
  type Row = { handle: string; contact_id: string };
  const r = await call<{ not_linked: Row[] }>("/not_linked");
  return new Set(r.not_linked.filter((n) => n.contact_id === contactId).map((n) => n.handle));
}

/** Take `handle` off `contactId`; anyone else who has it keeps it. */
export async function unlinkHandle(handle: string, contactId: string): Promise<void> {
  const before = holderIds(handle);
  await post("/unlink", { handle, contact_id: contactId });
  people.dropAnswers(withItsContacts(handle, before));
  contactsById.revalidate();
}

/** When `handle` stopped working for `contactId`, or `null` for working. */
export async function setStoppedWorking(
  handle: string,
  contactId: string,
  by: string | null,
): Promise<void> {
  await post("/stopped_working", { handle, contact_id: contactId, by });
  people.dropAnswers(withItsContacts(handle, holderIds(handle)));
  contactsById.revalidate();
}

/** Mark your contact as you, or stop: `from:me` then finds what its
 *  handles wrote. */
export async function setMe(contactId: string, me: boolean): Promise<void> {
  await post("/me", { contact_id: contactId, me });
  people.revalidate();
  contactsById.revalidate();
}

// A merge or a delete moves every handle of a contact, which this page
// may not hold the list of: everything held is asked again.

/** `from` is merged into `into`, which keeps its id; `from`'s id still
 *  answers as `into`. */
export async function mergeContacts(from: string, into: string): Promise<void> {
  await post("/merge", { from, into });
  people.revalidate();
  contactsById.revalidate();
}

/** The contact and everything of it; its handles are nobody's after. */
export async function deleteContact(contactId: string): Promise<void> {
  await call(`/contact/${encodeURIComponent(contactId)}`, { method: "DELETE" });
  people.revalidate();
  contactsById.revalidate();
}

// ── Yes and No to what agents suggested ─────────────────────────────────
// A subject is a handle or `contact:<id>`; `suggestions.ts` says what each is.

/** Agree with every link and label an agent proposed for each subject. */
export async function confirmReview(subjects: string[]): Promise<number> {
  const r = await post<{ confirmed: number }>("/review/confirm", { subjects });
  people.revalidate();
  contactsById.revalidate();
  return r.confirmed;
}

/** Turn the agent down: unlink what it linked, flip its labels. */
export async function rejectReview(subjects: string[]): Promise<number> {
  const r = await post<{ turned_down: number }>("/review/reject", { subjects });
  people.revalidate();
  contactsById.revalidate();
  return r.turned_down;
}

// ── Editing a contact on its card ─────────────────────────────────────
// The name, note and fields go through the contact's draft, which no
// reader sees until a save publishes it; a photo changes at once.

const contactPath = (id: string) => `/contact/${encodeURIComponent(id)}`;

/** The contact as published: what every reader sees. */
export function publishedEdit(contactId: string): Promise<ContactEdit> {
  return call<ContactEdit>(`${contactPath(contactId)}/edit`);
}

/** The contact's draft, or null when it has none. */
export async function draftOf(contactId: string): Promise<DraftView | null> {
  const r = await fetch(`${CONTACTS_APPLET}${contactPath(contactId)}/draft`);
  if (r.status === 404) return null;
  if (!r.ok) throw new Error(`draft → ${r.status}: ${await r.text()}`);
  return (await r.json()) as DraftView;
}

/** The contact's draft, cut now if it has none. */
export function openDraft(contactId: string): Promise<DraftView> {
  return call<DraftView>(`${contactPath(contactId)}/draft`, { method: "POST" });
}

/** Answers each field's value as a handle, by field id, where it is one. */
export async function autosaveDraft(
  contactId: string,
  edit: ContactEdit,
): Promise<Record<string, string>> {
  const r = await call<{ handles: Record<string, string> }>(`${contactPath(contactId)}/draft`, {
    method: "PUT",
    body: JSON.stringify(edit),
  });
  return r.handles;
}

/** Publish the draft, each address and number in it becoming the
 *  contact's, unless the contact moved since `seen`, the published commit
 *  the card last showed (the answer is then the new view), or one of
 *  those is another contact's and `held` does not say whose (the answer
 *  names them). A save renames every chip of the contact. */
export async function saveDraft(
  contactId: string,
  seen: string,
  held: Record<string, WhenHeld> = {},
): Promise<Saved> {
  const saved = await post<Saved>(`${contactPath(contactId)}/draft/save`, { seen, held });
  if (saved.outcome === "saved") {
    people.revalidate();
    contactsById.revalidate();
  }
  return saved;
}

export async function discardDraft(contactId: string): Promise<void> {
  await call(`${contactPath(contactId)}/draft`, { method: "DELETE" });
}

/** The image types the contacts app takes for a photo
 *  (`contact_schema::DRAWABLE_PHOTO_TYPES`, hand-kept). */
export const PHOTO_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"];

export async function setContactPhoto(contactId: string, photo: Blob): Promise<void> {
  await call(`/photo/${encodeURIComponent(contactId)}`, {
    method: "PUT",
    headers: { "content-type": photo.type },
    body: photo,
  });
  people.revalidate();
  contactsById.revalidate();
}

export async function dropContactPhoto(contactId: string): Promise<void> {
  await call(`/photo/${encodeURIComponent(contactId)}`, { method: "DELETE" });
  people.revalidate();
  contactsById.revalidate();
}

// ── Who a handle is, for the whole app ────────────────────────────────

export const NOBODY: Who = { mine: [], sourceContacts: [] };

let contactsApp = false;

export function noteContactsApp(there: boolean): void {
  contactsApp = there;
}

/** What the sources say of someone: `Who` without your own contacts. */
type SourcesSay = Omit<Who, "mine">;

/** What `answer` says of `handle`, and no more: an answer about one handle
 *  that held another's numbers would change with what it was asked beside. */
export function sourcesSay(answer: PeopleAnswer, handle: string): SourcesSay {
  const sourceContacts = answer.people[handle] ?? [];
  const sameDigits = answer.same_digits[handle] ?? [];
  const fullNumbers = numbersOf([...sourceContacts, ...sameDigits], answer.full_numbers);
  return {
    sourceContacts,
    ...(sameDigits.length ? { sameDigits } : {}),
    ...(Object.keys(fullNumbers).length ? { fullNumbers } : {}),
  };
}

/** The part of `full` that is about numbers `contacts` write. */
export function numbersOf(contacts: NormalizedContact[], full: FullNumbers): FullNumbers {
  const written = contacts.flatMap((c) => c.handles).filter((h) => !h.handle && full[h.value]);
  return Object.fromEntries(written.map((h) => [h.value, full[h.value]]));
}

// The toast dedupes itself, so a page of chips failing says so once.
const sayFailed = (e: Error) => pushToast(`Contacts: ${e.message}`);

/// Your contacts with each handle, as the contacts app answers.
const yourContacts = new Resolver<NormalizedContact[]>(async (handles) => {
  followLive();
  const mine = await resolveHandles(handles);
  noteContactsApp(mine !== null);
  return new Map(handles.map((h) => [h, mine?.[h] ?? []]));
}, sayFailed);

/// Every source's record of who has each handle, as the index answers,
/// which can be slow on a large library. The index knows handles and
/// never contacts, so an edit to a contact cannot change it.
const inSources = new Resolver<SourcesSay>(async (handles) => {
  const answer = await peopleFor(handles);
  return new Map(handles.map((h) => [h, sourcesSay(answer, h)]));
}, sayFailed);

/** Who each handle is: the contact a person made, if any, and every
 *  source's record of them. One for every document and grid, with a
 *  `Resolver`'s methods (`resolver.ts`) over the two that know: a handle
 *  has no answer until both have one. `dropAnswers` and `revalidate` are
 *  for an edit to a contact, so they reach your contacts alone. */
export const people = {
  get(handle: string): Who | undefined {
    const mine = yourContacts.get(handle);
    const sources = inSources.get(handle);
    return mine && sources && { mine, ...sources };
  },
  lookup(handle: string): Who | undefined {
    yourContacts.lookup(handle);
    inSources.lookup(handle);
    return people.get(handle);
  },
  async ask(handles: Iterable<string>): Promise<void> {
    const asked = [...handles];
    await Promise.all([yourContacts.ask(asked), inSources.ask(asked)]);
  },
  /** Every handle answered so far on a contact of yours that passes `test`. */
  onContactsWhere(test: (contact: NormalizedContact) => boolean): string[] {
    return yourContacts.keysWhere((mine) => mine.some(test));
  },
  dropAnswers: (handles: Iterable<string>) => yourContacts.dropAnswers(handles),
  revalidate: () => yourContacts.revalidate(),
  subscribe(listener: Listener): () => void {
    // Half an answer is none, so a half that lands alone changes nothing.
    const onceAnswered = (other: Resolver<unknown>) => (handles: ReadonlySet<string>) => {
      const moved = new Set([...handles].filter((h) => other.get(h) !== undefined));
      if (moved.size > 0) listener(moved);
    };
    const stops = [
      yourContacts.subscribe(onceAnswered(inSources)),
      inSources.subscribe(onceAnswered(yourContacts)),
    ];
    return () => stops.forEach((stop) => stop());
  },
};

/** Each contact by its id, as the contacts app answers `GET /contact/{id}`;
 *  one it does not have, or a root with no contacts app, is absent. */
export async function contactsFor(ids: string[]): Promise<Map<string, NormalizedContact>> {
  const out = new Map<string, NormalizedContact>();
  await Promise.all(
    ids.map(async (id) => {
      const r = await fetch(`${CONTACTS_APPLET}/contact/${encodeURIComponent(id)}`);
      const text = await r.text();
      if (r.status === 404 || isAbsent(r.status, text)) return;
      if (!r.ok) throw new Error(`contact → ${r.status}: ${text}`);
      out.set(id, JSON.parse(text) as NormalizedContact);
    }),
  );
  return out;
}

/** Each contact a chip names by its id (`from:contact:<id>`), for the
 *  whole app, asked again when the contacts app publishes an edit. */
export const contactsById = new Resolver<NormalizedContact>(
  async (ids) => {
    followLive();
    return contactsFor(ids);
  },
  (e) => pushToast(`Contacts: ${e.message}`),
);

/** How a chip naming one of your contacts looks: its name, initial and
 *  photo, and its handles on hover. `shown` is the name until the
 *  contact is read. */
export function contactLook(shown: string, contact: NormalizedContact | undefined): ChipLook {
  const name = contact ? nameOf(contact) : shown;
  const handles = (contact?.handles ?? []).map((h) => h.value);
  const me = contact?.account ?? false;
  return {
    text: name,
    me,
    ariaLabel: me ? `${name}, you` : `${name}, your contact`,
    classes: ["handle-chip", "handle-resolved", "contact-chip"],
    initial: [...name.trim()][0]?.toUpperCase() ?? "?",
    icon: null,
    photo: contact ? contactPhoto(contact) : null,
    title: [
      name,
      ...(me ? ["This is you"] : []),
      ...(handles.length > 0 ? [handles.join(", ")] : []),
    ].join("\n"),
  };
}

/** A contact's photo: its own, else the first its handles' records
 *  have, which is the face their chips show. */
function contactPhoto(contact: NormalizedContact): string | null {
  if (contact.photo_url) return contact.photo_url;
  for (const h of contact.handles) {
    const who = h.handle ? people.lookup(h.handle) : undefined;
    const photo = who ? photoOf(who) : null;
    if (photo) return photo;
  }
  return null;
}

/** The handles a contact's chip draws from beside the contact itself:
 *  an answer for any of them can change its photo. */
export function contactHandles(id: string): string[] {
  return (contactsById.get(id)?.handles ?? []).flatMap((h) => (h.handle ? [h.handle] : []));
}

/** A chip for one of your contacts, by its id. */
export function contactCell(
  contactId: string,
  shown: string,
  contact: NormalizedContact | undefined,
): HTMLAnchorElement {
  const a = document.createElement("a");
  a.className = "chip";
  a.dataset.contact = contactId;
  a.dataset.shownAs = shown;
  drawChip(a, contactLook(shown, contact));
  return a;
}

/** Whether a live frame can have moved who a handle is: the contacts
 *  app published an edit, from this window or any other, or an agent. */
export function movesPeople(e: RootEvent): boolean {
  return changed(e, "curated");
}

/// How often, at most, the index is asked again about everyone drawn. A
/// sync commits to it every few seconds, and asking reads every row that
/// names them.
const ASK_INDEX_EVERY_MS = 30_000;

/// Subscribed on the first question, for the life of the page, as
/// `entities` does: an edit made elsewhere, or what a sync changed, is
/// asked about again, each chip keeping its answer drawn until the new
/// one lands.
let following = false;
function followLive() {
  if (following) return;
  following = true;
  const indexMoved = throttled(() => inSources.revalidate(), ASK_INDEX_EVERY_MS);
  subscribeLive({
    root: (e) => {
      if (e.kind === "index_changed") indexMoved();
      if (movesPeople(e)) {
        people.revalidate();
        contactsById.revalidate();
      }
    },
    resync: () => {
      inSources.revalidate();
      people.revalidate();
      contactsById.revalidate();
    },
  });
}

/** Whether a contacts app answered the last question, so there is
 *  somewhere to add a person. */
export function hasContactsApp(): boolean {
  return contactsApp;
}

// ── The DOM ───────────────────────────────────────────────────────────

/** Ask who every chip link under `root` is and draw it as a chip, from
 *  `people`. A chip inside a `.chip-identifiers` block (a contact page's
 *  field list) shows its identifier rather than the person, as on the
 *  person card. Safe to call again — after an edit, or when `people` says an
 *  answer changed: each link keeps what the source showed in
 *  `data-shown-as`. A handle whose question failed is drawn unresolved. */
export async function decorateHandles(root: ParentNode): Promise<void> {
  const spans = chipAnchors(root);
  if (spans.length === 0) return;
  for (const s of spans) {
    if (s.dataset.shownAs === undefined) s.dataset.shownAs = s.textContent ?? "";
  }
  await people.ask(new Set(spans.map((s) => s.dataset.handle ?? "")));
  for (const s of spans) {
    if (!s.isConnected) continue;
    const handle = s.dataset.handle ?? "";
    const who = people.get(handle) ?? NOBODY;
    const shown = s.dataset.shownAs ?? "";
    drawChip(
      s,
      s.closest(".chip-identifiers")
        ? identifierLook(handle, shown, who)
        : chipLook(handle, shown, who),
    );
  }
}

/** Draw `look` onto a chip link: the lead (an initial in a disc, or the
 *  kind's mark), then the name, and the tooltip. The link's own class
 *  stays; a redraw replaces only what the chip added. */
export function drawChip(el: HTMLElement, look: ChipLook): void {
  el.dataset.baseClass ??= el.className;
  el.className = [el.dataset.baseClass, ...look.classes].join(" ");
  el.title = look.title;
  el.setAttribute("aria-label", look.ariaLabel);
  el.dataset.label = look.text;
  const lead = chipLead(el.ownerDocument, look);
  if (look.photo && lead) {
    // A photo the browser cannot draw (a type it does not decode, a blob
    // gone since the render) gives way to what the chip draws without one.
    lead.addEventListener("error", () => drawChip(el, { ...look, photo: null }), { once: true });
  }
  // The name in an element of its own, so a chip with less room than it
  // needs can end it in "…"; the tooltip has it whole.
  const text = el.ownerDocument.createElement("span");
  text.className = "chip-text";
  if (look.elide === "left") {
    // Right-to-left so the start is what overflows; the text itself in a
    // left-to-right isolate, or "2026-09-22 14:07" would draw its time
    // before its date.
    text.classList.add("chip-elide-left");
    const ltr = el.ownerDocument.createElement("span");
    ltr.className = "chip-ltr";
    ltr.textContent = look.text;
    text.replaceChildren(ltr);
  } else {
    text.textContent = look.text;
  }
  const parts: Node[] = lead ? [lead, text] : [text];
  if (look.me) {
    const me = el.ownerDocument.createElement("span");
    me.className = "chip-me";
    me.setAttribute("aria-hidden", "true");
    me.textContent = "me";
    parts.push(me);
  }
  if (look.status) parts.push(statusMark(el.ownerDocument, look.status));
  for (const count of look.counts ?? []) {
    const pill = el.ownerDocument.createElement("span");
    pill.className = `chip-count chip-count-${count.kind}`;
    pill.setAttribute("aria-hidden", "true");
    pill.textContent = count.text;
    parts.push(pill);
  }
  el.replaceChildren(...parts);
}

/// The Status column's mark, at chip size. Decoration: the chip's
/// `aria-label` and hover say the word.
function statusMark(doc: Document, status: NonNullable<ChipLook["status"]>): Element {
  const mark = doc.createElement("span");
  mark.className = `chip-status tone-${status.tone}`;
  mark.setAttribute("aria-hidden", "true");
  const glyph = STATUS_GLYPHS[status.key];
  if (status.key === "running") {
    const spin = doc.createElement("span");
    spin.className = "chip-spinner";
    mark.append(spin);
  } else if (glyph) {
    mark.append(glyphSvg(glyph, status.label, 12));
  } else {
    mark.textContent = status.label;
  }
  return mark;
}

/// The chip's lead: the photo, else the initial in a disc, else the
/// mark its icon token names — a bundled picture, or a pipeline glyph
/// for a step. Decoration: `aria-hidden`, and not copied.
function chipLead(doc: Document, look: ChipLook): Element | null {
  if (look.photo) {
    const img = doc.createElement("img");
    img.src = look.photo;
    img.alt = "";
    img.className = "handle-photo";
    img.setAttribute("aria-hidden", "true");
    return img;
  }
  if (look.initial) {
    const disc = doc.createElement("span");
    disc.className = "handle-initial";
    disc.textContent = look.initial;
    disc.setAttribute("aria-hidden", "true");
    return disc;
  }
  const url = iconUrl(look.icon);
  if (url) {
    const img = doc.createElement("img");
    img.src = url;
    img.alt = "";
    img.className = "handle-mark";
    img.setAttribute("aria-hidden", "true");
    return img;
  }
  const glyph =
    look.icon === "applet"
      ? STEP_GLYPHS.applet
      : look.icon === "place"
        ? PLACE_GLYPH
        : look.icon?.startsWith("step:")
          ? STEP_GLYPHS[look.icon.slice(5) as keyof typeof STEP_GLYPHS]
          : undefined;
  if (!glyph) return null;
  const mark = doc.createElement("span");
  mark.className = "handle-mark handle-glyph";
  mark.setAttribute("aria-hidden", "true");
  mark.append(doc.importNode(glyphSvg(glyph, "", 12), true));
  return mark;
}

/** A chip for a grid cell: the same link a renderer writes, drawn at
 *  once from what is known. `who` is undefined until the grid has asked. */
export function chipCell(handle: string, shownAs: string, who: Who | undefined): HTMLAnchorElement {
  const a = document.createElement("a");
  a.className = "chip";
  const uri = uriFromHandle(handle);
  if (uri) a.href = uri;
  a.dataset.handle = handle;
  a.dataset.shownAs = shownAs;
  drawChip(a, chipLook(handle, shownAs, who ?? NOBODY));
  return a;
}

/** A conversation titled by the people it is named after: one person's
 *  chip, or for several one pill with their photos side by side and each
 *  name a chip of its own, so each still opens and copies alone. */
export function peopleTitle(named: { handle: string; shownAs: string }[]): HTMLElement {
  const drawn = named.map(({ handle, shownAs }) => ({
    handle,
    shownAs,
    who: people.lookup(handle) ?? NOBODY,
  }));
  if (drawn.length === 1) {
    const [p] = drawn;
    return chipCell(p!.handle, p!.shownAs, p!.who);
  }
  const group = document.createElement("span");
  group.className = "chip-group";
  const faces = document.createElement("span");
  faces.className = "chip-group-faces";
  faces.setAttribute("aria-hidden", "true");
  group.append(faces);
  drawn.forEach(({ handle, shownAs, who }, i) => {
    const look = chipLook(handle, shownAs, who);
    faces.append(chipLead(document, look) ?? chipLead(document, { ...look, initial: "?" })!);
    if (i > 0) {
      const sep = document.createElement("span");
      sep.className = "chip-group-sep";
      sep.textContent = ", ";
      group.append(sep);
    }
    const name = chipCell(handle, shownAs, who);
    drawChip(name, { ...look, photo: null, initial: null, icon: null });
    name.classList.add("chip-bare");
    group.append(name);
  });
  return group;
}

/** Kinds whose identifier a service minted and no person reads: a Slack
 *  user's `T…/U…`, a Discord or WhatsApp number, a Signal or Notion id,
 *  a person tagged in Apple Photos or Lightroom,
 *  Google's `id/…`, and Facebook's and Google's `name/…` and `deleted/…`. */
const MINTED: ReadonlySet<HandleKind> = new Set<HandleKind>([
  "slack",
  "discord",
  "signal_aci",
  "notion",
  "whatsapp",
  "apple_photos",
  "lightroom",
  "facebook",
  "google",
]);

export function isMinted(handle: string): boolean {
  const kind = handleKind(handle);
  return kind !== null && MINTED.has(kind);
}

/** What a chip in a list of one person's handles says: an address, a
 *  number or a login as written; for an id a service minted, the name
 *  that service gives them, which its kind's mark beside it places. The
 *  id stays in the tooltip and the copied text. */
export function identifierText(handle: string, shown: string, who: Who): string {
  const written = shown.trim() || handleValue(handle);
  if (!isMinted(handle)) return written;
  const record = who.sourceContacts.find((c) => c.handles.some((h) => h.handle === handle));
  if (record?.names.length) return namedFor(sourceName(record, handle, who), handle);
  return handleValue(handle).match(/^name\/(.+)$/)?.[1] ?? namedFor(written, handle);
}

const SERVICE: Partial<Record<HandleKind, string>> = {
  slack: "Slack",
  discord: "Discord",
  signal_aci: "Signal",
  notion: "Notion",
  whatsapp: "WhatsApp",
  apple_photos: "Apple Photos",
  lightroom: "Lightroom",
  facebook: "Facebook",
  google: "Google",
};

/** `name`, unless it is nothing but the id a service minted (the id, or
 *  its last part: `U_TROI` of `slack:T1/U_TROI`), as when a source knows
 *  an account only by the id, a Slack user seen only in a reaction: then
 *  "Slack user", whose mark and tooltip say which. A `name/…` handle
 *  (Google's, Facebook's) is made of the name, so it is never only an id. */
export function namedFor(name: string, handle: string): string {
  if (!isMinted(handle)) return name;
  const id = handleValue(handle);
  const bare = name.trim();
  const own = id.match(/^name\/(.+)$/)?.[1];
  if (own !== undefined) return bare && bare !== id && bare !== handle ? name : own;
  const onlyTheId = !bare || bare === id || bare === handle || id.endsWith(`/${bare}`);
  const kind = handleKind(handle);
  return onlyTheId && kind && SERVICE[kind] ? `${SERVICE[kind]} user` : name;
}

/** A chip that shows the handle rather than the person, for a list of
 *  one person's handles (`identifierText`). Its colour, tooltip and menu
 *  are the person chip's; its lead is always the kind's mark. `shown` is
 *  the identifier as the source wrote it. */
export function identifierLook(handle: string, shown: string, who: Who): ChipLook {
  const text = identifierText(handle, shown, who);
  return {
    ...chipLook(handle, text, who),
    text,
    initial: null,
    photo: null,
    icon: handleIcon(handle),
  };
}

/** `identifierLook` drawn as a chip link, as `chipCell` draws a person. */
export function identifierCell(
  handle: string,
  shown: string,
  who: Who | undefined,
): HTMLAnchorElement {
  const a = document.createElement("a");
  a.className = "chip";
  const uri = uriFromHandle(handle);
  if (uri) a.href = uri;
  a.dataset.handle = handle;
  a.dataset.shownAs = shown;
  drawChip(a, identifierLook(handle, shown, who ?? NOBODY));
  return a;
}

/** The selection, as a range inside `root`, or null when it is elsewhere.
 *  The body is drawn in the document frame (`docFrame.ts`), whose own
 *  document holds the selection. */
function selectionWithin(root: HTMLElement): Range | null {
  const sel = root.ownerDocument.getSelection();
  if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return null;
  const range = sel.getRangeAt(0);
  return root.contains(range.commonAncestorContainer) ? range : null;
}

/** A copy from the document: chips become `Name <identifier>` in the
 *  plain text and a link with the handle's URI in the HTML, and
 *  `rewriteMore` makes the caller's own changes. A selection neither
 *  changes is left to the browser. */
export function copyWithHandles(
  ev: ClipboardEvent,
  root: HTMLElement,
  rewriteMore: (fragment: DocumentFragment) => boolean = () => false,
): void {
  const range = selectionWithin(root);
  if (!range || !ev.clipboardData) return;
  const fragment = range.cloneContents();
  const chipsChanged = rewriteChipsForCopy(fragment);
  if (!rewriteMore(fragment) && !chipsChanged) return;
  // `innerText` keeps line breaks only for a laid-out element, so the
  // copy is laid out off-screen for the moment it is read.
  const holder = root.ownerDocument.createElement("div");
  holder.style.cssText = "position:fixed;left:-99999px;top:0;width:800px";
  holder.append(fragment);
  root.append(holder);
  const text = holder.innerText;
  const html = holder.innerHTML;
  holder.remove();
  ev.clipboardData.setData("text/plain", text);
  ev.clipboardData.setData("text/html", html);
  ev.preventDefault();
}
