// What the Settings card offers (`SettingsCard.ce.vue`), as values.

const MB = 1_000_000;

/// The sizes the map tile store may be kept to, inside the server's range
/// (`http/src/map_tiles/mod.rs`, `LIMIT_RANGE`).
export const LIMIT_PRESETS: readonly number[] = [
  50 * MB,
  100 * MB,
  250 * MB,
  500 * MB,
  1000 * MB,
  2000 * MB,
  5000 * MB,
  10_000 * MB,
];

/// The presets, and the limit in force among them in order when it is
/// none of them (a settings file written by hand), so the picker shows
/// what holds. No limit (`null`) is offered beside them.
export function limitChoices(current: number | null): number[] {
  return current === null || LIMIT_PRESETS.includes(current)
    ? [...LIMIT_PRESETS]
    : [...LIMIT_PRESETS, current].sort((a, b) => a - b);
}

/// A limit as the picker's `<option>` value, and back.
export const NO_LIMIT = "none";
export function limitValue(limit: number | null): string {
  return limit === null ? NO_LIMIT : String(limit);
}
export function limitOf(value: string): number | null {
  return value === NO_LIMIT ? null : Number(value);
}
