<script setup lang="ts">
// `annotationsView()`: the Annotations app. With no argument, its labels,
// what agents suggested and the newest annotations; with `{label}`, what
// is filed under one label; with `{target, name}`, everything said about
// one thing, to change: its labels, stars, thumbs up or down and comments.
// What a person said is drawn with ✊ (`MARK`), so it is told from what a
// source said. Reads and writes `/applet/datalib_annotations/`
// (`annotations.ts`), and reads again whenever a curated store changes.
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { subscribeLive } from "@/live";
import { pushToast } from "@/toasts";
import { resolveTargets, targetChip } from "./annotationChips";
import {
  about,
  annotationsSource,
  AnnotationsError,
  comment,
  file,
  held,
  labels as readLabels,
  labelText,
  labelWithFiled,
  makeLabel,
  MARK,
  NO_APP,
  pick,
  rate,
  recent,
  removeAnnotation,
  removeLabel,
  renameLabel,
  review,
  saidBySources,
  sourceSaidText,
  suggestions as readSuggestions,
  suggestionText,
  type Annotation,
  type Label,
  type SourceSaid,
} from "./annotations";
import { fileUnder } from "./annotating";
import { carriesNames, droppedNames } from "./nodeDrag";
import NameDialog from "./NameDialog.ce.vue";
import { useNameDialog } from "./nameDialog";
import { chipElAt, chipOf, runChipAction } from "./chipActions";
import { movesPeople } from "./contacts";
import type { CardCtx } from "./types";

const props = defineProps<{
  ctx: CardCtx;
  label?: string | null;
  target?: string | null;
  name?: string | null;
}>();
const { asking, askName } = useNameDialog();
const target = props.target ?? null;
const labelUuid = props.label ?? null;
const shownAs = props.name ?? null;
const mode: "thing" | "label" | "app" = target ? "thing" : labelUuid ? "label" : "app";

props.ctx.setHelp(`
<p>What you say about anything in your library: the <b>labels</b> you file
it under, one to five <b>stars</b>, a <b>thumbs up or down</b>, and
<b>comments</b>. Labels are yours to make and to nest: a label inside
another is a kind of it, so <code>label:Work</code> finds what is filed
under "Clients" inside "Work" too.</p>
<p>What you said is marked ${MARK}. A source's own labels and stars (a
Gmail label, a Lightroom keyword or rating) are the source's, and search
finds both under one key: <code>label:</code>, <code>rating:</code>,
<code>pick:up</code>, <code>comment:</code>.</p>
<p>An agent's suggestion waits for your <em>Yes</em>; until then it is
filed nowhere and no search finds it. <em>No</em> is remembered.</p>`);

const all = ref<Label[]>([]);
const said = ref<Annotation[]>([]);
/// What the sources said of the thing, drawn without the mark.
const fromSources = ref<SourceSaid[]>([]);
const theLabel = ref<Label | null>(null);
const filed = ref<Annotation[]>([]);
const waiting = ref<Annotation[]>([]);
const newest = ref<Annotation[]>([]);
const error = ref<string | null>(null);
const absent = ref(false);
const busy = ref(false);
const loaded = ref(false);
const typedLabel = ref("");
const typedComment = ref("");
const newLabel = ref("");

const now = computed(() => held(said.value));
const knownPaths = computed(() =>
  all.value.filter((l) => l.role === null).map((l) => l.path.join(" › ")),
);

function title(): string {
  if (mode === "thing") return `Annotations: ${shownAs ?? target}`;
  if (mode === "label") {
    return theLabel.value ? labelText(theLabel.value.path) : "Label";
  }
  return "Annotations";
}

let asked = 0;
async function load() {
  const mine = ++asked;
  try {
    const labels = await readLabels();
    if (mine !== asked) return;
    all.value = labels;
    if (mode === "thing" && target) {
      said.value = (await about([target]))[target] ?? [];
      // A library with no index yet has nothing from its sources to show.
      fromSources.value =
        (await saidBySources([target]).catch((): Record<string, SourceSaid[]> => ({})))[target] ??
        [];
    } else if (mode === "label" && labelUuid) {
      const got = await labelWithFiled(labelUuid);
      theLabel.value = got.label;
      filed.value = got.filed;
    } else {
      [waiting.value, newest.value] = await Promise.all([readSuggestions(), recent(30)]);
    }
    if (mine !== asked) return;
    error.value = null;
    absent.value = false;
  } catch (e) {
    if (mine !== asked) return;
    absent.value = e instanceof AnnotationsError && e.absent;
    error.value = absent.value ? null : (e as Error).message;
  } finally {
    if (mine === asked) {
      loaded.value = true;
      props.ctx.setTitle(title());
    }
  }
}

async function act(run: () => Promise<unknown>) {
  busy.value = true;
  try {
    await run();
    await load();
  } catch (e) {
    pushToast((e as Error).message);
  } finally {
    busy.value = false;
  }
}

// ── One thing ──────────────────────────────────────────────────────────

/** The label a typed name or path names: one with that path, else by name. */
function typedBy(text: string): { label_uuid: string } | { label: string } {
  const path = text.split("›").map((s) => s.trim());
  const hit = all.value.find(
    (l) => l.path.join("\u0000").toLowerCase() === path.join("\u0000").toLowerCase(),
  );
  return hit ? { label_uuid: hit.label_uuid } : { label: text.trim() };
}

function giveLabel() {
  const text = typedLabel.value.trim();
  if (!text || !target) return;
  typedLabel.value = "";
  void act(() => file([target], typedBy(text), true, shownAs));
}

function takeLabel(a: Annotation) {
  if (!target || !a.label_uuid) return;
  void act(() => file([target], { label_uuid: a.label_uuid! }, null, shownAs));
}

function setStars(n: number) {
  if (!target) return;
  void act(() => rate([target], now.value.stars === n ? null : n, shownAs));
}

function setPick(v: 1 | -1) {
  if (!target) return;
  void act(() => pick([target], now.value.pick === v ? null : v, shownAs));
}

function addComment() {
  const text = typedComment.value.trim();
  if (!text || !target) return;
  typedComment.value = "";
  void act(() => comment(target, text, shownAs));
}

// ── The app and a label ────────────────────────────────────────────────

function openLabel(l: Label) {
  props.ctx.host.open(annotationsSource({ label: l.label_uuid }));
}

function addLabel() {
  const name = newLabel.value.trim();
  if (!name) return;
  newLabel.value = "";
  void act(() => makeLabel(name, mode === "label" ? labelUuid : null));
}

async function rename() {
  const l = theLabel.value;
  if (!l) return;
  const name = await askName(`Rename the label “${l.name}”`, l.name);
  if (name && name !== l.name) await act(() => renameLabel(l.label_uuid, name));
}

async function remove() {
  const l = theLabel.value;
  if (!l) return;
  await act(async () => {
    await removeLabel(l.label_uuid);
    pushToast(`Removed the label “${l.name}”`, "info");
  });
}

function unfile(a: Annotation) {
  if (!a.label_uuid) return;
  void act(() => file([a.target], { label_uuid: a.label_uuid! }, null));
}

function answer(a: Annotation, yes: boolean) {
  void act(() => review([a.annotation_uuid], yes));
}

// ── Dropping things on a label ─────────────────────────────────────────

const dropping = ref<string | null>(null);
const dropsOn = (uuid: string) => ({
  dragover: (e: DragEvent) => {
    if (!carriesNames(e.dataTransfer)) return;
    e.preventDefault();
    e.dataTransfer!.dropEffect = "copy";
    dropping.value = uuid;
  },
  dragleave: () => (dropping.value = null),
  drop: (e: DragEvent) => {
    dropping.value = null;
    const names = droppedNames(e.dataTransfer);
    if (names.length === 0) return;
    e.preventDefault();
    void fileUnder(uuid, names).then(load);
  },
});

function depth(l: Label): string {
  return `${(l.path.length - 1) * 1.1}rem`;
}

// ── Chips ──────────────────────────────────────────────────────────────

/** Draw the chip of what `a` is about into `el`, once. */
function chipInto(el: unknown, a: Annotation) {
  if (!(el instanceof HTMLElement) || el.dataset.drawn === a.target) return;
  el.dataset.drawn = a.target;
  el.replaceChildren(targetChip(a.target, a.shown_as));
  void resolveTargets(el, a.target, a.shown_as);
}

const chipHost = { openCard: (source: string) => void props.ctx.host.open(source) };

function onDblClick(ev: MouseEvent) {
  const el = chipElAt(ev.target);
  const chip = el ? chipOf(el, ev.target) : null;
  if (!chip) return;
  ev.preventDefault();
  void runChipAction("open", chip, chipHost);
}

function when(a: Annotation): string {
  return (a.edited_at_utc ?? a.decided_at_utc).slice(0, 10);
}

let stop: (() => void) | null = null;
onMounted(() => {
  props.ctx.setTitle(title());
  void load();
  stop = subscribeLive({ root: (e) => movesPeople(e) && void load(), resync: () => void load() });
});
onBeforeUnmount(() => stop?.());
</script>

<template>
  <div class="annotations-card" @dblclick="onDblClick">
    <p v-if="absent" class="annotations-muted">{{ NO_APP }}</p>
    <p v-else-if="error" class="annotations-error">{{ error }}</p>

    <template v-else-if="mode === 'thing'">
      <section class="annotations-section" aria-label="Labels">
        <h3>Labels</h3>
        <div class="annotations-labels">
          <span v-for="a in now.labels" :key="a.annotation_uuid" class="annotation-label">
            {{ labelText(a.label_path ?? []) }}
            <button
              type="button"
              class="annotation-off"
              :aria-label="`Take the label ${(a.label_path ?? []).join(' › ')} off`"
              :disabled="busy"
              @click="takeLabel(a)"
            >
              &times;
            </button>
          </span>
          <span
            v-for="a in now.notUnder"
            :key="a.annotation_uuid"
            class="annotation-label annotation-out"
            :title="`You said this is not under ${(a.label_path ?? []).join(' › ')}`"
          >
            {{ MARK }} not {{ (a.label_path ?? []).join(" › ") }}
            <button
              type="button"
              class="annotation-off"
              :aria-label="`Forget that this is not ${(a.label_path ?? []).join(' › ')}`"
              :disabled="busy"
              @click="takeLabel(a)"
            >
              &times;
            </button>
          </span>
        </div>
        <form class="annotations-add" @submit.prevent="giveLabel">
          <input
            v-model="typedLabel"
            list="annotations-known-labels"
            placeholder="Add a label"
            aria-label="Add a label"
            :disabled="busy"
          />
          <datalist id="annotations-known-labels">
            <option v-for="p in knownPaths" :key="p" :value="p" />
          </datalist>
        </form>
      </section>

      <section class="annotations-section annotations-row" aria-label="Stars and thumbs">
        <span class="annotations-mark" aria-hidden="true">{{ MARK }}</span>
        <span role="group" aria-label="Stars" class="annotations-stars">
          <button
            v-for="n in 5"
            :key="n"
            type="button"
            class="annotation-star"
            :aria-label="`${n} star${n === 1 ? '' : 's'}`"
            :aria-pressed="now.stars === n"
            :disabled="busy"
            @click="setStars(n)"
          >
            {{ (now.stars ?? 0) >= n ? "★" : "☆" }}
          </button>
        </span>
        <span role="group" aria-label="Thumbs" class="annotations-thumbs">
          <button
            type="button"
            class="annotation-thumb"
            aria-label="Thumbs up"
            :aria-pressed="now.pick === 1"
            :disabled="busy"
            @click="setPick(1)"
          >
            &#x1F44D;
          </button>
          <button
            type="button"
            class="annotation-thumb"
            aria-label="Thumbs down"
            :aria-pressed="now.pick === -1"
            :disabled="busy"
            @click="setPick(-1)"
          >
            &#x1F44E;
          </button>
        </span>
      </section>

      <section class="annotations-section" aria-label="Comments">
        <h3>Comments</h3>
        <ul class="annotations-comments">
          <li v-for="c in now.comments" :key="c.annotation_uuid" class="annotation-comment">
            <span class="annotations-mark" aria-hidden="true">{{ MARK }}</span>
            <span class="annotation-text">{{ c.text }}</span>
            <span class="annotations-muted">{{ when(c) }}</span>
            <button
              type="button"
              class="annotation-off"
              aria-label="Remove this comment"
              :disabled="busy"
              @click="act(() => removeAnnotation(c.annotation_uuid))"
            >
              &times;
            </button>
          </li>
        </ul>
        <form class="annotations-add" @submit.prevent="addComment">
          <textarea
            v-model="typedComment"
            rows="2"
            placeholder="Add a comment"
            aria-label="Add a comment"
            :disabled="busy"
          />
          <button type="submit" class="annotations-button" :disabled="busy || !typedComment.trim()">
            Comment
          </button>
        </form>
      </section>

      <section v-if="fromSources.length" class="annotations-section" aria-label="From the source">
        <h3>From the source</h3>
        <div class="annotations-labels">
          <span
            v-for="s in fromSources"
            :key="`${s.source_id}\u0000${s.kind}\u0000${s.value}`"
            class="annotation-label annotation-source"
            :title="`${s.source_id} says this (${s.kind})`"
          >
            {{ sourceSaidText(s) }}
          </span>
        </div>
      </section>

      <section v-if="now.waiting.length" class="annotations-section" aria-label="Suggested">
        <h3>Suggested</h3>
        <ul class="annotations-list">
          <li v-for="a in now.waiting" :key="a.annotation_uuid">
            <span>{{ suggestionText(a) }}</span>
            <span class="annotations-muted"
              >{{ a.agent }}{{ a.reason ? `: ${a.reason}` : "" }}</span
            >
            <button
              type="button"
              class="annotations-button"
              :disabled="busy"
              @click="answer(a, true)"
            >
              Yes
            </button>
            <button
              type="button"
              class="annotations-button"
              :disabled="busy"
              @click="answer(a, false)"
            >
              No
            </button>
          </li>
        </ul>
      </section>
    </template>

    <template v-else-if="mode === 'label'">
      <div class="annotations-bar">
        <button
          type="button"
          class="annotations-button"
          :disabled="busy || !theLabel"
          @click="rename"
        >
          Rename
        </button>
        <button
          type="button"
          class="annotations-button"
          :disabled="busy || theLabel?.role !== null || theLabel?.has_labels"
          :title="theLabel?.has_labels ? 'Move or remove the labels inside it first' : ''"
          @click="remove"
        >
          Remove
        </button>
        <form class="annotations-add" @submit.prevent="addLabel">
          <input v-model="newLabel" placeholder="New label inside" aria-label="New label inside" />
        </form>
      </div>
      <p v-if="loaded && filed.length === 0" class="annotations-muted">Nothing is filed here.</p>
      <ul
        class="annotations-list annotations-filed"
        :class="{ 'annotations-dropping': dropping === labelUuid }"
        aria-label="Filed here"
        v-on="dropsOn(labelUuid!)"
      >
        <li v-for="a in filed" :key="a.annotation_uuid">
          <span :ref="(el) => chipInto(el, a)" class="annotation-chip" />
          <button
            type="button"
            class="annotation-off"
            :aria-label="`Take ${a.shown_as ?? a.target} out of this label`"
            :disabled="busy"
            @click="unfile(a)"
          >
            &times;
          </button>
        </li>
      </ul>
    </template>

    <template v-else>
      <section class="annotations-section" aria-label="Labels">
        <h3>Labels</h3>
        <ul class="annotations-list">
          <li
            v-for="l in all"
            :key="l.label_uuid"
            :class="{ 'annotations-dropping': dropping === l.label_uuid }"
            :style="{ paddingLeft: depth(l) }"
            v-on="dropsOn(l.label_uuid)"
          >
            <button type="button" class="annotations-link" @click="openLabel(l)">
              {{ MARK }} {{ l.name }}
            </button>
            <span class="annotations-muted">{{ l.filed }}</span>
          </li>
        </ul>
        <form class="annotations-add" @submit.prevent="addLabel">
          <input v-model="newLabel" placeholder="New label" aria-label="New label" />
        </form>
      </section>
      <section v-if="waiting.length" class="annotations-section" aria-label="Suggested">
        <h3>Suggested</h3>
        <ul class="annotations-list">
          <li v-for="a in waiting" :key="a.annotation_uuid">
            <span :ref="(el) => chipInto(el, a)" class="annotation-chip" />
            <span>{{ suggestionText(a) }}</span>
            <span class="annotations-muted"
              >{{ a.agent }}{{ a.reason ? `: ${a.reason}` : "" }}</span
            >
            <button
              type="button"
              class="annotations-button"
              :disabled="busy"
              @click="answer(a, true)"
            >
              Yes
            </button>
            <button
              type="button"
              class="annotations-button"
              :disabled="busy"
              @click="answer(a, false)"
            >
              No
            </button>
          </li>
        </ul>
      </section>
      <section class="annotations-section" aria-label="Newest">
        <h3>Newest</h3>
        <p v-if="loaded && newest.length === 0" class="annotations-muted">
          Nothing yet: right-click anything's chip and choose <em>Annotate…</em>.
        </p>
        <ul class="annotations-list">
          <li v-for="a in newest" :key="a.annotation_uuid">
            <span :ref="(el) => chipInto(el, a)" class="annotation-chip" />
            <span>{{ MARK }} {{ suggestionText(a) }}</span>
            <span class="annotations-muted">{{ when(a) }}</span>
          </li>
        </ul>
      </section>
    </template>
    <NameDialog v-if="asking" :asking="asking" />
  </div>
</template>

<style>
.annotations-card {
  position: absolute;
  inset: 0;
  overflow: auto;
  padding: 0.5rem 0.75rem;
  color: var(--datalib-fg);
  background: var(--datalib-bg);
  font-size: var(--datalib-font-size);
}
.annotations-section {
  margin-bottom: 0.9rem;
}
.annotations-section h3 {
  margin: 0 0 0.35rem;
  font-size: 0.85em;
  font-weight: 600;
  color: var(--datalib-muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
.annotations-row,
.annotations-bar {
  display: flex;
  align-items: center;
  gap: 0.6rem;
  flex-wrap: wrap;
}
.annotations-labels {
  display: flex;
  flex-wrap: wrap;
  gap: 0.3rem;
  margin-bottom: 0.35rem;
}
.annotation-label {
  display: inline-flex;
  align-items: center;
  gap: 0.2rem;
  padding: 0.05rem 0.45rem;
  border: 1px solid var(--datalib-border-soft);
  border-radius: 999px;
  background: var(--datalib-surface);
}
.annotation-source {
  border-style: dashed;
}
.annotation-out {
  color: var(--datalib-muted);
  text-decoration: line-through;
}
.annotation-off,
.annotation-star,
.annotation-thumb {
  font: inherit;
  border: none;
  background: none;
  cursor: pointer;
  color: var(--datalib-muted);
  padding: 0 0.15rem;
}
.annotation-star {
  font-size: 1.15em;
  color: var(--datalib-accent, #c88a00);
}
.annotation-thumb {
  font-size: 1.1em;
  opacity: 0.45;
}
.annotation-thumb[aria-pressed="true"] {
  opacity: 1;
}
.annotations-add {
  display: flex;
  gap: 0.4rem;
  align-items: flex-start;
}
.annotations-add input,
.annotations-add textarea {
  font: inherit;
  flex: 1;
  min-width: 10rem;
  padding: 0.2rem 0.4rem;
  border: 1px solid var(--datalib-border-soft);
  border-radius: var(--datalib-radius);
  background: var(--datalib-surface);
  color: var(--datalib-fg);
}
.annotations-button,
.annotations-link {
  font: inherit;
  padding: 0.15rem 0.6rem;
  border: 1px solid var(--datalib-border-soft);
  border-radius: var(--datalib-radius);
  background: var(--datalib-surface);
  color: var(--datalib-fg);
  cursor: pointer;
}
.annotations-link {
  border: none;
  background: none;
  padding: 0;
  text-align: left;
}
.annotations-list,
.annotations-comments {
  list-style: none;
  margin: 0 0 0.4rem;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 0.3rem;
}
.annotations-list li,
.annotation-comment {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  flex-wrap: wrap;
}
.annotations-filed {
  min-height: 4rem;
}
.annotations-dropping {
  outline: 2px solid var(--datalib-accent);
  border-radius: var(--datalib-radius);
}
.annotation-text {
  white-space: pre-wrap;
}
.annotations-muted {
  color: var(--datalib-muted);
}
.annotations-error {
  color: var(--datalib-error, #b00020);
}
</style>
