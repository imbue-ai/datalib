<script setup lang="ts">
// *Not in contacts*, the contacts card's second tab: everyone the sources
// know who is on no contact, whoever wrote the most first
// (`GET …/people/unfiled`). Select rows and *Add to contacts* makes each
// a contact with every handle a source ties to them (`peopleToAdd`). A sender marked not real is left out
// unless asked for. docs/dev/contacts.md § "The contacts list".
import { computed, onBeforeUnmount, onMounted, ref, shallowRef } from "vue";
import type { ColumnSpec } from "@/api";
import { copyToClipboard } from "@/clipboard";
import { filterToken } from "@/grid/query";
import type { MenuEntry, MenuMake } from "@/grid/menu";
import { subscribeLive } from "@/live";
import { pushToast } from "@/toasts";
import { writeHandle } from "@/uri";
import { personSource, searchSource } from "./cardSources";
import {
  addedSummary,
  addPeople,
  personName,
  contactsById,
  movesPeople,
  NOBODY,
  people,
  unfiledPeople,
} from "./contacts";
import { file } from "./annotations";
import {
  filterUnfiled,
  LIST_SORTS,
  peopleToAdd,
  sortList,
  unfiledSortKey,
  type ListSort,
  type UnfiledRow,
} from "./contactsTable";
import { annotating, ensureAnnotations, knownAbout } from "./annotating";
import type { Subject } from "./annotateMany";
import NameDialog from "./NameDialog.ce.vue";
import { useNameDialog } from "./nameDialog";
import TableGrid from "./TableGrid.ce.vue";
import type { TableGridApi } from "./tableGridApi";
import type { CardCtx } from "./types";

const props = defineProps<{ ctx: CardCtx }>();
const emit = defineEmits<{ added: [] }>();

const columns = ref<ColumnSpec[]>([]);
const rows = ref<UnfiledRow[]>([]);
const loaded = ref(false);
const error = ref<string | null>(null);
const filter = ref("");
const sort = ref<ListSort>("most");
const notReal = ref(false);
const busy = ref(false);
const listEl = ref<HTMLElement | null>(null);
const grid = shallowRef<TableGridApi<UnfiledRow> | null>(null);
const shown = computed(() =>
  sortList(filterUnfiled(rows.value, filter.value), sort.value, unfiledSortKey),
);

let asked = 0;
async function load() {
  const mine = ++asked;
  try {
    const t = await unfiledPeople(notReal.value);
    if (mine !== asked) return;
    if (JSON.stringify(t.columns) !== JSON.stringify(columns.value)) columns.value = t.columns;
    rows.value = t.rows;
    error.value = null;
  } catch (e) {
    if (mine === asked) error.value = (e as Error).message;
  } finally {
    if (mine === asked) loaded.value = true;
  }
}

async function add(targets: UnfiledRow[]) {
  if (targets.length === 0) return;
  busy.value = true;
  error.value = null;
  try {
    await people.ask(targets.map((r) => r.handle));
    const added = await addPeople(peopleToAdd(targets, (h) => people.get(h)?.sourceContacts ?? []));
    pushToast(addedSummary(added), "info");
    emit("added");
    await load();
  } catch (e) {
    error.value = (e as Error).message;
  } finally {
    busy.value = false;
  }
}

function addSelected() {
  void add(grid.value?.selectedRows() ?? []);
}

/// Hide a sender: the person files them out of the Annotations app's
/// label with the role `real` (spam), so this list leaves them out; or,
/// shown again, files them in.
async function setReal(targets: UnfiledRow[], real: boolean) {
  try {
    await file(
      targets.map((r) => r.handle),
      { role: "real" },
      real,
    );
    await load();
  } catch (e) {
    error.value = (e as Error).message;
  }
}

function openPerson(row: UnfiledRow) {
  props.ctx.host.open(personSource(row.handle, { seenIn: null }));
}

const { asking, askName } = useNameDialog();
void ensureAnnotations();
const subject = (r: UnfiledRow): Subject => ({
  target: writeHandle(r.handle) ?? r.handle,
  name: personName(r.handle, r.person.label, people.get(r.handle) ?? NOBODY),
});

/// Its own entries, and labels, stars and a thumb for every row aimed at.
function menu(row: UnfiledRow, targets: UnfiledRow[]): MenuMake {
  const subjects = targets.map(subject);
  const own = entriesOn(row, targets);
  return {
    entries: () => [...own, { separator: true, name: "" }, ...annotating(subjects, askName)],
    until: knownAbout(subjects),
  };
}

function entriesOn(row: UnfiledRow, targets: UnfiledRow[]): MenuEntry[] {
  // The name the row's chip shows, not the index's: "Slack user" where
  // the index has only the id.
  const name = personName(row.handle, row.person.label, people.get(row.handle) ?? NOBODY);
  return [
    {
      name: targets.length === 1 ? "Add to contacts" : `Add ${targets.length} to contacts`,
      action: () => void add(targets),
    },
    { name: "Open", action: () => openPerson(row) },
    row.marks.length
      ? {
          name: targets.length === 1 ? "Show this sender" : `Show these ${targets.length} senders`,
          action: () => void setReal(targets, true),
        }
      : {
          name: targets.length === 1 ? "Hide this sender" : `Hide these ${targets.length} senders`,
          action: () => void setReal(targets, false),
        },
    {
      name: `Everything from ${name}`,
      action: () => props.ctx.host.open(searchSource(filterToken("from", row.handle, false))),
    },
    { separator: true, name: "" },
    {
      name: `Copy “${name}”`,
      action: () =>
        void copyToClipboard(name).then((ok) =>
          ok ? pushToast(`Copied ${name}`, "info") : pushToast("The clipboard refused the copy"),
        ),
    },
  ];
}

const chips = {
  who: (handle: string) => people.lookup(handle),
  contact: (id: string) => contactsById.lookup(id),
};

const stopPeople = people.subscribe(() => grid.value?.refreshCells(["person"]));
let stopLive: (() => void) | null = null;
onMounted(() => {
  void load();
  stopLive = subscribeLive(
    {
      root: (e) => {
        if (movesPeople(e)) void load();
      },
      resync: () => void load(),
    },
    { onScreen: listEl.value ?? undefined },
  );
});
onBeforeUnmount(() => {
  stopPeople();
  stopLive?.();
});
</script>

<template>
  <div ref="listEl" class="contacts-list">
    <div class="contacts-bar">
      <input
        v-model="filter"
        class="contacts-input"
        type="search"
        placeholder="Filter by name or handle"
        aria-label="Filter people not in contacts"
      />
      <select
        v-model="sort"
        class="contacts-input contacts-sort"
        aria-label="Sort people not in contacts"
      >
        <option v-for="s in LIST_SORTS" :key="s.sort" :value="s.sort">{{ s.label }}</option>
      </select>
      <span v-if="loaded" class="contacts-count">
        {{ shown.length === rows.length ? rows.length : `${shown.length} of ${rows.length}` }}
        {{ rows.length === 1 ? "person" : "people" }}
      </span>
      <label class="contacts-switch">
        <input v-model="notReal" type="checkbox" @change="load" />
        Show senders marked not real
      </label>
      <button type="button" class="contacts-button" :disabled="busy" @click="addSelected">
        Add selected to contacts
      </button>
    </div>
    <div v-if="error" class="contacts-error">{{ error }}</div>
    <p v-if="!loaded && !error" class="contacts-empty">Loading…</p>
    <p v-if="loaded && !error && rows.length === 0" class="contacts-empty">
      Everyone your sources know is in your contacts.
    </p>
    <div class="contacts-grid">
      <TableGrid
        :columns="columns"
        :rows="shown"
        rowKey="handle"
        :selectable="true"
        :chips="chips"
        :menu="(anchor, targets) => menu(anchor, targets)"
        :subject="subject"
        @ready="(api) => (grid = api)"
        @cellDoubleClick="(row) => openPerson(row)"
        @openCard="(source) => props.ctx.host.open(source)"
      />
    </div>
    <NameDialog v-if="asking" :asking="asking" />
  </div>
</template>
