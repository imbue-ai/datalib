import { describe, expect, it } from "vitest";
import { renderDocument } from "../src/cards/renderDocument";
import { sanitizeRenderedHtml as sanitize } from "../src/cards/sanitize";

const sanitizeRenderedHtml = (html: string) => sanitize(html).html;

/** An attachment at its blob-store address: what a body may load from our origin. */
const OWN = `/data/mail/ingest/blob/${"ab".repeat(32)}`;

/// The page holds the API session, so a message body that runs script is
/// a message that owns the user's data. These are the shapes that must
/// not survive, and the renderer vocabulary that must.
describe("sanitizeRenderedHtml", () => {
  it("strips what could run", () => {
    const out = sanitizeRenderedHtml(
      `<div class="msg"><script>alert(1)</script>` +
        `<img src=x onerror="alert(1)">` +
        `<a href="javascript:alert(1)">x</a>` +
        `<iframe src="https://evil.example/"></iframe>` +
        `<iframe srcdoc="<script>alert(1)</script>"></iframe>` +
        `<svg><script>alert(1)</script></svg>` +
        `<form action="/api/config"><input name="text"></form></div>`,
    );
    expect(out).not.toContain("<script");
    expect(out).not.toContain("onerror");
    expect(out).not.toContain("javascript:");
    expect(out).not.toContain("evil.example");
    expect(out).not.toContain("srcdoc");
    expect(out).not.toContain("<form");
  });

  it("keeps the section wrappers and their ids", () => {
    const wrapper =
      `<div id="m-abc" data-section-uuid="abc" class="msg msg--slack">` +
      `<h2>Picard</h2><p>Engage.</p></div>`;
    expect(sanitizeRenderedHtml(wrapper)).toBe(wrapper);
  });

  it("keeps the rest of the renderer vocabulary", () => {
    const md =
      `<details open><summary>3 tool calls</summary><p>x</p></details>` +
      `<time class="msg-ts" datetime="2364-04-11T00:00:00+00:00" title="full">short</time>` +
      `<audio controls src="${OWN}"></audio>` +
      `<video controls src="${OWN}"></video>` +
      `<a class="source-link" href="https://example.com/x" target="_blank" rel="noopener noreferrer">↗</a>` +
      `<a class="chip" href="slack://user?team=T1&amp;id=U2" title="Data (slack:T1/U2)" data-handle="slack:T1/U2">Data</a>` +
      `<a class="chip" href="datalib:group/slack">Slack</a>` +
      `<a href="tel:+15550123456">call</a>` +
      `<a href="gopher://old.example/">x</a>` +
      `<h1 class="page-title" data-page-title-uuid="p1">Title</h1>` +
      `<table><tr><th>a</th><td>b</td></tr></table>` +
      `<img src="${OWN}" alt="a" loading="lazy">` +
      `<blockquote><p>q</p></blockquote><ol start="3"><li>l</li></ol><dl><dt>t</dt><dd>d</dd></dl>` +
      `<p><sup>1</sup><sub>2</sub><s>3</s><u>4</u><small>5</small><b>6</b><i>7</i><br></p>`;
    const out = sanitizeRenderedHtml(md);
    for (const keep of [
      '<details open="">',
      "<summary>",
      'datetime="2364-04-11T00:00:00+00:00"',
      "<audio controls",
      "<video controls",
      'target="_blank"',
      'rel="noopener noreferrer"',
      'data-page-title-uuid="p1"',
      "<table>",
      'loading="lazy"',
      "<blockquote>",
      '<ol start="3">',
      "<dl><dt>t</dt><dd>d</dd></dl>",
      "<sup>1</sup><sub>2</sub><s>3</s><u>4</u><small>5</small><b>6</b><i>7</i><br>",
      // A chip link's two extra schemes and its title. Its marks come
      // from the renderer alone (below).
      'href="slack://user?team=T1&amp;id=U2"',
      'title="Data (slack:T1/U2)"',
      'href="datalib:group/slack"',
      'href="tel:+15550123456"',
    ]) {
      expect(out, keep).toContain(keep);
    }
    expect(out).not.toContain("gopher:");
  });

  it("keeps a diff document's wrappers and markers", () => {
    const md =
      `<div class="diff-modified"><div id="m-a" data-section-uuid="a" class="msg msg--contacts">` +
      `<p>Make it <del>so.</del><ins>so, Number One.</ins></p></div></div>` +
      `<div class="diff-removed"><p>gone</p></div><div class="diff-added"><p>new</p></div>`;
    expect(sanitizeRenderedHtml(md)).toBe(md);
  });

  // An `.html` a sender attached is a page on our origin; framed from a
  // message body it would run inside the app's chrome.
  // No renderer frames anything, so no iframe survives.
  it("drops every iframe", () => {
    for (const src of [
      "blobs/0123456789abcdef.html",
      OWN,
      "plots/t.html",
      "https://evil.example/",
      "javascript:alert(1)",
    ]) {
      const out = sanitizeRenderedHtml(`<iframe src="${src}"></iframe>`);
      expect(out, src).not.toContain("iframe");
    }
  });

  /// The sanitizer named what it refused, so a tag or an attribute no
  /// renderer writes survived unless it was on that list.
  it("drops what no renderer writes", () => {
    const out = sanitizeRenderedHtml(
      `<div class="msg"><form action="/api/config"><input name="q"><button>go</button>` +
        `<select><option>a</option></select><textarea>t</textarea></form>` +
        `<p onclick="x()" onmouseover="y()" tabindex="0" contenteditable="true" draggable="true" ` +
        `role="button" aria-label="Captain Picard" data-anything="1" data-section-header="">p</p>` +
        `<svg><foreignObject><div>inside</div></foreignObject><rect fill="red"/></svg>` +
        `<math><mi>x</mi></math><dialog open>d</dialog><marquee>m</marquee>` +
        `<object data="${OWN}"></object><embed src="${OWN}"><template><b>t</b></template>` +
        `<iframe src="${OWN}"></iframe><style>h1{}</style><link rel="stylesheet" href="${OWN}">` +
        `<meta http-equiv="refresh" content="0"><base href="https://evil.example/"></div>`,
    );
    const root = dom(out);
    for (const tag of [
      "form",
      "input",
      "button",
      "select",
      "option",
      "textarea",
      "svg",
      "foreignObject",
      "rect",
      "math",
      "mi",
      "dialog",
      "marquee",
      "object",
      "embed",
      "template",
      "iframe",
      "style",
      "link",
      "meta",
      "base",
    ]) {
      expect(root.getElementsByTagName(tag), tag).toHaveLength(0);
    }
    expect(root.querySelector("p")!.getAttributeNames()).toEqual([]);
    // A dropped form's text stays; a dropped SVG goes with all it held.
    expect(root.textContent).toContain("go");
    expect(root.textContent).not.toContain("inside");
  });

  it("keeps a chart's ids for the document view to draw", () => {
    const chart = `<div class="time-series-chart" data-time-series="a-1 b-2"></div>`;
    expect(sanitizeRenderedHtml(chart)).toBe(chart);
  });

  it("draws a file key not held as its name, and drops its player", () => {
    const key = "/data/slack/ingest/ref/slack_attachments/F0DELTA";
    const html =
      `<p><img src="${key}" alt="shield"></p>` +
      `<audio controls src="${key}"></audio><p><a href="${key}">shield.png</a> — 2 KiB</p>`;
    const drawn = sanitize(html, { held: () => false });
    expect(drawn.keys).toEqual([key, key, key]);
    const root = document.createElement("div");
    root.innerHTML = drawn.html;
    expect(root.querySelector("img, audio, a")).toBeNull();
    expect(Array.from(root.querySelectorAll("span.file-missing"), (s) => s.textContent)).toEqual([
      "shield — not downloaded",
      "shield.png — not downloaded",
    ]);
    const held = sanitize(html, { held: () => true });
    expect(held.html).toContain(`<img src="${key}" alt="shield">`);
  });

  it("holds back a third party's image named by its key until the key is held", () => {
    const url = "https://cdn.example/a.png";
    const key = `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(url)}`;
    const html = `<p><img src="${key}" alt="shield"></p>`;

    const unheld = sanitize(html, { held: () => false });
    expect(unheld.keys).toEqual([key]);
    expect(unheld.remote).toEqual([
      { url, host: "cdn.example", kind: "image", loaded: false, key },
    ]);
    const root = document.createElement("div");
    root.innerHTML = unheld.html;
    const img = root.querySelector("img")!;
    expect(img.getAttribute("src")).toBeNull();
    expect(img.getAttribute("data-remote-src")).toBe(url);
    expect(img.classList.contains("remote-blocked")).toBe(true);
    expect(img.classList.contains("remote-waiting")).toBe(false);
    expect(root.querySelector("span.file-missing")).toBeNull();

    const letLoad = sanitize(html, { held: () => false, accept: (u) => u === url });
    expect(letLoad.html).toContain("remote-waiting");
    expect(letLoad.html).not.toContain("/api/remote_media");

    const held = sanitize(html, { held: () => true });
    expect(held.html).toContain(`<img src="${key}" alt="shield">`);
    expect(held.remote).toEqual([{ url, host: "cdn.example", kind: "image", loaded: true, key }]);
  });

  it("holds back a srcset of third parties' keys unless every one is held", () => {
    const key = (u: string) =>
      `/data/mail/ingest/ref/email_remote_media/${encodeURIComponent(`https://cdn.example/${u}`)}`;
    const srcset = `${key("a1.png")} 1x, ${key("a2.png")} 2x`;
    const html = `<img srcset="${srcset}">`;
    const half = sanitize(html, { held: (k) => k === key("a1.png") });
    expect(half.keys).toEqual([key("a1.png"), key("a2.png")]);
    expect(half.html).toContain(
      `data-remote-srcset="https://cdn.example/a1.png 1x, https://cdn.example/a2.png 2x"`,
    );
    expect(half.html).not.toContain(" srcset=");
    expect(sanitize(html, { held: () => true }).html).toContain(`srcset="${srcset}"`);
  });

  it("drops a missing file's id a body writes itself", () => {
    const missing = `<span class="file-missing" data-ref="F_DELTA_SHIELD" data-key="/data/a/ingest/ref/b/c">delta_shield.png</span>`;
    expect(sanitize(missing).html).toBe(`<span class="file-missing">delta_shield.png</span>`);
  });
});

/// Every URL in the rendered body the browser would fetch on its own,
/// as it would resolve it against the app's page: path and query.
function fetchedOnOpen(html: string): string[] {
  const root = document.createElement("div");
  root.innerHTML = html;
  const out: string[] = [];
  const add = (raw: string) => {
    const url = new URL(raw.trim(), location.href);
    if (url.protocol === "data:" || url.protocol === "blob:") return;
    out.push(url.origin === location.origin ? url.pathname + url.search : url.href);
  };
  for (const el of Array.from(root.querySelectorAll("*"))) {
    for (const attr of ["src", "poster", "background"]) {
      const v = el.getAttribute(attr);
      if (v) add(v);
    }
    for (const c of (el.getAttribute("srcset") ?? "").split(",")) {
      const u = c.trim().split(/\s+/)[0];
      if (u) add(u);
    }
    for (const m of (el.getAttribute("style") ?? "").matchAll(/url\(\s*['"]?([^'")]*)/gi))
      add(m[1]);
  }
  return out;
}

/// A body is whatever the sender wrote, and the frame it is drawn in
/// may load from our own origin with the person's cookie. Only an
/// attachment's blob-store address may load from there: anything else is
/// a GET the sender chose, sent the moment the document opens.
describe("a body's references to our own origin", () => {
  it("load nothing but a blob-store address", () => {
    for (const url of [
      "/api/manage/rows?refresh=1",
      "api/manage/rows?refresh=1",
      "../api/config",
      "blobs/a.png",
      "/applet/unified_grid_and_search_index/asset/md-1/blobs/a.png",
      `/data/mail/ingest/blob/${"ab".repeat(32)}/../../../../api/config`,
      `/data/mail/ingest/blob/%2e%2e/%2e%2e/%2e%2e/api/config`,
      "/api/remote_media?url=https%3A%2F%2Fpixel.example%2Fa.gif&source=other",
      "/applet/unified_grid_and_search_index/problems",
    ]) {
      const body =
        `<img src="${url}"><video poster="${url}"></video><audio src="${url}"></audio>` +
        `<img srcset="${url} 2x"><div style="background:url('${url}')"></div>`;
      expect(fetchedOnOpen(renderDocument(body).html), url).toEqual([]);
    }
  });

  it("keep a blob-store address, and a part of a stored email", () => {
    const blob = `/data/mail/ingest/blob/${"ab".repeat(32)}`;
    const part = `${blob}/part/${"cd".repeat(32)}`;
    const html = renderDocument(`<img src="${blob}"><audio controls src="${part}"></audio>`).html;
    expect(fetchedOnOpen(html)).toEqual([blob, part]);
  });
});

/// A link in a body is the person's to click, and the app decides where
/// it goes (`DocCard.ce.vue` `onFrameLink`). What the sanitizer keeps is
/// the link a renderer writes, `<a href>`, in the schemes the app opens.
describe("a body's links", () => {
  it("keep a target only when it opens a new window", () => {
    const out = renderDocument(
      ["_blank", "_top", "_parent", "_self", "named", "_BLANK"]
        .map((t) => `<a href="https://x.example/${t}" target="${t}">${t}</a>`)
        .join("") +
        `<svg><a xlink:href="https://x.example/svg" target="_top"><text>s</text></a></svg>`,
    ).html;
    const targets = Array.from(dom(out).querySelectorAll("a"), (a) => a.getAttribute("target"));
    expect(targets).toEqual(["_blank", null, null, null, null, null]);
    expect(out).not.toContain("x.example/svg");
  });

  it("are never an image map or MathML", () => {
    const out = renderDocument(
      `<map name="m"><area shape="rect" coords="0,0,9,9" href="https://x.example/a" target="_top"></map>` +
        `<img usemap="#m" src="data:,">` +
        `<math href="https://x.example/m"><mi href="https://x.example/mi">x</mi></math>`,
    ).html;
    expect(out).not.toContain("x.example");
    expect(out).not.toMatch(/<(area|map|math|mi)\b/);
  });

  it("are only in the schemes the app opens", () => {
    const kept = [
      "https://x.example/",
      "http://x.example/",
      "mailto:a@x.example",
      "tel:+15550123456",
    ];
    const chips = ["slack://user?team=T1&id=U2", "datalib:group/slack", "geo:51.82,-0.09"];
    const dropped = [
      "sms:+15550123456",
      "callto:picard",
      "cid:part1@x.example",
      "xmpp:picard@x.example",
      "matrix:u/picard:x.example",
      "ftp://x.example/",
      "facetime:picard@x.example",
      "file:///etc/passwd",
    ];
    for (const href of [...kept, ...chips]) {
      const a = dom(renderDocument(`<a href="${href}">x</a>`).html).querySelector("a")!;
      expect(a.getAttribute("href"), href).toBe(href);
    }
    for (const href of dropped) {
      const a = dom(renderDocument(`<a href="${href}">x</a>`).html).querySelector("a")!;
      expect(a.getAttribute("href"), href).toBeNull();
    }
  });
});

/// A chip is a link the app resolves to a person, a group or a step, and
/// only the app's own renderer marks one (`chipLinks.js`). A sender's
/// HTML claiming to be a chip would draw as someone it is not.
describe("a chip's marks", () => {
  it("come from the renderer, never from the body's own HTML", () => {
    const html = renderDocument(
      `[Picard](mailto:picard@enterprise.example)\n\n` +
        `<a class="chip x" data-handle="email:picard@enterprise.example" href="https://x.example/">Picard</a>` +
        `<a class="chip" data-entity="datalib:group/mail" href="https://x.example/">Mail</a>`,
    ).html;
    const links = Array.from(dom(html).querySelectorAll("a"));
    expect(
      links.map((a) => [a.className, a.dataset.handle ?? null, a.dataset.entity ?? null]),
    ).toEqual([
      ["chip", "email:picard@enterprise.example", null],
      ["x", null, null],
      ["", null, null],
    ]);
    expect(html).not.toContain("data-chip-mark");
  });
});

/// What a style can load, read the way a browser reads it: an escape is
/// the letter it stands for, a quoted URL may hold a `)`, and
/// `image-set()` takes a bare string as a URL.
describe("a style's hidden references", () => {
  it("load nothing, however the URL is spelled", () => {
    for (const style of [
      `background:url("https://track.example/a)b")`,
      `background:url('https://track.example/a)b')`,
      `background-image:image-set("https://track.example/a.png" 1x)`,
      `background-image:-webkit-image-set("https://track.example/a.png" 1x)`,
      `background:\\75 rl(https://track.example/a.png)`,
      `background:u\\72 l(https://track.example/a.png)`,
      `background:url(https\\3a //track.example/a.png)`,
      `background:url(/api/manage/rows\\3f refresh=1)`,
      `background:\\75 rl(/api/manage/rows?refresh=1)`,
      `background:image-set("/api/manage/rows?refresh=1" 1x)`,
      `list-style:url("/api/config")`,
    ]) {
      const html = renderDocument(`<div style='${style}'>x</div>`).html;
      const kept = dom(html).querySelector("div")!.getAttribute("style") ?? "";
      expect(kept, style).not.toMatch(/track\.example|\/api\/|\\|image-set/i);
    }
  });

  it("keep what draws nothing from elsewhere", () => {
    const html = renderDocument(`<p style="color: red; padding: 2px">x</p>`).html;
    const style = dom(html).querySelector("p")!.getAttribute("style") ?? "";
    expect(style).toMatch(/color: red/);
    expect(style).toMatch(/padding: 2px/);
  });
});

/// A message's box is the containing block of whatever it positions
/// (`contain: paint` in `documentBody.css`), so a style that moves a block
/// out of the text's flow could draw a fake author, time or chip over the
/// message's own header.
describe("a message's style", () => {
  const MOVES = [
    "position",
    "top",
    "left",
    "right",
    "bottom",
    "inset",
    "z-index",
    "transform",
    "translate",
    "margin-top",
    "float",
    "display",
    "vertical-align",
    "--x",
  ];

  function kept(style: string): CSSStyleDeclaration {
    const html = renderDocument(
      `<div id="m-a" data-section-uuid="a" class="msg"><div style="${style}">Captain Picard</div></div>`,
    ).html;
    const decl = document.createElement("div").style;
    decl.cssText = dom(html).querySelector("#m-a > div")!.getAttribute("style") ?? "";
    return decl;
  }

  it("cannot move a block out of the text", () => {
    const decl = kept(
      "position:absolute; top:0; left:0; right:0; bottom:0; inset:0; z-index:9999; " +
        "transform:translateY(-3em); translate:0 -3em; margin-top:-3em; float:left; " +
        "display:block; vertical-align:3em; --x:1; color:red",
    );
    for (const name of MOVES) expect(decl.getPropertyValue(name), name).toBe("");
    expect(decl.getPropertyValue("color")).toBe("red");
  });

  it("keeps a table's alignment, which markdown writes as a style", () => {
    const html = renderDocument("| a | b |\n|--:|:-:|\n| 1 | 2 |\n").html;
    const cells = Array.from(dom(html).querySelectorAll("th, td"), (c) => {
      const decl = document.createElement("div").style;
      decl.cssText = c.getAttribute("style") ?? "";
      return decl.getPropertyValue("text-align");
    });
    expect(cells).toEqual(["right", "center", "right", "center"]);
  });
});

/// An SVG fetches through more attributes than HTML does (an image's
/// `href`, a filter's `<feImage>`, a `url(…)` in `fill` or `mask`), and no
/// renderer writes one.
describe("an SVG", () => {
  it("is dropped with all it holds, and loads nothing", () => {
    const { html, remote } = renderDocument(
      `<svg><filter id="f"><feImage href="https://track.example/a.png"/>` +
        `<feImage xlink:href="/api/manage/rows?refresh=1"/></filter>` +
        `<image href="https://track.example/i.png"/>` +
        `<rect fill="url(/api/manage/rows?refresh=1#x)" mask="url(https://track.example/m.svg#m)"/>` +
        `<text>Engage</text></svg>`,
    );
    expect(html).not.toMatch(/<(svg|filter|feImage|image|rect|text)\b/i);
    expect(html).not.toMatch(/track\.example|\/api\/|Engage/);
    expect(remote).toEqual([]);
  });
});

function dom(html: string): HTMLElement {
  const root = document.createElement("div");
  root.innerHTML = html;
  return root;
}
