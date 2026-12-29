<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { RouterView } from "vue-router";
import SyncProgressChrome from "@/components/SyncProgressChrome.vue";
import ToastStack from "@/components/ToastStack.vue";
import AgentHandoffModal from "@/components/AgentHandoffModal.vue";
import FirstRunView from "@/views/FirstRunView.vue";
import ConfigErrorView from "@/views/ConfigErrorView.vue";
import NewerRootView from "@/views/NewerRootView.vue";
import PassIndicator from "@/components/PassIndicator.vue";
import { fetchConfig, openRequest, type ConfigResponse } from "@/api";
import { newestAnswer, subscribeLive } from "@/live";
import CommandBox from "@/components/CommandBox.vue";
import LibraryCrumb from "@/components/LibraryCrumb.vue";
import { isDesktopApp } from "@/desktop";
import { compactionView, missingData, upgradeView } from "@/pass";
import { watchModelStarts } from "@/modelStarts";
import { useUpgradeRows } from "@/upgradeRows";
import { heldErrors, holdErrors } from "@/toasts";
import { hasIndex } from "@/indexApplet";
import { LOG_CARD, showCard, showDataSources } from "@/surface";

// The app window has no browser chrome, so it draws the two buttons a
// tab would have; the browser keeps its own.
const desktop = isDesktopApp();
// On macOS the desktop app's page runs under the title bar (the Tauri
// shell's `under_title_bar`): the toolbar is the title bar, so it leaves
// the window buttons room and its empty areas move the window.
const underTitleBar = desktop && /Mac/.test(navigator.platform);

// The gate in front of the whole app, for the states where showing the
// app would be a lie.
const config = ref<ConfigResponse | null>(null);
const checked = ref(false);

const gate = computed<"first-run" | "newer-root" | "config-error" | null>(() => {
  const c = config.value;
  if (!c) return null;
  // A refused root comes first: with no store open, "no config" and
  // "not ready" are both consequences of it, not states of their own.
  if (c.newer_root) return "newer-root";
  if (!c.exists) return "first-run";
  if (!c.app_ready) return "config-error";
  // An upgrade does not close the library: while it runs, what the app
  // shows may be incomplete, and the chip says so (AGENTS.md §"While an
  // upgrade runs, the app may show less").
  return null;
});

/// Set once the cards have been shown. From then on the gate hides
/// them rather than unmounting them: a config broken for a moment (an
/// agent's write caught half done, a `git checkout`) must not cost every
/// open card its scroll, selection and query.
const cardsShown = ref(false);
watch(
  () => checked.value && !gate.value,
  (open) => {
    if (open) cardsShown.value = true;
  },
  { immediate: true },
);

/// Only the newest answer is kept: an older "not ready" landing after a
/// newer "ready" would put the gate up over a config that is fine. One
/// fetch at a time, at most four a second: every move of the loop's
/// record sends a `pass_changed`, a pass over the steps moves it twice
/// per step, milliseconds apart, and the pill need not show every one.
const refresh = newestAnswer(
  () => fetchConfig().catch(() => null),
  (next) => {
    // Before the cards mount, so the first of them already knows.
    if (next?.app_ready) hasIndex.value = next.has_index;
    config.value = next;
    checked.value = true;
  },
  { spacing: 250 },
);

// Initializing just wrote the config, so drop the gate on the click
// rather than on the round trip after it — `refresh` then replaces this
// guess with the truth, and `config_changed` would have anyway.
function onInitialized() {
  if (config.value) config.value = { ...config.value, exists: true, app_ready: true };
  refresh();
}

// The toolbar's pills. A failed upgrade, or steps the launch found in a
// shape this version does not read, come back on the next page load;
// a finished "Compact the library" stays dismissed, by its id, in this
// browser, or it would greet every reload until the server restarts.
const upgradeDismissed = ref(false);
const upgradeRows = useUpgradeRows(() => config.value?.upgrade.request ?? null);
const upgradePill = computed(() =>
  config.value
    ? upgradeView(config.value.upgrade, upgradeRows.value, upgradeDismissed.value)
    : null,
);
const DISMISSED_KEY = "datalib.dismissedCompaction";
function readDismissed(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(DISMISSED_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}
const compactionDismissed = ref<string[]>(readDismissed());
const compactionPill = computed(() => {
  const pass = config.value?.compaction ?? null;
  return compactionView(pass, !!pass && compactionDismissed.value.includes(pass.id));
});
function dismissCompaction() {
  const id = config.value?.compaction?.id;
  if (!id) return;
  compactionDismissed.value = [...compactionDismissed.value, id].slice(-20);
  try {
    localStorage.setItem(DISMISSED_KEY, JSON.stringify(compactionDismissed.value));
  } catch {
    // Private windows and blocked storage: dismissed for this page only.
  }
}

// While the line under the toolbar says the library is being updated,
// errors are held there rather than toasted (`toasts.ts`): it turns red,
// counts them, and lists them on a click.
const updating = computed(() => !gate.value && !!config.value && missingData(config.value.upgrade));
const unsure = computed(() => !checked.value || !!config.value?.upgrade.migrating);
watch(() => updating.value || (unsure.value ? null : false), holdErrors, { immediate: true });
const heldShown = ref(false);
const heldLabel = computed(() => {
  const n = heldErrors.length;
  return `${n} ${n === 1 ? "error" : "errors"}`;
});

let stop: (() => void) | null = null;
let stopModelStarts: (() => void) | null = null;
onMounted(() => {
  refresh();
  stopModelStarts = watchModelStarts();
  stop = subscribeLive({
    root: (e) => {
      if (e.kind === "config_changed" || e.kind === "pass_changed") refresh();
    },
    resync: refresh,
  });
});
onUnmounted(() => {
  stop?.();
  stopModelStarts?.();
});
</script>

<template>
  <main class="datalib-shell">
    <!-- The toolbar: the app and library names, and the search box. The
         first-run screen keeps the names, which are the way back to the
         other libraries; there is nothing yet to sync or search. -->
    <nav
      v-if="!gate || gate === 'first-run'"
      class="datalib-toolbar"
      :class="{ 'datalib-toolbar--titlebar': underTitleBar }"
      aria-label="App"
      data-tauri-drag-region
    >
      <div class="datalib-toolbar-start" data-tauri-drag-region>
        <LibraryCrumb :config-path="config?.path ?? null" />
      </div>
      <template v-if="!gate">
        <div class="datalib-toolbar-sync" data-tauri-drag-region>
          <PassIndicator
            :view="upgradePill"
            testid="upgrade-pill"
            @dismiss="upgradeDismissed = true"
            @act="(steps) => openRequest(steps, 'upgrade')"
          />
          <PassIndicator
            :view="compactionPill"
            testid="compaction-pill"
            @dismiss="dismissCompaction"
          />
          <SyncProgressChrome />
        </div>
        <!-- Up before the config is read, so nothing typed early is lost. -->
        <div v-if="hasIndex" class="datalib-toolbar-search"><CommandBox /></div>
      </template>
    </nav>
    <div
      v-if="updating"
      class="datalib-strip"
      :class="{ 'datalib-strip--errors': heldErrors.length > 0 }"
      role="status"
      data-testid="upgrade-strip"
    >
      <p>
        Updating your library for this version of Datalib. Search and some documents may be missing
        until it finishes. Nothing is being downloaded again.
        <button
          v-if="heldErrors.length > 0"
          type="button"
          class="datalib-strip-button datalib-upgrade-strip-toggle"
          :aria-expanded="heldShown"
          data-testid="upgrade-strip-errors"
          @click="heldShown = !heldShown"
        >
          {{ heldLabel }}
        </button>
      </p>
      <ul v-if="heldShown && heldErrors.length > 0" class="datalib-upgrade-strip-list">
        <li v-for="m in heldErrors" :key="m">{{ m }}</li>
      </ul>
    </div>

    <div
      v-if="!gate && !hasIndex"
      class="datalib-strip datalib-strip--info"
      role="status"
      data-testid="no-index-strip"
    >
      <p>
        This library has no search index (<code>config.toml</code> runs no
        <code>unified_grid_and_search_index</code> applet), so only its syncs show here:
        <button type="button" class="datalib-strip-button" @click="showDataSources">Sources</button
        >,
        <button type="button" class="datalib-strip-button" @click="showCard(LOG_CARD)">Log</button>.
      </p>
    </div>

    <!-- The cards go edge to edge; the gates keep the shell's
         padding, set here. -->
    <div v-if="gate" class="datalib-gate">
      <FirstRunView
        v-if="gate === 'first-run' && config"
        :config="config"
        @initialized="onInitialized"
      />
      <NewerRootView v-else-if="gate === 'newer-root' && config" :config="config" />
      <ConfigErrorView
        v-else-if="gate === 'config-error' && config"
        :config="config"
        @saved="refresh"
      />
    </div>
    <div v-if="cardsShown" v-show="!gate" class="datalib-cards">
      <RouterView />
    </div>
    <ToastStack />
    <!-- Agent hand-off instructions dialog; opened via handoff.ts from
         the card surface and the config editor. -->
    <AgentHandoffModal />
  </main>
</template>

<style>
/* Only there to be hidden behind the gate; lays nothing out itself. */
.datalib-cards {
  display: contents;
}

.datalib-shell {
  /* Viewport-pinned flex column: the toolbar takes its natural height
     and the routed view flexes into the rest, so full-height views
     (the card layout) reach the bottom without guessing the chrome height.
     min-height (not height) so taller views (sync) still
     scroll the page normally. */
  display: flex;
  flex-direction: column;
  min-height: 100vh;
  box-sizing: border-box;
}
.datalib-strip {
  flex: 0 0 auto;
  margin: 0;
  padding: 3px 14px;
  border-bottom: 1px solid var(--datalib-warn-border);
  background: var(--datalib-warn-bg);
  color: var(--datalib-warn-fg);
  font-size: var(--datalib-font-size-small);
}
.datalib-strip p {
  margin: 0;
}
.datalib-strip--info {
  border-bottom-color: var(--datalib-border);
  background: var(--datalib-sidebar);
  color: var(--datalib-muted);
}
.datalib-strip--errors {
  border-bottom-color: var(--datalib-error-border);
  background: var(--datalib-error-bg);
  color: var(--datalib-error-fg);
}
.datalib-upgrade-strip-toggle {
  margin-left: 6px;
}
.datalib-strip-button {
  padding: 0;
  border: 0;
  background: none;
  color: inherit;
  font: inherit;
  font-weight: 600;
  text-decoration: underline;
  cursor: pointer;
}
.datalib-upgrade-strip-list {
  margin: 4px 0 2px;
  padding-left: 18px;
  max-height: 30vh;
  overflow-y: auto;
  overflow-wrap: anywhere;
}
.datalib-gate {
  flex: 1 1 auto;
  display: flex;
  flex-direction: column;
  padding: 1rem;
}
.datalib-toolbar {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  gap: 4px;
  height: var(--datalib-toolbar-h);
  box-sizing: border-box;
  padding: 0 10px;
  background: var(--datalib-ground);
  border-bottom: 1px solid var(--datalib-border);
}
/* The title bar's height, whatever the density: the window buttons are
   placed once, when the window opens, at this bar's middle. So its
   controls keep their step-0 height too; taller ones crowd a 40px bar. */
.datalib-toolbar--titlebar {
  --datalib-control-h: 24px;
  height: 40px;
  padding-left: 92px;
  -webkit-user-select: none;
  user-select: none;
}
/* The search box at the right end. As the window narrows the search
   box shrinks first, from 440px to its min-width (its far larger
   flex-shrink leaves it nearly all the shrinking); past that the
   crumb's library name ellipsizes. The desktop shell's minimum window
   width (MIN_WINDOW_WIDTH in datalib/tauri/src/main.rs) keeps both in
   view. */
.datalib-toolbar-start {
  flex: 1 1 auto;
  display: flex;
  align-items: center;
  gap: 4px;
  min-width: 0;
}
.datalib-toolbar-sync {
  flex: 0 0 auto;
  display: flex;
  gap: 8px;
}
.datalib-toolbar-search {
  flex: 0 1000 440px;
  min-width: 180px;
  display: flex;
}
</style>
