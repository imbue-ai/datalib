<script setup lang="ts">
// The search as a list: each result with the words that were typed
// marked. A click opens the result where the browser puts it: in this
// pane, or the one it feeds. The strip at a row's right edge and ⌥-click
// open it in a pane beside; ⌘ and Shift select more and open nothing
// (grid/listSelection.ts). One of the Search card's two views
// (GridCard.ce.vue hosts it and owns the query, the selection and the
// menu); the other is the table.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useTemplateRef, watch } from "vue";
import type { SearchResponse, SearchRow } from "@/api";
import { useApi } from "@/cards/cardApi";
import type { CardCtx } from "./types";
import { oneAtATime, subscribeLive } from "@/live";
import { iconUrl } from "@/config/icons";
import { ensureFrontend } from "./frontendRegistry";
import { thumbnailUrl } from "./photos";
import { markWords, titleWithin } from "./search";
import { countOf } from "./placesMap";
import { datesInText, listDateText } from "./dates";
import { contactPageCell, contactPages } from "./contactPages";
import { nameInText, people, peopleTitle } from "./contacts";
import { contactPageFromUri, handleFromUri } from "./chipLinks";
import { nodeCopyText, nodes } from "./nodeChip";
import { endWait, startWait, type Wait } from "@/telemetry";
import { formatBytes } from "@/config/bytes";
import {
  asking,
  firstWindow,
  nextFetch,
  withoutPage,
  withPage,
  type Page,
  type PagedWindow,
} from "@/grid/pagedWindow";
import { writeNode } from "@/uri";
import { sortsBySize } from "@/grid/searchSort";
import { tabLeavesRows } from "@/grid/rowIdioms";
import { clickInList, keyInList, onlyPick, type ListPicks } from "@/grid/listSelection";
import { copyToClipboard } from "@/clipboard";
import { outsideLink } from "@/outsideLink";
import { openRow, subjectOf } from "./rowCard";
import { noteHow } from "./openHow";
import { chipElAt } from "./chipActions";
import { startDrag } from "./nodeDrag";
import { saidInShort } from "./annotateMany";
import { canAnnotate, said } from "./annotating";

const props = defineProps<{
  ctx: CardCtx;
  // The query to show results for: the host's, once typing has paused.
  query: string;
  // The order the host asks for; null for the search's own.
  sort: string | null;
  // The name of the place the search is held to, which a result's own name
  // may only repeat.
  within?: string | null;
  // What is selected, shared with the table, and the one of them last picked.
  selected: ReadonlySet<string>;
  current: string | null;
}>();
const emit = defineEmits<{
  // A new search's answer: what it said beyond its rows, and which rows it
  // holds, for what of the selection is still in it.
  answered: [
    answer: {
      echo: SearchResponse["query_echo"];
      q: string;
      sort: string | null;
      holds: (id: string) => boolean;
      whole: boolean;
      current: () => boolean;
    },
  ];
  select: [picks: ListPicks];
  // The rows selected among those held, whenever they change.
  picked: [rows: SearchRow[]];
  // A right-click on `row`, about `targets`.
  menu: [row: SearchRow, targets: SearchRow[], e: MouseEvent];
  "open-tab": [row: SearchRow];
}>();
const api = useApi();

const PAGE = 50;

const results = ref<SearchRow[]>([]);
const total = ref(0);
const nextOffset = ref<number | null>(null);
/// The rows held, a prefix of the search's, as the table holds its own.
let win: PagedWindow<SearchRow, number> | null = null;
const notice = ref<string | null>(null);
const loading = ref(false);
// The query the results on screen answer; null before the first answer.
const shownQuery = ref<string | null>(null);
// The results on screen are another search's: the one asked for has none.
const showingStale = computed(
  () => notice.value !== null && results.value.length > 0 && shownQuery.value !== props.query,
);
// That query with the order it was answered in.
let answered: string | null = null;
const keyNow = () => `${props.sort ?? ""}\u0000${props.query}`;
const pageOf = (r: SearchResponse): Page<SearchRow, number> => ({
  rows: r.rows,
  next: r.next_offset,
  total: r.total,
  at: r.at ?? null,
});
const now = Date.now();

let inflight: AbortController | null = null;

/// The person's wait for an answer not yet on screen, as the table
/// times its own (GridCard.ce.vue).
let wait: Wait | null = startWait("open");

function report(q: string, outcome: "rows" | "refused" | "failed", more = {}) {
  if (!wait) return;
  endWait("search_answered", wait, {
    card: props.ctx.cardId,
    card_type: props.ctx.cardType,
    view: "list",
    q,
    sort: props.sort,
    outcome,
    ...more,
  });
  wait = null;
}

/// Ask for the first page, or, when the index moved under the rows on
/// screen, for as many as are held and through the picked one, so nobody
/// loses their place.
async function run(keepPick = false, seek = false) {
  if (!keepPick) wait ??= startWait("search");
  inflight?.abort();
  const ctrl = new AbortController();
  inflight = ctrl;
  const q = props.query;
  const key = keyNow();
  const again = keepPick && answered === key;
  loading.value = true;
  try {
    const page: SearchResponse = await api.fetchSearch(
      q,
      again ? Math.max(PAGE, results.value.length) : PAGE,
      ctrl.signal,
      { toast: false },
      { sort: props.sort, through: again || seek ? props.current : null },
    );
    if (ctrl.signal.aborted) return;
    const echo = page.query_echo;
    notice.value =
      page.refused?.[0] ??
      (echo?.search_index_missing
        ? "Nothing has been indexed for search yet, so there is nothing to match your words against. Sync a source first."
        : (echo?.search_error ?? null));
    // A query the search cannot read yet leaves the last results up.
    if (page.refused?.length) return report(q, "refused");
    win = firstWindow(pageOf(page));
    results.value = win.rows;
    total.value = page.total;
    nextOffset.value = win.next;
    shownQuery.value = q;
    answered = key;
    if (!again) {
      const { rows, next } = win;
      const sort = props.sort;
      emit("answered", {
        echo,
        q,
        sort,
        holds: (id) => rows.some((r) => r.uuid === id),
        whole: next === null,
        current: () => answered === key,
      });
      rowsEl.value?.scrollTo({ top: 0 });
      if (seek) void nextTick(showCurrent);
    }
    report(q, "rows", { rows: page.rows.length, total: page.total });
    // The observer speaks only when the end comes or goes; a first page
    // too short to push it out of view would otherwise wait for a scroll.
    void nextTick(readOnIfNearEnd);
  } catch (e) {
    if (!ctrl.signal.aborted) {
      notice.value = (e as Error).message;
      report(q, "failed");
    }
  } finally {
    if (inflight === ctrl) loading.value = false;
  }
}

// The page on its way, so a second ask while it is out waits for it.
let moreOut: Promise<void> | null = null;
const loadingMore = ref(false);

function more(): Promise<void> {
  if (moreOut) return moreOut;
  const fetch = win && nextFetch(win, win.rows.length, PAGE);
  if (!win || !fetch) return Promise.resolve();
  win = asking(win, fetch);
  loadingMore.value = true;
  moreOut = fetchMore(fetch).finally(() => {
    moreOut = null;
    loadingMore.value = false;
    // A list shorter than its box still shows its end: read on.
    void nextTick(readOnIfNearEnd);
  });
  return moreOut;
}

async function fetchMore(fetch: { from: number; limit: number }) {
  const key = keyNow();
  try {
    const page = await api.fetchSearch(
      props.query,
      fetch.limit,
      undefined,
      {},
      { offset: fetch.from, sort: props.sort },
    );
    // A page of a search since replaced lines up with nothing on screen.
    if (key !== keyNow() || !win) return;
    const next = withPage(win, fetch.from, pageOf(page));
    if (next === "moved") return void run(true);
    win = next;
    results.value = win.rows;
    total.value = page.total;
    nextOffset.value = win.next;
  } catch (e) {
    notice.value = (e as Error).message;
    if (win) win = withoutPage(win, fetch.from);
  }
}

watch(
  () => [props.query, props.sort] as const,
  () => {
    if (keyNow() !== answered) void run();
  },
);

// ── Opening what is picked, in the tab's view.

// Arrowing down the list opens each result it stops on, once it stops.
const SETTLE_MS = 120;
let opening: ReturnType<typeof setTimeout> | undefined;

function openPicked(row: SearchRow) {
  clearTimeout(opening);
  void openRow(row, (source) => props.ctx.host.open(source));
}

// ── What is selected.

const order = computed(() => results.value.map((r) => r.uuid));

/// The row picked is the one Enter opens and the keyboard is on: the last
/// one picked, else the first selected here, else what the place opens with.
const picks = computed((): ListPicks => {
  const here = order.value.filter((id) => props.selected.has(id));
  const current = props.current !== null && here.includes(props.current) ? props.current : here[0];
  return { ids: props.selected, current: current ?? null, anchor: anchor.value };
});
const anchor = ref<string | null>(null);
const currentRow = computed(() => results.value.find((r) => r.uuid === picks.value.current));
const pickedRows = computed(() => results.value.filter((r) => picks.value.ids.has(r.uuid)));
watch(pickedRows, (rows) => emit("picked", rows));

function select(next: ListPicks) {
  anchor.value = next.anchor;
  emit("select", next);
}

function openBeside(row: SearchRow) {
  select(onlyPick(row.uuid));
  clearTimeout(opening);
  void openRow(row, (source) => {
    noteHow("beside");
    props.ctx.host.open(source);
  });
}

/// ⌘, Ctrl and Shift only select, as in Mail; ⌥ opens beside, as anywhere.
function onRowClick(e: MouseEvent, row: SearchRow) {
  select(clickInList(picks.value, order.value, row.uuid, e));
  if (e.metaKey || e.ctrlKey || e.shiftKey) clearTimeout(opening);
  else openPicked(row);
}

function onRowAux(e: MouseEvent, row: SearchRow) {
  if (e.button !== 1) return;
  e.preventDefault();
  emit("open-tab", row);
}

/// What an act on `row` is about: the selection when the row is in it,
/// else the row alone, and the selection stays as it is.
function aimedAt(row: SearchRow): SearchRow[] {
  return picks.value.ids.has(row.uuid) ? pickedRows.value : [row];
}

function onRowDrag(e: DragEvent, row: SearchRow) {
  // A chip in a result not selected drags alone, as the link it is.
  if (chipElAt(e.target) && !picks.value.ids.has(row.uuid)) return;
  startDrag(e, aimedAt(row).map(subjectOf));
}

function copyPicked() {
  const lines = pickedRows.value.map((r) => {
    const { target, name } = subjectOf(r);
    return nodeCopyText(outsideLink(target), name ?? target);
  });
  void copyToClipboard(lines.join("\n"));
}

/// A photo's row leads with its picture rather than its source's mark.
function tileOf(row: SearchRow): { src: string; picture: boolean } | null {
  const picture = row.image ? thumbnailUrl(row.image) : null;
  if (picture) return { src: picture, picture: true };
  const mark = iconUrl(row.source_ref?.icon);
  return mark ? { src: mark, picture: false } : null;
}

// The list is one stop for Tab, on the picked result; the arrows move
// the pick, and Enter opens it, as they do in the table. Tab from a
// result focuses one of these zero-size stops either side of the list,
// and the browser's own Tab goes on from there, past the chips in the
// results below it.
const beforeList = useTemplateRef<HTMLElement>("beforeList");
const afterList = useTemplateRef<HTMLElement>("afterList");

function onListKey(e: KeyboardEvent) {
  if (!(e.target as Element | null)?.closest?.(".sc-result")) return;
  const exit = tabLeavesRows(e);
  if (exit) return void (exit === "after" ? afterList : beforeList).value?.focus();
  const mod = e.metaKey || e.ctrlKey;
  if (e.key === "Enter" && !mod && !e.altKey && !e.shiftKey) {
    if (!currentRow.value) return;
    e.preventDefault();
    openPicked(currentRow.value);
    return;
  }
  if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "c") {
    if (pickedRows.value.length === 0) return;
    e.preventDefault();
    copyPicked();
    return;
  }
  const was = picks.value;
  const next = keyInList(was, order.value, e);
  if (!next) return;
  e.preventDefault();
  const atEnd = e.key === "ArrowDown" && next.current === was.current && !e.shiftKey;
  if (atEnd && was.ids.size < 2 && nextOffset.value != null) {
    const at = order.value.indexOf(was.current ?? "");
    void more().then(() => order.value[at + 1] && go(onlyPick(order.value[at + 1]!)));
    return;
  }
  go(next, !e.shiftKey && !mod);
}

/// Takes the keyboard to what `next` picks, and opens it once the arrows
/// stop when `open`, unless it would take the place of this list.
function go(next: ListPicks, open = true) {
  select(next);
  clearTimeout(opening);
  const row = open && props.ctx.host.feeds() && results.value.find((r) => r.uuid === next.current);
  if (row) opening = setTimeout(() => openPicked(row), SETTLE_MS);
  void nextTick(() => {
    const el = rowOf(next.current);
    el?.focus();
    el?.scrollIntoView({ block: "nearest" });
  });
}

function rowOf(id: string | null): HTMLElement | undefined {
  return rowsEl.value?.querySelectorAll<HTMLElement>(".sc-result")[order.value.indexOf(id ?? "")];
}
function showCurrent() {
  rowOf(picks.value.current)?.scrollIntoView({ block: "nearest" });
}

/// Tab into the list from outside lands on the picked result, not on
/// a chip in one (a chip is a link, so the browser stops on each).
function onListFocus(e: FocusEvent) {
  const el = e.target as HTMLElement;
  const inResult = el.closest?.(".sc-result") && !el.classList.contains("sc-result");
  if (!inResult || !el.matches(":focus-visible")) return;
  (rowOf(picks.value.current) ?? rowOf(order.value[0] ?? null))?.focus();
}

function titled(row: SearchRow) {
  return titleWithin(
    {
      name: row.name ?? row.above.at(-1)?.name ?? "",
      author: row.author,
      snippet: row.snippet,
      kind: row.kind,
    },
    props.within ?? null,
  );
}

// A contact's row is titled by its chip: the photo and the name your
// contacts give them. `people` answering redraws it.
const peopleAnswered = ref(0);
const stopPeople = people.subscribe(() => peopleAnswered.value++);
const stopPages = contactPages.subscribe(() => peopleAnswered.value++);
const stopNodes = nodes.subscribe(() => peopleAnswered.value++);

/// Who a row is titled by: a contact's own row by the contact, a
/// conversation named after its people by them, and so is a message in
/// one; empty for a row titled by its name.
function titlePeople(row: SearchRow): { handle: string; shownAs: string }[] {
  if (titled(row).repeats) return [];
  const contact = row.contact_ref ? handleFromUri(row.contact_ref.id) : null;
  if (contact) return [{ handle: contact, shownAs: row.contact_ref!.label }];
  if (!row.name) return conversationPeople(row);
  return (row.name_ref ?? []).flatMap((p) => {
    const handle = handleFromUri(p.id);
    return handle ? [{ handle, shownAs: p.label }] : [];
  });
}

/// Who the conversation a message is in is named after, once `nodes` has
/// answered; empty where one of them has no handle to draw a chip by.
function conversationPeople(row: SearchRow): { handle: string; shownAs: string }[] {
  const conversation = row.above.at(-1);
  if (!conversation) return [];
  const named = nodes.lookup(writeNode(conversation.uuid))?.people ?? [];
  const chips = named.flatMap((p) => (p.handle ? [{ handle: p.handle, shownAs: p.shown }] : []));
  return chips.length === named.length ? chips : [];
}

/// The page a contact's own row is titled by, where its card has no handle.
function titlePage(row: SearchRow): string | null {
  return row.contact_ref && !titled(row).repeats ? contactPageFromUri(row.contact_ref.id) : null;
}

function titledByChip(row: SearchRow): boolean {
  void peopleAnswered.value;
  return titlePeople(row).length > 0 || titlePage(row) !== null;
}

function drawTitle(el: unknown, row: SearchRow) {
  if (!(el instanceof HTMLElement)) return;
  const page = titlePage(row);
  const named = titlePeople(row);
  if (!page && named.length === 0) return;
  const title = page
    ? contactPageCell(page, row.contact_ref!.label, contactPages.lookup(page))
    : peopleTitle(named);
  // The row is picked by a click anywhere on it, the chips included; a
  // chip's href is for a copy, never to be followed from here.
  title.addEventListener("click", (e) => e.preventDefault());
  el.replaceChildren(title);
}

/// Who wrote it, as your contacts name them.
function authorOf(row: SearchRow): string {
  void peopleAnswered.value;
  const handle = row.author_ref && handleFromUri(row.author_ref.id);
  return handle ? nameInText(handle, row.author) : row.author;
}

// What a person said of each result, drawn with its source.
const saidAnswered = ref(0);
const stopSaid = said.subscribe(() => saidAnswered.value++);
function saidOf(row: SearchRow): string {
  void saidAnswered.value;
  return canAnnotate() ? saidInShort(said.lookup(subjectOf(row).target)) : "";
}

function when(iso: string | null): string {
  return iso ? listDateText(iso, now) : "";
}

const listEl = useTemplateRef<HTMLDivElement>("listEl");
const rowsEl = useTemplateRef<HTMLUListElement>("rowsEl");

// The next page is asked for as the end of the list nears the bottom of
// its box, a few screens early so a steady scroll rarely waits on it.
const endEl = useTemplateRef<HTMLLIElement>("endEl");
const READ_AHEAD_PX = 600;
let endObserver: IntersectionObserver | null = null;

/// Measured, not the observer's last word, which lags rows just added.
function readOnIfNearEnd() {
  const el = rowsEl.value;
  if (!el || el.clientHeight === 0) return;
  if (el.scrollHeight - el.scrollTop - el.clientHeight < READ_AHEAD_PX) void more();
}
const refresh = oneAtATime(() => run(true));
let stop: (() => void) | null = null;
onMounted(() => {
  // Which applet serves pictures is in the frontend manifest; a row's
  // thumbnail waits for it.
  void ensureFrontend();
  void run();
  if (rowsEl.value && endEl.value && typeof IntersectionObserver !== "undefined") {
    endObserver = new IntersectionObserver(
      ([e]) => {
        if (e.isIntersecting) void more();
      },
      { root: rowsEl.value, rootMargin: `0px 0px ${READ_AHEAD_PX}px 0px` },
    );
    endObserver.observe(endEl.value);
  }
  stop = subscribeLive(
    {
      root: (e) => {
        if (e.kind === "index_changed") refresh();
      },
      resync: refresh,
    },
    { onScreen: listEl.value ?? undefined },
  );
});
onBeforeUnmount(() => {
  endObserver?.disconnect();
  stop?.();
  stopPeople();
  stopPages();
  stopSaid();
  stopNodes();
  inflight?.abort();
  clearTimeout(opening);
});
</script>

<template>
  <div ref="listEl" class="sc">
    <div class="sc-bar">
      <p class="sc-count" aria-live="polite" data-testid="search-list-count">
        {{ loading ? "Searching…" : showingStale ? "" : countOf(total, "result")
        }}<template v-if="pickedRows.length > 1"> · {{ pickedRows.length }} selected</template>
      </p>
      <slot />
    </div>
    <p v-if="notice" class="sc-notice" role="status">
      {{ notice }}
      <span v-if="showingStale" class="sc-notice-stale"
        >The results below are from the previous search.</span
      >
    </p>

    <div class="sc-main" :data-shown-query="shownQuery">
      <span ref="beforeList" class="sc-edge" tabindex="-1" />
      <ul
        ref="rowsEl"
        class="sc-list"
        :class="{ 'sc-list--stale': showingStale }"
        role="listbox"
        aria-multiselectable="true"
        aria-label="Results"
        @keydown="onListKey"
        @focusin="onListFocus"
      >
        <li
          v-for="r in results"
          :key="r.uuid"
          class="sc-result"
          :class="{ 'is-picked': picks.ids.has(r.uuid), 'is-deleted': r.deleted_upstream_at_utc }"
          role="option"
          :data-uuid="r.uuid"
          :aria-selected="picks.ids.has(r.uuid)"
          :tabindex="(currentRow ?? results[0])?.uuid === r.uuid ? 0 : -1"
          draggable="true"
          @click="onRowClick($event, r)"
          @auxclick="onRowAux($event, r)"
          @contextmenu.prevent="emit('menu', r, aimedAt(r), $event)"
          @dragstart="onRowDrag($event, r)"
        >
          <img
            v-if="tileOf(r)"
            class="sc-tile"
            :class="{ 'is-picture': tileOf(r)!.picture }"
            :src="tileOf(r)!.src"
            loading="lazy"
            alt=""
          />
          <span class="sc-text">
            <span class="sc-line">
              <strong
                v-if="titledByChip(r)"
                :ref="(el) => drawTitle(el, r)"
                class="sc-title"
                :data-answered="peopleAnswered"
              />
              <strong v-else class="sc-title">{{ titled(r).title }}</strong>
              <span class="sc-when">{{ when(r.touched_at) }}</span>
            </span>
            <span class="sc-snippet"
              ><template
                v-for="(p, i) in markWords(datesInText(titled(r).snippet), shownQuery ?? '')"
                :key="i"
                ><mark v-if="p.hit">{{ p.text }}</mark
                ><template v-else>{{ p.text }}</template></template
              ></span
            >
            <span class="sc-meta">
              {{ r.source_ref?.label ?? r.source
              }}<template v-if="r.author"> · {{ authorOf(r) }}</template
              ><template v-if="sortsBySize(sort) && r.size_bytes != null">
                · {{ formatBytes(r.size_bytes) }}</template
              ><template v-if="r.deleted_upstream_at_utc"> · deleted at its source</template
              ><span v-if="saidOf(r)" class="sc-said"> · {{ saidOf(r) }}</span>
            </span>
          </span>
          <button
            type="button"
            class="sc-beside"
            tabindex="-1"
            title="Open beside this list (⌥-click)"
            aria-label="Open beside this list"
            @click.stop="openBeside(r)"
          >
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 4h18v16H3zM12 4v16" /></svg>
          </button>
        </li>
        <li ref="endEl" role="presentation" class="sc-more" data-testid="search-list-end">
          <template v-if="nextOffset != null && loadingMore">Loading more…</template>
        </li>
        <li v-if="!loading && results.length === 0 && !notice" role="presentation" class="sc-empty">
          Nothing matches. Try fewer words.
        </li>
      </ul>
      <span ref="afterList" class="sc-edge" tabindex="-1" />
    </div>
  </div>
</template>

<style scoped>
.sc {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
  font-size: var(--datalib-font-size);
  color: var(--datalib-fg);
  border: 1px solid var(--datalib-border-soft);
  border-radius: 4px;
}
.sc-bar {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px var(--datalib-pad);
  border-bottom: 1px solid var(--datalib-border-soft);
}
.sc-count {
  margin: 0;
  color: var(--datalib-muted);
}
.sc-notice {
  flex: 0 0 auto;
  margin: 0;
  padding: 6px var(--datalib-pad);
  background: var(--datalib-warn-bg);
  color: var(--datalib-warn-fg);
  border-bottom: 1px solid var(--datalib-warn-border);
}
.sc-notice-stale {
  display: block;
}
.sc-main {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
}
.sc-edge {
  width: 0;
  height: 0;
  overflow: hidden;
  outline: none;
}
.sc-list--stale {
  opacity: 0.5;
}
.sc-list {
  --sc-beside-w: 32px;
  flex: 1 1 auto;
  min-width: 0;
  margin: 0;
  padding: 0;
  list-style: none;
  overflow-y: auto;
}
.sc-result {
  position: relative;
  display: flex;
  gap: 10px;
  box-sizing: border-box;
  width: 100%;
  padding: 8px calc(var(--sc-beside-w) + 8px) 8px var(--datalib-pad);
  border-left: 3px solid transparent;
  border-bottom: 1px solid var(--datalib-border-soft);
  cursor: pointer;
  /* A Shift-click would select the text between, and a drag the text
     under it. */
  user-select: none;
  -webkit-user-select: none;
  -webkit-user-drag: element;
}
.sc-result:focus-visible {
  outline: 2px solid var(--datalib-accent);
  outline-offset: -2px;
}
.sc-result:hover {
  background: var(--datalib-hover);
}
.sc-result.is-picked {
  background: color-mix(in srgb, var(--datalib-accent) 10%, var(--datalib-bg));
  border-left-color: var(--datalib-accent);
}
/* Kept here, deleted at its source, as the Table draws it. */
.sc-result.is-deleted .sc-text {
  opacity: 0.7;
}
.sc-result.is-deleted .sc-title,
.sc-result.is-deleted .sc-snippet {
  text-decoration: line-through;
}
.sc-tile {
  flex: 0 0 auto;
  width: calc(var(--datalib-icon-size) + 4px);
  height: calc(var(--datalib-icon-size) + 4px);
}
.sc-tile.is-picture {
  width: 64px;
  height: 64px;
  object-fit: contain;
  border-radius: 3px;
}
.sc-text {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
/* Short of room, the date moves to a line of its own. */
.sc-line {
  display: flex;
  flex-wrap: wrap;
  gap: 2px 8px;
  align-items: baseline;
}
.sc-title {
  flex: 1 1 9em;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sc-when,
.sc-meta {
  flex: 0 0 auto;
  color: var(--datalib-faint);
  font-size: var(--datalib-font-size-small);
}
/* The row's whole right edge. Its room is kept while it is hidden, so no
   row changes size under the pointer. */
.sc-beside {
  position: absolute;
  inset: 0 0 0 auto;
  width: var(--sc-beside-w);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  border: none;
  border-left: 1px solid var(--datalib-border-soft);
  background: none;
  color: var(--datalib-muted);
  cursor: pointer;
  opacity: 0;
}
.sc-result:hover .sc-beside {
  opacity: 1;
}
.sc-result .sc-beside:hover {
  background: var(--datalib-accent);
  color: var(--datalib-bg);
}
.sc-beside svg {
  width: 18px;
  height: 18px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.6;
}
.sc-snippet {
  color: var(--datalib-muted);
  line-height: 1.4;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.sc-snippet mark {
  background: color-mix(in srgb, var(--datalib-warn-dot) 35%, transparent);
  color: inherit;
  border-radius: 3px;
  padding: 0 1px;
}
.sc-said {
  color: var(--datalib-fg);
}
.sc-more:empty {
  padding: 0;
}
.sc-more,
.sc-empty {
  padding: 10px var(--datalib-pad);
  color: var(--datalib-muted);
}
</style>
