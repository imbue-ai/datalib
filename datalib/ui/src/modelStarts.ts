// A toast that stays up while the search model compiles its GPU code again
// at every start on a mac: seconds on each sync and each first search, that
// nothing else on screen would show
// (`datalib/backend/runtime/src/model_starts.rs`).

import { fetchModelStarts } from "./api";
import { changed, newestAnswer, subscribeLive, type Unsubscribe } from "./live";
import { dismissToast, pushToast } from "./toasts";

export function slowStartMessage(ms: number): string {
  return (
    `The search model is slow every time it starts: ${(ms / 1000).toFixed(1)} s the last time, ` +
    "where it should take under a second. macOS is probably compiling its GPU code again at " +
    "each start because Datalib cannot keep it, which slows every sync that embeds and the " +
    "first search. Update Datalib; if you have the latest, please report this."
  );
}

/// Says so once, for as long as it stays true. A toast the person closed is
/// not raised again until the starts have been quick in between.
export function watchModelStarts(): Unsubscribe {
  let toast: number | null = null;
  const look = newestAnswer(fetchModelStarts, ({ always_slow_ms: slow }) => {
    if (slow === null) {
      if (toast !== null) dismissToast(toast);
      toast = null;
    } else toast ??= pushToast(slowStartMessage(slow));
  });
  look();
  return subscribeLive({
    root: (e) => {
      if (changed(e, "model_starts")) look();
    },
    resync: look,
  });
}
