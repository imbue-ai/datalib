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

// `pictures`: scroll the list until that many photographs are in view,
// since a search by meaning ranks them below its first screen. `map`: the
// search's places map beside it, which takes the whole width on a phone.
const SLIDES = [
  { name: "search", query: "Darcy" },
  { name: "meaning", query: "emotionally intense moments with Darcy", pictures: 3 },
  { name: "map", query: "Darcy", map: true },
];

// The desktop picture stops above the status bar, which names the folder
// the library was unzipped to. The phone picture is the card alone.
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

async function take(browser, slide, size, scheme) {
  const context = await browser.newContext({
    viewport: size.viewport,
    deviceScaleFactor: 2,
    colorScheme: scheme.scheme,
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
  if (size.phone || slide.map) await sidebar.click();
  const box = page.getByRole("searchbox", { name: "Search your data" });
  await box.click();
  await box.fill(slide.query);
  await box.press("Enter");
  const list = page.getByRole("region", { name: "List" });
  await list.getByText(/^\d+ results?$/).waitFor({ timeout: DEADLINE_MS });

  let shown = list;
  if (slide.map) {
    await page.getByTestId("search-open-map").click();
    await waitFor("the map to show its cells", () =>
      page.getByText(/located rows? in view · [1-9]\d* cells?/).isVisible(),
    );
    if (size.phone) {
      await page.getByRole("button", { name: "Show or hide the list" }).click();
      shown = page.getByRole("region", { name: "View" });
      // As tall as the picture, so that Fit puts every cell in it.
      const at = await shown.boundingBox();
      const height = size.viewport.height - (at.height - size.height);
      await page.setViewportSize({ width: size.viewport.width, height });
    }
    await page.getByRole("button", { name: "Fit", exact: true }).click();
  }
  await settled();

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
  await page.screenshot({ path: file, clip });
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
