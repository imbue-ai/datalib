import { test, expect } from "@playwright/test";
import { EVERY_ROW, openRowByUuid, docBody, hasOwnBox } from "./grid-helpers";

// Regression test for the off-by-one bug: clicking a grid row in the
// message list highlighted a *different* message in the document pane
// than the one the row pointed at. Repro fixture is "Sonnet on a Cat
// Named Spot", where the underlying ChatGPT payload has a leading
// system / model_editable_context message that the renderer filters
// out — but datalib_nodes used to count it, so the rendered index and
// `message_index` were off by one.
//
// Selection is keyed off `data-section-uuid` (== the row's `uuid`):
// the grid opens `documentView(document_uuid, row.uuid)` and the doc
// card highlights the section whose `data-section-uuid` matches. The
// invariant: whichever section ends up with `.selected`, its
// `data-section-uuid` must equal the clicked row's `uuid`.

type Row = {
  uuid: string;
  document_uuid: string | null;
  name: string | null;
  above: { name: string | null }[];
  source_id: string | null;
  kind: string;
  is_document: boolean;
};

// A renderer numbers every conversation of its source the same way, so a
// few of each stand for the rest: a click per conversation in the corpus
// grows past any timeout as sources are added to it.
const CONVERSATIONS_PER_SOURCE = 3;

// The conversation the bug was found in, which is always one of them.
const REPRO = "Sonnet on a Cat Named Spot";

test("clicked grid row highlights the section with the matching uuid", async ({
  page,
  request,
}) => {
  // Per-row click + chat fetch is ~1s; with many candidates we need
  // headroom past the 30s default.
  test.setTimeout(120_000);
  const resp = await request.get("/applet/unified_grid_and_search_index/search?q=&limit=2000");
  expect(resp.ok()).toBeTruthy();
  const data = (await resp.json()) as { rows: Row[] };

  await page.goto(EVERY_ROW);
  await page.locator(".grid-box .slick-row").first().waitFor({ timeout: 10_000 });

  // Build the set of rows we'll exercise: every non-Chat row that has a
  // box of its own in the conversation body (the renderer drops some
  // messages — system / model_editable_context — and draws a reaction
  // inside its message, so neither has a box to highlight). Cache chat bodies by
  // conversation so we don't refetch per row; sample one row per
  // conversation, and a few conversations per source.
  const bodyCache = new Map<string, string>();
  async function bodyFor(conv: string): Promise<string | null> {
    const cached = bodyCache.get(conv);
    if (cached !== undefined) return cached;
    const r = await request.get(
      `/applet/unified_grid_and_search_index/doc/${encodeURIComponent(conv)}`,
    );
    if (!r.ok()) {
      bodyCache.set(conv, "");
      return null;
    }
    const j = (await r.json()) as { body: string };
    bodyCache.set(conv, j.body);
    return j.body;
  }

  const candidates: Row[] = [];
  const seenConvs = new Set<string>();
  const perSource = new Map<string, number>();
  const isRepro = (r: Row) => (r.name ?? r.above.at(-1)?.name) === REPRO;
  const rows = [...data.rows.filter(isRepro), ...data.rows.filter((r) => !isRepro(r))];
  for (const r of rows) {
    if (r.kind === "Chat") continue;
    // Opens as the track view, not its page (track-view.spec.ts).
    if (r.kind.startsWith("GPX ")) continue;
    if (r.is_document) continue;
    if (r.document_uuid == null) continue;
    if (seenConvs.has(r.document_uuid)) continue;
    const taken = perSource.get(r.source_id ?? "") ?? 0;
    if (taken >= CONVERSATIONS_PER_SOURCE) continue;
    const body = await bodyFor(r.document_uuid);
    if (!body) continue;
    if (!hasOwnBox(body, r.uuid)) continue;
    candidates.push(r);
    seenConvs.add(r.document_uuid);
    perSource.set(r.source_id ?? "", taken + 1);
  }
  expect(candidates.some(isRepro), `${REPRO} is sampled`).toBe(true);
  expect(
    candidates.length,
    "fixture must contain at least one message row whose rendered section exists",
  ).toBeGreaterThan(0);

  // Click each candidate row and record any mismatch between the
  // clicked row's uuid and the highlighted section's uuid. Collecting
  // all of them (instead of bailing on the first) makes the failure
  // message useful for diagnosing how widespread the misalignment is.
  type Mismatch = {
    uuid: string;
    conv: string;
    selectedId: string | null;
  };
  const mismatches: Mismatch[] = [];

  for (const pick of candidates) {
    await openRowByUuid(page, pick.uuid);

    // Each open is a fresh documentView card; gate on the card
    // for the opened row's markdown being in place before reading
    // the selection.
    const card = page.locator(
      `.chat-preview[data-document-uuid="${pick.document_uuid ?? pick.uuid}"]`,
    );
    await card.waitFor({ timeout: 10_000 });

    // The card is there before its document is: the body is fetched
    // after the card mounts, and the selection is applied a tick after
    // the body is drawn. So this waits for the two things in turn — the
    // clicked row's own section in this card's body (it exists: the
    // candidates were filtered on it above), then a selection — rather
    // than giving both one short allowance, which a busy runner
    // overran and read as "nothing selected".
    //
    // Neither can be a plain `waitFor`: a row that leaves nothing
    // selected is a misalignment this test exists to *report*, not to
    // time out on. So each wait is swallowed, and a card that never
    // gets a selection falls through to the null case below.
    const body = docBody(card);
    await body
      .locator(`[data-section-uuid="${pick.uuid}"]`)
      .first()
      .waitFor({ state: "attached", timeout: 15_000 })
      .catch(() => {});
    await body
      .locator(".msg.selected")
      .first()
      .waitFor({ timeout: 10_000 })
      .catch(() => {});

    // Scoped to *this* card, not to `.chat-preview` at large. The
    // previous pick's card can still be in the DOM, and an unscoped
    // lookup would happily read its selection and call it this row's.
    // Bounded: with nothing selected, an unbounded read would wait out
    // the whole test instead of reporting the mismatch.
    const selectedSectionUuid = await body
      .locator(".msg.selected")
      .first()
      .getAttribute("data-section-uuid", { timeout: 1_000 })
      .catch(() => null);
    if (selectedSectionUuid !== pick.uuid) {
      mismatches.push({
        uuid: pick.uuid,
        conv: pick.document_uuid!,
        selectedId: selectedSectionUuid,
      });
    }
  }

  expect(
    mismatches,
    `every clicked row must highlight the section with its own uuid; mismatches: ${JSON.stringify(
      mismatches,
      null,
      2,
    )}`,
  ).toEqual([]);
});
