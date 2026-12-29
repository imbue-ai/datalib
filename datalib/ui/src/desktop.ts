/**
 * Desktop-app capabilities, feature-detected at runtime.
 *
 * The same bundle is served to two very different hosts: the Tauri
 * desktop app, and any browser pointed at `datalib-http`. Nothing here
 * may assume Tauri is present — every export degrades to "not
 * available" in a plain browser.
 *
 * ## The split with `@tauri-apps/plugin-opener`
 *
 * The plugin package owns the part that can drift upstream: the IPC
 * command name (`plugin:opener|reveal_item_in_dir`) and its argument
 * shape. A Tauri major that renames either is then a `pnpm update`
 * rather than a silent no-op. Calling `invoke` by hand (the package is
 * four lines deep over `window.__TAURI_INTERNALS__.invoke`) would
 * leave exactly that hole.
 *
 * `@tauri-apps/plugin-dialog` is here on the same terms, for the same
 * reason: it owns `plugin:dialog|open` and that command's argument
 * shape, so an upstream rename is a dependency bump rather than a
 * button that silently stops working.
 *
 * This module owns the part the package cannot help with: knowing
 * whether we are in the app at all. The package's own `isTauri()`
 * checks `globalThis.isTauri`, a *different* global from the
 * `__TAURI_INTERNALS__` its `invoke` then calls through; detecting on
 * the object we actually use keeps the check and the call in
 * agreement. That matters here more than in a normal Tauri app,
 * because this bundle is genuinely served to plain browsers, where
 * `invoke` throws a bare `TypeError` rather than degrading.
 */

import { homeDir } from "@tauri-apps/api/path";
import { confirm as confirmDialog, open as openDialog } from "@tauri-apps/plugin-dialog";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { parseFile } from "./uri";

/** Tauri's IPC bridge, injected only into windows it trusts. */
interface TauriInternals {
  invoke: (cmd: string, args?: unknown) => Promise<unknown>;
}

function internals(): TauriInternals | null {
  const w = window as unknown as { __TAURI_INTERNALS__?: TauriInternals };
  const t = w.__TAURI_INTERNALS__;
  return t && typeof t.invoke === "function" ? t : null;
}

/**
 * True when running inside the Tauri app *with* IPC reachable.
 *
 * Note this is stricter than "is the desktop app": the app loads the UI
 * from localhost as an external URL, and Tauri withholds IPC from a
 * remote origin unless a capability lists it (see
 * `datalib/tauri/capabilities/reveal-local-files.json`). If that
 * capability is missing or its URL patterns stop matching, this returns
 * false and the UI falls back to browser behavior — which is the
 * failure mode we want: a missing menu item, not a broken one.
 */
export function isDesktopApp(): boolean {
  return internals() !== null;
}

/**
 * Reveal a local file in Finder / Explorer / the platform file manager.
 *
 * Returns false when not in the app, or when the IPC call fails (an
 * absent capability, a path that no longer exists). Callers should
 * treat false as "tell the user", not "throw".
 */
export async function revealInFileManager(path: string): Promise<boolean> {
  // Guard before calling: in a browser the plugin's `invoke` reaches
  // for `window.__TAURI_INTERNALS__.invoke` and throws a bare
  // TypeError, which is not a useful thing to surface from a menu
  // click.
  if (!isDesktopApp()) return false;
  try {
    await revealItemInDir(path);
    return true;
  } catch (e) {
    // Reachable with the bridge present but the command unauthorized —
    // a capability whose URL patterns stopped matching, say — or a
    // path that has since moved.
    console.warn("revealItemInDir failed", e);
    return false;
  }
}

/** The open library and the others the top bar's menu offers. */
export interface LibraryMenu {
  current: string | null;
  // The library's folder name: an encrypted library's config is in a
  // `data` folder inside it, so the config's path does not name it.
  current_name: string | null;
  others: { name: string; path: string; found: boolean }[];
}

/**
 * What the library menu lists (`library_menu` in
 * `datalib/tauri/src/main.rs`). Null outside the app, or when the
 * capability (`capabilities/switch-libraries.json`) does not reach this
 * page.
 */
export async function libraryMenu(): Promise<LibraryMenu | null> {
  const t = internals();
  if (!t) return null;
  try {
    return (await t.invoke("library_menu")) as LibraryMenu;
  } catch (e) {
    console.warn("library_menu failed", e);
    return null;
  }
}

/**
 * Close this library and open another. The window this runs in closes
 * with it, so on success nothing comes back; a refusal (the folder is
 * no longer a library) comes back as its message.
 */
export async function switchLibrary(path: string): Promise<string | null> {
  const t = internals();
  if (!t) return "only the desktop app can switch libraries";
  try {
    await t.invoke("library_switch", { path });
    return null;
  } catch (e) {
    return String(e);
  }
}

/** Close this library and go back to the libraries screen. */
export async function showLibraries(): Promise<void> {
  const t = internals();
  if (!t) return;
  try {
    await t.invoke("libraries_show");
  } catch (e) {
    console.warn("libraries_show failed", e);
  }
}

/**
 * Open a download step's raw store, read-only: in DB Browser for SQLite
 * when that is what opens `.doltlite_db` files here, otherwise in the
 * bundled doltlite shell in a terminal. The shell picks, and says which
 * (`open_raw_store` in `datalib/tauri/src/main.rs`).
 *
 * An app command rather than a plugin one, so there is no package to
 * own the command name; `capabilities/open-raw-stores.json` grants it.
 */
export async function openRawStore(
  path: string,
): Promise<{ ok: true; openedIn: string } | { ok: false; reason: string }> {
  const t = internals();
  if (!t) return { ok: false, reason: "only the desktop app can open a store" };
  try {
    const openedIn = (await t.invoke("open_raw_store", { path })) as string;
    return { ok: true, openedIn };
  } catch (e) {
    return { ok: false, reason: String(e) };
  }
}

/**
 * The platform's name for "show this file where it lives", so the menu
 * item reads the way the OS does.
 *
 * Uses the user-agent rather than `@tauri-apps/plugin-os` to avoid a
 * second plugin, a second permission, and a second version pin for one
 * string.
 */
export function revealActionLabel(): string {
  const ua = navigator.userAgent;
  if (/Mac OS X|Macintosh/.test(ua)) return "Reveal in Finder";
  if (/Windows/.test(ua)) return "Show in Explorer";
  return "Show in File Manager";
}

/**
 * Where a link names a file on this computer: a `file://` URL's path, or
 * a `datalib:file/…` name's path under the library's folder `root` (what
 * `/api/health` says the library's root is). Null for any other link,
 * and for a `datalib:file` name when the root is not known.
 *
 * A `file://` URL is decoded: the backend builds these with Rust's
 * `Url::from_file_path`, which percent-encodes spaces, `#`, and
 * non-ASCII. Handing the raw URL to the reveal IPC would look for a
 * file literally named `...%20...`.
 */
export function filePathFromUrl(url: string, root: string | null): string | null {
  if (url.startsWith("datalib:")) {
    const rel = parseFile(url);
    return rel === null || !root ? null : underRoot(root, rel);
  }
  if (!url.startsWith("file://")) return null;
  try {
    const u = new URL(url);
    // `pathname` keeps the percent-encoding; decodeURIComponent undoes
    // exactly what Url::from_file_path applied.
    const p = decodeURIComponent(u.pathname);
    return p || null;
  } catch {
    return null;
  }
}

/** Whether `url` names a file on this computer rather than a page to
 *  open: a `file://` URL or a `datalib:file/…` name. */
export function isLocalFileLink(url: string): boolean {
  return url.startsWith("file://") || url.startsWith("datalib:file/");
}

/** `rel`, a path of `/`-joined segments, under `root`, in the root's own
 *  separator. */
function underRoot(root: string, rel: string): string {
  const sep = root.includes("\\") && !root.includes("/") ? "\\" : "/";
  return root.replace(/[\\/]+$/, "") + sep + rel.split("/").join(sep);
}

/**
 * Ask the user to confirm a destructive action; call this, never
 * `window.confirm`.
 *
 * In the app, `window.confirm` is broken beyond a permission: the
 * dialog plugin's init script replaces it with an async function
 * that invokes `plugin:dialog|confirm`, a command the plugin does not
 * register, and the Promise it returns is truthy — `if
 * (!window.confirm(…)) return` never returns. The plugin's own
 * `confirm` goes through `plugin:dialog|message`, granted by
 * `capabilities/confirm-actions.json`. A refused call rejects, and the
 * action does not happen.
 */
export async function confirmAction(message: string): Promise<boolean> {
  if (!isDesktopApp()) return window.confirm(message);
  return confirmDialog(message, { kind: "warning" });
}

/**
 * What a picker invocation did. Three outcomes, not two: canceling and
 * being denied look identical to a caller that only gets `string |
 * null`, and they need opposite responses — cancel must leave the
 * field alone and say nothing, denial has to be visible.
 *
 * Denial is a real failure mode here rather than a theoretical one.
 * The webview reaches this command only through
 * `capabilities/pick-local-paths.json`, and an unlisted or
 * no-longer-matching remote URL pattern makes Tauri refuse the call —
 * with no user-visible signal of its own.
 */
export type PathPick =
  /// `unreadable` says what refused when the app could not read what
  /// was chosen; macOS can refuse even a path picked just now.
  | { outcome: "picked"; path: string; unreadable?: string }
  | { outcome: "canceled" }
  | { outcome: "unavailable"; reason: string };

/** What kind of thing the dialog should let the user choose. */
export interface PathPickRequest {
  picks: "file" | "dir";
  /** Dialog title. Name the thing being chosen, not the widget. */
  title: string;
  /** Where to open: the field's current value, when it names a place. */
  startAt?: string;
  /** Where to open when `startAt` does not: the field's `startIn`. */
  startIn?: string;
  /** For `picks: "file"`, extensions to filter on, without the dot. */
  extensions?: string[];
}

/**
 * Open the OS file/folder picker and return what the user chose.
 *
 * Returns `unavailable` in a plain browser: this is a genuinely
 * desktop-only capability, and there is no browser equivalent to fall
 * back to. `<input type="file">` cannot stand in — the browser hands
 * back a sandboxed `File` and never a filesystem path, and the path
 * this feeds is one on the machine running the *backend*, which in the
 * browser-served case need not even be the user's machine. Callers
 * should keep their typed input working and hide the button when
 * `isDesktopApp()` is false. See `docs/dev/wizard_file_pickers.md`.
 */
export async function pickPath(req: PathPickRequest): Promise<PathPick> {
  if (!isDesktopApp()) {
    return { outcome: "unavailable", reason: "not running in the desktop app" };
  }
  try {
    const chosen = await openDialog({
      title: req.title,
      directory: req.picks === "dir",
      multiple: false,
      defaultPath: await startDirectory([req.startAt, req.startIn]),
      filters:
        req.picks === "file" && req.extensions?.length
          ? [{ name: "Supported files", extensions: req.extensions }]
          : undefined,
    });
    // `multiple: false` makes this `string | null`; the array arm of
    // the plugin's return type is unreachable, and narrowing rather
    // than casting keeps that true if the option ever changes.
    const path = Array.isArray(chosen) ? chosen[0] : chosen;
    if (!path) return { outcome: "canceled" };
    const unreadable = await readRefusal(path);
    return unreadable ? { outcome: "picked", path, unreadable } : { outcome: "picked", path };
  } catch (e) {
    // Reachable with the bridge present but the command unauthorized.
    console.warn("dialog open failed", e);
    return { outcome: "unavailable", reason: String(e) };
  }
}

/// What refused when the app read `path`, or null when it could — asked
/// of the app process right after the pick, rather than learned from a
/// sync days later. Null too when the check itself is not allowed, which
/// says nothing about the path.
async function readRefusal(path: string): Promise<string | null> {
  const t = internals();
  if (!t) return null;
  try {
    return ((await t.invoke("check_read_access", { path })) as string | null) ?? null;
  } catch (e) {
    console.warn("check_read_access unavailable", e);
    return null;
  }
}

async function startDirectory(candidates: (string | undefined)[]): Promise<string | undefined> {
  let home: string | undefined;
  if (candidates.some((c) => c?.trim().startsWith("~"))) {
    try {
      home = await homeDir();
    } catch (e) {
      // The capability lacks `core:path:allow-resolve-directory`: a `~`
      // path is then no start at all, and the dialog opens where it likes.
      console.warn("home directory unavailable", e);
    }
  }
  for (const c of candidates) {
    const at = absoluteStart(c, home);
    if (at) return at;
  }
  return undefined;
}

/**
 * A typed path as something worth opening the dialog at, or nothing.
 *
 * The field is free text, so it may hold a half-typed path or a `~`
 * prefix. Tauri passes `defaultPath` to the platform dialog verbatim —
 * no shell is involved, so nothing expands `~`, and a literal
 * `~/backups` is a *relative* path that resolves against the process's
 * working directory. That opens the dialog somewhere arbitrary, which
 * is worse than not asking for a start directory at all.
 */
export function absoluteStart(
  typed: string | undefined,
  home: string | undefined,
): string | undefined {
  const t = typed?.trim();
  if (!t) return undefined;
  if (t === "~" || t.startsWith("~/")) {
    return home ? home.replace(/\/+$/, "") + t.slice(1) : undefined;
  }
  // POSIX absolute, or a Windows drive/UNC path.
  return t.startsWith("/") || /^[A-Za-z]:[\\/]/.test(t) || t.startsWith("\\\\") ? t : undefined;
}

/** The open library's lockdown (`lockdown_state` in `datalib/tauri/src/main.rs`). */
export interface LockdownState {
  network: boolean;
  writes: boolean;
  /** Refusals the kernel reported since the library opened. */
  refused: number;
  /** The latest of them, newest first. */
  latest: { program: string; what: string }[];
}

/**
 * Null outside the app, off macOS, or when the capability
 * (`capabilities/lockdown.json`) does not reach this page.
 */
export async function lockdownState(): Promise<LockdownState | null> {
  const t = internals();
  if (!t) return null;
  try {
    return (await t.invoke("lockdown_state")) as LockdownState;
  } catch {
    return null;
  }
}

/**
 * Ask the shell to set the switches. It confirms in a native dialog and,
 * if the person agrees, restarts the library, closing this window; so on
 * a yes nothing much comes back. A refusal comes back as its message.
 */
export async function setLockdown(network: boolean, writes: boolean): Promise<string | null> {
  const t = internals();
  if (!t) return "only the desktop app on macOS has lockdown";
  try {
    await t.invoke("lockdown_set", { network, writes });
    return null;
  } catch (e) {
    return String(e);
  }
}
