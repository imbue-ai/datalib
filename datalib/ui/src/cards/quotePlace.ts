// Where the words a search result quotes are in the document as drawn.
// The quote is plain text on one line and the drawing has markup, line
// breaks and buttons of its own, so the two are compared by their letters
// and digits alone. A name or a date can still be drawn otherwise than it
// is quoted, so the longest run they share is what counts as the place.

/// The most a chance match is likely to be long, in letters and digits.
const CHANCE = 24;

/// What a quote cut to length ends with: part of a word, usually.
const CUT = /\s\S{0,30}…$/u;

const SAYS = /[\p{L}\p{N}]/u;

function lettersOf(text: string): string {
  let out = "";
  for (const c of text) if (SAYS.test(c)) out += c.toLowerCase();
  return out;
}

/// The longest run of `quote` that `text` holds, where `text` first holds
/// it; null for one too short to be the quote's.
function longestRun(text: string, quote: string): { from: number; to: number } | null {
  const whole = text.indexOf(quote);
  if (whole >= 0) return { from: whole, to: whole + quote.length };
  let best = { from: 0, to: 0 };
  let length = Math.max(CHANCE, Math.ceil(quote.length / 3));
  for (let at = 0; at + length <= quote.length; at++) {
    let from = text.indexOf(quote.slice(at, at + length));
    while (from >= 0) {
      best = { from, to: from + length };
      length++;
      from = at + length <= quote.length ? text.indexOf(quote.slice(at, at + length)) : -1;
    }
  }
  return best.to > 0 ? best : null;
}

/// The part of `root` that says `quote`, or null where none does.
export function rangeOfQuote(root: Element, quote: string): Range | null {
  const wanted = lettersOf(quote.replace(CUT, ""));
  if (!wanted) return null;
  const doc = root.ownerDocument;
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT, (node) =>
    node.parentElement?.closest("button") ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT,
  );
  const texts: { node: Text; at: number }[] = [];
  let said = "";
  while (walker.nextNode()) {
    const node = walker.currentNode as Text;
    texts.push({ node, at: said.length });
    said += lettersOf(node.data);
  }
  const run = longestRun(said, wanted);
  if (!run) return null;

  /// The character that gave letter `nth`: the text it is in, and where
  /// it starts and ends there.
  const placeOf = (nth: number) => {
    const { node, at } = texts.filter((t) => t.at <= nth).at(-1)!;
    let letters = at;
    let from = 0;
    for (const c of node.data) {
      letters += lettersOf(c).length;
      if (letters > nth) return { node, from, to: from + c.length };
      from += c.length;
    }
    throw new Error(`no letter ${nth} in the text it was counted in`);
  };
  const first = placeOf(run.from);
  const last = placeOf(run.to - 1);
  const range = doc.createRange();
  range.setStart(first.node, first.from);
  range.setEnd(last.node, last.to);
  return range;
}
