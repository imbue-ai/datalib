import { describe, expect, it } from "vitest";
import { rangeOfQuote } from "./quotePlace";

function drawn(html: string): HTMLElement {
  const root = document.createElement("div");
  root.innerHTML = html;
  return root;
}

const found = (html: string, quote: string) =>
  rangeOfQuote(drawn(html), quote)?.toString().replace(/\s+/g, " ") ?? null;

describe("where a quote is in what was drawn", () => {
  it("is found across markup, line breaks and curled quotes", () => {
    const html =
      "<h2>The Neutral Zone</h2><p>Nothing yet.</p>" +
      "<p>“The <b>Rom</b>ulans\n decloaked,”</p><p>said Worf. He raged.</p>";
    expect(found(html, '"The Romulans decloaked," said Worf.')).toBe(
      "The Romulans decloaked,”said Worf",
    );
  });

  it("ends at the last whole word of a cut quote", () => {
    expect(found("<p>All hands to battle stations, now.</p>", "hands to battle sta…")).toBe(
      "hands to battle",
    );
  });

  it("is the run the two share where a name is drawn otherwise", () => {
    const html =
      "<p>Ask <a>Jean-Luc Picard</a> before the away team beams down to the surface.</p>";
    expect(found(html, "Ask Capt. P. before the away team beams down to the surface.")).toBe(
      "before the away team beams down to the surface",
    );
  });

  it("is not what a button says", () => {
    const html = "<button>Show more</button><p>Show me <button>Copy</button>more.</p>";
    expect(found(html, "show more")).toBeNull();
    expect(found(html, "Show me more")).toBe("Show me Copymore");
  });

  it("is nowhere when only a few letters are shared", () => {
    expect(found("<p>The captain left the bridge.</p>", "The captain ate his supper alone.")).toBe(
      null,
    );
    expect(found("<p>Anything.</p>", "…")).toBeNull();
  });

  it("counts letters that lower-case to more than one", () => {
    expect(found("<p>İİİ then the bridge</p>", "the bridge")).toBe("the bridge");
  });
});
