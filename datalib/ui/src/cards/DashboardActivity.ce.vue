<script setup lang="ts">
// The newest documents in the library, each opening its document. Nothing
// at all in a library with no index, which has none to list.
import { onBeforeUnmount, ref } from "vue";
import type { SearchRow } from "@/api";
import { iconUrl } from "@/config/icons";
import { writeNode } from "@/uri";
import EntityChip from "./EntityChip.ce.vue";
import { onNodeChipsMoved, titleOfNode } from "./nodeChip";
import type { Dashboard } from "./useDashboard";

defineProps<{ d: Dashboard }>();

const namesMoved = ref(0);
onBeforeUnmount(onNodeChipsMoved(() => namesMoved.value++));
function titled(doc: SearchRow): string {
  void namesMoved.value;
  return titleOfNode(writeNode(doc.uuid), doc.name || doc.kind);
}
</script>

<template>
  <section v-if="d.hasIndex" class="panel" aria-label="Latest activity">
    <h2 class="panel-head">
      <span class="section-title">Latest activity</span>
      <button class="link" @click="d.open('searchView()')">Search everything</button>
    </h2>
    <p v-if="d.recent.length === 0" class="empty">Nothing indexed yet.</p>
    <!-- A row, not a button: a source's chip sits inside it, and a link
         inside a button is not allowed. -->
    <div
      v-for="doc in d.recent"
      :key="doc.uuid"
      class="row recent"
      role="link"
      tabindex="0"
      @click="d.openDocument(doc)"
      @keydown.enter="d.openDocument(doc)"
    >
      <EntityChip
        v-if="doc.source_ref?.entity"
        :uri="doc.source_ref.entity"
        :shown="doc.source_ref.label"
        quiet
        :open-card="(source) => d.open(source)"
      />
      <img
        v-else-if="iconUrl(doc.source_ref?.icon)"
        class="tile tile-small"
        :src="iconUrl(doc.source_ref?.icon)!"
        alt=""
      />
      <strong class="recent-title">{{ titled(doc) }}</strong>
      <span class="recent-snippet">{{ doc.snippet }}</span>
      <span class="muted">{{ d.when(doc.touched_at) }}</span>
    </div>
  </section>
</template>
