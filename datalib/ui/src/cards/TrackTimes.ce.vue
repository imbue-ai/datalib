<script setup lang="ts">
// The time selector: a recording's tracks along a time axis, with a bar under
// them whose ends are the start and end times. Drag an end to change it,
// drag the bar to push both, drag over the tracks to choose afresh.
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { formatAt, timeView } from "@/config/timeView";
import { meanSpeed, type TrackDoc } from "./trackDoc";
import { lasting, moveTo, span, ticks, withEnd, withStart, zoomed, type Range } from "./trackTime";

const props = defineProps<{ doc: TrackDoc; colours: string[]; cursor: number | null }>();
/// The shortest time that can be selected, in seconds.
const LEAST = 1;
const LANES = 54;
const selection = defineModel<Range>({ required: true });
const emit = defineEmits<{ hover: [t: number | null] }>();

const whole = computed<Range>(() => {
  const { start, end } = props.doc.time ?? { start: 0, end: 0 };
  return { start, end: Math.max(end, start + LEAST) };
});
const view = ref<Range>({ ...whole.value });
const box = ref<HTMLElement | null>(null);
const canvas = ref<HTMLCanvasElement | null>(null);
const width = ref(800);

const px = (t: number) => ((t - view.value.start) / span(view.value)) * width.value;
const bar = computed(() => ({ left: px(selection.value.start), right: px(selection.value.end) }));
/// The profile is faint outside the chosen time.
const fade = computed(() => {
  const [a, b] = [`${bar.value.left}px`, `${bar.value.right}px`];
  return `linear-gradient(to right, rgb(0 0 0 / 0.45) ${a}, #000 ${a}, #000 ${b}, rgb(0 0 0 / 0.45) ${b})`;
});
const axis = computed(() => ticks(view.value, width.value, props.doc.t0, timeView.value));
const zoomedIn = computed(() => span(view.value) < span(whole.value) * 0.999);

/// Tracks that overlap in time go on rows of their own.
const rows = computed(() => {
  const ends: number[] = [];
  return props.doc.tracks.map((tr) => {
    if (!tr.time) return -1;
    let r = ends.findIndex((e) => e <= tr.time!.start);
    if (r < 0) r = ends.length;
    ends[r] = tr.time.end;
    return r;
  });
});

function draw() {
  const el = canvas.value;
  if (!el) return;
  const ratio = window.devicePixelRatio || 1;
  const w = width.value;
  el.width = w * ratio;
  el.height = LANES * ratio;
  const g = el.getContext("2d")!;
  g.scale(ratio, ratio);
  const count = Math.max(1, ...rows.value.map((r) => r + 1));
  const high = (LANES - 4) / count;
  props.doc.tracks.forEach((tr, n) => {
    if (rows.value[n] < 0) return;
    const base = 2 + (rows.value[n] + 1) * high - 1;
    g.fillStyle = props.colours[n % props.colours.length];
    for (const seg of tr.segments) {
      const [x0, x1] = [px(seg.start), px(seg.end)];
      if (x1 < 0 || x0 > w) continue;
      g.globalAlpha = 1;
      g.beginPath();
      g.roundRect(x0, base - 3, Math.max(1.5, x1 - x0), 3, 1.5);
      g.fill();
      // How fast it went, on a square-root scale so a walk still shows
      // beside a drive: it is how a person finds the outing they mean.
      g.globalAlpha = 0.5;
      g.beginPath();
      g.moveTo(Math.max(0, x0), base - 3);
      const least = Math.max(span(view.value) / w / ratio, 10) / 2;
      for (let x = Math.max(0, Math.floor(x0)); x <= Math.min(w, x1); x += 1 / ratio) {
        const t = view.value.start + ((x + 0.5) / w) * span(view.value);
        const v = Math.min(1, Math.sqrt(meanSpeed(props.doc, seg, t - least, t + least) / 16));
        g.lineTo(x, base - 3 - v * (high - 5));
      }
      g.lineTo(Math.min(w, x1), base - 3);
      g.fill();
    }
  });
  g.globalAlpha = 1;
}

let observer: ResizeObserver | null = null;
onMounted(() => {
  observer = new ResizeObserver(() => {
    width.value = box.value?.clientWidth || 800;
  });
  observer.observe(box.value!);
  width.value = box.value!.clientWidth;
  draw();
});
onBeforeUnmount(() => {
  observer?.disconnect();
  stopEdge();
});
watch([view, width, () => props.colours], draw, { flush: "post" });
watch(
  () => props.doc,
  () => {
    view.value = { ...whole.value };
    draw();
  },
  { flush: "post" },
);

// --- dragging ---------------------------------------------------------------
type Drag = { what: "start" | "end" | "both" | "new"; grab: number; x: number };
let drag: Drag | null = null;
const dragging = ref<Drag["what"] | null>(null);
let edge = 0;

const timeAt = (x: number) => view.value.start + (x / width.value) * span(view.value);
const xOf = (e: PointerEvent | WheelEvent) => e.clientX - box.value!.getBoundingClientRect().left;

function begin(what: Drag["what"], e: PointerEvent) {
  if (e.button !== 0) return;
  e.preventDefault();
  e.stopPropagation();
  const x = xOf(e);
  const held = what === "end" ? selection.value.end : selection.value.start;
  drag = { what, x, grab: what === "new" ? timeAt(x) : timeAt(x) - held };
  dragging.value = what;
  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", finish, { once: true });
  window.addEventListener("pointercancel", finish, { once: true });
}

function apply() {
  if (!drag) return;
  const t = timeAt(drag.x);
  const s = selection.value;
  if (drag.what === "both") selection.value = moveTo(s, t - drag.grab, whole.value);
  if (drag.what === "start") selection.value = withStart(s, t - drag.grab, whole.value, LEAST);
  if (drag.what === "end") selection.value = withEnd(s, t - drag.grab, whole.value, LEAST);
  if (drag.what === "new") {
    const [a, b] = [Math.min(drag.grab, t), Math.max(drag.grab, t)];
    // A click is not a choice of time.
    if (((b - a) / span(view.value)) * width.value < 4) return;
    selection.value = {
      start: Math.max(whole.value.start, a),
      end: Math.min(whole.value.end, b),
    };
  }
}

function onMove(e: PointerEvent) {
  if (!drag) return;
  drag.x = xOf(e);
  apply();
  if (!edge) edge = requestAnimationFrame(alongEdge);
}

/// Zoomed in, a drag held at either side moves the axis under it.
let before = 0;
function alongEdge(now: number) {
  edge = 0;
  if (!drag) return;
  const past =
    drag.x < 12 ? drag.x - 12 : drag.x > width.value - 12 ? drag.x - width.value + 12 : 0;
  if (!past || !zoomedIn.value) {
    before = 0;
    return;
  }
  const dt = before ? Math.min(50, now - before) / 1000 : 0;
  before = now;
  const rate = Math.max(-60, Math.min(60, past)) / 40;
  view.value = moveTo(view.value, view.value.start + rate * dt * span(view.value), whole.value);
  apply();
  edge = requestAnimationFrame(alongEdge);
}

function stopEdge() {
  if (edge) cancelAnimationFrame(edge);
  edge = 0;
  before = 0;
  window.removeEventListener("pointermove", onMove);
}

function finish() {
  drag = null;
  dragging.value = null;
  stopEdge();
}

function onWheel(e: WheelEvent) {
  e.preventDefault();
  if (Math.abs(e.deltaX) > Math.abs(e.deltaY) || e.shiftKey) {
    const by = ((e.deltaX || e.deltaY) / width.value) * span(view.value);
    view.value = moveTo(view.value, view.value.start + by, whole.value);
  } else view.value = zoomed(view.value, timeAt(xOf(e)), Math.exp(e.deltaY * 0.004), whole.value);
}

/// Arrow keys move what has focus by a minute, ten with Shift, a second
/// with Option.
function onKey(what: "start" | "end" | "both", e: KeyboardEvent) {
  const way = e.key === "ArrowLeft" ? -1 : e.key === "ArrowRight" ? 1 : 0;
  if (!way) return;
  e.preventDefault();
  const by = way * (e.altKey ? 1 : e.shiftKey ? 600 : 60);
  const s = selection.value;
  if (what === "both") selection.value = moveTo(s, s.start + by, whole.value);
  if (what === "start") selection.value = withStart(s, s.start + by, whole.value, LEAST);
  if (what === "end") selection.value = withEnd(s, s.end + by, whole.value, LEAST);
}

const say = (t: number) =>
  formatAt({ ms: props.doc.t0 + t * 1000, offsetMin: null }, timeView.value, {
    day: "noYear",
    clock: true,
    seconds: true,
  });

function zoomToSelection() {
  const s = selection.value;
  const room = Math.max(span(s) * 0.25, 30);
  view.value = moveTo({ start: 0, end: span(s) + 2 * room }, s.start - room, whole.value);
}
defineExpose({ zoomToSelection, zoomOut: () => (view.value = { ...whole.value }), zoomedIn });
</script>

<template>
  <div
    class="strip"
    :class="dragging && `is-${dragging}`"
    @wheel="onWheel"
    @pointermove="emit('hover', timeAt(xOf($event)))"
    @pointerleave="emit('hover', null)"
  >
    <div ref="box" class="inner">
      <div class="overview" :class="{ on: zoomedIn }">
        <i
          :style="{
            left: `${((view.start - whole.start) / span(whole)) * 100}%`,
            width: `${(span(view) / span(whole)) * 100}%`,
          }"
        />
      </div>
      <div
        class="lanes"
        title="Drag to choose a stretch of time"
        @pointerdown="begin('new', $event)"
      >
        <canvas ref="canvas" :style="{ height: `${LANES}px`, maskImage: fade }" />
        <div
          class="frame"
          :style="{ left: `${bar.left}px`, width: `${Math.max(2, bar.right - bar.left)}px` }"
        />
        <span class="what">Speed</span>
        <span
          v-for="(w, n) in doc.waypoints.filter((w) => w.t !== null)"
          :key="n"
          class="mark"
          :style="{ left: `${px(w.t!)}px` }"
        />
      </div>
      <div class="rail">
        <div
          class="bar"
          role="slider"
          tabindex="0"
          aria-label="Selected time: both ends"
          :aria-valuenow="Math.round(selection.start)"
          :aria-valuetext="`${say(selection.start)}, ${lasting(span(selection))}`"
          :style="{ left: `${bar.left}px`, width: `${Math.max(2, bar.right - bar.left)}px` }"
          @pointerdown="begin('both', $event)"
          @keydown="onKey('both', $event)"
        >
          <span v-if="bar.right - bar.left > 64">{{ lasting(span(selection)) }}</span>
        </div>
        <button
          class="end start"
          role="slider"
          aria-label="Start time"
          :aria-valuenow="Math.round(selection.start)"
          :aria-valuetext="say(selection.start)"
          :style="{ left: `${bar.left}px` }"
          @pointerdown="begin('start', $event)"
          @keydown="onKey('start', $event)"
        />
        <button
          class="end finish"
          role="slider"
          aria-label="End time"
          :aria-valuenow="Math.round(selection.end)"
          :aria-valuetext="say(selection.end)"
          :style="{ left: `${bar.right}px` }"
          @pointerdown="begin('end', $event)"
          @keydown="onKey('end', $event)"
        />
      </div>
      <div class="axis">
        <span
          v-for="k in axis"
          :key="k.t"
          :class="{ day: k.day }"
          :style="{ left: `${px(k.t)}px` }"
          >{{ k.label }}</span
        >
      </div>
      <div v-if="cursor !== null" class="cursor" :style="{ left: `${px(cursor)}px` }" />
    </div>
  </div>
</template>

<style scoped>
.strip {
  position: relative;
  user-select: none;
  touch-action: none;
  overflow: hidden;
  padding: 0 28px;
}
.inner {
  position: relative;
}
.overview {
  height: 3px;
  border-radius: 2px;
  background: color-mix(in srgb, var(--datalib-fg) 8%, transparent);
  opacity: 0;
  transition: opacity 0.15s;
}
.overview.on {
  opacity: 1;
}
.overview i {
  display: block;
  position: relative;
  height: 100%;
  min-width: 8px;
  border-radius: 2px;
  background: var(--datalib-faint);
}
.lanes {
  position: relative;
  cursor: crosshair;
  margin-top: 4px;
}
canvas {
  display: block;
  width: 100%;
}
.frame {
  position: absolute;
  top: 0;
  bottom: 0;
  background: color-mix(in srgb, var(--datalib-accent) 9%, transparent);
  border-radius: 6px 6px 0 0;
  pointer-events: none;
}
.mark {
  position: absolute;
  top: 1px;
  width: 6px;
  height: 6px;
  margin-left: -3px;
  border-radius: 50%;
  background: var(--datalib-fg);
  opacity: 0.7;
  pointer-events: none;
}
.what {
  position: absolute;
  left: 0;
  top: 10px;
  font-size: 11px;
  color: var(--datalib-faint);
  pointer-events: none;
}
.rail {
  position: relative;
  height: 28px;
}
.rail::before {
  content: "";
  position: absolute;
  inset: 0 -14px;
  border-radius: 9px;
  background: color-mix(in srgb, var(--datalib-fg) 6%, transparent);
}
.bar {
  position: absolute;
  top: 0;
  bottom: 0;
  background: color-mix(in srgb, var(--datalib-accent) 30%, var(--datalib-bg));
  cursor: grab;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  overflow: hidden;
  transition: background 0.12s;
}
.bar:hover,
.is-both .bar {
  background: color-mix(in srgb, var(--datalib-accent) 40%, var(--datalib-bg));
}
.is-both,
.is-both .bar {
  cursor: grabbing;
}
.end {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 14px;
  background: var(--datalib-accent);
  cursor: ew-resize;
  touch-action: none;
}
.end::before {
  content: "";
  position: absolute;
  inset: 0 -6px;
}
.end::after {
  content: "";
  position: absolute;
  left: 5.5px;
  top: 8px;
  bottom: 8px;
  width: 3px;
  background: var(--datalib-on-accent);
  border-radius: 2px;
}
.start {
  transform: translateX(-100%);
  border-radius: 9px 0 0 9px;
}
.finish {
  border-radius: 0 9px 9px 0;
}
.start::before {
  right: 0;
}
.finish::before {
  left: 0;
}
.bar:focus-visible,
.end:focus-visible {
  outline: 2px solid var(--datalib-fg);
  outline-offset: 1px;
  z-index: 2;
}
.is-start,
.is-end {
  cursor: ew-resize;
}
.axis {
  position: relative;
  height: 20px;
  font-size: 11px;
  color: var(--datalib-faint);
  font-variant-numeric: tabular-nums;
}
.axis span {
  position: absolute;
  top: 5px;
  white-space: nowrap;
  line-height: 13px;
}
.axis .day {
  color: var(--datalib-muted);
  font-weight: 600;
}
.cursor {
  position: absolute;
  top: 7px;
  bottom: 20px;
  width: 1.5px;
  margin-left: -0.75px;
  border-radius: 1px;
  background: var(--datalib-fg);
  pointer-events: none;
}
</style>
