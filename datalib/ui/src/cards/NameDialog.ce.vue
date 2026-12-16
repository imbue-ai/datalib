<script setup lang="ts">
// The question `useNameDialog` asks: a title, a box and OK. Enter answers
// it; Escape, Cancel or a click outside answers nothing.
import { onUnmounted, ref } from "vue";
import { keepFocus } from "@/keyboardFocus";
import type { Asking } from "./nameDialog";

const props = defineProps<{ asking: Asking }>();
const name = ref(props.asking.initial);

const giveFocusBack = keepFocus();
onUnmounted(giveFocusBack);

const vFocusSelect = {
  mounted(el: HTMLInputElement) {
    el.focus();
    el.select();
  },
};
</script>

<template>
  <div class="name-ask-backdrop" @click.self="asking.answer(null)">
    <form class="name-ask" @submit.prevent="asking.answer(name)">
      <label class="name-ask-title" for="name-ask-input">{{ asking.title }}</label>
      <input
        id="name-ask-input"
        v-model="name"
        v-focus-select
        @keydown.esc.prevent="asking.answer(null)"
      />
      <div class="name-ask-buttons">
        <button type="button" @click="asking.answer(null)">Cancel</button>
        <button type="submit" class="name-ask-ok" :disabled="!name.trim()">OK</button>
      </div>
    </form>
  </div>
</template>

<style>
.name-ask-backdrop {
  position: fixed;
  inset: 0;
  z-index: 1500;
  display: flex;
  align-items: flex-start;
  justify-content: center;
  padding-top: 15vh;
  background: color-mix(in srgb, var(--datalib-fg) 18%, transparent);
}
.name-ask {
  width: min(360px, calc(100vw - 32px));
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 14px;
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  box-shadow: 0 8px 24px color-mix(in srgb, var(--datalib-fg) 20%, transparent);
}
.name-ask-title {
  font-weight: 600;
}
.name-ask input {
  font: inherit;
  padding: 4px 6px;
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
}
.name-ask-buttons {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
.name-ask-buttons button {
  font: inherit;
  padding: 3px 12px;
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  cursor: pointer;
}
.name-ask-buttons .name-ask-ok {
  color: var(--datalib-bg);
  background: var(--datalib-accent);
  border-color: var(--datalib-accent);
}
.name-ask-buttons button:disabled {
  opacity: 0.5;
  cursor: default;
}
</style>
