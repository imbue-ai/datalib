<script setup lang="ts">
// `timeSeriesView()`: every time series in the time-series index, picked
// from a list and drawn together on one chart, one axis per quantity and
// two axes at most. Read from the `unified_time_series_index` applet; the
// rules are timeSeries.ts.
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { subscribeLive } from "@/live";
import {
  alignedSpan,
  decodeState,
  emptyListNote,
  encodeState,
  grouped,
  newestMs,
  refusal,
  toMs,
  unitText,
  type Answered,
  type Listed,
} from "./timeSeries";
import { fetchAlignedPoints, fetchPoints, fetchTimeSeries } from "./timeSeriesApi";
import { seriesColor } from "./plot/plot";
import TimeSeriesChart from "./TimeSeriesChart.vue";
import TimeWindowPicker from "./TimeWindowPicker.ce.vue";
import {
  DEFAULT_WINDOW,
  alignedWindowSpan,
  parseWindow,
  storedText,
  windowSpan,
  type TimeWindow,
} from "./timeWindow";
import { UTC } from "@/config/timeView";
import EntityChip from "./EntityChip.ce.vue";
import type { CardCtx } from "./types";
import type { TimeSeriesViewOpts } from "./cardSources";
import { parseNode } from "@/uri";
import { isAtOrUnder } from "./seriesNodes";

const props = defineProps<{ ctx: CardCtx; of?: TimeSeriesViewOpts }>();
props.ctx.setTitle("Time series");
props.ctx.setHelp(`
<p>Every time series your sources keep — a Garmin metric by day, a
sensor's readings — from the time-series index. Tick time series in the
list to draw them on one chart. Time series of one quantity share an
axis, converted to one unit — minutes and hours, kilograms and pounds; a
second quantity gets the right-hand axis, and a chart holds two at
most. A time series of text is listed but not drawn yet.</p>
<p>Past a few hundred points a line shows each stretch's mean, with the
shaded band from its lowest to its highest value; a shorter range shows
every point. Hover the chart to read each line's value at that time.</p>
<p>Click a line in the legend to turn it off or on; double-click it to
show it alone, and again to show them all. Drag across the chart to zoom
in, which reads that stretch again in finer detail; double-click the
chart to go back.</p>
<p>The box at the top right is the time window. Focus it for a list of
windows, or type one and press Enter: a duration such as <code>15m</code>,
<code>6h</code>, <code>7d</code> or <code>1y</code> (the stretch ending at the newest
point picked), <code>all</code>, or two dates such as <code>2369-04-14 07:00 to
2369-04-14 09:00</code>, read in the clock's time zone. A bare date is its
whole day.</p>
<p><b>Align starts</b> draws each line against the time since its own
first point, so two runs on different days start together at 0 and the
axis reads time since start. A duration is then the first that much of
each line; two dates do not apply, and each line is drawn whole.</p>
`);

const restored = decodeState(props.ctx.initialState);
const listed = ref<Listed[] | null>([]);
const all = computed(() => {
  const of = props.of;
  if (!of) return listed.value ?? [];
  const about = parseNode(of.node);
  return (listed.value ?? []).filter((s) =>
    of.source !== undefined
      ? s.source_id === of.source
      : about !== null && s.about_uuid !== null && isAtOrUnder(s.about_uuid, about),
  );
});
const ids = ref<string[]>(restored.ids);
/// A state string is stored in UTC (`storedText`), so it reads the same
/// whatever the clock's zone; one this build cannot read is the default.
const shownWindow = ref<TimeWindow>(
  parseWindow(restored.range, UTC) ?? parseWindow(DEFAULT_WINDOW, UTC)!,
);
const aligned = ref(restored.aligned);
const filter = ref("");
const answered = ref<Map<string, Answered>>(new Map());
const error = ref<string | null>(null);
const notice = ref<string | null>(null);
const loaded = ref(false);

const cardEl = ref<HTMLElement | null>(null);
const chartWidth = ref(600);

const byId = computed(() => new Map(all.value.map((s) => [s.time_series_id, s])));
const picked = computed(() =>
  ids.value.flatMap((id) => {
    const s = byId.value.get(id);
    return s ? [s] : [];
  }),
);
const groups = computed(() => grouped(all.value, filter.value));

/// The documents whose time series are unfolded in the list, by uuid. A
/// pick unfolds its document and taking it off folds nothing; only the
/// person folds a document.
const unfolded = ref(new Set<string>());
watch(
  [picked],
  () => {
    const add = picked.value.flatMap((p) =>
      p.about_uuid && !unfolded.value.has(p.about_uuid) ? [p.about_uuid] : [],
    );
    if (add.length) unfolded.value = new Set([...unfolded.value, ...add]);
  },
  { immediate: true },
);
/// A filter unfolds every document it matches, without touching what the
/// person unfolded.
const isUnfolded = (uuid: string) => filter.value.trim() !== "" || unfolded.value.has(uuid);

/// The `toggle` event fires for our own changes to `open` too; only one
/// that disagrees with `isUnfolded` was the person's click.
function onFold(uuid: string, e: Event) {
  const open = (e.target as HTMLDetailsElement).open;
  if (open === isUnfolded(uuid)) return;
  const next = new Set(unfolded.value);
  if (open) next.add(uuid);
  else next.delete(uuid);
  unfolded.value = next;
}
const colorOf = (id: string) => seriesColor(Math.max(0, ids.value.indexOf(id)));

function persist() {
  props.ctx.host.setState(
    encodeState({ ids: ids.value, range: storedText(shownWindow.value), aligned: aligned.value }),
  );
}

function toggle(s: Listed) {
  notice.value = null;
  if (ids.value.includes(s.time_series_id)) {
    ids.value = ids.value.filter((id) => id !== s.time_series_id);
  } else {
    const why = refusal(picked.value, s);
    if (why) {
      notice.value = why;
      return;
    }
    ids.value = [...ids.value, s.time_series_id];
  }
  persist();
}

function pickWindow(w: TimeWindow) {
  shownWindow.value = w;
  persist();
}

/// Why the window box's window is not what the chart shows, or null.
const windowNote = computed(() =>
  aligned.value && shownWindow.value.kind === "between"
    ? "Two dates do not apply while starts are aligned; each line is drawn whole."
    : null,
);

function toggleAligned() {
  aligned.value = !aligned.value;
  persist();
}

// ── Loading ────────────────────────────────────────────────────────

let listAsked = 0;
async function loadList() {
  const mine = ++listAsked;
  try {
    const got = await fetchTimeSeries();
    if (mine !== listAsked) return;
    listed.value = got;
    error.value = null;
  } catch (e) {
    if (mine === listAsked) error.value = (e as Error).message;
  } finally {
    if (mine === listAsked) loaded.value = true;
  }
}

/// What the chart spans, in milliseconds: with starts aligned, from 0 to
/// the window's length or the end of the longest line; else the window,
/// a duration ending at the newest point picked, or everything the
/// picked time series hold.
const span = computed<{ fromMs: number; toMs: number } | null>(() => {
  if (aligned.value) {
    const whole = alignedSpan(picked.value);
    return whole && alignedWindowSpan(shownWindow.value, whole.toMs);
  }
  const newest = newestMs(picked.value);
  if (newest === null) return null;
  const bounded = windowSpan(shownWindow.value, newest);
  if (bounded) return bounded;
  const firsts = picked.value.flatMap((p) =>
    p.first_t === null ? [] : [toMs(p.time_kind, p.first_t)],
  );
  return { fromMs: Math.min(...firsts), toMs: newest };
});

let pointsAsked = 0;
async function loadPoints() {
  const mine = ++pointsAsked;
  const s = span.value;
  if (!s || !picked.value.length) {
    answered.value = new Map();
    return;
  }
  try {
    const ask = aligned.value ? fetchAlignedPoints : fetchPoints;
    const got = await ask(picked.value, s, Math.max(50, Math.round(chartWidth.value)));
    if (mine !== pointsAsked) return;
    answered.value = got.answered;
    error.value = got.unreadable.length
      ? got.unreadable
          .map(
            (u) =>
              `${byId.value.get(u.time_series_id)?.human_name ?? u.time_series_id}: ${u.error}`,
          )
          .join("\n")
      : null;
  } catch (e) {
    if (mine === pointsAsked) error.value = (e as Error).message;
  }
}

let pointsTimer: ReturnType<typeof setTimeout> | null = null;
function schedulePoints() {
  if (pointsTimer) clearTimeout(pointsTimer);
  pointsTimer = setTimeout(() => void loadPoints(), 120);
}
watch([ids, shownWindow, aligned, () => Math.round(chartWidth.value / 50), all], schedulePoints);

// ── Lifecycle ──────────────────────────────────────────────────────

let stopLive: (() => void) | null = null;
onMounted(() => {
  void loadList();
  stopLive = subscribeLive(
    {
      root: (e) => {
        if (e.kind === "time_series_index_changed") void loadList();
      },
      resync: () => void loadList(),
    },
    { onScreen: cardEl.value ?? undefined },
  );
});
onBeforeUnmount(() => {
  stopLive?.();
  if (pointsTimer) clearTimeout(pointsTimer);
});
</script>

<template>
  <div ref="cardEl" class="ts-card">
    <div class="ts-list">
      <div class="ts-filter">
        <input
          v-model="filter"
          class="ts-input"
          type="search"
          placeholder="Find a time series"
          aria-label="Find a time series"
        />
      </div>
      <div class="ts-groups">
        <div v-if="loaded && emptyListNote(listed)" class="ts-empty">
          {{ emptyListNote(listed) }}
        </div>
        <div v-else-if="loaded && !groups.length" class="ts-empty">
          Nothing matches “{{ filter }}”.
        </div>
        <section v-for="g in groups" :key="g.source" class="ts-group">
          <h3 class="ts-source">
            <EntityChip
              :entry="{ kind: 'group', id: g.source }"
              :shown="g.source"
              quiet
              :open-card="(source) => props.ctx.host.open(source)"
            />
            · {{ g.items.length + g.abouts.reduce((n, a) => n + a.items.length, 0) }}
          </h3>
          <label
            v-for="s in g.items"
            :key="s.time_series_id"
            class="ts-item"
            :class="{ 'ts-picked': ids.includes(s.time_series_id) }"
          >
            <input type="checkbox" :checked="ids.includes(s.time_series_id)" @change="toggle(s)" />
            <span
              class="ts-swatch"
              :style="{
                background: ids.includes(s.time_series_id)
                  ? colorOf(s.time_series_id)
                  : 'transparent',
              }"
            ></span>
            <span class="ts-label">{{ s.human_name }}</span>
            <span class="ts-meta">{{ unitText(s) }} · {{ s.point_count }}</span>
          </label>
          <details
            v-for="a in g.abouts"
            :key="a.uuid"
            class="ts-about"
            :open="isUnfolded(a.uuid)"
            @toggle="onFold(a.uuid, $event)"
          >
            <summary class="ts-about-name">{{ a.name }} · {{ a.items.length }}</summary>
            <label
              v-for="s in a.items"
              :key="s.time_series_id"
              class="ts-item ts-nested"
              :class="{ 'ts-picked': ids.includes(s.time_series_id) }"
            >
              <input
                type="checkbox"
                :checked="ids.includes(s.time_series_id)"
                @change="toggle(s)"
              />
              <span
                class="ts-swatch"
                :style="{
                  background: ids.includes(s.time_series_id)
                    ? colorOf(s.time_series_id)
                    : 'transparent',
                }"
              ></span>
              <span class="ts-label">{{ s.human_name }}</span>
              <span class="ts-meta">{{ unitText(s) }} · {{ s.point_count }}</span>
            </label>
          </details>
        </section>
      </div>
    </div>
    <div class="ts-main">
      <div class="ts-bar">
        <span class="ts-hint">{{
          picked.length
            ? "Drag across the chart to zoom; double-click to go back."
            : "Tick a time series to draw it."
        }}</span>
        <div class="ts-controls">
          <button
            type="button"
            class="ts-range"
            :aria-pressed="aligned"
            title="Draw each line from its own start, so they all begin at 0"
            @click="toggleAligned"
          >
            Align starts
          </button>
          <TimeWindowPicker :window="shownWindow" @pick="pickWindow" />
        </div>
      </div>
      <div v-if="windowNote" class="ts-notice">{{ windowNote }}</div>
      <div v-if="notice" class="ts-notice">{{ notice }}</div>
      <div v-if="error" class="ts-error">{{ error }}</div>
      <TimeSeriesChart
        :picked="picked"
        :answered="answered"
        :span="span"
        :aligned="aligned"
        :color-of="colorOf"
        :remove="(id) => toggle(byId.get(id)!)"
        @resize="(w) => (chartWidth = w)"
      />
    </div>
  </div>
</template>

<style src="./timeSeriesChart.css"></style>
<style>
.ts-card {
  position: absolute;
  inset: 0;
  display: flex;
  container-type: inline-size;
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  font-size: var(--datalib-font-size);
}
.ts-list {
  flex: 0 0 15rem;
  display: flex;
  flex-direction: column;
  border-right: 1px solid var(--datalib-border-soft);
  min-height: 0;
  max-height: 100%;
}
.ts-filter {
  padding: 0.5rem 0.75rem;
  border-bottom: 1px solid var(--datalib-border-soft);
}
.ts-input {
  width: 100%;
  box-sizing: border-box;
  font: inherit;
  padding: 0.2rem 0.45rem;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-input-bg);
  color: var(--datalib-fg);
}
.ts-groups {
  flex: 1 1 auto;
  overflow: auto;
  padding-bottom: 0.5rem;
}
.ts-source {
  display: flex;
  align-items: center;
  gap: 0.35rem;
  margin: 0;
  padding: 0.6rem 0.75rem 0.2rem;
  font-size: var(--datalib-font-size-small);
  font-weight: 600;
  color: var(--datalib-muted);
}
.ts-item {
  display: flex;
  align-items: center;
  gap: 0.4rem;
  padding: 0.25rem 0.75rem;
  cursor: pointer;
}
.ts-item:hover {
  background: var(--datalib-hover);
}
.ts-picked {
  background: var(--datalib-selected);
}
.ts-about-name {
  padding: 0.25rem 0.75rem;
  cursor: pointer;
  color: var(--datalib-muted);
}
.ts-about-name:hover {
  background: var(--datalib-hover);
}
.ts-nested {
  padding-left: 1.75rem;
}
.ts-label {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ts-meta {
  white-space: nowrap;
}
.ts-meta,
.ts-hint,
.ts-empty {
  color: var(--datalib-muted);
  font-size: var(--datalib-font-size-small);
}
.ts-empty {
  padding: 0.75rem;
}
.ts-swatch {
  display: inline-block;
  width: 0.7rem;
  height: 0.2rem;
  border-radius: 1px;
  flex: none;
}
.ts-main {
  flex: 1 1 0;
  min-width: 0;
  display: flex;
  flex-direction: column;
  padding: 0.5rem 0.75rem;
  gap: 0.4rem;
  min-height: 16rem;
}
.ts-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4rem 0.75rem;
}
.ts-hint {
  flex: 1 1 auto;
}
/* Align starts and the window box stay together on one line, at the
   right; the hint wraps above them when the card is narrow. */
.ts-controls {
  display: flex;
  align-items: center;
  gap: 0.4rem;
  flex: none;
  margin-left: auto;
}
.ts-range {
  font: inherit;
  font-size: var(--datalib-font-size-small);
  padding: 0.15rem 0.55rem;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-surface);
  color: var(--datalib-fg);
  cursor: pointer;
}
.ts-range[aria-pressed="true"] {
  background: var(--datalib-accent);
  border-color: var(--datalib-accent);
  color: var(--datalib-on-accent);
}
.ts-notice {
  padding: 0.3rem 0.5rem;
  border: 1px solid var(--datalib-warn-border);
  background: var(--datalib-warn-bg);
  color: var(--datalib-warn-fg);
  border-radius: var(--datalib-radius);
}
.ts-error {
  color: var(--datalib-error-fg);
  white-space: pre-line;
}
/* A narrow card stacks the list over the chart. */
@container (max-width: 34rem) {
  .ts-card {
    flex-direction: column;
  }
  .ts-list {
    flex: 0 0 40%;
    border-right: 0;
    border-bottom: 1px solid var(--datalib-border-soft);
  }
}
</style>
