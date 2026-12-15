<script setup lang="ts">
// The Sources card: the tree of what config.toml declares over
// `GET /api/manage/rows`, drawn by TableGrid — a header that says what
// the last sync did, notices as strips above the table, and a status
// column that says its word before its time. Its logic is
// sourcesCardModel.ts.
import { computed, onBeforeUnmount, onMounted } from "vue";
import type { Column } from "@slickgrid-universal/common";
import type { CardCtx } from "./types";
import type { Quantity, StatusView } from "@/api";
import { quantityText, renderQuantity } from "./cellRenderers";
import TableGrid from "./TableGrid.ce.vue";
import SourceWizard from "@/components/SourceWizard.vue";
import ConfirmDialog from "@/components/ConfirmDialog.vue";
import PackagesDialog from "@/components/PackagesDialog.vue";
import { SOURCES_HELP, useSourcesCard, type Row } from "./sourcesCardModel";
import { formatRelative, formatStamp } from "@/config/timeFormat";
import { density } from "@/density";
import { statusTone } from "./dashboard";
import { entities } from "./entities";
import type { TableGridApi } from "./tableGridApi";

// `add`: open on the add-source form, as the Dashboard's "Add source" does.
const props = defineProps<{ ctx: CardCtx; add?: boolean; packages?: boolean }>();

props.ctx.setTitle("Sources");
props.ctx.setHelp(SOURCES_HELP);

const {
  banner,
  busy,
  parseError,
  configError,
  loadError,
  configPath,
  droppedRows,
  emptyDiagnosis,
  emptyTable,
  rowsError,
  manage,
  rows,
  syncAll,
  actions,
  openConfig,
  openAdd,
  contextMenuItems,
  isGroupOpenByDefault,
  onGridReady,
  canEditCell,
  onCellDoubleClicked,
  onCellEdit,
  onRowGroupOpened,
  isMovable,
  onRowMove,
  wizardOpen,
  wizardKey,
  takenIds,
  editing,
  closeWizard,
  onWizardSubmit,
  onWizardApp,
  appletIds,
  asking,
  packagesOpen,
  addPackageEntry,
  updatePackageEntry,
  removePackageEntry,
  retryPackage,
  failedPackages,
} = useSourcesCard(props.ctx);

/// What the header says when no action of this card has anything to
/// say: how the last sync went.
const runLine = computed(() => {
  if (!manage.value) return { ok: true, text: "Loading…" };
  const run = manage.value.run;
  if (!run) return { ok: true, text: "Not synced yet" };
  if (run.live) return { ok: true, text: "Syncing now" };
  return { ok: true, text: `Last sync finished ${formatRelative(run.finished_at, Date.now())}` };
});
const headLine = computed(() => banner.value ?? runLine.value);

const configBlocked = computed(() => busy.value || !!parseError.value || !!configError.value);

/// A part of the status cell that is a quantity: its figure, or the
/// word it has in place of one, then what the figure counts.
function quantityPart(cls: string, q: Quantity, counted: string): HTMLElement {
  const part = document.createElement("span");
  part.className = cls;
  if (q.detail) part.title = q.detail;
  const figure = renderQuantity(q);
  part.appendChild(figure);
  if (q.value != null) part.append(` ${counted}`);
  return part;
}

/// The status as a word first, then when: "Failed · 2 hours ago". A row
/// with work queued goes on to say how much and when it is done:
/// "Running · 2 minutes ago · 1,204 to go · 3m left"; a row at rest whose
/// last run left work undone says how much: "Stopped · 1 hour ago · 412
/// owed". A running step ends with what it says it is doing, which is
/// the one thing that moves while a long phase counts nothing: "building
/// the search indexes: 7 of 20 done". The mark carries
/// the word for assistive tech (`role="img"`), and the cell keeps the
/// shared `tg-status*` classes the tests read it by.
function statusCell(s: StatusView | null, row: Row | undefined): HTMLElement {
  const wrap = document.createElement("span");
  if (!s) return wrap;
  const key = s.key.replace(/[\s_]+/g, "-");
  wrap.className = `tg-status tg-status-${key} sx-status tone-${statusTone(s.key)}`;
  wrap.title = s.detail ? `${s.label} — ${s.detail}` : s.label;
  const mark = document.createElement("span");
  mark.className = s.key === "running" ? "tg-spinner sx-spinner" : "sx-dot";
  mark.setAttribute("role", "img");
  mark.setAttribute("aria-label", s.label);
  wrap.appendChild(mark);
  const word = document.createElement("span");
  word.className = "sx-word";
  word.setAttribute("aria-hidden", "true");
  word.textContent = s.label;
  wrap.appendChild(word);
  if (s.at) {
    const when = document.createElement("span");
    when.className = "tg-status-at sx-when";
    when.textContent = formatRelative(s.at, Date.now());
    when.title = formatStamp(s.at);
    wrap.appendChild(when);
  }
  if (row && row.queue?.value !== 0 && quantityText(row.queue)) {
    wrap.appendChild(quantityPart("sx-queue", row.queue, "to go"));
  }
  if (row && quantityText(row.eta)) wrap.appendChild(quantityPart("sx-eta", row.eta, "left"));
  if (row && quantityText(row.owed)) wrap.appendChild(quantityPart("sx-owed", row.owed, "owed"));
  if (row?.kind === "step" && s.key === "running" && s.detail) {
    const doing = document.createElement("span");
    doing.className = "sx-doing";
    doing.textContent = s.detail;
    wrap.appendChild(doing);
  }
  return wrap;
}

// Narrower than their types' defaults, so more of the table is in view
// before it scrolls sideways; Status is wider, for the queue and the ETA.
const columnOverrides: Record<string, Partial<Column<Row>>> = {
  name: { width: 270 },
  status: {
    width: 250,
    formatter: (_r, _c, value, _col, row) => statusCell(value as StatusView | null, row),
  },
  items: { width: 140 },
  disk: { width: 140 },
};

onMounted(() => {
  if (props.add) openAdd();
  if (props.packages) packagesOpen.value = true;
});

// A group's or step's Name is its chip (sourcesCardModel's `decorate`),
// a step under the short name the row gives it; the Status column beside
// it says what its dot would.
const chips = {
  who: () => undefined,
  entity: (uri: string) => entities.lookup(uri),
  keepLabels: true,
  quiet: true,
};
let grid: TableGridApi<Row> | null = null;
function onReady(api: TableGridApi<Row>) {
  grid = api;
  onGridReady(api);
}
const stopEntities = entities.subscribe(() => grid?.refreshCells(["name"]));
onBeforeUnmount(stopEntities);

// Rows sized to the density; the grid reads its height once, so a
// change rebuilds it.
const rowHeight = computed(() => Math.round(28 + 8 * density.value));
</script>

<template>
  <section ref="cardEl" class="sx">
    <header class="sx-head">
      <p
        class="sx-line"
        :class="headLine.ok ? 'sx-line-ok' : 'sx-line-bad'"
        :title="headLine.text"
        role="status"
      >
        {{ headLine.text }}
      </p>
      <button
        class="sx-btn"
        :class="{ 'sx-btn-danger': syncAll.glyph === 'stop' }"
        :disabled="configBlocked || !!syncAll.blocked"
        :title="syncAll.blocked ?? syncAll.label"
        @click="
          syncAll.stops.length > 0 ? actions.stopSyncs(syncAll.stops) : actions.runEverything()
        "
      >
        {{ syncAll.label }}
      </button>
      <button class="sx-btn" :disabled="configBlocked" @click="packagesOpen = true">
        Packages
      </button>
      <button class="sx-btn sx-btn-primary" :disabled="configBlocked" @click="openAdd">
        Add source
      </button>
    </header>

    <p v-if="loadError" class="sx-strip sx-strip-bad">
      <span class="sx-strip-text">Could not load the config: {{ loadError }}</span>
    </p>
    <p v-if="parseError" class="sx-strip sx-strip-bad">
      <span class="sx-strip-text">
        <b>The config doesn’t parse,</b> so the table below can’t be trusted: {{ parseError }}
      </span>
    </p>
    <div v-else-if="configError" class="sx-strip sx-strip-bad">
      <span class="sx-strip-text">
        <b>Datalib won’t run this config.</b> {{ configError }} Nothing syncs, and applets don’t
        start, until it is fixed.
      </span>
      <button class="sx-btn" @click="openConfig">Show the config</button>
    </div>
    <div v-else-if="droppedRows.length" class="sx-strip sx-strip-bad">
      <span class="sx-strip-text">
        <b>
          {{ droppedRows.length }}
          {{ droppedRows.length === 1 ? "entry isn’t" : "entries aren’t" }} in the pipeline.
        </b>
        The rest of the config loaded and still syncs.
        <template v-for="(r, i) in droppedRows" :key="r.id"
          >{{ i ? "; " : "" }}<code>{{ r.id }}</code> — {{ r.dropped?.message }}</template
        >. You can also run <code>datalib-pipeline check {{ configPath }}</code
        >.
      </span>
      <button class="sx-btn" @click="openConfig">Show the config</button>
    </div>

    <div v-for="p in failedPackages" :key="p.id" class="sx-strip sx-strip-bad">
      <span class="sx-strip-text">
        <b>Couldn't fetch the {{ p.manifest?.name ?? p.id }} package</b> this library lists:
        {{ p.error }}.
        <template v-if="p.used_by.length">
          {{ p.used_by.join(", ") }} won't sync until it's here; everything else still does.
        </template>
      </span>
      <button class="sx-btn" @click="retryPackage(p)">Try again</button>
    </div>

    <div class="sx-grid">
      <TableGrid
        :key="rowHeight"
        :columns="manage?.columns ?? []"
        :rows="rows"
        :tree="true"
        :virtualizeRows="false"
        :actions="actions.buttons"
        :menu="contextMenuItems"
        :selectable="true"
        :openByDefault="isGroupOpenByDefault"
        :pinnedColumns="1"
        :columnOverrides="columnOverrides"
        :rowHeight="rowHeight"
        :movable="isMovable"
        :chips="chips"
        :canEdit="canEditCell"
        @ready="onReady"
        @cellDoubleClick="onCellDoubleClicked"
        @openCard="(source) => props.ctx.host.open(source)"
        @edit="onCellEdit"
        @rowGroupOpened="onRowGroupOpened"
        @move="onRowMove"
      />
    </div>

    <div v-if="emptyDiagnosis && !parseError" class="sx-strip sx-strip-bad">
      <span class="sx-strip-text">
        <b>This table is empty, and it shouldn’t be.</b> {{ emptyDiagnosis }}
      </span>
      <button class="sx-btn" @click="openConfig">Show the config</button>
    </div>
    <p v-else-if="emptyTable === 'loading' && !parseError" class="sx-empty" role="status">
      Loading the sources…
    </p>
    <p v-else-if="emptyTable === 'failed' && !parseError" class="sx-strip sx-strip-bad">
      <span class="sx-strip-text">Could not load the sources: {{ rowsError }}</span>
    </p>
    <p v-else-if="emptyTable === 'empty' && !parseError" class="sx-empty">
      Nothing configured yet. <b>Add source</b> walks you through one.
    </p>

    <Teleport to="body">
      <SourceWizard
        v-if="wizardOpen"
        :key="wizardKey"
        :taken-ids="takenIds"
        :applet-ids="appletIds"
        :editing="editing"
        :add-package="addPackageEntry"
        @close="closeWizard"
        @submit="onWizardSubmit"
        @app="onWizardApp"
      />
      <PackagesDialog
        v-if="packagesOpen"
        :add-package="addPackageEntry"
        :update-package="updatePackageEntry"
        :remove-package="removePackageEntry"
        :retry="retryPackage"
        @close="packagesOpen = false"
      />
      <ConfirmDialog
        v-if="asking"
        title="Remove"
        :message="asking.message"
        :check-label="asking.checkLabel"
        confirm-label="Remove"
        @answer="asking.resolve"
      />
    </Teleport>
  </section>
</template>
