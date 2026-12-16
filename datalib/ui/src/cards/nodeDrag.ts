// Things with a `datalib:` name on a drag: rows of a list or a table,
// dropped on a label to file them or on a folder of Home to keep links to
// them. A chip's own drag carries one name as `text/uri-list`, which a drop
// takes too. A drag may come from another app, so every name is checked.
import { isLinkName } from "./library";
import type { Subject } from "./annotateMany";

/// Names with what each is called, which `text/uri-list` has no room for.
const NAMED = "application/x-datalib-named";
const LINKS = "text/uri-list";

export function carriesNames(data: DataTransfer | null): boolean {
  return !!data && (data.types.includes(NAMED) || data.types.includes(LINKS));
}

export function startDrag(e: DragEvent, subjects: readonly Subject[]): void {
  const data = e.dataTransfer;
  if (!data || subjects.length === 0) return;
  data.clearData();
  data.setData(NAMED, JSON.stringify(subjects));
  data.setData(LINKS, subjects.map((s) => s.target).join("\r\n"));
  data.setData("text/plain", subjects.map((s) => s.name ?? s.target).join("\n"));
  data.effectAllowed = "copyLink";
  if (subjects.length > 1) showCount(data, subjects.length);
}

/// Every name a drop carries that a link may point at.
export function droppedNames(data: DataTransfer | null): Subject[] {
  const named = data?.getData(NAMED);
  if (named) return namedIn(named);
  return (data?.getData(LINKS) ?? "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l !== "" && !l.startsWith("#") && isLinkName(l))
    .map((target) => ({ target, name: null }));
}

export function namedIn(json: string): Subject[] {
  let all: unknown;
  try {
    all = JSON.parse(json);
  } catch {
    return [];
  }
  if (!Array.isArray(all)) return [];
  return all.flatMap((s: Partial<Subject> | null) =>
    typeof s?.target === "string" && isLinkName(s.target)
      ? [{ target: s.target, name: typeof s.name === "string" ? s.name : null }]
      : [],
  );
}

/// What the pointer carries: how many. The browser draws it once, as the
/// drag starts, from an element that has to be on the page.
function showCount(data: DataTransfer, n: number): void {
  const badge = document.createElement("div");
  badge.textContent = `${n} things`;
  badge.style.cssText =
    "position:fixed;top:-100px;left:0;padding:4px 12px;border-radius:999px;" +
    "font:600 13px system-ui;color:#fff;background:#2f6fde;";
  document.body.append(badge);
  data.setDragImage(badge, -8, -8);
  setTimeout(() => badge.remove(), 0);
}
