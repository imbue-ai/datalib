// The Sources card's rows while the upgrade's re-run request is open, for
// the chip to say how far each source has got. Read again when the loop's
// record moves and on a timer, since a queue's count and its estimate move
// with the step's metrics, which no live frame announces.

import { onMounted, onUnmounted, ref, watch, type Ref } from "vue";
import { fetchManageRows, type ManageRow } from "@/api";
import { changed, subscribeLive } from "@/live";

const PROGRESS_EVERY_MS = 5000;

export function useUpgradeRows(request: () => string | null): Ref<ManageRow[] | null> {
  const rows = ref<ManageRow[] | null>(null);
  // Only the newest answer is kept, so a slow one cannot bring back a
  // source that has since finished.
  let asked = 0;
  async function load() {
    if (request() === null) {
      rows.value = null;
      return;
    }
    const mine = ++asked;
    try {
      const now = (await fetchManageRows()).rows;
      if (mine === asked) rows.value = now;
    } catch {
      // Best effort: the chip says "Re-running…" without them.
    }
  }
  let timer: ReturnType<typeof setInterval> | null = null;
  let unsubscribe: (() => void) | null = null;
  onMounted(() => {
    void load();
    timer = setInterval(() => {
      if (request() !== null) void load();
    }, PROGRESS_EVERY_MS);
    unsubscribe = subscribeLive({
      root: (e) => {
        if (changed(e, "dag") && request() !== null) void load();
      },
      resync: load,
    });
  });
  onUnmounted(() => {
    if (timer) clearInterval(timer);
    unsubscribe?.();
  });
  watch(request, () => void load());
  return rows;
}
