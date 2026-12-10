// What the chrome and the chips can ask of the browser — show a card,
// show a thing where it lives in the Library — without reaching into it.
// BrowserView registers itself here. The toolbar is there before it: the
// browser mounts only once the app has read its config, behind a
// first-run screen not at all, so what is asked for sooner waits for it.
import { ref } from "vue";
import { searchSource } from "@/cards/cardSources";
import { SOURCES_CARD } from "@/cards/sourcesAsk";

export { SOURCES_CARD };
export const LOG_CARD = "logView()";
export const SEARCH_CARD = "searchView()";

export type SurfaceCommands = {
  // Show `source`: the tab showing exactly it, else a new tab in front.
  showCard(source: string): void;
  // Show what the `datalib:` name `name` names where it lives in the
  // Library tree, and open it in this tab.
  locate(name: string): void;
};

export const surface = ref<SurfaceCommands | null>(null);

const waiting: ((s: SurfaceCommands) => void)[] = [];

/// Called by BrowserView once its tabs are in place, and as it unmounts.
/// What was asked for before then is done then.
export function registerSurface(commands: SurfaceCommands | null) {
  surface.value = commands;
  if (commands) for (const ask of waiting.splice(0)) ask(commands);
}

function ask(f: (s: SurfaceCommands) => void) {
  if (surface.value) f(surface.value);
  else waiting.push(f);
}

export function showDataSources() {
  showCard(SOURCES_CARD);
}

/// Show the card `source` names, opening it where none is: a chip in
/// the chrome double-clicked, or one of its menu's entries.
export function showCard(source: string) {
  ask((s) => s.showCard(source));
}

/// A search on `q`, in a tab of its own.
export function searchFor(q: string) {
  showCard(searchSource(q));
}

/// "Show in canonical location".
export function locate(name: string) {
  ask((s) => s.locate(name));
}
