<script setup lang="ts">
// One panel's rows of a menu (ChipMenu.ce.vue, which holds its styles):
// entries, ticked entries, entries that open a submenu, and rows of small
// buttons. A row a person can land on carries `data-row`.
import type { MenuItem } from "@/grid/menu";

defineProps<{ items: MenuItem[]; opened?: string | null }>();
const emit = defineEmits<{
  pick: [id: string];
  over: [item: MenuItem, el: HTMLElement];
  press: [item: MenuItem, el: HTMLElement];
}>();

const role = (e: MenuItem) => (e.checked === undefined ? "menuitem" : "menuitemcheckbox");
const ticked = (e: MenuItem) =>
  e.checked === undefined ? undefined : e.checked === "mixed" ? "mixed" : e.checked;
const boxed = (items: MenuItem[]) => items.some((e) => e.checked !== undefined);

function press(e: MenuItem, ev: MouseEvent) {
  if (e.disabled) return;
  if (e.submenu) emit("press", e, ev.currentTarget as HTMLElement);
  else emit("pick", e.id);
}
</script>

<template>
  <template v-for="e in items" :key="e.id">
    <div v-if="e.separator" class="chip-menu-divider" role="separator" />
    <div
      v-if="e.choices"
      class="chip-menu-choices"
      role="group"
      :aria-label="e.label"
      data-row
      @pointerenter="emit('over', e, $event.currentTarget as HTMLElement)"
    >
      <button
        v-for="c in e.choices"
        :key="c.id"
        type="button"
        class="chip-menu-choice"
        role="menuitemcheckbox"
        tabindex="-1"
        :aria-checked="c.on"
        :aria-label="c.label"
        :title="c.label"
        @click="emit('pick', c.id)"
      >
        {{ c.glyph }}
      </button>
    </div>
    <div
      v-else
      class="chip-menu-item"
      :class="{
        'chip-menu-disabled': !!e.disabled,
        'chip-menu-danger': e.danger,
        'chip-menu-opened': opened === e.id,
        'chip-menu-boxed': boxed(items),
      }"
      :role="role(e)"
      tabindex="-1"
      :aria-disabled="e.disabled ? 'true' : undefined"
      :aria-checked="ticked(e)"
      :aria-haspopup="e.submenu ? 'menu' : undefined"
      :aria-expanded="e.submenu ? opened === e.id : undefined"
      :title="e.disabled ?? undefined"
      :data-row="e.disabled ? undefined : ''"
      @pointerenter="emit('over', e, $event.currentTarget as HTMLElement)"
      @click="press(e, $event)"
    >
      <span v-if="boxed(items)" class="chip-menu-tick" aria-hidden="true">{{
        e.checked === "mixed" ? "–" : e.checked ? "✓" : ""
      }}</span>
      <span class="chip-menu-label">{{ e.label }}</span>
      <span v-if="e.submenu" class="chip-menu-more" aria-hidden="true">›</span>
    </div>
  </template>
</template>
