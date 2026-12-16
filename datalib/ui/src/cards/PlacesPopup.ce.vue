<script setup lang="ts">
// What is at a clicked spot of the places map, over the map: the card of
// each thing there, side by side, swiped or stepped through one at a time.
// Only the card in view and the ones beside it are drawn.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import type { SearchRow } from "@/api";
import { useApi } from "./cardApi";
import { ctxInside } from "./cardInside";
import { compileCardSource } from "./cardSource";
import { noteClick } from "./openHow";
import type { PopupBox } from "./placesMap";
import { documentOfRow, openRow } from "./rowCard";
import type { CardCtx, Teardown } from "./types";

const props = defineProps<{ ctx: CardCtx; q: string; box: PopupBox }>();
const emit = defineEmits<{ close: []; search: [ev: MouseEvent] }>();
const api = useApi();

const PAGE = 24;
const rows = ref<SearchRow[]>([]);
const total = ref<number | null>(null);
const error = ref<string | null>(null);
const at = ref(0);
const root = ref<HTMLElement | null>(null);
const strip = ref<HTMLElement | null>(null);

// --- what is there ----------------------------------------------------
const stopped = new AbortController();
let nextOffset: number | null = 0;
let asking = false;

async function more() {
  if (asking || nextOffset === null) return;
  asking = true;
  try {
    const r = await api.fetchSearch(
      props.q,
      PAGE,
      stopped.signal,
      { toast: false },
      { offset: nextOffset },
    );
    rows.value.push(...r.rows);
    total.value = r.total;
    nextOffset = r.next_offset;
  } catch (e) {
    if (!stopped.signal.aborted) error.value = (e as Error).message;
  } finally {
    asking = false;
  }
}

watch(at, (n) => {
  if (n >= rows.value.length - 4) void more();
});

// --- the cards --------------------------------------------------------
const teardowns = new Map<number, Teardown>();

async function draw(n: number, el: HTMLElement) {
  const source = documentOfRow(rows.value[n]);
  if (!source) return;
  let gone = false;
  teardowns.set(n, () => (gone = true));
  try {
    const { render } = await compileCardSource(source);
    if (gone) return;
    const card = el.shadowRoot ?? el.attachShadow({ mode: "open" });
    card.replaceChildren();
    teardowns.set(n, render(card, ctxInside(props.ctx, `popup-${n}`, "documentView")));
  } catch (e) {
    error.value = (e as Error).message;
  }
}

const isDrawn = (n: number) => Math.abs(n - at.value) <= 1;

/// A ref function: the host of card `n` as it comes and goes.
function cardHost(n: number, el: unknown) {
  if (el && !teardowns.has(n)) void draw(n, el as HTMLElement);
  if (!el) {
    teardowns.get(n)?.();
    teardowns.delete(n);
  }
}

// --- moving through them ----------------------------------------------
function go(n: number, behavior: ScrollBehavior = "smooth") {
  const el = strip.value;
  if (!el || n < 0 || n >= rows.value.length) return;
  el.scrollTo({ left: n * el.clientWidth, behavior });
}

function onScroll() {
  const el = strip.value;
  if (el && el.clientWidth) at.value = Math.round(el.scrollLeft / el.clientWidth);
}

watch(
  () => props.box.width,
  () => nextTick(() => go(at.value, "instant")),
);

const typing = (t: EventTarget | undefined) =>
  t instanceof HTMLElement && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));

function onKey(e: KeyboardEvent) {
  if (e.defaultPrevented || typing(e.composedPath()[0])) return;
  if (e.key === "ArrowRight") go(at.value + 1);
  else if (e.key === "ArrowLeft") go(at.value - 1);
  else return;
  e.preventDefault();
  e.stopPropagation();
}

function open(ev: MouseEvent) {
  noteClick(ev);
  void openRow(rows.value[at.value], props.ctx.host.open);
}

const where = computed(() =>
  total.value === null
    ? "…"
    : `${(at.value + 1).toLocaleString()} of ${total.value.toLocaleString()}`,
);

const style = computed(() => ({
  left: `${props.box.left}px`,
  top: `${props.box.top}px`,
  width: `${props.box.width}px`,
  height: `${props.box.height}px`,
  "--tail": `${props.box.tail}px`,
}));

onMounted(() => {
  void more();
  root.value?.focus({ preventScroll: true });
});
onBeforeUnmount(() => {
  stopped.abort();
  for (const down of teardowns.values()) down();
  teardowns.clear();
});
</script>

<template>
  <div
    ref="root"
    class="places-popup"
    :class="`places-popup-${box.side}`"
    :style="style"
    role="dialog"
    aria-label="What is here"
    tabindex="-1"
    @keydown="onKey"
  >
    <div class="places-popup-bar">
      <!-- The steps are aria-disabled at an end, not disabled: a disabled
           button loses the keyboard, and Esc and the arrows with it. -->
      <template v-if="total !== 1">
        <button type="button" aria-label="Previous" :aria-disabled="at === 0" @click="go(at - 1)">
          ‹
        </button>
        <span class="places-popup-where">{{ where }}</span>
        <button
          type="button"
          aria-label="Next"
          :aria-disabled="at + 1 >= rows.length"
          @click="go(at + 1)"
        >
          ›
        </button>
      </template>
      <span class="places-popup-gap"></span>
      <button type="button" :disabled="!rows.length" @click="open">Open</button>
      <button
        v-if="total !== 1"
        type="button"
        title="Open the search narrowed to what is here"
        @click="emit('search', $event)"
      >
        Search these
      </button>
      <button type="button" aria-label="Close" title="Close (Esc)" @click="emit('close')">×</button>
    </div>
    <div v-if="error" class="places-popup-note places-error">{{ error }}</div>
    <div v-else-if="total === null" class="places-popup-note places-muted">loading…</div>
    <div v-else-if="total === 0" class="places-popup-note places-muted">Nothing is here now.</div>
    <div v-else ref="strip" class="places-popup-strip" @scroll.passive="onScroll">
      <div v-for="(row, n) in rows" :key="row.uuid" class="places-popup-slide">
        <template v-if="isDrawn(n)">
          <div
            v-if="documentOfRow(row)"
            :ref="(el) => cardHost(n, el)"
            class="places-popup-card"
          ></div>
          <div v-else class="places-popup-note">{{ row.name || row.snippet || "(untitled)" }}</div>
        </template>
      </div>
    </div>
  </div>
</template>

<style>
.places-popup {
  position: absolute;
  z-index: 3;
  display: flex;
  flex-direction: column;
  box-sizing: border-box;
  background: var(--datalib-bg, #fff);
  border: 1px solid var(--datalib-border, #8884);
  border-radius: var(--datalib-radius);
  box-shadow: 0 6px 24px rgba(0, 0, 0, 0.28);
  outline: none;
}
/* The tail: a square's corner, its other two sides under the popup. */
.places-popup::after {
  content: "";
  position: absolute;
  left: calc(var(--tail) - 7px);
  width: 13px;
  height: 13px;
  background: inherit;
  border: solid var(--datalib-border, #8884);
  border-width: 0 1px 1px 0;
}
.places-popup-above::after {
  bottom: -7px;
  transform: rotate(45deg);
}
.places-popup-below::after {
  top: -7px;
  transform: rotate(225deg);
}
.places-popup-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  border-bottom: 1px solid var(--datalib-border, #8884);
  font-size: var(--datalib-font-size-small);
}
.places-popup-bar button:disabled,
.places-popup-bar button[aria-disabled="true"] {
  opacity: 0.4;
  cursor: default;
}
.places-popup-where {
  font-variant-numeric: tabular-nums;
}
.places-popup-gap {
  flex: 1;
}
.places-popup-strip {
  flex: 1;
  min-height: 0;
  display: flex;
  overflow-x: auto;
  overflow-y: hidden;
  scroll-snap-type: x mandatory;
  /* A swipe past the last card is not the browser's "back". */
  overscroll-behavior-x: contain;
  scrollbar-width: none;
}
.places-popup-slide {
  position: relative;
  flex: 0 0 100%;
  min-width: 0;
  scroll-snap-align: start;
  scroll-snap-stop: always;
}
.places-popup-card {
  position: absolute !important;
  inset: 0;
}
.places-popup-note {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  text-align: center;
}
</style>
