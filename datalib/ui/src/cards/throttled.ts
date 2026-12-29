/** A call that comes in bursts, spaced out: how a chip's answers are asked
 *  again while a sync moves them. */

/** `run` now, then at most once per `everyMs` however often it is called,
 *  with one more call at the end of a window that was asked for, so the
 *  last change is never dropped. */
export function throttled(run: () => void, everyMs: number): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let owed = false;
  const windowEnds = () => {
    timer = null;
    if (owed) {
      owed = false;
      run();
      timer = setTimeout(windowEnds, everyMs);
    }
  };
  return () => {
    if (timer) {
      owed = true;
      return;
    }
    run();
    timer = setTimeout(windowEnds, everyMs);
  };
}
