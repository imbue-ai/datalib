// A document's problems drawn at the sections they are about, under each
// section's heading, so a reader sees what went wrong where it went wrong.
// The banner above the body still lists them all; one about the whole
// document, or a record that left no section, is drawn only there.

import type { DocProblem } from "@/api";
import { answers, sectionEl } from "./chatSections.js";
import { severityWord } from "./problems";

const LIST_CLASS = "section-problems";

/** The element a section's problems go after: its heading, when it opens
 *  with one (past the copy-link button `chatSections.js` may have put
 *  first), else none, and they open the section. */
function headingOf(section: Element): Element | null {
  const first = Array.from(section.children).find((c) => !c.matches("button.copy-link"));
  return first && /^H[1-6]$/.test(first.tagName) ? first : null;
}

/** Draw each of `problems` that names a section at that section, in place
 *  of what an earlier call drew. */
export function decorateSectionProblems(root: HTMLElement, problems: readonly DocProblem[]) {
  for (const el of Array.from(root.querySelectorAll(`.${LIST_CLASS}`))) el.remove();
  const bySection = new Map<string, DocProblem[]>();
  for (const p of problems) {
    if (!p.item_uuid) continue;
    bySection.set(p.item_uuid, [...(bySection.get(p.item_uuid) ?? []), p]);
  }
  const doc = root.ownerDocument;
  for (const [uuid, found] of bySection) {
    const section = sectionEl(root, uuid);
    if (!section || !answers(root, section)) continue;
    const list = doc.createElement("ul");
    list.className = LIST_CLASS;
    for (const p of found) {
      const li = doc.createElement("li");
      li.className = `section-problem section-problem-${p.severity}`;
      if (p.muted) li.classList.add("section-problem-muted");
      li.title = p.first_seen_at ? `${p.code}, first seen ${p.first_seen_at}` : p.code;
      const severity = doc.createElement("span");
      severity.className = "section-problem-severity";
      severity.textContent = p.muted
        ? `${severityWord(p.severity)}, muted`
        : severityWord(p.severity);
      const text = doc.createElement("span");
      text.className = "section-problem-text";
      text.textContent = p.message;
      li.append(severity, text);
      list.append(li);
    }
    const heading = headingOf(section);
    if (heading) heading.after(list);
    else section.prepend(list);
  }
}

/** Take the problems out of a copy: they are the app's, not the
 *  document's. Whether there were any. */
export function dropSectionProblemsForCopy(fragment: DocumentFragment | Element): boolean {
  const lists = Array.from(fragment.querySelectorAll(`.${LIST_CLASS}`));
  for (const el of lists) el.remove();
  return lists.length > 0;
}
