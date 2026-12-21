import { describe, expect, it } from "vitest";
import type { DocProblem } from "@/api";
import { injectCopyLinkButtons } from "./chatSections.js";
import { decorateSectionProblems, dropSectionProblemsForCopy } from "./sectionProblems";

function body(html: string): HTMLElement {
  const el = document.createElement("div");
  el.innerHTML = html;
  return el;
}

function problem(over: Partial<DocProblem>): DocProblem {
  return {
    uuid: "p1",
    severity: "warning",
    code: "coercion_failed",
    message: "location: [Nowhere](geo:95,0) is no place",
    item_uuid: "h1",
    first_seen_at: null,
    muted: false,
    ...over,
  };
}

const NOTE =
  '<div data-section-uuid="doc"><h1>Log</h1><p>Arrived.</p></div>' +
  '<div data-section-uuid="h1"><h2>Later</h2><p>date:: the next day</p></div>' +
  '<div data-section-uuid="h2"><p>No heading here.</p></div>';

describe("a section's problems", () => {
  it("are drawn under the heading of the section each names", () => {
    const root = body(NOTE);
    injectCopyLinkButtons(root, { pageTitle: false });
    decorateSectionProblems(root, [
      problem({ uuid: "p1" }),
      problem({ uuid: "p2", severity: "error", message: "the id is also Bridge's" }),
      problem({ uuid: "p3", item_uuid: "h2", message: "a stamp it cannot store" }),
    ]);
    const h1 = root.querySelector('[data-section-uuid="h1"]')!;
    const list = h1.querySelector("h2 + ul.section-problems")!;
    expect(Array.from(list.querySelectorAll("li")).map((li) => li.textContent)).toEqual([
      "WARNlocation: [Nowhere](geo:95,0) is no place",
      "ERRORthe id is also Bridge's",
    ]);
    const h2 = root.querySelector('[data-section-uuid="h2"]')!;
    expect(h2.querySelector(":scope > ul.section-problems")?.textContent).toBe(
      "WARNa stamp it cannot store",
    );
    expect(root.querySelector('[data-section-uuid="doc"] .section-problems')).toBeNull();
  });

  it("leaves out one about the whole document or a section not drawn", () => {
    const root = body(NOTE);
    decorateSectionProblems(root, [
      problem({ item_uuid: null }),
      problem({ uuid: "p2", item_uuid: "dropped" }),
    ]);
    expect(root.querySelectorAll(".section-problems")).toHaveLength(0);
  });

  it("are drawn once however often the body is decorated, and go when fixed", () => {
    const root = body(NOTE);
    decorateSectionProblems(root, [problem({})]);
    decorateSectionProblems(root, [problem({})]);
    expect(root.querySelectorAll(".section-problem")).toHaveLength(1);
    decorateSectionProblems(root, []);
    expect(root.querySelectorAll(".section-problem")).toHaveLength(0);
  });

  it("say when they are muted", () => {
    const root = body(NOTE);
    decorateSectionProblems(root, [problem({ muted: true })]);
    const li = root.querySelector(".section-problem")!;
    expect(li.classList.contains("section-problem-muted")).toBe(true);
    expect(li.querySelector(".section-problem-severity")?.textContent).toBe("WARN, muted");
  });

  it("are left out of a copy", () => {
    const root = body(NOTE);
    decorateSectionProblems(root, [problem({})]);
    const copy = root.cloneNode(true) as HTMLElement;
    expect(dropSectionProblemsForCopy(copy)).toBe(true);
    expect(copy.querySelector(".section-problems")).toBeNull();
    expect(copy.textContent).toContain("date:: the next day");
    expect(dropSectionProblemsForCopy(copy)).toBe(false);
  });
});
