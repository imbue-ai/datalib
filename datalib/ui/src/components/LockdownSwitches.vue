<script setup lang="ts">
// Lockdown, in the status bar: whether libraries may reach the network
// and whether they may write outside their folders, each a switch, and how
// many attempts the locks refused in this library. The switches are the
// app's, for every library; the libraries screen and Settings show them too. Only in the desktop app on macOS; nothing
// is drawn anywhere else. A click asks the app, which confirms in its own
// dialog and restarts the library under the new switches.
import { onBeforeUnmount, onMounted, ref } from "vue";
import { lockdownState, setLockdown, type LockdownState } from "@/desktop";
import { networkLabel, networkTitle, refusedTitle, writesLabel, writesTitle } from "@/lockdown";
import { pushToast } from "@/toasts";

const state = ref<LockdownState | null>(null);
let timer: ReturnType<typeof setInterval> | undefined;

async function load() {
  state.value = await lockdownState();
}

async function set(network: boolean, writes: boolean) {
  const refused = await setLockdown(network, writes);
  if (refused) pushToast(refused, "error");
  await load();
}

onMounted(async () => {
  await load();
  if (state.value) timer = setInterval(load, 5000);
});
onBeforeUnmount(() => clearInterval(timer));
</script>

<template>
  <div v-if="state" class="lockdown" role="group" aria-label="Lockdown, for all of Datalib">
    <button
      class="lockdown-switch"
      :class="{ on: state.network }"
      :title="networkTitle(state)"
      @click="set(!state.network, state.writes)"
    >
      {{ networkLabel(state) }}
    </button>
    <button
      class="lockdown-switch"
      :class="{ on: state.writes }"
      :title="writesTitle(state)"
      @click="set(state.network, !state.writes)"
    >
      {{ writesLabel(state) }}
    </button>
    <span v-if="state.refused > 0" class="lockdown-refused" :title="refusedTitle(state)">
      {{ state.refused }} refused
    </span>
  </div>
</template>

<style scoped>
.lockdown {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  gap: 4px;
}
.lockdown-switch {
  height: calc(var(--datalib-control-h) - 6px);
  border: 1px solid var(--datalib-border);
  border-radius: var(--datalib-radius);
  background: var(--datalib-surface);
  color: var(--datalib-muted);
  cursor: pointer;
  font: inherit;
  padding: 0 8px;
}
.lockdown-switch.on {
  color: var(--datalib-fg);
  font-weight: 600;
}
.lockdown-refused {
  color: var(--datalib-error-fg);
  cursor: help;
}
</style>
