import { beforeAll, describe, expect, it } from "vitest";
import utilsSource from "../public/dactal/vendor/dactal_utils.js?raw";

/// DACTAL draws every value it shows through `h()` into `innerHTML`. Upstream
/// passed `h()`'s `&` pattern to `replaceAll` as a string, which matches only
/// that literal text, so a value holding `&lt;b&gt;` showed as `<b>`.

let h: (value: unknown) => string;

beforeAll(() => {
  h = new Function(`${utilsSource}; return h;`)() as typeof h;
});

describe("h", () => {
  it("escapes every character that is markup", () => {
    expect(h(`<a href="x" title='y'>`)).toBe("&lt;a href=&quot;x&quot; title=&#039;y&#039;&gt;");
  });

  it("escapes an ampersand, so a value shows the text it holds", () => {
    expect(h("Tom & Jerry")).toBe("Tom &amp; Jerry");
    expect(h("&lt;b&gt;")).toBe("&amp;lt;b&amp;gt;");
  });

  it("draws a value as its text when the browser reads it back", () => {
    const value = "&amp;lt;script&gt; & <b>";
    const el = document.createElement("span");
    el.innerHTML = h(value);
    expect(el.textContent).toBe(value);
  });
});
