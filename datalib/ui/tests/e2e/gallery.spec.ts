import { test, expect, type Page } from "@playwright/test";
import { cardOf, GRID, shownCards, shownTabName, tabLabels } from "./grid-helpers";

// A new card starts in the new-card gallery: ＋ (or ⌘T) opens a tab on a
// `galleryView()` card — a list of parameter-less components — and
// picking an entry REPLACES that card via host.setSource. Components that need arguments
// hide behind a picker: the gallery's "Document" entry opens
// documentPickerView (a /applet/unified_grid_and_search_index/docs listing), which in
// turn replaces itself with `documentView("<uuid>")` on pick.

async function newTab(page: Page) {
  await page.getByRole("button", { name: "New tab" }).click();
  await expect(cardOf(page, "galleryView()")).toHaveCount(1);
}

test.describe("new-card gallery", () => {
  test("＋ → gallery → Document → picker → document card", async ({ page }) => {
    await page.goto("/");
    await newTab(page);

    // The gallery card appears, builtins listed by title.
    const galleryRows = page.locator(".gv-row");
    await expect(galleryRows.first()).toContainText("Annotations");
    await expect(cardOf(page, "galleryView()")).toHaveCount(1);

    // Pick "Markdown Document" → the gallery card becomes the document picker.
    await galleryRows.filter({ hasText: "Markdown Document" }).first().click();
    const docRows = page.locator(".dp-row");
    await expect(docRows.first()).toBeVisible({ timeout: 10_000 });
    await expect(cardOf(page, "documentPickerView()")).toHaveCount(1);
    await expect(cardOf(page, "galleryView()")).toHaveCount(0);

    // Pick the first document → the picker becomes that document.
    await docRows.first().click();
    await expect(page.locator(".chat-preview")).toBeVisible({ timeout: 10_000 });
    await expect(cardOf(page, 'documentView("')).toHaveCount(1);
  });

  test("gallery's Logs entry becomes a log card over every run", async ({ page }) => {
    await page.goto("/");
    await newTab(page);
    // Logs is a developer tool: listed in that section, after the views.
    const section = page.getByRole("region", { name: "Developer tools" });
    const titles = section.locator(".gv-row .gv-title");
    // The card draws only once /api/frontend has answered, and then draws
    // the whole section at once, so the last title being there means they
    // all are.
    await expect(titles.last()).toHaveText("New component, built by an agent");
    // Each group is in alphabetical order by title.
    const listed = (await titles.allTextContents()).slice(0, -1);
    expect(listed).toContain("Logs");
    expect(listed).toEqual(
      [...listed].sort((x, y) => x.localeCompare(y, undefined, { sensitivity: "base" })),
    );
    await expect(
      page.locator(".gv-row", { hasText: "Markdown Document" }).and(section.locator(".gv-row")),
    ).toHaveCount(0);
    await section.locator(".gv-row", { hasText: "Logs" }).click();
    const col = shownCards(page).filter({ has: page.locator(".rl-panel") });
    await expect(col).toBeVisible({ timeout: 10_000 });
    await expect(shownTabName(page)).toHaveText("Log · everything");
    await expect(cardOf(page, "logView()")).toHaveCount(1);
  });

  test("gallery's Search entry becomes a second search", async ({ page }) => {
    await page.goto(GRID);
    await expect(tabLabels(page)).toHaveText(["Data · Dashboard", "Search"]);
    await newTab(page);
    await page
      .locator(".gv-row", { has: page.locator(".gv-title", { hasText: /^Search$/ }) })
      .click();
    // A tab of its own beside the one the page opened on.
    await expect(tabLabels(page)).toHaveText(["Data · Dashboard", "Search", "Search"]);
    await expect(cardOf(page, "searchView(")).toHaveCount(1);
    await expect(cardOf(page, "galleryView()")).toHaveCount(0);
    await expect(shownCards(page).locator(".sc-result").first()).toBeVisible({
      timeout: 10_000,
    });
  });

  test("the gallery's Dashboard makes the card the Dashboard", async ({ page }) => {
    await page.goto("/");
    await newTab(page);
    await page
      .locator(".gv-row", { has: page.locator(".gv-title", { hasText: /^Dashboard$/ }) })
      .click();
    await expect(cardOf(page, "galleryView()")).toHaveCount(0);
    await expect(cardOf(page, "dashboardView()")).toHaveCount(1);
    await expect(shownCards(page).getByRole("button", { name: "Open Sources" })).toBeVisible();
  });

  test("a Dashboard section is listed among the developer tools", async ({ page }) => {
    await page.goto("/");
    await newTab(page);
    const library = page.locator(".gv-row", {
      has: page.locator(".gv-title", { hasText: /^Dashboard: Your library$/ }),
    });
    await expect(library).toHaveCount(1);
    await expect(
      page.getByRole("region", { name: "Developer tools" }).locator(".gv-row").and(library),
    ).toHaveCount(1);
    await library.click();
    await expect(cardOf(page, "libraryView()")).toHaveCount(1);
  });
});
