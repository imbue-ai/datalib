<script setup lang="ts">
// One search box over a list to pick from, the first one picked by Enter:
// what "Add to a contact…" and "Add to Riker…" on a person's page open.
// The card answers what was typed; `ready` is whether `options` are for
// it yet, so an Enter pressed before the answer waits for it.
import { nextTick, onMounted, ref, watch } from "vue";

export type PickOption = { id: string; label: string; note?: string | null };

const props = defineProps<{
  label: string;
  query: string;
  options: PickOption[];
  ready: boolean;
  disabled?: boolean;
}>();
const emit = defineEmits<{ "update:query": [q: string]; pick: [id: string]; close: [] }>();

const input = ref<HTMLInputElement | null>(null);
const active = ref(0);
const entered = ref(false);

onMounted(async () => {
  await nextTick();
  input.value?.focus();
  input.value?.select();
});

function pickActive() {
  const option = props.options[active.value];
  if (!option || props.disabled) return;
  emit("pick", option.id);
}

watch(
  () => [props.options, props.ready] as const,
  () => {
    if (active.value >= props.options.length) active.value = 0;
    if (!entered.value || !props.ready) return;
    entered.value = false;
    pickActive();
  },
);

function onInput(ev: Event) {
  active.value = 0;
  entered.value = false;
  emit("update:query", (ev.target as HTMLInputElement).value);
}

function onKey(ev: KeyboardEvent) {
  const n = props.options.length;
  if (ev.key === "ArrowDown" && n) active.value = (active.value + 1) % n;
  else if (ev.key === "ArrowUp" && n) active.value = (active.value + n - 1) % n;
  else if (ev.key === "Escape") emit("close");
  else if (ev.key === "Enter") {
    if (props.ready) pickActive();
    else entered.value = true;
  } else return;
  ev.preventDefault();
}
</script>

<template>
  <div class="pick">
    <div class="pick-bar">
      <input
        ref="input"
        class="pick-input"
        role="combobox"
        aria-expanded="true"
        aria-controls="pick-options"
        :aria-activedescendant="options.length ? `pick-${active}` : undefined"
        :aria-label="label"
        :placeholder="label"
        :value="query"
        @input="onInput"
        @keydown="onKey"
      />
      <button type="button" class="pick-cancel" @click.stop="emit('close')">Cancel</button>
    </div>
    <ul id="pick-options" class="pick-options" role="listbox" :aria-label="label">
      <li
        v-for="(o, i) in options"
        :id="`pick-${i}`"
        :key="o.id"
        class="pick-option"
        role="option"
        :aria-selected="i === active"
        :aria-disabled="disabled"
        @mousemove="active = i"
        @click.stop="disabled || emit('pick', o.id)"
      >
        <span>{{ o.label }}</span>
        <span v-if="o.note" class="pick-note">{{ o.note }}</span>
      </li>
    </ul>
    <p v-if="ready && options.length === 0" class="pick-none">Nobody here goes by that.</p>
  </div>
</template>

<style>
.pick {
  max-width: 34rem;
  margin-top: 0.5rem;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-surface);
}
.pick-bar {
  display: flex;
  gap: 0.4rem;
  padding: 0.4rem;
}
.pick-input {
  flex: 1;
  min-width: 0;
  font: inherit;
  padding: 0.2rem 0.4rem;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-input-bg);
  color: var(--datalib-fg);
}
.pick-cancel {
  font: inherit;
  padding: 0.2rem 0.6rem;
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-bg);
  color: var(--datalib-fg);
  cursor: pointer;
}
.pick-options {
  margin: 0;
  padding: 0 0 0.25rem;
  list-style: none;
}
.pick-option {
  display: flex;
  flex-wrap: wrap;
  gap: 0 0.5rem;
  padding: 0.25rem 0.6rem;
  cursor: pointer;
}
.pick-option[aria-selected="true"] {
  background: var(--datalib-hover);
}
.pick-option[aria-disabled="true"] {
  cursor: default;
  opacity: 0.6;
}
.pick-note,
.pick-none {
  color: var(--datalib-muted);
}
.pick-none {
  margin: 0;
  padding: 0 0.6rem 0.4rem;
}
</style>
