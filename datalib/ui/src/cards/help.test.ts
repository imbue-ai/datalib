import { describe, expect, it } from "vitest";
import { escapeHtml } from "./help";

describe("escapeHtml", () => {
  /// It left `'` as it was, so a value in a single-quoted attribute could
  /// close the attribute and open another.
  it("leaves nothing that opens a tag or closes an attribute quoted either way", () => {
    expect(escapeHtml(`<b title='x' class="y">&amp;</b>`)).toBe(
      "&lt;b title=&#39;x&#39; class=&quot;y&quot;&gt;&amp;amp;&lt;/b&gt;",
    );
    const el = document.createElement("div");
    el.innerHTML =
      `<span title='${escapeHtml("a' onclick='x")}' class="${escapeHtml('b" onclick="y')}">` +
      `${escapeHtml("<i>t</i>")}</span>`;
    const span = el.querySelector("span")!;
    expect(span.getAttributeNames().sort()).toEqual(["class", "title"]);
    expect(span.getAttribute("title")).toBe("a' onclick='x");
    expect(span.textContent).toBe("<i>t</i>");
  });
});
