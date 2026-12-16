<script setup lang="ts">
// The right-click menu: on a chip, on a grid's rows, on the Library tree.
// It shows the entries it is given and reports which was picked; the
// surface does it. A click anywhere else, a second right-click or Escape
// closes it. The keys are a desktop menu's: the arrows walk it, → and ←
// go into a submenu and back, letters jump to an entry, Enter picks. The
// keyboard goes back to where it was once the menu closes.
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef } from "vue";

import {
  menuPlacement,
  stepInMenu,
  submenuPlacement,
  typedInMenu,
  type MenuItem,
} from "@/grid/menu";
import MenuRows from "./MenuRows.ce.vue";

// `alignRight`: `x` is where the menu's right edge goes — under a button
// at the right end of a bar.
const props = defineProps<{ entries: MenuItem[]; x: number; y: number; alignRight?: boolean }>();
const emit = defineEmits<{ pick: [id: string]; close: [] }>();

const viewport = () => ({ width: window.innerWidth, height: window.innerHeight });

const menu = ref<HTMLElement | null>(null);
const size = ref({ width: 0, height: 0 });

const style = computed(() => {
  const x = props.alignRight ? props.x - size.value.width : props.x;
  const { left, top } = menuPlacement({ x, y: props.y }, size.value, viewport());
  return { left: `${left}px`, top: `${top}px` };
});

// ---- the submenu ----

const sub = ref<HTMLElement | null>(null);
const opened = shallowRef<{ item: MenuItem; el: HTMLElement } | null>(null);
const subAt = ref({ left: "0px", top: "0px" });

async function openSub(item: MenuItem, el: HTMLElement) {
  if (opened.value?.item.id === item.id) return;
  opened.value = { item, el };
  await nextTick();
  if (!sub.value) return;
  const { left, top } = submenuPlacement(
    el.getBoundingClientRect(),
    sub.value.getBoundingClientRect(),
    viewport(),
  );
  subAt.value = { left: `${left}px`, top: `${top}px` };
}

// Long enough to cross the entries between one and its submenu without
// opening theirs.
const HOVER_MS = 120;
let hovering: ReturnType<typeof setTimeout> | undefined;
function onOver(item: MenuItem, el: HTMLElement) {
  clearTimeout(hovering);
  hovering = setTimeout(() => {
    if (item.submenu && !item.disabled) void openSub(item, el);
    else opened.value = null;
  }, HOVER_MS);
}
function keepSub() {
  clearTimeout(hovering);
}
function onPress(item: MenuItem, el: HTMLElement) {
  clearTimeout(hovering);
  if (item.submenu && !item.disabled) void openSub(item, el);
}

// ---- the keyboard ----

/// The rows of the panel the keyboard is in, each what in it takes focus.
function rowsOf(panel: HTMLElement): HTMLElement[][] {
  return [...panel.querySelectorAll<HTMLElement>("[data-row]")].map((row) => {
    const buttons = [...row.querySelectorAll<HTMLElement>("button")];
    return buttons.length ? buttons : [row];
  });
}

function focused(): HTMLElement | null {
  return (menu.value?.getRootNode() as Document | ShadowRoot).activeElement as HTMLElement | null;
}

let typed = "";
let typedAt = 0;
const TYPING_MS = 700;

function onKey(ev: KeyboardEvent) {
  if (ev.metaKey || ev.ctrlKey || ev.altKey) return;
  const at = focused();
  const inSub = !!at && !!sub.value?.contains(at);
  const panel = inSub ? sub.value : menu.value;
  if (!panel) return;
  const rows = rowsOf(panel);
  const row = rows.findIndex((r) => at !== null && r.includes(at));
  const column = row < 0 ? 0 : rows[row]!.indexOf(at!);
  const take = () => {
    ev.preventDefault();
    ev.stopPropagation();
  };
  const to = stepInMenu(ev.key, row, rows.length);
  if (to !== null) {
    take();
    rows[to]!.at(Math.min(column, rows[to]!.length - 1))?.focus();
    return;
  }
  switch (ev.key) {
    case "Escape":
      take();
      if (inSub) closeSub();
      else emit("close");
      return;
    case "Tab":
      take();
      emit("close");
      return;
    case "ArrowLeft":
      take();
      if (column > 0) rows[row]![column - 1]!.focus();
      else if (inSub) closeSub();
      return;
    case "ArrowRight":
      take();
      if (row >= 0 && column + 1 < rows[row]!.length) rows[row]![column + 1]!.focus();
      else if (!inSub && at) void intoSub(at);
      return;
    case "Enter":
    case " ":
      take();
      if (!at || row < 0) return;
      if (!inSub && at.getAttribute("aria-haspopup")) void intoSub(at);
      else at.click();
      return;
  }
  if (ev.key.length !== 1) return;
  take();
  const now = Date.now();
  typed = now - typedAt > TYPING_MS ? ev.key : typed + ev.key;
  typedAt = now;
  const labels = rows.map((r) => r[0]!.querySelector(".chip-menu-label")?.textContent ?? "");
  const hit = typedInMenu(typed, labels, row);
  if (hit !== null) rows[hit]![0]!.focus();
}

async function intoSub(el: HTMLElement) {
  if (!el.getAttribute("aria-haspopup")) return;
  clearTimeout(hovering);
  el.click();
  await nextTick();
  if (sub.value) rowsOf(sub.value)[0]?.[0]?.focus();
}

function closeSub() {
  const el = opened.value?.el;
  opened.value = null;
  el?.focus();
}

/// Where the keyboard was, through the cards' shadow roots.
function deepFocus(): HTMLElement | null {
  let el = document.activeElement as HTMLElement | null;
  while (el?.shadowRoot?.activeElement) el = el.shadowRoot.activeElement as HTMLElement;
  return el;
}
let before: HTMLElement | null = null;

onMounted(() => {
  const r = menu.value?.getBoundingClientRect();
  if (r) size.value = { width: r.width, height: r.height };
  before = deepFocus();
  menu.value?.focus({ preventScroll: true });
  // On the way down, before whatever the press lands in: VS Code's tree
  // (`<vs-tree>`) takes Escape for itself and stops it there.
  window.addEventListener("keydown", onKey, true);
});
onUnmounted(() => {
  clearTimeout(hovering);
  window.removeEventListener("keydown", onKey, true);
  // What was picked may have taken the keyboard itself; only a menu that
  // still had it gives it back.
  const now = deepFocus();
  if (before?.isConnected && (now === null || now === document.body || !now.isConnected)) {
    before.focus({ preventScroll: true });
  }
});
</script>

<template>
  <div class="chip-menu-overlay" @click="emit('close')" @contextmenu.prevent.stop="emit('close')">
    <div ref="menu" class="chip-menu" role="menu" tabindex="-1" :style="style" @click.stop>
      <MenuRows
        :items="entries"
        :opened="opened?.item.id ?? null"
        @pick="emit('pick', $event)"
        @over="onOver"
        @press="onPress"
      />
    </div>
    <div
      v-if="opened"
      ref="sub"
      class="chip-menu chip-submenu"
      role="menu"
      :aria-label="opened.item.label"
      :style="subAt"
      @click.stop
      @pointerenter="keepSub"
    >
      <MenuRows :items="opened.item.submenu!" @pick="emit('pick', $event)" />
    </div>
  </div>
</template>

<style>
.chip-menu-overlay {
  position: fixed;
  inset: 0;
  z-index: 1500;
  background: transparent;
}
.chip-menu {
  position: fixed;
  min-width: 180px;
  max-width: 320px;
  max-height: calc(100vh - 16px);
  overflow-y: auto;
  box-sizing: border-box;
  outline: none;
  padding: 4px 0;
  background: var(--datalib-input-bg, #fff);
  color: var(--datalib-fg, #000);
  border: 1px solid var(--datalib-border, #ccc);
  border-radius: var(--datalib-radius, 6px);
  box-shadow: 0 2px 10px rgb(0 0 0 / 20%);
  font-size: 13px;
}
.chip-menu-item {
  display: flex;
  gap: 6px;
  padding: 5px 14px;
  cursor: pointer;
  user-select: none;
  outline: none;
}
.chip-menu-label {
  flex: 1 1 auto;
  min-width: 0;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.chip-menu-boxed {
  padding-left: 8px;
}
.chip-menu-tick {
  flex: 0 0 1em;
  text-align: center;
}
.chip-menu-more {
  opacity: 0.6;
}
.chip-menu-item:hover,
.chip-menu-item:focus,
.chip-menu-opened {
  background: var(--datalib-hover, #eee);
}
.chip-menu-choices {
  display: flex;
  align-items: center;
  padding: 2px 10px;
}
.chip-menu-choice {
  padding: 2px 4px;
  font: inherit;
  font-size: 16px;
  line-height: 1.2;
  color: inherit;
  background: none;
  border: 0;
  border-radius: 4px;
  outline: none;
  cursor: pointer;
}
.chip-menu-choice:hover,
.chip-menu-choice:focus {
  background: var(--datalib-hover, #eee);
}
.chip-menu-danger {
  color: var(--datalib-log-error);
}
.chip-menu-disabled {
  opacity: 0.45;
  cursor: default;
}
.chip-menu-disabled:hover {
  background: transparent;
}
.chip-menu-divider {
  height: 1px;
  background: var(--datalib-border, #ccc);
  margin: 4px 0;
}
</style>
