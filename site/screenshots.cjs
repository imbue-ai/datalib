// Takes the landing page's pictures of the app (README.md) from a Datalib
// server that has the Pride and Prejudice sample library open: each slide
// on a desktop and a phone, in the light and the dark theme, as PNGs named
// for the webp files the page shows. screenshots.sh runs it.
//
//   node screenshots.cjs <server url> <api token> <output folder>
const { chromium } = require("@playwright/test");
const path = require("node:path");

const [base, token, outDir] = process.argv.slice(2);
if (!outDir) throw new Error("usage: node screenshots.cjs <server url> <api token> <output folder>");

// Each slide is a search, then:
// - `open`: open the first result from that source in a pane beside the
//   list (on a phone, in the list's place).
// - `pictures`: scroll the list until that many photographs are in view,
//   since a search by meaning ranks them below its first screen.
// - `map`: the search's places map in a pane beside the list (on a phone,
//   in its place), with the sidebar hidden to give it the width.
// - `track`: open the first result from that source in the list's place, a
//   recording drawn on its map.
// - `tree`: the branches of the sidebar's tree to open, each a path of
//   names from the top, on a desktop.
const SLIDES = [
  {
    name: "search",
    query: "Darcy",
    tree: [
      ["Data", "Letters", "elizabeth@longbourn.example"],
      ["Data", "Photos", "Elizabeth"],
    ],
  },
  {
    name: "chat",
    query: "Netherfield Park",
    open: "WhatsApp",
    tree: [["Data", "WhatsApp"], ["Data", "The Novel"]],
  },
  {
    name: "meaning",
    query: "emotionally intense moments with Darcy",
    pictures: 3,
    tree: [["Annotations", "Bookmarks"]],
  },
  { name: "map", query: "Darcy", map: true },
  {
    name: "track",
    query: "To Pemberley, through the woods",
    track: "GPS Tracks",
    tree: [["Data", "GPS Tracks", "The northern tour"]],
  },
];

// The desktop picture stops above the status bar, which names the folder
// the library was unzipped to. The phone picture is the pane alone.
const SIZES = [
  { suffix: "", viewport: { width: 1200, height: 801 }, height: 774 },
  { suffix: "-phone", viewport: { width: 480, height: 1000 }, height: 600, phone: true },
];

const SCHEMES = [
  { suffix: "", scheme: "light" },
  { suffix: "-dark", scheme: "dark" },
];

const DEADLINE_MS = 60_000;

async function waitFor(what, check) {
  const end = Date.now() + DEADLINE_MS;
  for (;;) {
    const got = await check();
    if (got) return got;
    if (Date.now() > end) throw new Error(`gave up after ${DEADLINE_MS / 1000}s waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 200));
  }
}

// Every source on the page is marked as up to date. A server that has just
// started checks its library, and meanwhile the marks say other things.
async function upToDate(page, sidebar) {
  const marks = await page
    .locator(".chip-status")
    .evaluateAll((all) => all.map((m) => m.querySelector("[aria-label]")?.getAttribute("aria-label")));
  return (marks.length > 0 || !sidebar) && marks.every((m) => m === "Up to date");
}

// Every request the page has started has finished, and none has started
// for a second: the results, their pictures and the map's tiles are in.
function trackRequests(page) {
  let open = 0;
  let lastChange = Date.now();
  const long = (r) => r.resourceType() === "eventsource" || /\/stream\b/.test(r.url());
  const done = (r) => {
    if (long(r)) return;
    open -= 1;
    lastChange = Date.now();
  };
  page.on("request", (r) => {
    if (long(r)) return;
    open += 1;
    lastChange = Date.now();
  });
  page.on("requestfinished", done);
  page.on("requestfailed", done);
  return () => waitFor("the page's requests to finish", () => open <= 0 && Date.now() - lastChange > 1000);
}

// Opens each name in `names` in the sidebar's tree, top down. A name is
// the row's own: the first row of that name one level below the last.
async function openTree(page, names) {
  let above = -Infinity;
  for (const [i, name] of names.entries()) {
    const rows = page.locator(`[role=treeitem][aria-level="${i + 1}"][aria-label=${JSON.stringify(name)}]`);
    const row = await waitFor(`"${names.slice(0, i + 1).join(" › ")}" in the tree`, async () => {
      for (const r of await rows.all()) {
        const at = await r.boundingBox();
        if (at && at.y > above) return { r, y: at.y };
      }
      return null;
    });
    above = row.y;
    if ((await row.r.getAttribute("aria-expanded")) === "false") {
      await row.r.locator(".monaco-tl-twistie").click();
      await waitFor(`"${name}" to open`, async () => (await row.r.getAttribute("aria-expanded")) === "true");
    }
  }
}

// Cuts the screen so that `pane` is the picture's height and lays out to
// fit it.
async function fitHeight(page, pane, size) {
  const at = await pane.boundingBox();
  await page.setViewportSize({ width: size.viewport.width, height: size.viewport.height - (at.height - size.height) });
}

async function take(browser, slide, size, scheme) {
  const context = await browser.newContext({
    viewport: size.viewport,
    deviceScaleFactor: 2,
    colorScheme: scheme.scheme,
    // The story's own clock, whatever zone the pictures are taken in.
    timezoneId: "UTC",
  });
  const page = await context.newPage();
  const settled = trackRequests(page);

  // What tabs are open is kept in the library, not the browser: start each
  // picture from none, so one picture's search is not another's tab.
  const reset = await context.request.put(`${base}/api/ui/state/browser?token=${token}`, {
    headers: { "content-type": "application/json" },
    data: "null",
  });
  if (!reset.ok()) throw new Error(`resetting the open tabs answered ${reset.status()}`);

  await page.goto(`${base}/?token=${token}`);
  const sidebar = page.getByRole("button", { name: "Show or hide the sidebar" });
  const hasSidebar = !size.phone && !slide.map;
  if (!hasSidebar) await sidebar.click();
  const box = page.getByRole("searchbox", { name: "Search your data" });
  await box.click();
  await box.fill(slide.query);
  await box.press("Enter");
  const panes = page.locator("[data-pane-id]");
  const list = panes.first();
  await list.getByText(/^\d+ results?$/).waitFor({ timeout: DEADLINE_MS });

  // What is opened goes beside the list on a desktop, and in its place on
  // a phone: either way it is the last pane.
  const shown = panes.last();
  const opened = () => waitFor("the pane to open", async () => (await panes.count()) === (size.phone ? 1 : 2));
  if (slide.open) {
    const result = list.getByRole("option").filter({ hasText: `${slide.open} ·` }).first();
    if (size.phone) await result.click();
    else {
      await result.hover();
      await result.getByRole("button", { name: "Open beside this list" }).click();
    }
    await opened();
    await shown.locator("iframe.doc-frame").waitFor({ timeout: DEADLINE_MS });
    await shown.frameLocator("iframe.doc-frame").locator("img").first().waitFor({ timeout: DEADLINE_MS });
    if (size.phone) await fitHeight(page, shown, size);
  }
  if (slide.map) {
    await list.getByRole("tab", { name: "Map", exact: true }).click(size.phone ? {} : { modifiers: ["Alt"] });
    await opened();
    await waitFor("the map to show its cells", () =>
      page.getByText(/located rows? in view · [1-9]\d* cells?/).isVisible(),
    );
    if (size.phone) await fitHeight(page, shown, size);
    await page.getByRole("button", { name: "Fit", exact: true }).click();
  }
  if (slide.track) {
    await list.getByRole("option").filter({ hasText: slide.track }).first().click();
    await shown.locator(".track-card canvas").first().waitFor({ timeout: DEADLINE_MS });
    if (size.phone) await fitHeight(page, shown, size);
  }
  if (!size.phone) for (const names of slide.tree ?? []) await openTree(page, names);
  // No focus ring on the last row opened.
  await page.evaluate(() => {
    let e = document.activeElement;
    while (e?.shadowRoot?.activeElement) e = e.shadowRoot.activeElement;
    e?.blur();
  });
  await settled();

  if (slide.open) {
    // From the chat's title, not the result's message halfway under the bar.
    const frame = await shown.locator("iframe.doc-frame").elementHandle();
    await (await frame.contentFrame()).evaluate(() => {
      for (const e of [document.scrollingElement, ...document.querySelectorAll("*")]) if (e.scrollTop > 0) e.scrollTop = 0;
    });
    await settled();
  }
  const top = size.phone ? (await shown.boundingBox()).y : 0;
  const clip = { x: 0, y: top, width: size.viewport.width, height: size.height };
  if (slide.pictures) {
    const last = list.locator("li[role=option]:has(img.sc-tile.is-picture)").nth(slide.pictures - 1);
    await last.waitFor({ state: "attached", timeout: DEADLINE_MS });
    // Far enough down that the last picture is whole, then on to the next
    // result's top edge, so the first one shown is whole too.
    await last.evaluate((li, bottom) => {
      const ul = li.closest("ul");
      const box = ul.getBoundingClientRect();
      const want = ul.scrollTop + li.getBoundingClientRect().bottom - Math.min(box.bottom, bottom) + 12;
      const tops = [...ul.children].map((r) => r.getBoundingClientRect().top - box.top + ul.scrollTop);
      ul.scrollTop = tops.find((t) => t >= want) ?? want;
    }, clip.y + clip.height);
    await settled();
  }
  await page.mouse.move(0, 0);

  const file = path.join(outDir, `${slide.name}${size.suffix}${scheme.suffix}.png`);
  await waitFor("every source to be up to date", async () => {
    if (!(await upToDate(page, hasSidebar))) return false;
    await page.screenshot({ path: file, clip });
    return upToDate(page, hasSidebar);
  });
  console.log(file);
  await context.close();
}

(async () => {
  const browser = await chromium.launch();
  try {
    for (const slide of SLIDES)
      for (const size of SIZES) for (const scheme of SCHEMES) await take(browser, slide, size, scheme);
  } finally {
    await browser.close();
  }
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
