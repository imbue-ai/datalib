// Turn a tree of rendered markdown into one interactive HTML page, so a
// rendering change can be reviewed — clicked, expanded, re-themed —
// without a data root. Every provider's output lands on the same page,
// which is the point: standardizing them is impossible if comparing
// them means opening sixteen files.
//
// The fidelity comes from reading the app's own sources rather than
// re-stating them: markdown-it with the same options as
// `src/cards/renderDocument.ts`, the CSS variables lifted out of
// `src/theme.css`, the document body's own `src/cards/documentBody.css`
// and every `<style>` block of the two card components verbatim, and
// `src/cards/chatSections.js` — the very module the
// component imports — inlined into the page. Nothing about the layout
// is re-implemented here; only the preview's own chrome (the toolbar,
// and the light/dark switch below) is new.
//
// Usage: node render_preview.mjs --md <dir-of-md> --out <file.html> [--ui <ui-root>]
//          [--only <text>] [--title <title>]
//        node render_preview.mjs --edges <hostile_samples.json> --out <file.html> [--ui <ui-root>]
//
// `--only` keeps the documents whose markdown holds that text: the
// contact preview is every page contact-common wrote.
//
// `--edges` draws the text-edge library (datalib/backend/etl/text_edges)
// instead, each case through the app's own `renderDocument` (sanitizer
// and per-message fragments included), bundled by Vite and run in jsdom.
// The markdown pages draw with markdown-it alone, because the fixture's
// files come without the section layout the app renders by.

import { existsSync, readFileSync, readdirSync, writeFileSync, mkdirSync } from "node:fs";
import { join, dirname, extname, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import MarkdownIt from "markdown-it";
import hljs from "highlight.js";

function arg(name, fallback) {
  const i = process.argv.indexOf(`--${name}`);
  if (i >= 0 && process.argv[i + 1]) return process.argv[i + 1];
  if (fallback !== undefined) return fallback;
  throw new Error(`missing --${name}`);
}

const edgesFile = arg("edges", "");
const mdDir = edgesFile ? "" : resolve(arg("md"));
const outFile = resolve(arg("out"));
// Two roots, deliberately. `--ui` is the *source* tree, so editing a
// .vue and re-running shows the new CSS with no rebuild. Packages come
// from wherever this script actually sits, which under `bazel run` is
// the rules_js-linked node_modules rather than a host `pnpm install`.
const uiRoot = resolve(arg("ui", join(import.meta.dirname, "..")));
const only = arg("only", "");
const pageTitle = arg("title", edgesFile ? "Text edges" : "Render preview");
const pkgRoot = resolve(import.meta.dirname, "..");

/** Every `<style>` block of a .vue file, concatenated. */
function vueStyles(relPath) {
  const src = readFileSync(join(uiRoot, relPath), "utf8");
  return [...src.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)]
    .map((m) => m[1])
    .join("\n");
}

/**
 * theme.css defines its dark tokens only inside
 * `@media (prefers-color-scheme: dark)`, which no button can flip. Move
 * that block's declarations onto an explicit `:root.preview-dark` rule
 * and drop the media query, so the toolbar's switch actually decides —
 * and a reviewer on a dark OS can still see the light theme. The tokens
 * themselves are still theme.css's; only the selector changes.
 */
function themeSwitchable(themeCss) {
  const media = /@media \(prefers-color-scheme: dark\)\s*\{\s*:root\s*\{([\s\S]*?)\}\s*\}/;
  const m = themeCss.match(media);
  if (!m) throw new Error("theme.css no longer has a prefers-color-scheme block");
  return `${themeCss.replace(media, "")}\n:root.preview-dark {${m[1]}}`;
}

/** A stylesheet with each `@import "./x.css";` it opens with replaced by
 *  that file, as Vite inlines it for the app; a raw `@import` in the
 *  page's one `<style>` would load nothing. */
function withImports(rel) {
  const path = join(uiRoot, rel);
  return readFileSync(path, "utf8").replace(/^@import "(\.\/[^"]+\.css)";$/gm, (_, dep) =>
    withImports(join(dirname(rel), dep)),
  );
}

const css = [
  themeSwitchable(readFileSync(join(uiRoot, "src/theme.css"), "utf8")),
  readFileSync(
    join(pkgRoot, "node_modules/highlight.js/styles/github-dark.css"),
    "utf8",
  ),
  readFileSync(join(uiRoot, "src/cards/documentBody.css"), "utf8"),
  withImports("src/cards/chip.css"),
  vueStyles("src/cards/DocCard.ce.vue"),
  vueStyles("src/cards/ChatBody.ce.vue"),
  // Preview-only chrome. The real pane is a resizable Miller column;
  // pin a plausible width and let the page grow to its content.
  `
  body { margin: 0; background: var(--datalib-bg); color: var(--datalib-fg);
         font-family: system-ui, sans-serif; }
  .preview-bar { position: sticky; top: 0; z-index: 2; display: flex; gap: 1rem;
    align-items: center; padding: .5rem 1rem; font-size: .85rem;
    background: var(--datalib-card-bg); border-bottom: 1px solid var(--datalib-border); }
  .preview-bar button { font: inherit; cursor: pointer; padding: .2rem .6rem;
    border: 1px solid var(--datalib-border); border-radius: 4px;
    background: var(--datalib-input-bg); color: inherit; }
  .preview-doc { margin: 0 0 1.5rem; }
  .preview-doc > h3.preview-name { font-size: .7rem; font-weight: 600; margin: 1.25rem 0 .25rem;
    text-transform: uppercase; letter-spacing: .06em; color: var(--datalib-muted); }
  .preview-source { max-width: 760px; margin: 0 auto; }
  .preview-source-name { font-size: 1.1rem; margin: 2.5rem 0 0; scroll-margin-top: .5rem;
    border-top: 2px solid var(--datalib-accent); padding-top: .75rem; }
  .preview-count { font-size: .75rem; font-weight: 400; color: var(--datalib-muted); }
  .preview-edge { font-size: .85rem; color: var(--datalib-muted); margin: 0 0 .4rem; }
  .preview-failing { font-size: .8rem; margin: 0 0 .4rem; padding: .2rem .5rem;
    border-left: 3px solid #d97706; background: color-mix(in srgb, #d97706 12%, transparent); }
  .preview-typed { font-size: .75rem; margin: 0 0 .5rem; padding: .4rem .6rem; white-space: pre-wrap;
    border: 1px dashed var(--datalib-border); border-radius: 4px; }
  .preview-jump { flex: none; display: flex; flex-wrap: wrap; gap: .5rem; padding: .4rem 1rem;
    font-size: .8rem; border-bottom: 1px solid var(--datalib-border);
    background: var(--datalib-card-bg); }
  .preview-jump a { color: var(--datalib-muted); text-decoration: none; }
  .preview-jump a:hover { color: var(--datalib-fg); text-decoration: underline; }
  /* ONE scrollport for the whole page, not one per document. The pane
     has to really scroll or the sticky headers and jump controls have
     nothing to work against — but a scroll box per document would stack
     scrollbars inside a scrollbar, which the app never does and nobody
     wants to read. */
  html, body { height: 100%; }
  body { display: flex; flex-direction: column; }
  .preview-bar { flex: none; }
  .chat-preview { flex: 1; min-height: 0; }
  `,
].join("\n");

// The app's own decoration module, inlined verbatim. Read from
// `--ui` so an edit shows up on the next run without a rebuild.
const sectionsModule = readFileSync(
  join(uiRoot, "src/cards/chatSections.js"),
  "utf8",
);

// Preview-only wiring: the app calls these from ChatBody's lifecycle
// hooks and drives selection from a grid-row click; here a plain click
// stands in, so the selected styling is part of what gets reviewed.
const PREVIEW_SCRIPT = String.raw`
// Nothing resolves a chip here, so every person chip draws grey, as one
// not linked to a contact; the switch draws them all as linked, blue.
document.getElementById("linked").addEventListener("click", (ev) => {
  const on = ev.target.getAttribute("aria-pressed") !== "true";
  ev.target.setAttribute("aria-pressed", String(on));
  for (const a of document.querySelectorAll("a.chip[data-handle]")) {
    a.classList.toggle("handle-chip", on);
    a.classList.toggle("handle-resolved", on);
  }
});
for (const body of document.querySelectorAll(".chat-body")) {
  injectCopyLinkButtons(body);
  decorateLongMessages(body);
}
document.addEventListener("click", (ev) => {
  let el = ev.target.closest?.("[data-section-uuid]");
  while (el && !answers(document, el)) el = el.parentElement?.closest("[data-section-uuid]");
  if (!el || ev.target.closest("button, a, summary")) return;
  for (const s of document.querySelectorAll(".selected")) s.classList.remove("selected");
  el.classList.add("selected");
  openEnclosingDetails(el);
});
const root = document.documentElement;
const themeBtn = document.getElementById("theme");
const setDark = (dark) => {
  root.classList.toggle("preview-dark", dark);
  root.style.colorScheme = dark ? "dark" : "light";
  themeBtn.textContent = dark ? "Light theme" : "Dark theme";
};
setDark(window.matchMedia("(prefers-color-scheme: dark)").matches);
themeBtn.addEventListener("click", () => setDark(!root.classList.contains("preview-dark")));
document.getElementById("expand").addEventListener("click", () => {
  const anyClosed = [...document.querySelectorAll("details")].some((d) => !d.open);
  for (const d of document.querySelectorAll("details")) d.open = anyClosed;
});
`;

// The app's own chip plugin, so a `[Name](mailto:…)` the renderers write
// is an `a.chip` here as in the app. Nothing resolves it in the preview,
// so it draws in the unresolved look.
const { chipLinks } = await import(pathToFileURL(join(uiRoot, "src/cards/chipLinks.js")));

const md = new MarkdownIt({
  html: true,
  linkify: true,
  breaks: false,
  highlight: (code, lang) => {
    if (lang && hljs.getLanguage(lang)) {
      try {
        return hljs.highlight(code, { language: lang }).value;
      } catch {
        /* fall through to escape */
      }
    }
    return code
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;");
  },
});
md.use(chipLinks);

// A photo or attachment beside a page (`blobs/x.svg`) is inlined, so the
// page shows it wherever the preview is opened. The fixture's markdown
// tar carries no blobs, so one that is not there draws as a grey disc,
// and so does one linked in its source's blob store (`/data/…`), which
// no server answers here.
const MISSING = `data:image/svg+xml;base64,${Buffer.from(
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><rect width="8" height="8" fill="#94a3b8"/></svg>',
).toString("base64")}`;
const IMAGE_TYPES = { ".svg": "image/svg+xml", ".png": "image/png", ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg", ".gif": "image/gif", ".webp": "image/webp" };
const renderImage = md.renderer.rules.image;
md.renderer.rules.image = (tokens, idx, options, env, self) => {
  const token = tokens[idx];
  const src = token.attrGet("src") ?? "";
  if (src.startsWith("/data/")) {
    token.attrSet("src", MISSING);
  } else if (env?.dir && src && !/^[a-z][a-z0-9+.-]*:|^\//i.test(src)) {
    const file = join(env.dir, src);
    const type = IMAGE_TYPES[extname(file).toLowerCase()];
    token.attrSet(
      "src",
      type && existsSync(file)
        ? `data:${type};base64,${readFileSync(file).toString("base64")}`
        : MISSING,
    );
  }
  return renderImage(tokens, idx, options, env, self);
};

/** Drop the YAML frontmatter the backend strips before serving. */
function stripFrontmatter(text) {
  if (!text.startsWith("---\n")) return text;
  const end = text.indexOf("\n---\n", 4);
  return end < 0 ? text : text.slice(end + 5);
}

/**
 * Replace the byte figures in a storage report with a fixed token.
 *
 * A doltlite store's size is not reproducible: it drifts a few bytes
 * between rebuilds on one machine and differs outright between
 * machines, so CI's Linux runner measures 261.4 KiB where a Mac
 * measures 261.3. `Subject::summary` already keeps sizes out of the
 * hashed text for this reason (see `introspect.rs`); a checked-in
 * golden of the *rendered* report needs the same treatment, or it can
 * never be green on both platforms at once.
 *
 * Scoped to the storage documents, which alone carry `measured_at` in
 * their front matter. Sizes everywhere else — an attachment's `— 384 B`
 * — come from fixture metadata and are stable, and are worth seeing
 * rendered.
 */
function redactVolatileSizes(raw, text) {
  const frontmatter = raw.startsWith("---\n") ? raw.slice(0, raw.indexOf("\n---\n", 4) + 1) : "";
  if (!frontmatter.includes("\nmeasured_at: ")) return text;
  return text.replace(/\b\d+(\.\d+)? (B|KiB|MiB|GiB)\b/g, "‹size›");
}

const slug = (s) => s.replace(/[^a-zA-Z0-9]+/g, "-");

function markdownPages() {
const mdFiles = readdirSync(mdDir, { recursive: true })
  .filter((f) => typeof f === "string" && f.endsWith(".md"))
  .filter((f) => !only || readFileSync(join(mdDir, f), "utf8").includes(only))
  .sort();
if (mdFiles.length === 0) throw new Error(`no .md files under ${mdDir}`);

/** Documents are grouped by the first path segment: the source that wrote them. */
const bySource = new Map();
for (const rel of mdFiles) {
  const source = rel.split(/[/\\]/)[0];
  if (!bySource.has(source)) bySource.set(source, []);
  bySource.get(source).push(rel);
}

const docs = [...bySource]
  .map(
    ([source, rels]) => `<section class="preview-source" id="src-${slug(source)}">
<h2 class="preview-source-name">${source} <span class="preview-count">${rels.length} document${
      rels.length === 1 ? "" : "s"
    }</span></h2>
${rels
  .map((rel) => {
    const raw = readFileSync(join(mdDir, rel), "utf8");
    return `<div class="preview-doc">
<h3 class="preview-name">${rel}</h3>
<div class="chat-body markdown-body">${md.render(redactVolatileSizes(raw, stripFrontmatter(raw)), {
      dir: dirname(join(mdDir, rel)),
    })}</div>
</div>`;
  })
  .join("\n")}
</section>`,
  )
  .join("\n");
  return { docs, jump: [...bySource.keys()] };
}

const escapeHtml = (s) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** The app's `renderDocument`, bundled by Vite from the `--ui` tree and
 *  run against a jsdom window, so DOMPurify sanitizes as in a page. */
async function appRenderDocument() {
  const { JSDOM } = await import("jsdom");
  const { build } = await import("vite");
  const dom = new JSDOM("<!doctype html><html><body></body></html>");
  globalThis.window = dom.window;
  globalThis.document = dom.window.document;
  const built = await build({
    configFile: false,
    logLevel: "silent",
    root: uiRoot,
    resolve: { alias: { "@": join(uiRoot, "src") } },
    build: {
      write: false,
      minify: false,
      lib: {
        entry: join(uiRoot, "src/cards/renderDocument.ts"),
        formats: ["es"],
        fileName: "renderDocument",
      },
    },
  });
  const chunk = [built].flat()[0].output.find((o) => o.type === "chunk" && o.isEntry);
  const url = `data:text/javascript;base64,${Buffer.from(chunk.code).toString("base64")}`;
  return (await import(url)).renderDocument;
}

/** Each case of the text-edge library as the app draws it, grouped by
 *  how its text arrives, under what it is about and the text as typed. */
async function edgePages() {
  const renderDocument = await appRenderDocument();
  const { cases } = JSON.parse(readFileSync(resolve(edgesFile), "utf8")).edges;
  const byEnters = new Map();
  for (const c of cases) {
    if (!byEnters.has(c.enters)) byEnters.set(c.enters, []);
    byEnters.get(c.enters).push(c);
  }
  const docs = [...byEnters]
    .map(
      ([enters, list]) => `<section class="preview-source" id="src-${slug(enters)}">
<h2 class="preview-source-name">${enters} <span class="preview-count">${list.length} case${
        list.length === 1 ? "" : "s"
      }</span></h2>
${list
  .map((c) => {
    const r = c.rendered;
    const failing = c.fails_today
      ? `<p class="preview-failing">Fails today: ${escapeHtml(c.fails_today)}</p>\n`
      : "";
    return `<div class="preview-doc" id="case-${slug(c.id)}">
<h3 class="preview-name">${escapeHtml(c.id)}</h3>
<p class="preview-edge">${escapeHtml(c.edge)}</p>
${failing}<pre class="preview-typed">${escapeHtml(c.text.trim())}</pre>
<div class="chat-body markdown-body">${renderDocument(r.sections ?? r.body).html}</div>
</div>`;
  })
  .join("\n")}
</section>`,
    )
    .join("\n");
  return { docs, jump: [...byEnters.keys()] };
}

const { docs, jump } = edgesFile ? await edgePages() : markdownPages();
const jumpList = jump.map((s) => `<a href="#src-${slug(s)}">${s}</a>`).join("");

const html = `<!doctype html>
<html><head><meta charset="utf-8"><title>${pageTitle}</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>${css}</style></head>
<body>
<div class="preview-bar">
  <strong>${pageTitle}</strong>
  <button id="theme" type="button">Dark theme</button>
  <button id="linked" type="button" aria-pressed="false">Draw chips as linked</button>
  <button id="expand" type="button">Expand / collapse all</button>
  <span>Click a message to select it.</span>
</div>
<nav class="preview-jump">${jumpList}</nav>
<section class="chat-preview doc-scroll">
${docs}
</section>
<script type="module">${sectionsModule}\n${PREVIEW_SCRIPT}</script>
</body></html>`;

mkdirSync(dirname(outFile), { recursive: true });
writeFileSync(outFile, html);
process.stdout.write(`${outFile}\n`);
