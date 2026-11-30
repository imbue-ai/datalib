// The right-click target a missing file offers: only a span the render
// marked as fetchable names one.

import { describe, expect, it } from "vitest";

import { missingFileAt, recordKey } from "./fetchFile";
import { sanitizeRenderedHtml } from "./sanitize";

function body(html: string): HTMLElement {
  const div = document.createElement("div");
  div.innerHTML = sanitizeRenderedHtml(html).html;
  return div;
}

describe("missingFileAt", () => {
  it("names the file a fetchable placeholder carries, through the sanitizer", () => {
    const el = body(
      '<p>📎 <span class="file-missing" data-ref="F_DELTA_SHIELD">delta_shield.png — 52.0 MiB, not downloaded</span></p>',
    );
    const inner = el.querySelector("span.file-missing")!.firstChild as Text;
    expect(missingFileAt(inner.parentElement)).toEqual({
      ref: "F_DELTA_SHIELD",
      name: "delta_shield.png",
    });
  });

  it("offers nothing for a placeholder its source cannot fetch", () => {
    const el = body(
      '<p>📎 <span class="file-missing">holodeck.mov — 3.0 GiB, not downloaded</span></p>',
    );
    expect(missingFileAt(el.querySelector("span"))).toBeNull();
    expect(missingFileAt(el.querySelector("p"))).toBeNull();
    expect(missingFileAt(null)).toBeNull();
  });
});

describe("recordKey", () => {
  it("is the source id, a slash, then the file id", () => {
    expect(recordKey("slack-enterprise", "F/1")).toBe("slack-enterprise/F/1");
  });
});
