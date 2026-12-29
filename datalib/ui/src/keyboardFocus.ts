// Giving the keyboard back: a menu or a dialog takes it while it is open,
// and once it closes the arrows and the digits should go on from the row
// the person was at.

/** Where the keyboard is, through the cards' shadow roots. */
function deepFocus(): HTMLElement | null {
  let el = document.activeElement as HTMLElement | null;
  while (el?.shadowRoot?.activeElement) el = el.shadowRoot.activeElement as HTMLElement;
  return el;
}

/** Remembers where the keyboard is now. The function it returns puts it
 *  back, unless something else has taken it since. */
export function keepFocus(): () => void {
  const before = deepFocus();
  return () => {
    const now = deepFocus();
    const free = now === null || now === document.body || !now.isConnected;
    if (free && before?.isConnected) before.focus({ preventScroll: true });
  };
}
