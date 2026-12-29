<script setup lang="ts">
// The ways to look at what a pane shows, as tabs. Dragging one along the
// row changes the order for everything of its kind.
import { computed, ref } from "vue";
import { VIEW_LOOKS, type ViewId } from "@/cards/viewOrder";

const props = defineProps<{ views: ViewId[]; now: ViewId | null }>();
const emit = defineEmits<{ pick: [id: ViewId]; order: [ids: ViewId[]] }>();

/// How far the pointer goes before a press is a drag and not a click.
const DRAG_PX = 4;

const row = ref<HTMLElement | null>(null);
const dragged = ref<{ id: ViewId; order: ViewId[] } | null>(null);
const shown = computed(() => dragged.value?.order ?? props.views);
let swallowClick = false;

function onDown(ev: PointerEvent, id: ViewId) {
  swallowClick = false;
  if (ev.button !== 0) return;
  const el = ev.currentTarget as HTMLElement;
  const from = ev.clientX;
  const move = (e: PointerEvent) => {
    if (!dragged.value) {
      if (Math.abs(e.clientX - from) < DRAG_PX) return;
      el.setPointerCapture(e.pointerId);
      dragged.value = { id, order: props.views };
    }
    dragged.value = { id, order: orderAt(id, e.clientX) };
  };
  const end = (e: PointerEvent) => {
    window.removeEventListener("pointermove", move);
    window.removeEventListener("pointerup", end);
    window.removeEventListener("pointercancel", end);
    const order = dragged.value?.order;
    dragged.value = null;
    if (!order) return;
    swallowClick = true;
    if (e.type === "pointerup" && order.some((v, i) => v !== props.views[i])) emit("order", order);
  };
  window.addEventListener("pointermove", move);
  window.addEventListener("pointerup", end);
  window.addEventListener("pointercancel", end);
}

/// The order with `id` where the pointer is: after every other tab whose
/// middle it has passed.
function orderAt(id: ViewId, x: number): ViewId[] {
  const others = [...row.value!.querySelectorAll<HTMLElement>("[data-view]")].filter(
    (el) => el.dataset.view !== id,
  );
  const ids = others.map((el) => el.dataset.view as ViewId);
  const at = others.filter((el) => {
    const r = el.getBoundingClientRect();
    return r.left + r.width / 2 < x;
  }).length;
  return [...ids.slice(0, at), id, ...ids.slice(at)];
}

function onClick(id: ViewId) {
  if (swallowClick) swallowClick = false;
  else if (id !== props.now) emit("pick", id);
}
</script>

<template>
  <div ref="row" class="vt" role="tablist" aria-label="Views" data-testid="views">
    <button
      v-for="(id, i) in shown"
      :key="id"
      class="vt-tab"
      :class="{ 'is-on': id === now, 'is-dragged': id === dragged?.id }"
      role="tab"
      :aria-selected="id === now"
      :aria-label="VIEW_LOOKS[id].label"
      :title="`${VIEW_LOOKS[id].label}${i === 0 ? ', what opening one of these shows' : ''}. Drag to reorder.`"
      :data-view="id"
      @pointerdown="onDown($event, id)"
      @click="onClick(id)"
    >
      <svg viewBox="0 0 24 24" aria-hidden="true"><path :d="VIEW_LOOKS[id].icon" /></svg>
      <span class="vt-label">{{ VIEW_LOOKS[id].label }}</span>
    </button>
  </div>
</template>

<style scoped>
.vt {
  flex: 0 0 auto;
  align-self: stretch;
  display: flex;
  margin: 0 4px;
}
.vt-tab {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px 0;
  border: none;
  border-bottom: 2px solid transparent;
  background: none;
  color: var(--datalib-muted);
  cursor: pointer;
  font: inherit;
  white-space: nowrap;
  touch-action: none;
  user-select: none;
  -webkit-user-select: none;
}
.vt-tab:hover {
  background: var(--datalib-hover);
  color: var(--datalib-fg);
}
.vt-tab.is-on {
  color: var(--datalib-fg);
  border-bottom-color: var(--datalib-accent);
}
.vt-tab.is-dragged {
  background: var(--datalib-hover);
  cursor: grabbing;
}
.vt-tab svg {
  width: 14px;
  height: 14px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.8;
  stroke-linejoin: round;
}
@container (max-width: 560px) {
  .vt-tab {
    padding: 2px 6px 0;
  }
  .vt-label {
    display: none;
  }
}
</style>
