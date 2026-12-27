<script setup lang="ts">
// A person: the name and the handles you put together as your contact, or,
// for someone in none of them, what adding them would take; and a line for
// each source that knows them, which opens on what it says. Opened by
// double-clicking a person's chip. What it shows is `person.ts`; who a
// handle is comes from `people`, the resolver every chip shares. Every
// handle on the card is a chip, pale blue where it is on a contact and
// grey where not, with the double-click and right-click of a chip in a
// document (docs/dev/chips.md § Clicks); its menu also puts the handle on
// this contact or takes it off. docs/dev/contacts.md § "In the UI".
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { formatStamp } from "@/config/timeFormat";
import { writeContact } from "@/uri";
import { confirmAction } from "@/desktop";
import { filterToken } from "@/grid/query";
import { contactSubject, personSource, searchSource } from "./cardSources";
import { isBrowserClick } from "./chatLink";
import ChipMenu from "./ChipMenu.ce.vue";
import EntityChip from "./EntityChip.ce.vue";
import { contactPageCell, contactPages } from "./contactPages";
import {
  chipCell,
  contactCell,
  addedSummary,
  addPeople,
  contactsById,
  createContact,
  deleteContact,
  handleValue,
  hasContactsApp,
  identifierCell,
  identifierText,
  isMinted,
  mintedBy,
  linkHandle,
  mergeContacts,
  nameOf,
  NOBODY,
  notTheirs,
  people,
  personName,
  publishedEdit,
  renameContact,
  searchContacts,
  setMe,
  setStoppedWorking,
  todayPartialDate,
  unfiledPeople,
  unlinkHandle,
  type HandleFrom,
  type NormalizedContact,
  type WhenHeld,
} from "./contacts";
import { filterUnfiled, type UnfiledRow } from "./contactsTable";
import {
  chipElAt,
  chipMenuOf,
  chipOf,
  everythingWith,
  justOpened,
  runChipAction,
  type Chip,
  type ChipEntryId,
  type ChipHost,
} from "./chipActions";
import type { MenuItem } from "@/grid/menu";
import { entries, entryKey } from "./entities";
import PickBox, { type PickOption } from "./PickBox.ce.vue";
import {
  alsoTheirs,
  handleMenu,
  isHandleAction,
  linkState,
  nameToOffer,
  offerNote,
  offers,
  othersWith,
  parseSubject,
  personModel,
  savedLines,
  sectionLines,
  shownHandles,
  wroteText,
  type AlsoTheirs,
  type Answers,
  type Offer,
  type PersonSection,
  type SaidLine,
} from "./person";
import SuggestionItem from "./SuggestionItem.ce.vue";
import {
  answerSuggestions,
  loadSuggestions,
  suggestionsAbout,
  type Suggestion,
} from "./suggestions";
import { labelsOn, labelText, type Annotation } from "./annotations";
import type { CardCtx } from "./types";

const props = defineProps<{ ctx: CardCtx; subject: string; seenIn: string | null }>();

/// Who the page is about: what it was opened on, until someone with no
/// handle is added here, whom only their contact then names.
const written = ref(props.subject);
watch(
  () => props.subject,
  (s) => (written.value = s),
);
const subject = computed(() => parseSubject(written.value));

// Bumped whenever an answer this card reads changes, so the computed
// model reads the resolvers again.
const version = ref(0);
const error = ref<string | null>(null);

const answers: Answers = {
  who: (h) => people.get(h),
  contact: (id) => contactsById.get(id),
  page: (p) => contactPages.get(p),
};
const modelNow = () => personModel(subject.value, props.seenIn, answers);
const model = computed(() => {
  void version.value;
  return modelNow();
});
/// The answers about who the page is about are in, so one with nothing to
/// show can say so.
const asked = ref(false);
/// The handles you took off this contact, so not offered again.
const takenOff = ref<ReadonlySet<string>>(new Set());

/// What agents suggested that waits for the person; the page shows those
/// about whoever it is about.
const waiting = ref<Suggestion[]>([]);
const aboutHere = computed(() => {
  void version.value;
  const now = model.value;
  const opened = subject.value.kind === "handle" ? [subject.value.handle] : [];
  return suggestionsAbout(
    waiting.value,
    [...opened, ...now.handles, ...shownHandles(now)],
    now.mine?.key ?? null,
  );
});

async function ask() {
  error.value = null;
  // A contacts app from before suggestions answers 404: none to show.
  const suggested = loadSuggestions().catch(() => []);
  try {
    const s = subject.value;
    if (s.kind === "handle") await people.ask([s.handle]);
    if (s.kind === "contact") await contactsById.ask([s.id]);
    if (s.kind === "page") await contactPages.ask([s.page]);
    // Each answer names more handles: a card's numbers say whose contact
    // it is, whose handles say which sources know them.
    await people.ask(shownHandles(modelNow()));
    await people.ask(modelNow().handles);
    const now = modelNow();
    await people.ask(shownHandles(now));
    await entries.ask(now.sections.map((x) => sourceKey(x.sourceId)));
    takenOff.value = now.mine ? await notTheirs(now.mine.key) : new Set();
    const labelled = now.mine ? await labelsOn(writeContact(now.mine.key)) : null;
    labels.value = labelled?.on ?? [];
    saved.value = now.mine ? savedLines(await publishedEdit(now.mine.key), now.mine) : [];
    waiting.value = await suggested;
  } catch (e) {
    error.value = (e as Error).message;
  }
  asked.value = true;
  version.value++;
  await takeKeyboard();
}

const stopPeople = people.subscribe((changed) => {
  const now = modelNow();
  const opened = subject.value.kind === "handle" ? [subject.value.handle] : [];
  if ([...opened, ...now.handles, ...shownHandles(now)].some((h) => changed.has(h))) void ask();
});
const stopContacts = contactsById.subscribe((ids) => {
  if (subject.value.kind === "contact" && ids.has(subject.value.id)) void ask();
});
const stopPages = contactPages.subscribe((pages) => {
  if (subject.value.kind === "page" && pages.has(subject.value.page)) void ask();
});
const stopEntities = entries.subscribe(() => version.value++);
onUnmounted(() => {
  stopPeople();
  stopContacts();
  stopPages();
  stopEntities();
});
onMounted(ask);
watch([written, () => props.seenIn], () => {
  asked.value = false;
  ticks.value = {};
  heldAs.value = {};
  box.value = null;
  renaming.value = false;
  void ask();
});

watch(
  () => model.value.title,
  (title) => props.ctx.setTitle(title || "Contact"),
  { immediate: true },
);
props.ctx.setHelp(`
<p>Everything this library knows about one person. A contact is a name and
the handles you put on it: the addresses, numbers and accounts that are
theirs. Nobody becomes a contact until you say so, and opening this page
adds nobody.</p>
<p><em>Add to a contact…</em>, for someone who is not on one, asks which:
type a name, and pick one of your contacts or a new one. Any other handle
a source says is theirs comes too, unless you untick it. One that is on
another contact is not ticked: tick it and say whether <em>both</em> have
it, as two people who share an address do, or it <em>moves here</em>.</p>
<p>On a contact's page:</p>
<ul>
<li><em>Remove</em>, beside a handle, takes it off this contact, so it can
go on someone else. No agent suggests it for them again.</li>
<li><em>Add to …</em> finds a handle that is on nobody, or another of your
contacts. Picking a contact brings all of its handles here, and it stops
being a contact of its own.</li>
<li><em>Rename</em> changes the name you gave them.</li>
<li>The <em>⋯</em> menu has <em>This is me</em>, which makes
<code>from:me</code>, <code>to:me</code> and <code>with:me</code> find
every handle on it, and <em>Delete contact</em>.</li>
</ul>
<p>Under <em>In your sources</em>, each line is one source's record of them,
as that source has it. Open the line for what it says, or <em>Show
all</em> for everything with them there. Sources are never merged: one
phone number can carry a WhatsApp account, a name in a text-message
backup and a Signal profile, and they need not agree. The source of the
chip you opened this from comes first.</p>
<p>An address several of your contacts share has a page of its own, with
each of them on it. Their own pages say it is shared.</p>
<p>Every handle is a chip: pale blue when it is on a contact, grey when
not. Right-click one for the same actions.</p>
`);

function sourceKey(sourceId: string): string {
  return entryKey({ kind: "group", id: sourceId });
}

function sourceLabel(sourceId: string): string {
  void version.value;
  return entries.get(sourceKey(sourceId))?.label || sourceId;
}

/// The search for everything with them; none for a card with no handle,
/// which no search names.
const everythingQuery = computed(() => {
  const s = subject.value;
  const { mine } = model.value;
  if (s.kind === "handle") return everythingWith(s.handle, people.get(s.handle)?.mine ?? []);
  return mine ? everythingWith("", [mine]) : null;
});
function everything(sourceId?: string) {
  const all = everythingQuery.value;
  if (!all) return;
  const there = sourceId ? `${all} ${filterToken("source", sourceId, false)}` : all;
  props.ctx.host.open(searchSource(there));
}

// ── Chips ─────────────────────────────────────────────────────────────

/** The handles that put a record on this page, as a person reads them;
 *  an id a service minted is left to the record's own chip below. */
function readableVia(s: { via: string[] }): string[] {
  return s.via.filter((h) => !isMinted(h)).map(handleValue);
}

/** What a handle line shows: the identifier as the source wrote it, or,
 *  for a kind with no address of its own (a Slack id), the handle. */
function shownValue(h: NormalizedContact["handles"][number]): string {
  return h.handle && h.medium === "other" ? handleValue(h.handle) : h.value;
}

/// A handle as its chip reads, for a sentence or a button about it.
function named(handle: string, shown: string): string {
  return identifierText(handle, shown, people.get(handle) ?? NOBODY);
}

/// The heading: whoever the page is about, as their chip.
function drawHeading(el: unknown, _version: number) {
  if (!(el instanceof HTMLElement)) return;
  const s = subject.value;
  const { title, mine } = model.value;
  if (s.kind === "handle") {
    el.replaceChildren(chipCell(s.handle, title, people.get(s.handle) ?? NOBODY));
  } else if (mine) {
    el.replaceChildren(contactCell(mine.key, title, mine));
  } else if (s.kind === "page") {
    el.replaceChildren(contactPageCell(s.page, title, contactPages.get(s.page)));
  } else {
    el.replaceChildren();
  }
}

/// One of the contacts an address is shared by, as their chip.
function drawContact(el: unknown, c: NormalizedContact, _version: number) {
  if (!(el instanceof HTMLElement)) return;
  el.replaceChildren(contactCell(c.key, nameOf(c), c));
}

/// Draw a handle's chip into its slot, showing the identifier. Called from a
/// function ref, so every render (each `version` bump) draws it again from
/// the latest answer.
function drawInto(el: unknown, handle: string, shown: string, _version: number) {
  if (!(el instanceof HTMLElement)) return;
  el.replaceChildren(identifierCell(handle, shown, people.get(handle) ?? NOBODY));
}

function chipAt(ev: Event): HTMLElement | null {
  const t = ev.target;
  return t instanceof Element
    ? t.closest<HTMLElement>("a.chip[data-handle], a.chip[data-contact], a.chip[data-contact-page]")
    : null;
}

const menu = ref<{ chip: Chip; entries: MenuItem[]; x: number; y: number } | null>(null);

/// A click on a person does nothing, and above all does not open the mail
/// client its href names; a click with a modifier is the browser's, as on
/// any link.
function onClick(ev: MouseEvent) {
  if (chipAt(ev) && !isBrowserClick(ev)) ev.preventDefault();
}

/// What a chip's entries do on this card: open a card beside it, but not
/// this person's own again.
const chipHost: ChipHost = {
  openCard: (source) => {
    if (source !== personSource(written.value, { seenIn: null })) props.ctx.host.open(source);
  },
};

function onDblClick(ev: MouseEvent) {
  const el = chipElAt(ev.target);
  const chip = el ? chipOf(el, ev.target) : null;
  if (!el || !chip) return;
  ev.preventDefault();
  void runChipAction("open", chip, chipHost);
}

function onContextMenu(ev: MouseEvent) {
  const el = chipElAt(ev.target);
  const chip = el ? chipOf(el) : null;
  if (!el || !chip) return;
  ev.preventDefault();
  const handle = chip.ref.kind === "person" ? chip.ref.handle : null;
  const entries = [...chipMenuOf(chip), ...(handle ? handleMenu(handle, model.value, whoOf) : [])];
  menu.value = { chip, entries, x: ev.clientX, y: ev.clientY };
}

async function onMenuPick(id: string) {
  const m = menu.value;
  menu.value = null;
  if (!m) return;
  const handle = m.chip.ref.kind === "person" ? m.chip.ref.handle : null;
  const mine = model.value.mine;
  if (!handle || !mine || !isHandleAction(id)) {
    await runChipAction(id as ChipEntryId, m.chip, chipHost);
    return;
  }
  if (id === "handle-remove") {
    await removeHandle(handle);
    return;
  }
  if (id === "handle-stopped" || id === "handle-works") {
    await setStopped(handle, id === "handle-stopped" ? todayPartialDate() : null);
    return;
  }
  const held = { "handle-add": undefined, "handle-share": "share", "handle-move": "move" } as const;
  await act(() => linkHandle(handle, mine.key, held[id]));
}

const busy = ref(false);

async function answerSuggestion(s: Suggestion, yes: boolean) {
  await act(async () => {
    await answerSuggestions([s], yes);
    await ask();
  });
}
async function act(f: () => Promise<void>) {
  busy.value = true;
  error.value = null;
  removed.value = null;
  try {
    await f();
  } catch (e) {
    error.value = (e as Error).message;
  } finally {
    busy.value = false;
  }
}

// ── The handles on this contact ───────────────────────────────────────

function whoOf(h: string) {
  void version.value;
  return people.get(h);
}

/// The full numbers a number with no country code may be.
function numbersLike(value: string): string {
  return (model.value.fullNumbers[value] ?? []).map(handleValue).join(" or ");
}

function stateOf(h: string | null) {
  return h ? linkState(h, model.value.mine, whoOf) : null;
}

/// Who else has a handle, by name: "Robert Picard and Marie Picard".
function othersNamed(h: string | null): string {
  return h ? othersWith(h, model.value.mine, whoOf).map(nameOf).join(" and ") : "";
}

/// What the sources say is theirs too, and is on nobody.
const also = computed(() => alsoTheirs(model.value, whoOf, takenOff.value));
const addAlso = (h: AlsoTheirs) =>
  act(async () => {
    const mine = model.value.mine;
    const said = { label: h.label, copied_from: h.card };
    if (mine) await linkHandle(h.handle, mine.key, undefined, said);
  });

/// `by` is the date the handle had stopped working by; `null`, it works.
/// Busy until the card holds the new date: Remove keeps the one it holds
/// for Undo.
async function setStopped(handle: string, by: string | null) {
  const mine = model.value.mine;
  if (!mine) return;
  await act(async () => {
    await setStoppedWorking(handle, mine.key, by);
    await ask();
  });
}

/// The handle just taken off this contact, for Undo.
type Removed = { handle: string; shown: string; label: string | null; stopped: string | null };
const removed = ref<Removed | null>(null);

async function removeHandle(handle: string) {
  const mine = model.value.mine;
  const was = mine?.handles.find((h) => h.handle === handle);
  if (!mine || !was) return;
  const shown = named(handle, shownValue(was));
  // A page opened by the handle would turn into the handle's own.
  written.value = contactSubject(mine.key);
  await act(async () => {
    await unlinkHandle(handle, mine.key);
    removed.value = { handle, shown, label: was.label, stopped: was.stopped_working_by };
  });
}

async function undoRemove() {
  const mine = model.value.mine;
  const back = removed.value;
  if (!mine || !back) return;
  await act(async () => {
    await linkHandle(back.handle, mine.key, "share", { label: back.label });
    if (back.stopped) await setStoppedWorking(back.handle, mine.key, back.stopped);
  });
}

/// Your contact's labels, in the Annotations app, and what else it holds.
const labels = ref<Annotation[]>([]);
const saved = ref<SaidLine[]>([]);

// ── The contact's name, and its menu ──────────────────────────────────

const renaming = ref(false);
const typedName = ref("");
const nameInput = ref<HTMLInputElement | null>(null);

async function startRename() {
  typedName.value = model.value.mine ? nameOf(model.value.mine) : "";
  renaming.value = true;
  await nextTick();
  nameInput.value?.focus();
  nameInput.value?.select();
}

/// Enter, or leaving the box, saves; Escape has closed it first.
async function rename() {
  const mine = model.value.mine;
  if (!renaming.value || !mine) return;
  renaming.value = false;
  const name = typedName.value.trim();
  if (name && name !== nameOf(mine)) await act(() => renameContact(mine.key, name));
}

const pageMenu = ref<{ entries: MenuItem[]; x: number; y: number } | null>(null);

function openPageMenu(ev: MouseEvent) {
  const mine = model.value.mine;
  if (!mine) return;
  const at = (ev.currentTarget as HTMLElement).getBoundingClientRect();
  pageMenu.value = {
    x: at.left,
    y: at.bottom,
    entries: [
      { id: "me", label: mine.account ? "This is not me" : "This is me" },
      { id: "delete", label: "Delete contact…", separator: true, danger: true },
    ],
  };
}

async function onPageMenuPick(id: string) {
  pageMenu.value = null;
  const mine = model.value.mine;
  if (!mine) return;
  if (id === "me") await act(() => setMe(mine.key, !mine.account));
  if (id !== "delete") return;
  if (!(await confirmAction(`Delete “${nameOf(mine)}”? Their handles will be nobody’s.`))) return;
  await act(() => deleteContact(mine.key));
}

// ── The search box: "Add to a contact…" and "Add to Riker…" ───────────

/// Which of the two is open: this person goes on a contact, or something
/// goes on this contact.
const box = ref<"onto-a-contact" | "onto-this-one" | null>(null);
const query = ref("");
const answered = ref<{ query: string; options: PickOption[] }>({ query: "", options: [] });
const boxReady = computed(() => answered.value.query === query.value);
/// Everyone on no contact, read when the box opens.
let onNobody: Promise<UnfiledRow[]> = Promise.resolve([]);

const MAX_CONTACTS = 6;
const MAX_HANDLES = 8;

function openBox(which: "onto-a-contact" | "onto-this-one") {
  // A source rarely has their whole name as you wrote it, so the last word
  // of it finds more of what could go on this contact.
  query.value =
    which === "onto-a-contact"
      ? nameToOffer(subject.value, model.value)
      : (model.value.title.trim().split(/\s+/).at(-1) ?? "");
  answered.value = { query: "", options: [] };
  if (which === "onto-this-one") onNobody = unfiledPeople(false).then((t) => t.rows);
  box.value = which;
  void findOptions();
}

async function findOptions() {
  const asking = query.value;
  const q = asking.trim();
  try {
    const exact = (name: string) => name.toLowerCase() === q.toLowerCase();
    const hits = (await searchContacts(q)).filter((c) => c.contact_id !== model.value.mine?.key);
    const contacts = [...hits.filter((c) => exact(c.name)), ...hits.filter((c) => !exact(c.name))]
      .slice(0, MAX_CONTACTS)
      .map((c) => ({ id: `contact:${c.contact_id}`, label: c.name, note: "in your contacts" }));
    const rest = box.value === "onto-this-one" ? await handlesFor(q) : newContactFor(q);
    if (asking === query.value) answered.value = { query: asking, options: [...contacts, ...rest] };
  } catch (e) {
    error.value = (e as Error).message;
  }
}
watch(query, () => box.value && void findOptions());

const newContactFor = (q: string): PickOption[] =>
  q ? [{ id: "new", label: `New contact “${q}”` }] : [];

async function handlesFor(q: string): Promise<PickOption[]> {
  return filterUnfiled(await onNobody, q)
    .slice(0, MAX_HANDLES)
    .map((r) => ({
      id: `handle:${r.handle}`,
      label: personName(r.handle, r.person.label, people.get(r.handle) ?? NOBODY),
      note: [
        mintedBy(r.handle) ?? handleValue(r.handle),
        ...(r.items ? [`wrote ${r.items} ${r.items === 1 ? "item" : "items"}`] : []),
      ].join(" · "),
    }));
}

async function onPick(id: string) {
  const which = box.value;
  const name = answered.value.options.find((o) => o.id === id)?.label ?? "";
  const contact = id.startsWith("contact:") ? id.slice("contact:".length) : null;
  if (which === "onto-a-contact") {
    if (contact) await addTo(contact);
    else await addNew(query.value.trim());
  } else if (contact) {
    if (!(await mergeHere(contact, name))) return;
  } else {
    const mine = model.value.mine;
    const handle = id.slice("handle:".length);
    if (mine) await act(() => linkHandle(handle, mine.key));
  }
  if (!error.value) box.value = null;
}

/// Every handle of `other` comes here, and `other` is this contact after.
/// False where the person changed their mind.
async function mergeHere(other: string, name: string): Promise<boolean> {
  const mine = model.value.mine;
  if (!mine) return false;
  const here = nameOf(mine);
  const ok = await confirmAction(
    `Add everything of ${name} to ${here}? Its handles, labels and details come to ${here}, ` +
      `and ${name} stops being a contact of its own.`,
  );
  if (!ok) return false;
  await act(async () => {
    await mergeContacts(other, mine.key);
    await ask();
  });
  return true;
}

// ── Adding them, when they are on no contact ──────────────────────────

const canAdd = computed(() => {
  void version.value;
  if (model.value.mine || model.value.sharedBy.length || !hasContactsApp()) return false;
  switch (subject.value.kind) {
    case "handle":
      return true;
    case "page":
      return model.value.sections[0]?.contact.kind === "person";
    case "contact":
      return false;
  }
});

/// What the person ticked or unticked; the rest are as offered.
const ticks = ref<Record<string, boolean>>({});
const offered = computed(() => {
  void version.value;
  return canAdd.value ? offers(subject.value, model.value, answers) : [];
});
const isTicked = (o: Offer) => ticks.value[o.handle] ?? o.ticked;
const ticked = computed(() => offered.value.filter(isTicked));
function tick(o: Offer, ev: Event) {
  ticks.value = { ...ticks.value, [o.handle]: (ev.target as HTMLInputElement).checked };
}
/// For a ticked handle another contact has: both have it, unless the
/// person says it moves here.
const heldAs = ref<Record<string, WhenHeld>>({});
const whenHeld = (o: Offer): WhenHeld | undefined =>
  o.owners.length ? (heldAs.value[o.handle] ?? "share") : undefined;
function holdAs(o: Offer, held: WhenHeld) {
  heldAs.value = { ...heldAs.value, [o.handle]: held };
}
/// What the card an offered handle came from said of it.
const offerSaid = (o: Offer): HandleFrom => ({ label: o.label, copied_from: o.card });

const addTo = (contactId: string) =>
  act(async () => {
    for (const o of ticked.value) {
      await linkHandle(o.handle, contactId, whenHeld(o), offerSaid(o));
    }
    // A card with no handle has nothing to put on the contact.
    if (ticked.value.length === 0) {
      props.ctx.host.open(personSource(contactSubject(contactId), { seenIn: null }));
    }
  });
const addNew = (name: string) =>
  act(async () => {
    if (ticked.value.length === 0) {
      // Nothing but the contact names someone added with no handle.
      written.value = contactSubject(await createContact(name, []));
      return;
    }
    const held: Record<string, WhenHeld> = {};
    for (const o of ticked.value) {
      const when = whenHeld(o);
      if (when) held[o.handle] = when;
    }
    const added = await addPeople([
      {
        name,
        handles: ticked.value.filter((o) => !o.owners.length).map((o) => o.handle),
        held,
        said: Object.fromEntries(ticked.value.map((o) => [o.handle, offerSaid(o)])),
      },
    ]);
    if (added.skipped.length) error.value = addedSummary(added);
  });

const addButton = ref<HTMLButtonElement | null>(null);
/// Opened from a chip, the page takes the keyboard, so that Enter adds;
/// opened by the chip's "Add to a contact…", the box is open already.
async function takeKeyboard() {
  const opened = justOpened.value;
  if (opened?.subject !== written.value) return;
  justOpened.value = null;
  if (!canAdd.value) return;
  if (opened.adding) openBox("onto-a-contact");
  await nextTick();
  addButton.value?.focus();
}
watch(justOpened, () => {
  if (asked.value) void takeKeyboard();
});

// ── The sources ───────────────────────────────────────────────────────

const sectionKey = (s: PersonSection) => `${s.sourceId}\u0000${s.contact.key}`;

/// Whether a source says more than its line does: more about them, or a
/// handle other than those the page found it by.
function saysMore(s: PersonSection): boolean {
  return (
    sectionLines(s.contact).length > 0 ||
    s.contact.handles.some((h) => !h.handle || !s.via.includes(h.handle))
  );
}

/// The lines opened or closed by hand; the source the chip was seen in,
/// or an only one, starts open.
const opened = ref<Record<string, boolean>>({});
const isOpen = (s: PersonSection) =>
  saysMore(s) && (opened.value[sectionKey(s)] ?? (s.seenHere || model.value.sections.length === 1));
function toggle(s: PersonSection) {
  opened.value = { ...opened.value, [sectionKey(s)]: !isOpen(s) };
}
const openable = computed(() => model.value.sections.filter(saysMore));
const allOpen = computed(() => openable.value.every(isOpen));
function toggleAll() {
  const to = !allOpen.value;
  opened.value = Object.fromEntries(openable.value.map((s) => [sectionKey(s), to]));
}

/// What the page says where it has nobody to show.
const nothing = computed(() => {
  const s = subject.value;
  if (model.value.mine || model.value.sections.length > 0) return null;
  switch (s.kind) {
    case "handle":
      return `No source says anything more about ${handleValue(s.handle)}.`;
    case "contact":
      return asked.value ? "This contact is no longer in your contacts." : null;
    case "page":
      return asked.value ? "No source has this card any more." : null;
  }
});

/// The photos that would not load: a source's photo the server answers
/// 404 for, its bytes not (or no longer) held. Each is no photo, so the
/// card never draws a broken image.
const unloadable = ref<Set<string>>(new Set());
function photoFailed(ev: Event) {
  const src = (ev.target as HTMLImageElement).getAttribute("src");
  if (src) unloadable.value = new Set([...unloadable.value, src]);
}

function photoOf(c: NormalizedContact): string | null {
  const url = c.photo_url ?? null;
  return url && !unloadable.value.has(url) ? url : null;
}

const headPhoto = computed(() => {
  void version.value;
  const m = model.value;
  return (
    (m.mine && photoOf(m.mine)) || m.sections.map((s) => photoOf(s.contact)).find(Boolean) || null
  );
});
</script>
<template>
  <div class="person" @click="onClick" @dblclick="onDblClick" @contextmenu="onContextMenu">
    <header class="person-head">
      <img
        v-if="headPhoto"
        class="person-head-photo"
        :src="headPhoto"
        alt=""
        @error="photoFailed"
      />
      <div class="person-head-text">
        <div class="person-title">
          <form v-if="renaming" @submit.prevent="rename">
            <input
              ref="nameInput"
              v-model="typedName"
              class="person-input person-rename"
              aria-label="Name"
              @keydown.esc="renaming = false"
              @blur="rename"
            />
          </form>
          <h1 v-else class="person-name" :ref="(el) => drawHeading(el, version)"></h1>
          <button
            v-if="model.mine && !renaming"
            type="button"
            class="person-link"
            :disabled="busy"
            @click.stop="startRename"
          >
            Rename
          </button>
        </div>
        <p v-if="model.mine || model.sharedBy.length || canAdd" class="person-about">
          <template v-if="model.sharedBy.length">
            Shared by {{ model.sharedBy.length }} of your contacts
          </template>
          <template v-else-if="model.mine">In your contacts</template>
          <template v-else>Not in your contacts</template>
        </p>
        <ul v-if="model.sharedBy.length" class="person-shared" aria-label="Who has it">
          <li
            v-for="c in model.sharedBy"
            :key="c.key"
            :ref="(el) => drawContact(el, c, version)"
          ></li>
        </ul>
        <div class="person-actions">
          <button
            v-if="canAdd"
            ref="addButton"
            type="button"
            class="person-button"
            :disabled="busy || box !== null"
            @click.stop="openBox('onto-a-contact')"
          >
            Add to a contact…
          </button>
          <button
            v-if="model.mine"
            type="button"
            class="person-button"
            :disabled="busy || box !== null"
            @click.stop="openBox('onto-this-one')"
          >
            Add to {{ nameOf(model.mine) }}…
          </button>
          <button
            v-if="everythingQuery"
            type="button"
            class="person-button"
            @click.stop="everything()"
          >
            Everything with them
          </button>
          <button
            v-if="model.mine"
            type="button"
            class="person-button"
            title="This is me, Delete contact…"
            aria-label="More for this contact"
            :disabled="busy"
            @click.stop="openPageMenu"
          >
            ⋯
          </button>
        </div>
        <div v-if="box" class="person-box">
          <ul
            v-if="box === 'onto-a-contact' && offered.length"
            class="person-offers"
            aria-label="Handles to add"
          >
            <li v-for="o in offered" :key="o.handle">
              <input
                type="checkbox"
                :aria-label="o.shown"
                :checked="isTicked(o)"
                :disabled="busy"
                @change="tick(o, $event)"
              />
              <span
                class="person-chip"
                :ref="(el) => drawInto(el, o.handle, o.shown, version)"
              ></span>
              <span v-if="o.label" class="person-muted">{{ o.label }}</span>
              <span class="person-muted">{{ offerNote(o, sourceLabel) }}</span>
              <span
                v-if="o.owners.length && isTicked(o)"
                class="person-held"
                role="radiogroup"
                :aria-label="`${o.shown}: ${offerNote(o, sourceLabel)}`"
              >
                <label>
                  <input
                    type="radio"
                    :name="`held-${o.handle}`"
                    :checked="whenHeld(o) === 'share'"
                    :disabled="busy"
                    @change="holdAs(o, 'share')"
                  />
                  Keep it on both
                </label>
                <label>
                  <input
                    type="radio"
                    :name="`held-${o.handle}`"
                    :checked="whenHeld(o) === 'move'"
                    :disabled="busy"
                    @change="holdAs(o, 'move')"
                  />
                  Move it here
                </label>
              </span>
            </li>
          </ul>
          <p
            v-if="box === 'onto-a-contact' && offered.length && !ticked.length"
            class="person-muted"
          >
            Tick at least one handle to add.
          </p>
          <PickBox
            :key="box"
            v-model:query="query"
            :label="
              box === 'onto-a-contact' ? 'Which contact?' : 'A handle, or another of your contacts'
            "
            :options="answered.options"
            :ready="boxReady"
            :disabled="
              busy || (box === 'onto-a-contact' && offered.length > 0 && ticked.length === 0)
            "
            @pick="onPick"
            @close="box = null"
          />
        </div>
        <p v-if="error" class="person-error">{{ error }}</p>
      </div>
    </header>

    <section v-if="aboutHere.length" class="person-part" aria-label="Suggested">
      <h2 class="person-part-name">Suggested</h2>
      <SuggestionItem
        v-for="x in aboutHere"
        :key="x.subject"
        :suggestion="x"
        :busy="busy"
        @yes="answerSuggestion(x, true)"
        @no="answerSuggestion(x, false)"
      />
    </section>

    <section v-if="model.mine" class="person-part person-mine" aria-label="Handles">
      <h2 class="person-part-name">Handles</h2>
      <ul class="person-handles">
        <li v-for="h in model.mine.handles" :key="h.value">
          <span
            v-if="h.handle"
            class="person-chip"
            :ref="(el) => drawInto(el, h.handle!, shownValue(h), version)"
          ></span>
          <span v-else>{{ h.value }}</span>
          <span v-if="h.label" class="person-muted">{{ h.label }}</span>
          <label v-if="h.handle && h.stopped_working_by" class="person-muted">
            stopped working by
            <input
              class="person-input person-date"
              :disabled="busy"
              :value="h.stopped_working_by"
              size="10"
              title="2019, 2019-06 or 2019-06-14; empty when it works again"
              @change="
                setStopped(h.handle, ($event.target as HTMLInputElement).value.trim() || null)
              "
            />
          </label>
          <span v-if="othersNamed(h.handle)" class="person-muted">
            shared with {{ othersNamed(h.handle) }}
          </span>
          <button
            v-if="h.handle"
            type="button"
            class="person-link"
            :aria-label="`Remove ${named(h.handle, shownValue(h))} from ${nameOf(model.mine)}`"
            :title="`Remove from ${nameOf(model.mine)}`"
            :disabled="busy"
            @click.stop="removeHandle(h.handle)"
          >
            Remove
          </button>
          <button
            v-if="h.handle"
            type="button"
            class="person-link"
            :class="{ 'person-on-point': !h.stopped_working_by }"
            :aria-label="`${named(h.handle, shownValue(h))} ${h.stopped_working_by ? 'works again' : 'no longer works'}`"
            :title="
              h.stopped_working_by
                ? 'Take the date off'
                : 'An old address or number: still theirs in what it wrote, and marked as old'
            "
            :disabled="busy"
            @click.stop="setStopped(h.handle, h.stopped_working_by ? null : todayPartialDate())"
          >
            {{ h.stopped_working_by ? "Works again" : "No longer works" }}
          </button>
        </li>
      </ul>
      <p v-if="model.mine.handles.length === 0" class="person-muted">
        None yet, so no search finds what they wrote.
      </p>
      <p v-if="removed" class="person-muted" role="status">
        Removed {{ removed.shown }} from {{ nameOf(model.mine) }}.
        <button type="button" class="person-link" :disabled="busy" @click.stop="undoRemove">
          Undo
        </button>
      </p>
      <div v-if="also.length" class="person-also" role="group" aria-label="Also theirs">
        <p class="person-muted">Your sources say these are theirs too:</p>
        <ul class="person-handles">
          <li v-for="h in also" :key="h.handle">
            <span
              class="person-chip"
              :ref="(el) => drawInto(el, h.handle, h.shown, version)"
            ></span>
            <span v-if="h.label" class="person-muted">{{ h.label }}</span>
            <span class="person-muted">{{ h.sources.map(sourceLabel).join(", ") }}</span>
            <button
              type="button"
              class="person-link"
              :aria-label="`Add ${named(h.handle, h.shown)} to ${nameOf(model.mine)}`"
              :title="`Add to ${nameOf(model.mine)}`"
              :disabled="busy"
              @click.stop="addAlso(h)"
            >
              Add
            </button>
          </li>
        </ul>
      </div>
      <div v-if="labels.length" class="person-labels" role="group" aria-label="Labels">
        <span v-for="l in labels" :key="l.annotation_uuid" class="person-label">
          {{ labelText(l.label_path ?? []) }}
        </span>
      </div>
      <dl v-if="saved.length" class="person-lines">
        <template v-for="line in saved" :key="line.label + line.value">
          <dt>{{ line.label }}</dt>
          <dd>{{ line.value }}</dd>
        </template>
      </dl>
    </section>

    <section v-if="model.sections.length" class="person-part" aria-label="In your sources">
      <h2 class="person-part-name">
        In your sources
        <button
          v-if="openable.length > 1"
          type="button"
          class="person-link"
          @click.stop="toggleAll"
        >
          {{ allOpen ? "Close all" : "Open all" }}
        </button>
      </h2>
      <section
        v-for="s in model.sections"
        :key="sectionKey(s)"
        class="person-section"
        :class="{ 'person-seen-here': s.seenHere }"
        :aria-label="sourceLabel(s.sourceId)"
      >
        <div class="person-source">
          <button
            type="button"
            class="person-toggle"
            :class="{ 'person-toggle-none': !saysMore(s) }"
            :disabled="!saysMore(s)"
            :aria-expanded="isOpen(s)"
            :aria-label="`What ${sourceLabel(s.sourceId)} says`"
            @click.stop="toggle(s)"
          >
            {{ isOpen(s) ? "▾" : "▸" }}
          </button>
          <EntityChip
            :entry="{ kind: 'group', id: s.sourceId }"
            :shown="s.sourceId"
            quiet
            :open-card="(source) => props.ctx.host.open(source)"
          />
          <span class="person-record-name">{{ nameOf(s.contact) }}</span>
          <span v-if="s.seenHere" class="person-badge">seen here</span>
          <span v-if="s.sameDigits.length" class="person-badge">same digits</span>
          <span v-if="readableVia(s).length" class="person-via">
            via {{ readableVia(s).join(", ") }}
          </span>
          <span v-if="wroteText(s.contact, formatStamp)" class="person-via">
            {{ wroteText(s.contact, formatStamp) }}
          </span>
          <button
            v-if="everythingQuery"
            type="button"
            class="person-link"
            :aria-label="`Show all with them in ${sourceLabel(s.sourceId)}`"
            @click.stop="everything(s.sourceId)"
          >
            Show all
          </button>
        </div>
        <div v-if="isOpen(s)" class="person-record">
          <img
            v-if="photoOf(s.contact)"
            class="person-photo"
            :src="photoOf(s.contact)!"
            alt=""
            @error="photoFailed"
          />
          <div>
            <ul class="person-handles">
              <li v-for="h in s.contact.handles" :key="h.value">
                <span
                  v-if="h.handle"
                  class="person-chip"
                  :ref="(el) => drawInto(el, h.handle!, shownValue(h), version)"
                ></span>
                <span v-else>{{ h.value }}</span>
                <span v-if="h.label" class="person-muted">{{ h.label }}</span>
                <span v-if="!h.handle && numbersLike(h.value)" class="person-muted">
                  same digits as {{ numbersLike(h.value) }}
                </span>
                <span v-if="stateOf(h.handle) === 'other'" class="person-muted">
                  on {{ othersNamed(h.handle) }}
                </span>
              </li>
            </ul>
            <dl v-if="sectionLines(s.contact).length" class="person-lines">
              <template v-for="line in sectionLines(s.contact)" :key="line.label + line.value">
                <dt>{{ line.label }}</dt>
                <dd>{{ line.value }}</dd>
              </template>
            </dl>
          </div>
        </div>
      </section>
    </section>

    <p v-if="nothing" class="person-muted person-empty">{{ nothing }}</p>
    <ChipMenu
      v-if="pageMenu"
      :entries="pageMenu.entries"
      :x="pageMenu.x"
      :y="pageMenu.y"
      @pick="onPageMenuPick"
      @close="pageMenu = null"
    />
    <ChipMenu
      v-if="menu"
      :entries="menu.entries"
      :x="menu.x"
      :y="menu.y"
      @pick="onMenuPick"
      @close="menu = null"
    />
  </div>
</template>

<style>
.person {
  height: 100%;
  overflow-y: auto;
  padding: 0.75rem 1rem;
  box-sizing: border-box;
  font-size: var(--datalib-font-size);
  color: var(--datalib-fg);
  background: var(--datalib-bg);
}
.person-head {
  display: flex;
  gap: 0.9rem;
  align-items: flex-start;
  margin-bottom: 0.75rem;
}
.person-head-photo {
  width: 64px;
  height: 64px;
  border-radius: 50%;
  object-fit: cover;
  flex-shrink: 0;
}
.person-head-text {
  min-width: 0;
}
.person-name {
  margin: 0;
  font-size: 1.3em;
  font-weight: 600;
}
.person-about {
  display: flex;
  align-items: center;
  gap: 0.3rem;
}
.person-about,
.person-muted {
  margin: 0.1rem 0 0;
  color: var(--datalib-muted);
}
.person-title {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.6rem;
}
.person-rename {
  font-size: 1.3em;
}
.person-link {
  font: inherit;
  font-size: var(--datalib-font-size-small);
  padding: 0;
  border: none;
  background: none;
  color: var(--datalib-accent);
  cursor: pointer;
}
.person-link:hover:not(:disabled) {
  text-decoration: underline;
}
.person-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
  margin-top: 0.5rem;
}
.person-offers {
  margin: 0.5rem 0 0;
  padding: 0;
  list-style: none;
}
.person-offers li {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.35rem;
}
.person-offers li + li {
  margin-top: 0.15rem;
}
.person-held {
  display: inline-flex;
  gap: 0.6rem;
}
.person-held label {
  display: inline-flex;
  align-items: center;
  gap: 0.2rem;
}
.person-shared {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
  margin: 0.5rem 0 0;
  padding: 0;
  list-style: none;
}
.person-button {
  font: inherit;
  padding: 0.2rem 0.6rem;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-surface);
  color: var(--datalib-fg);
  cursor: pointer;
}
.person-button:hover:not(:disabled) {
  background: var(--datalib-hover);
}
.person-input {
  font: inherit;
  padding: 0.2rem 0.4rem;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-input-bg);
  color: var(--datalib-fg);
}
.person-error {
  color: var(--datalib-error-fg);
}
.person-labels {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.3rem;
  margin-top: 0.45rem;
}
.person-label {
  display: inline-flex;
  align-items: center;
  gap: 0.15rem;
  padding: 0 0.5rem;
  border: 1px solid var(--datalib-border);
  border-radius: 999px;
  background: var(--datalib-surface);
}
.person-part {
  border-top: 1px solid var(--datalib-border-soft);
  padding: 0.6rem 0;
}
.person-part-name {
  display: flex;
  align-items: baseline;
  gap: 0.6rem;
  margin: 0 0 0.35rem;
  font-size: 1em;
  font-weight: 600;
}
.person-also {
  margin-top: 0.5rem;
}
.person-section {
  padding: 0.15rem 0;
}
.person-seen-here {
  border-left: 3px solid var(--datalib-accent);
  padding-left: 0.4rem;
}
.person-source {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0 0.5rem;
}
.person-toggle {
  width: 1.2rem;
  padding: 0;
  border: none;
  background: none;
  color: var(--datalib-muted);
  cursor: pointer;
}
.person-toggle-none {
  visibility: hidden;
}
.person-via {
  font-weight: normal;
  font-size: var(--datalib-font-size-small);
  color: var(--datalib-muted);
}
.person-handles li + li {
  margin-top: 0.15rem;
}
.person-badge {
  font-weight: normal;
  font-size: var(--datalib-font-size-small);
  color: var(--datalib-accent);
}
.person-record {
  display: flex;
  gap: 0.6rem;
  align-items: flex-start;
  margin: 0.2rem 0 0.5rem 1.7rem;
}
.person-photo {
  width: 48px;
  height: 48px;
  border-radius: 50%;
  object-fit: cover;
}
.person-handles {
  list-style: none;
  margin: 0.2rem 0 0;
  padding: 0;
}
.person-handles li {
  display: flex;
  align-items: center;
  gap: 0.35rem;
}
/* A rare thing to say, once per handle: shown on the row you point at. */
@media (hover: hover) {
  .person-handles li:not(:hover, :focus-within) .person-on-point {
    opacity: 0;
  }
}
.person-date {
  width: 6.5rem;
  padding: 0 0.3rem;
}
.person-lines {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 0.15rem 0.75rem;
  margin: 0.4rem 0 0;
}
.person-lines dt {
  color: var(--datalib-muted);
}
.person-lines dd {
  margin: 0;
}
.person-empty {
  margin-top: 0.75rem;
}
</style>
