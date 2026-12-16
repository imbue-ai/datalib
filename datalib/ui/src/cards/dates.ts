// A date drawn as a chip (docs/dev/chips.md § "A date"): every
// `<time datetime>` a render writes, shown in the zone and format the
// status bar's clock sets (`config/timeView.ts`) by the one formatter
// here, or as its distance from T0 while one is set, with the precise
// instant on hover, a copy that keeps the instant, and a menu that
// searches around it. The rules are pure; `decorateDates` is the one
// function that touches the DOM.

import { formatRelative } from "@/config/timeFormat";
import {
  LOCAL,
  UTC,
  WRITTEN,
  dayBounds,
  formatAt,
  formatDay,
  millisText,
  namesNoClock,
  offsetAt,
  offsetText,
  readsAsMachine,
  sinceT0,
  timeView,
  wallClock,
  zoneName,
  type TimeView,
  type Wall,
} from "@/config/timeView";
import { filterToken } from "@/grid/query";
import { drawChip, type ChipLook } from "./contacts";

/** What a `datetime` names: an instant with the offset it was written
 *  in (null for `Z`, which names no clock), or a day with no time
 *  of day. */
export type Stamp =
  | { kind: "instant"; ms: number; offsetMin: number | null }
  | { kind: "day"; year: number; month: number; day: number };

const INSTANT =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d+)?)?(Z|([+-])(\d{2}):(\d{2}))$/;
const DAY = /^(\d{4})-(\d{2})-(\d{2})$/;

/** The stamp a `datetime` attribute names, or null for anything a render
 *  does not write: a time with no offset, a date that does not exist. */
export function parseStamp(datetime: string): Stamp | null {
  const s = datetime.trim();
  const i = INSTANT.exec(s);
  if (i) {
    const ms = Date.parse(s);
    if (Number.isNaN(ms)) return null;
    const offsetMin = namesNoClock(i[7]!) ? null : (i[8] === "-" ? -1 : 1) * (+i[9] * 60 + +i[10]);
    return { kind: "instant", ms, offsetMin };
  }
  const d = DAY.exec(s);
  if (!d) return null;
  const [year, month, day] = [+d[1], +d[2], +d[3]];
  const check = new Date(Date.UTC(year, month - 1, day));
  if (check.getUTCMonth() !== month - 1 || check.getUTCDate() !== day) return null;
  return { kind: "day", year, month, day };
}

/** A day as an instant at its noon in UTC, so formatting it in UTC can
 *  never cross into the day before or after. */
function dayMs(s: Extract<Stamp, { kind: "day" }>): number {
  return Date.UTC(s.year, s.month - 1, s.day, 12);
}

const p2 = (n: number) => String(n).padStart(2, "0");

function wallText(w: Wall): string {
  return `${w.year}-${p2(w.month)}-${p2(w.day)} ` + `${p2(w.hour)}:${p2(w.minute)}:${p2(w.second)}`;
}

/** A date as a date, whatever T0 is: `Tue, Apr 15, 2369, 12:05` in
 *  the view's zone, or `Tue, Mar 18, 2369` for a day. */
export function dateWallText(s: Stamp, view = timeView.value): string {
  if (s.kind === "day") return formatDay(s.year, s.month, s.day, view, "short");
  return formatAt(s, view, { day: "short", clock: true });
}

/** The text a date chip shows: `dateWallText`, or for an instant while
 *  a T0 is set, how far it is from T0 (`+1:05.200`). A day has no
 *  instant to measure, so it stays a day. */
export function dateText(s: Stamp, view = timeView.value): string {
  if (s.kind === "instant" && view.t0) return sinceT0(s.ms, view.t0.ms);
  return dateWallText(s, view);
}

/** A list row's date, where rows of every age sit together: how long
 *  ago for the last day, which is the question about something that just
 *  happened; otherwise the date itself, without the year when it is this
 *  year in the view's zone. "214 years ago" tells no two rows apart. */
export function listDateText(iso: string, now: number, view = timeView.value): string {
  const s = parseStamp(iso);
  if (!s) return iso;
  if (s.kind === "day") return dateWallText(s, view);
  if (view.t0) return sinceT0(s.ms, view.t0.ms);
  if (now - s.ms >= 0 && now - s.ms < 86_400_000) return formatRelative(iso, now);
  const thisYear = wallClock({ ms: now, offsetMin: null }, view.zone).year;
  const sameYear = wallClock(s, view.zone).year === thisYear;
  return formatAt(s, view, { day: sameYear ? "noYear" : "medium", clock: true });
}

const INSTANT_IN_TEXT = /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:\d{2})/g;

/** Text read out of a render (a snippet, a row's preview), where each
 *  date is the instant its `<time>` named: shown as a chip says it. */
export function datesInText(text: string, view = timeView.value): string {
  return text.replace(INSTANT_IN_TEXT, (stamp) => {
    const s = parseStamp(stamp);
    return s ? dateText(s, view) : stamp;
  });
}

/** The hover: the whole instant to the second in the view's zone, the
 *  same in UTC, the clock the source wrote it in where that is neither,
 *  and how long ago. A day says which day and how long ago. */
export function dateTitle(s: Stamp, now: number, view = timeView.value): string {
  if (s.kind === "day") {
    const iso = `${s.year}-${p2(s.month)}-${p2(s.day)}`;
    const ago = formatRelative(new Date(dayMs(s)).toISOString(), now);
    return [
      formatDay(s.year, s.month, s.day, { ...view, days: "locale" }, "long"),
      `${iso} · ${ago}`,
    ].join("\n");
  }
  const here = formatAt(
    s,
    { ...view, days: "locale" },
    {
      day: "long",
      clock: true,
      seconds: true,
      zoneName: true,
    },
  );
  const lines = [here, `${wallText(wallClock(s, UTC))} UTC`];
  const shown = offsetAt(s, view.zone);
  if (s.offsetMin !== null && s.offsetMin !== 0 && s.offsetMin !== shown) {
    lines.push(`${wallText(wallClock(s, WRITTEN))} ${offsetText(s.offsetMin)} as written`);
  }
  lines.push(formatRelative(new Date(s.ms).toISOString(), now));
  return lines.join("\n");
}

/** How a date chip looks. `classes` keeps the element's own (`msg-ts`
 *  in a message header) through `drawChip`'s base class. Short of room
 *  it ends in "…" on the side `elide` names; from T0 always on the left,
 *  since the seconds are what tell two of them apart. */
export function dateLook(
  s: Stamp,
  now: number,
  view = timeView.value,
  elide: "left" | "right" = "right",
): ChipLook {
  const text = dateText(s, view);
  const fromT0 = s.kind === "instant" && !!view.t0;
  return {
    elide: fromT0 ? "left" : elide,
    text,
    ariaLabel: text,
    classes: ["handle-chip", "date-chip", ...(fromT0 ? ["date-from-t0"] : [])],
    initial: null,
    icon: null,
    photo: null,
    title: dateTitle(s, now, view),
  };
}

/** A date as copied text: the date, with the zone that reading is in,
 *  so a paste anywhere means the same instant; never its distance from
 *  T0, which means nothing outside this page. A day is its text. */
export function dateCopyText(s: Stamp, view = timeView.value): string {
  const text = dateWallText(s, view);
  return s.kind === "day" ? text : `${text} ${zoneName(s, view.zone)}`;
}

/** A calendar day, `YYYY-MM-DD`, and the day after. */
function dayAndNext(year: number, month: number, day: number): [string, string] {
  const next = new Date(Date.UTC(year, month - 1, day + 1));
  return [
    `${year}-${p2(month)}-${p2(day)}`,
    `${next.getUTCFullYear()}-${p2(next.getUTCMonth() + 1)}-${p2(next.getUTCDate())}`,
  ];
}

/** The search for everything on the stamp's day in the view's zone. The
 *  search reads a bare day in `after:` and `before:` as midnight on the
 *  machine that runs it, so a day there is written bare only when the
 *  view reads instants as this machine does; otherwise its two midnights
 *  are written out with their offsets. */
export function dayQuery(s: Stamp, view = timeView.value): string {
  const [from, to] = dayRange(s, view);
  return `${filterToken("after", from, false)} ${filterToken("before", to, false)}`;
}

function dayRange(s: Stamp, view: TimeView): [string, string] {
  if (s.kind === "day") return dayAndNext(s.year, s.month, s.day);
  if (!readsAsMachine(view)) return dayBounds(s, view.zone);
  const w = wallClock(s, LOCAL);
  return dayAndNext(w.year, w.month, w.day);
}

/** The search for everything before or after the stamp: the instant
 *  itself, or for a day, before it starts or after it ends. */
export function sideQuery(datetime: string, s: Stamp, side: "before" | "after"): string {
  if (s.kind === "instant") return filterToken(side, datetime.trim(), false);
  const [day, next] = dayAndNext(s.year, s.month, s.day);
  return filterToken(side, side === "before" ? day : next, false);
}

/** A date chip for a surface that draws its own: a `<time>` element
 *  `decorateDates` would have made of the render's. */
export function dateCell(datetime: string, now = Date.now(), view = timeView.value): HTMLElement {
  const el = document.createElement("time");
  el.setAttribute("datetime", datetime);
  el.className = "chip";
  const s = parseStamp(datetime);
  if (s) drawChip(el, dateLook(s, now, view));
  else el.textContent = datetime;
  return el;
}

/** A date chip to the millisecond, `2026-09-22 14:07:47.190` in the
 *  view's zone, for a log, where the seconds and milliseconds are what
 *  tell one line from the next: short of room it loses its date, not its
 *  milliseconds. From T0 it reads as every chip does. */
export function millisDateCell(
  datetime: string,
  now = Date.now(),
  view = timeView.value,
): HTMLElement {
  const el = dateCell(datetime, now, view);
  const s = parseStamp(datetime);
  if (s?.kind !== "instant") return el;
  const look = dateLook(s, now, view, "left");
  const text = view.t0 ? look.text : millisText(s, view.zone);
  drawChip(el, { ...look, text, ariaLabel: text });
  return el;
}

/** What a date falls back to where there is no room for `dateText`:
 *  its day and clock as numbers, then its day. */
export function shortDateTexts(s: Stamp, view = timeView.value): [string, string] {
  const iso: TimeView = { ...view, days: "iso" };
  if (s.kind === "day") {
    const day = formatDay(s.year, s.month, s.day, iso, "short");
    return [day, day];
  }
  if (view.t0) {
    const since = sinceT0(s.ms, view.t0.ms);
    return [since, since];
  }
  return [formatAt(s, iso, { day: "short", clock: true }), formatAt(s, iso, { day: "short" })];
}

/** A date chip for a table's cell, which falls back to `shortDateTexts`
 *  as its column narrows: `.date-fit` in chip.css picks the form by the
 *  cell's width, so a column dragged narrower needs no redraw. The text
 *  stays the whole date, for a copy and a screen reader. */
export function fittingDateCell(datetime: string, now = Date.now()): HTMLElement {
  const chip = dateCell(datetime, now);
  const s = parseStamp(datetime);
  if (s) [chip.dataset.compact, chip.dataset.day] = shortDateTexts(s);
  const fit = document.createElement("span");
  fit.className = "date-fit";
  fit.append(chip);
  return fit;
}

/** A copy from the document: each date chip becomes a plain `<time>`
 *  whose text is `dateCopyText`, so the plain text keeps the zone and
 *  the HTML keeps the instant. */
export function rewriteDatesForCopy(fragment: DocumentFragment | Element): boolean {
  const chips = Array.from(fragment.querySelectorAll<HTMLElement>("time.date-chip[datetime]"));
  for (const chip of chips) {
    const datetime = chip.getAttribute("datetime") ?? "";
    const s = parseStamp(datetime);
    if (!s) continue;
    const t = chip.ownerDocument.createElement("time");
    t.setAttribute("datetime", datetime);
    t.textContent = dateCopyText(s);
    chip.replaceWith(t);
  }
  return chips.length > 0;
}

export type DateMenuId =
  "copy-name" | "copy-id" | "search" | "before" | "after" | "use-t0" | "clear-t0";
export type DateMenuEntry = { id: DateMenuId; label: string; separator?: boolean };

/** A date chip's menu: copy it as shown or as written, then search on
 *  its day, before it or after it; then, for an instant, draw every
 *  date from it (T0), and clear a T0 that is set. */
export function dateMenu(datetime: string, s: Stamp, view = timeView.value): DateMenuEntry[] {
  const day = s.kind === "day" ? dateWallText(s, view) : formatAt(s, view, { day: "short" });
  const entries: DateMenuEntry[] = [
    { id: "copy-name", label: `Copy “${dateCopyText(s, view)}”` },
    { id: "copy-id", label: `Copy ${datetime.trim()}` },
    { id: "search", label: `Everything on ${day}`, separator: true },
    { id: "before", label: "Everything before this" },
    { id: "after", label: "Everything after this" },
  ];
  const isT0 = s.kind === "instant" && view.t0?.ms === s.ms;
  if (s.kind === "instant" && !isT0) entries.push({ id: "use-t0", label: "Use as T0" });
  if (view.t0) entries.push({ id: "clear-t0", label: "Clear T0" });
  if (entries.length > 5) entries[5] = { ...entries[5]!, separator: true };
  return entries;
}

/** What the end of a span (`<span class="time-range">`, an event's
 *  start and end) shows when it falls on its start's day in the view's
 *  zone: its clock alone. Null when it shows what any chip would: its
 *  own day, or its distance from T0. */
export function rangeEndText(start: Stamp, end: Stamp, view = timeView.value): string | null {
  if (start.kind !== "instant" || end.kind !== "instant" || view.t0) return null;
  const [a, b] = [wallClock(start, view.zone), wallClock(end, view.zone)];
  if (a.year !== b.year || a.month !== b.month || a.day !== b.day) return null;
  return formatAt(end, view, { clock: true });
}

/** Draw every `<time datetime>` under `root` as a date chip. A stamp the
 *  viewer cannot read keeps the render's own text and hover. */
export function decorateDates(root: ParentNode, now = Date.now(), view = timeView.value): void {
  for (const el of Array.from(root.querySelectorAll<HTMLElement>("time[datetime]"))) {
    const s = parseStamp(el.getAttribute("datetime") ?? "");
    if (!s) continue;
    el.classList.add("chip");
    el.draggable = true;
    const look = dateLook(s, now, view);
    const text = spanEndText(el, s, view);
    drawChip(el, text ? { ...look, text, ariaLabel: look.text } : look);
  }
}

/** The day a stamp falls on in the view's zone, as a key that changes
 *  when the day does and as the text a day divider shows. */
export function dayOf(s: Stamp, view = timeView.value): { key: string; text: string } {
  const { year, month, day } = s.kind === "day" ? s : wallClock(s, view.zone);
  return {
    key: `${year}-${p2(month)}-${p2(day)}`,
    text: formatDay(year, month, day, view, "long"),
  };
}

/** A divider before each chat message (`msg--chat`) whose day, in the
 *  view's zone, is not the day of the chat message before it: where a day
 *  ends depends on the reader's clock, which only the viewer knows. Drawn
 *  anew on every call. */
export function decorateChatDays(root: ParentNode, view = timeView.value): void {
  for (const old of Array.from(root.querySelectorAll(".day-divider"))) old.remove();
  let last: string | null = null;
  for (const msg of Array.from(root.querySelectorAll<HTMLElement>(".msg--chat"))) {
    const time = msg.querySelector<HTMLElement>("time.msg-ts[datetime]");
    const s = time ? parseStamp(time.getAttribute("datetime") ?? "") : null;
    if (!s) continue;
    const day = dayOf(s, view);
    if (day.key === last) continue;
    last = day.key;
    const divider = msg.ownerDocument.createElement("div");
    divider.className = "day-divider";
    divider.setAttribute("role", "separator");
    const text = msg.ownerDocument.createElement("span");
    text.textContent = day.text;
    divider.append(text);
    msg.before(divider);
  }
}

/** The end of a span's clock-only text, where `el` is that end. */
function spanEndText(el: HTMLElement, end: Stamp, view: TimeView): string | null {
  const span = el.parentElement;
  if (!span?.classList.contains("time-range")) return null;
  const times = span.querySelectorAll<HTMLElement>(":scope > time[datetime]");
  if (times.length !== 2 || times[1] !== el) return null;
  const start = parseStamp(times[0]!.getAttribute("datetime") ?? "");
  return start ? rangeEndText(start, end, view) : null;
}
