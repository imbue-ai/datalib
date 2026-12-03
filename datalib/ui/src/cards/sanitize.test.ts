// The sanitizer's treatment of remote references (issue #648): every
// way a body can make the browser fetch from another host is held
// back, and the placeholders say what was held. Only an image the body
// names by its key ever loads, from its source's blob store
// (tests/sanitize.test.ts); one named only by its URL never does.

import { describe, expect, it } from "vitest";

import { decorateRemoteMedia } from "./remoteMedia";
import { sanitizeRenderedHtml } from "./sanitize";

function dom(html: string): HTMLElement {
  const div = document.createElement("div");
  div.innerHTML = html;
  return div;
}

const PIXEL = "https://pixel.example/open.gif?m=1";
const HERO = "https://cdn.example/hero.jpg";
/** An attachment at its blob-store address, the one thing on this origin a body loads. */
const own = (pair: string) => `/data/mail/ingest/blob/${pair.repeat(32)}`;

describe("sanitizeRenderedHtml and remote references", () => {
  it("holds an image's remote src and reports it", () => {
    const { html, remote } = sanitizeRenderedHtml(
      `<p><img src="${HERO}" alt="Hero"><img src="${own("a1")}" alt="own"></p>`,
    );
    const imgs = dom(html).querySelectorAll("img");
    expect(imgs[0].getAttribute("src")).toBeNull();
    expect(imgs[0].getAttribute("data-remote-src")).toBe(HERO);
    expect(imgs[0].classList.contains("remote-blocked")).toBe(true);
    expect(imgs[1].getAttribute("src")).toBe(`${own("a1")}`);
    expect(imgs[1].classList.contains("remote-blocked")).toBe(false);
    expect(remote).toEqual([{ url: HERO, host: "cdn.example", kind: "image", loaded: false }]);
  });

  it("never lets a reference named only by its URL load, whatever a row says", () => {
    const { html, remote } = sanitizeRenderedHtml(`<img src="${HERO}">`, {
      accept: () => true,
    });
    const img = dom(html).querySelector("img")!;
    expect(img.getAttribute("src")).toBeNull();
    expect(img.getAttribute("data-remote-src")).toBe(HERO);
    expect(img.classList.contains("remote-not-kept")).toBe(true);
    expect(img.classList.contains("remote-waiting")).toBe(false);
    expect(remote.map((r) => r.loaded)).toEqual([false]);
  });

  it("covers every attribute a browser fetches from", () => {
    const body = [
      `<video src="https://v.example/a.mp4" poster="https://v.example/a.jpg" controls></video>`,
      `<audio src="//a.example/x.mp3"></audio>`,
      `<picture><source srcset="https://s.example/a.jpg 1x, ${own("b2")} 2x"><img src="${own("c3")}"></picture>`,
      `<table><tr><td background="https://t.example/bg.png">x</td></tr></table>`,
      `<p style="color: red; background-image: url('https://c.example/bg.png')">y</p>`,
      `<svg><image href="https://i.example/a.svg"></image></svg>`,
    ].join("");
    const { html, remote } = sanitizeRenderedHtml(body);
    const root = dom(html);
    // Nothing left points at a remote host.
    expect(html).not.toMatch(/(?<![\w-])(src|poster|background|href|srcset)="(https?:|\/\/)/);
    expect(html).not.toMatch(/ style="[^"]*url\(["']?(https?:|\/\/)/);
    expect(root.querySelector("p")!.getAttribute("style")).toBe(
      "color: red; background-image: none;",
    );
    expect(root.querySelector("source")!.getAttribute("srcset")).toBeNull();
    // A cell's `background` and an SVG are not kept at all, so neither
    // is a reference to show.
    expect(root.querySelector("td")!.getAttribute("background")).toBeNull();
    expect(root.querySelector("svg")).toBeNull();
    expect(remote.map((r) => r.url).sort()).toEqual(
      [
        "https://v.example/a.mp4",
        "https://v.example/a.jpg",
        "//a.example/x.mp3",
        "https://s.example/a.jpg",
        "https://c.example/bg.png",
      ].sort(),
    );
    expect(remote.find((r) => r.url === "https://v.example/a.mp4")!.kind).toBe("media");
    expect(remote.find((r) => r.url === "https://c.example/bg.png")!.kind).toBe("style");
    expect(remote.find((r) => r.url === "//a.example/x.mp3")!.host).toBe("a.example");

    // And none of them loads when a row covers it.
    const covered = sanitizeRenderedHtml(body, { accept: () => true });
    expect(covered.html).not.toMatch(
      /(?<![\w-])(src|poster|background|href|srcset)="(https?:|\/\/)/,
    );
    expect(covered.html).not.toMatch(/ style="[^"]*url\(["']?(https?:|\/\/)/);
    expect(covered.remote.every((r) => !r.loaded)).toBe(true);
  });

  /** A bare background hid its whole element, text and all, and a bare
   *  poster hid a video of the source's own file. Neither reference ever
   *  loads, so what the element shows stayed hidden for good. */
  it("keeps an element shown whose bare reference is a background, or beside its own file", () => {
    const { html, remote } = sanitizeRenderedHtml(
      `<p style="color: red; background-image: url('${HERO}')">still here</p>` +
        `<video src="${own("e5")}" poster="${PIXEL}"></video>`,
    );
    const root = dom(html);
    decorateRemoteMedia(root);
    const p = root.querySelector("p")!;
    expect(p.textContent).toBe("still here");
    expect(p.classList.contains("remote-blocked")).toBe(false);
    const video = root.querySelector("video")!;
    expect(video.getAttribute("src")).toBe(own("e5"));
    expect(video.getAttribute("data-remote-poster")).toBe(PIXEL);
    expect(video.classList.contains("remote-blocked")).toBe(false);
    expect(video.classList.contains("remote-not-kept")).toBe(false);
    expect(root.querySelector(".remote-media")).toBeNull();
    expect(remote.map((r) => [r.url, r.loaded])).toEqual([
      [HERO, false],
      [PIXEL, false],
    ]);
  });

  it("does not show a reference the source itself claimed to have held", () => {
    const { html, remote } = sanitizeRenderedHtml(`<img data-remote-src="${HERO}" alt="x">`);
    expect(dom(html).querySelector("img")!.getAttribute("data-remote-src")).toBeNull();
    expect(remote).toEqual([]);
  });

  it("leaves links, own paths and data URIs alone", () => {
    const body = `<a href="https://x.example/">x</a><img src="data:image/png;base64,AAAA"><img src="${own("d4")}">`;
    const { html, remote } = sanitizeRenderedHtml(body);
    expect(remote).toEqual([]);
    expect(html).toContain('href="https://x.example/"');
    expect(html).toContain('src="data:image/png;base64,AAAA"');
    expect(html).toContain(`src="${own("d4")}"`);
  });
});

describe("the placeholders", () => {
  it("name the host, keep the URL on hover, and call a 1×1 a tracking pixel", () => {
    const key = `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(HERO)}`;
    const { html } = sanitizeRenderedHtml(
      `<p><img src="${key}" alt="Hero"></p><img src="${PIXEL}" width="1" height="1" alt="">`,
      { held: () => false },
    );
    const root = dom(html);
    decorateRemoteMedia(root);
    decorateRemoteMedia(root);
    const chips = root.querySelectorAll(".remote-media");
    expect(chips).toHaveLength(2);
    expect(chips[0].textContent).toBe("🖼cdn.exampleHero");
    expect(chips[0].getAttribute("title")).toContain(HERO);
    expect(chips[1].textContent).toBe("🖼pixel.exampletracking pixel");
    expect(chips[1].classList.contains("remote-media--pixel")).toBe(true);
  });

  it("offer to load an image named by its key, and nothing for one named by its URL", () => {
    const key = `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(HERO)}`;
    const { html } = sanitizeRenderedHtml(`<img src="${key}" alt="Hero"><img src="${PIXEL}">`, {
      held: () => false,
    });
    const root = dom(html);
    decorateRemoteMedia(root);
    const [keyed, bare] = Array.from(root.querySelectorAll<HTMLElement>(".remote-media"));
    expect(keyed.tagName).toBe("BUTTON");
    expect(keyed.dataset.remoteUrl).toBe(HERO);
    expect(bare.tagName).toBe("SPAN");
    expect(bare.dataset.remoteUrl).toBeUndefined();
    expect(bare.classList.contains("remote-media--not-kept")).toBe(true);
    expect(bare.getAttribute("title")).toContain("keeps no copy");
  });

  /** In the app the body is in the document frame, another realm, where
   *  an `instanceof HTMLButtonElement` check never held and the clickable
   *  placeholder lost its `type="button"`. */
  it("make a clickable placeholder a plain button in the document frame too", () => {
    const key = `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(HERO)}`;
    const { html } = sanitizeRenderedHtml(`<img src="${key}" alt="Hero"><img src="${PIXEL}">`, {
      held: () => false,
    });
    const frame = document.createElement("iframe");
    document.body.append(frame);
    try {
      const body = frame.contentDocument!.body;
      expect(body.ownerDocument.defaultView!.HTMLButtonElement).not.toBe(HTMLButtonElement);
      body.innerHTML = html;
      decorateRemoteMedia(body);
      const [keyed, bare] = Array.from(body.querySelectorAll<HTMLElement>(".remote-media"));
      expect(keyed.getAttribute("type")).toBe("button");
      expect(bare.hasAttribute("type")).toBe(false);
    } finally {
      frame.remove();
    }
  });

  /** A bare poster beside a keyed source marked the whole video not kept,
   *  so its placeholder offered nothing though the source could load. */
  it("offer to load an element whose keyed reference waits, beside a bare one", () => {
    const key = `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(HERO)}`;
    const { html } = sanitizeRenderedHtml(`<video src="${key}" poster="${PIXEL}"></video>`, {
      held: () => false,
    });
    const root = dom(html);
    decorateRemoteMedia(root);
    const chip = root.querySelector<HTMLElement>(".remote-media")!;
    expect(chip.tagName).toBe("BUTTON");
    expect(chip.dataset.remoteUrl).toBe(HERO);
    expect(root.querySelector("video")!.classList.contains("remote-not-kept")).toBe(false);
  });

  /** A bare poster beside a held source hid the whole video, so what its
   *  source holds never showed. */
  it("show an element that loads from a held key, without a bare reference beside it", () => {
    const key = `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(HERO)}`;
    const { html, remote } = sanitizeRenderedHtml(
      `<video src="${key}" poster="${PIXEL}"></video>`,
      { held: () => true },
    );
    const root = dom(html);
    decorateRemoteMedia(root);
    const video = root.querySelector("video")!;
    expect(video.getAttribute("src")).toBe(key);
    expect(video.getAttribute("poster")).toBeNull();
    expect(video.getAttribute("data-remote-poster")).toBe(PIXEL);
    expect(video.classList.contains("remote-blocked")).toBe(false);
    expect(video.classList.contains("remote-not-kept")).toBe(false);
    expect(root.querySelector(".remote-media")).toBeNull();
    expect(remote.map((r) => [r.url, r.loaded])).toEqual([
      [HERO, true],
      [PIXEL, false],
    ]);
  });

  /** A bare `src` before a keyed `poster` gave the placeholder the bare
   *  URL, so a click let load a URL no download fetches. */
  it("offer the keyed reference, not a bare one in an earlier attribute", () => {
    const key = `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(HERO)}`;
    const { html } = sanitizeRenderedHtml(`<video src="${PIXEL}" poster="${key}"></video>`, {
      held: () => false,
    });
    const root = dom(html);
    decorateRemoteMedia(root);
    const chip = root.querySelector<HTMLElement>(".remote-media")!;
    expect(chip.tagName).toBe("BUTTON");
    expect(chip.dataset.remoteUrl).toBe(HERO);
    expect(chip.getAttribute("title")).toContain(HERO);
  });
});
