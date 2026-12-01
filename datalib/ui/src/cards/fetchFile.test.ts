// The right-click target a missing file offers: a key the server says is
// not held, drawn by the sanitizer as the file's name.

import { describe, expect, it } from "vitest";

import { missingFileAt, recordKey } from "./fetchFile";
import { sanitizeRenderedHtml } from "./sanitize";

const SHIELD = "/data/slack-enterprise/ingest/ref/slack_attachments/F_DELTA%2FSHIELD";

function body(html: string, held: string[] = []): HTMLElement {
  const div = document.createElement("div");
  div.innerHTML = sanitizeRenderedHtml(html, { held: (a) => held.includes(a) }).html;
  return div;
}

describe("missingFileAt", () => {
  it("names the file and its key when the key is not held", () => {
    const el = body(`<p>📎 <a href="${SHIELD}">delta_shield.png</a> — 52.0 MiB</p>`);
    const span = el.querySelector("span.file-missing")!;
    expect(span.textContent).toBe("delta_shield.png — not downloaded");
    expect(missingFileAt(span.firstChild!.parentElement)).toEqual({
      name: "delta_shield.png",
      key: {
        address: SHIELD,
        group: "slack-enterprise",
        function: "ingest",
        edge: "slack_attachments",
        ref: "F_DELTA/SHIELD",
      },
    });
  });

  it("offers nothing for a held key, or a placeholder written into the body", () => {
    const held = body(`<p>📎 <a href="${SHIELD}">delta_shield.png</a></p>`, [SHIELD]);
    expect(held.querySelector("a")?.getAttribute("href")).toBe(SHIELD);
    expect(missingFileAt(held.querySelector("a"))).toBeNull();
    const written = body(
      `<p>📎 <span class="file-missing" data-key="${SHIELD}">holodeck.mov — not downloaded</span></p>`,
    );
    expect(missingFileAt(written.querySelector("span"))).toBeNull();
    expect(missingFileAt(null)).toBeNull();
  });
});

describe("recordKey", () => {
  it("is the source id, a slash, then the file id", () => {
    expect(recordKey("slack-enterprise", "F/1")).toBe("slack-enterprise/F/1");
  });
});
