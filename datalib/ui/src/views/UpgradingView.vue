<script setup lang="ts">
// The screen in front of the library while it is upgraded for this
// version: the launch's pass over the steps, then the request the server
// opens to re-run what it found in a shape this version does not read,
// the search index below them included. Nothing reads those stores
// meanwhile, so the cards would only show refusals; the screen says how
// far each source has got and when it is done. Once nothing is running
// and a source still waits, Sources is offered, to fix or turn it off.
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import type { ManageRow, Upgrade } from "@/api";
import { useApi } from "@/cards/cardApi";
import { changed, subscribeLive } from "@/live";
import { keepsItsName, upgradingView } from "@/pass";
import { showCard } from "@/surface";
import { uriFromEntity } from "@/cards/chipLinks";
import ChipMenu from "@/cards/ChipMenu.ce.vue";
import EntityChip from "@/cards/EntityChip.ce.vue";
import { adoptStyles } from "@/cards/documentStyles";
import "@/cards/chip.css";

adoptStyles(EntityChip, ChipMenu);

const props = defineProps<{ upgrade: Upgrade }>();
const emit = defineEmits<{ (e: "open-sources"): void }>();

const { fetchManageRows } = useApi();
const rows = ref<ManageRow[] | null>(null);

/// Only the newest answer is kept, so a slow one cannot bring back a
/// source that has since finished.
let asked = 0;
async function load() {
  if (props.upgrade.request === null) return;
  const mine = ++asked;
  try {
    const now = (await fetchManageRows()).rows;
    if (mine === asked) rows.value = now;
  } catch {
    // The rows are best effort: the screen says "Re-running" without them.
  }
}

// A queue's count and its estimate move with the step's metrics, which
// no live frame announces, so the rows are read again on a timer too.
const PROGRESS_EVERY_MS = 5000;
let timer: ReturnType<typeof setInterval> | null = null;
let unsubscribe: (() => void) | null = null;
onMounted(() => {
  void load();
  timer = setInterval(() => void load(), PROGRESS_EVERY_MS);
  unsubscribe = subscribeLive({
    root: (e) => {
      if (changed(e, "dag")) void load();
    },
    resync: load,
  });
});
onUnmounted(() => {
  if (timer) clearInterval(timer);
  unsubscribe?.();
});
watch(
  () => props.upgrade.request,
  () => void load(),
);

const view = computed(() => upgradingView(props.upgrade, rows.value));
/// Nothing is left running for the upgrade and yet the library still
/// waits: a re-run failed, or a source is turned off.
const stuck = computed(
  () =>
    !props.upgrade.migrating && props.upgrade.request === null && props.upgrade.rerender.length > 0,
);
</script>

<template>
  <section class="upgrading notice" data-testid="upgrading">
    <div class="card">
      <h2>{{ view.heading }}</h2>
      <p>{{ view.blurb }}</p>
      <ul class="rows" role="status" aria-live="polite">
        <li v-for="r in view.rows" :key="r.group" :data-state="r.state">
          <EntityChip
            :uri="uriFromEntity('group', r.group)"
            :shown="r.source"
            :short="keepsItsName(r.group)"
            quiet
            :open-card="showCard"
          />
          <span class="said">{{ r.said }}</span>
          <span v-if="r.error" class="error">{{ r.error }}</span>
        </li>
      </ul>
      <p v-if="stuck" class="sources">
        A source that cannot be re-run keeps the library waiting.
        <button class="btn ghost" @click="emit('open-sources')">Open Sources</button>
        to see its log, fix it or turn it off.
      </p>
    </div>
  </section>
</template>

<style scoped src="./notice.css"></style>
<style scoped>
.card {
  width: 100%;
  max-width: 48rem;
}
.rows {
  list-style: none;
  margin: 0.75rem 0;
  padding: 0;
}
.rows li {
  display: flex;
  align-items: baseline;
  gap: 0.75rem;
  padding: 0.25rem 0;
}
.said {
  color: var(--datalib-muted);
}
.error {
  color: var(--datalib-error-fg);
}
</style>
