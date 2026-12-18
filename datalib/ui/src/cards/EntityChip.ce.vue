<script setup lang="ts">
// A group or step drawn as its chip in a card's own template, where no
// grid or document draws it: the same chip, kept live by `entities`,
// with the same double-click and right-click as everywhere
// (docs/dev/chips.md § Clicks). A card that uses it lists it, ChipMenu
// and chip.css in its `styleSources`.
import { onBeforeUnmount, ref, watchEffect } from "vue";
import ChipMenu from "./ChipMenu.ce.vue";
import { chipMenuOf, chipOf, runChipAction, type Chip, type ChipEntryId } from "./chipActions";
import type { MenuItem } from "@/grid/menu";
import { entities, entityCell, entries, entryCell, entryKey, type ConfigEntry } from "./entities";

const props = defineProps<{
  /** The node it names, as the server wrote its name. */
  uri?: string;
  /** Or the group or step by its config id, where that is all this place
   *  has: drawn once `entries` says what its node is. */
  entry?: ConfigEntry;
  /** The name to show until the chip resolves. */
  shown: string;
  /** Keep `shown` as the chip's text: the context names the rest. */
  short?: boolean;
  /** No status dot: a status is drawn right beside the chip. */
  quiet?: boolean;
  /** Open a card, from the double-click or the menu. */
  openCard: (source: string) => void;
  /** Entries this place adds ahead of the chip's own, as the log-line
   *  card's Keep only and Exclude. */
  extra?: { label: string; run: () => void }[];
}>();

const box = ref<HTMLElement | null>(null);
const version = ref(0);

watchEffect(() => {
  void version.value;
  const el = box.value;
  if (!el) return;
  const context = { keepShown: props.short === true, quiet: props.quiet === true };
  if (props.entry) {
    entries.lookup(entryKey(props.entry));
    el.replaceChildren(entryCell(props.entry, props.shown, null, context));
  } else if (props.uri) {
    el.replaceChildren(
      entityCell(props.uri, props.shown, entities.lookup(props.uri), null, context),
    );
  }
});

const stops = [
  entities.subscribe((uris) => {
    if (props.uri && uris.has(props.uri)) version.value++;
  }),
  entries.subscribe((keys) => {
    if (props.entry && keys.has(entryKey(props.entry))) version.value++;
  }),
];
onBeforeUnmount(() => stops.forEach((stop) => stop()));

function chip(at?: EventTarget | null): Chip | null {
  const el = box.value?.querySelector<HTMLElement>("a.chip");
  return el ? chipOf(el, at) : null;
}

const host = () => ({ openCard: (source: string) => props.openCard(source) });

/// A click does nothing: the href names something in this app, not a
/// page, and a chip inside a clickable row is not a click on the row.
function onClick(ev: MouseEvent) {
  ev.preventDefault();
  ev.stopPropagation();
}

function onDblClick(ev: MouseEvent) {
  const c = chip(ev.target);
  if (!c) return;
  ev.preventDefault();
  ev.stopPropagation();
  void runChipAction("open", c, host());
}

const menu = ref<{ chip: Chip; entries: MenuItem[]; x: number; y: number } | null>(null);
const EXTRA = "extra:";

function onContextMenu(ev: MouseEvent) {
  const c = chip();
  if (!c) return;
  ev.preventDefault();
  ev.stopPropagation();
  const extra: MenuItem[] = (props.extra ?? []).map((e, i) => ({
    id: `${EXTRA}${i}`,
    label: e.label,
  }));
  const own = chipMenuOf(c).map((e, i) =>
    i === 0 && extra.length ? { ...e, separator: true } : e,
  );
  menu.value = { chip: c, entries: [...extra, ...own], x: ev.clientX, y: ev.clientY };
}

async function onPick(id: string) {
  const m = menu.value;
  menu.value = null;
  if (!m) return;
  if (id.startsWith(EXTRA)) props.extra?.[Number(id.slice(EXTRA.length))]?.run();
  else await runChipAction(id as ChipEntryId, m.chip, host());
}
</script>

<template>
  <span
    ref="box"
    class="entity-chip-box"
    @click="onClick"
    @dblclick="onDblClick"
    @contextmenu="onContextMenu"
  />
  <ChipMenu
    v-if="menu"
    :entries="menu.entries"
    :x="menu.x"
    :y="menu.y"
    @pick="onPick"
    @close="menu = null"
  />
</template>

<style>
.entity-chip-box {
  display: inline-flex;
  min-width: 0;
  max-width: 100%;
}
</style>
