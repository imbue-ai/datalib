# Datalib Tauri shell

Tauri v2 bin crate (bundle identifier `com.imbue.datalib`). On launch
the **libraries screen** (`launcher-dist/index.html`) asks which
library to open — one it lists, an existing one via the native
picker, or a new one — and the app then
spawns the bundled **`datalib-http` binary** — the same binary the
web packaging runs — on an ephemeral 127.0.0.1 port and opens the main
window at that URL. That server serves both the rust-embed'd Vue UI and
`/api/*`, so the UI's relative `fetch('/api/…')` transport works
unchanged — the same code the hosted packaging serves.

The backend is deliberately **not** linked in-process: the shell is a
thin process manager, so there is no backend crate graph in this cargo
workspace, no doltlite static-link plumbing, and no drift between what
the web and desktop packagings run. `datalib-http`, `datalib-pipeline`,
`datalib-step`, `datalib-applet`, `datalib-migrate-config`,
`datalib-doltlite`, the two latchkey curl binaries and the `latchkey`
launcher are Bazel-built (fully cached) and shipped under the .app's
`Contents/Resources/binaries/`, with the Node runtime beside them
(`stage-runtime.sh`); see `tauri.conf.json`'s
`beforeBuildCommand` + `bundle.resources` and `resolve_bundled` in
`src/main.rs`. Port handshake: the child gets
`DATALIB_BIND=127.0.0.1:0` and `--url-stdout`, and prints its bound
URL as the first line of its stdout, a pipe only the shell holds; the
shell reads it, opens the window, and kills the child on exit. That
URL carries the backend's per-process API token as `?token=…`
(every route requires it — see `datalib/backend/http/src/auth.rs`); the
webview trades it for an HttpOnly session cookie on the first load and
is redirected to the clean URL, so nothing else in the shell has to know
about auth. The URL never goes through a file. A file's mode does not
keep out another process of the same user, and with the token that
process could read a library through the server without opening its
folder (`src/backend_output.rs`).

**Not owned by Bazel** — this crate is a standalone cargo workspace (see
the `[workspace]` table in `Cargo.toml`) so that Bazel's crate_universe,
which reads `datalib/backend/Cargo.toml` via `crate.from_cargo`,
never has to resolve the tauri dependency tree. Drive it with cargo/pnpm:

```sh
# Run it — one command. Bazel-builds the bundled binaries via the
# config's beforeBuildCommand, compiles the shell, bundles the .app, and
# launches it. Optional data-root arg skips the folder picker. Every
# build below bundles `-c opt` binaries, as the release tarballs do;
# DATALIB_COMPILATION_MODE=fastbuild builds quicker and syncs about
# twice as slowly. From the repo root:
./run-app.sh
./run-app.sh ~/Datalib/Default.datalib

# Release bundle → target/release/bundle/macos/Datalib.app. The CLI is
# pinned by package.json + pnpm-lock.yaml here (never `pnpm dlx`, which
# resolves from the live registry — the signing job runs this CLI with
# the Developer ID certificate in its environment).
pnpm install --frozen-lockfile --ignore-scripts && pnpm exec tauri build

# Signed + notarized release build (.app + .dmg) — the same script the
# release workflow's macos-app-* jobs run in CI, a phase each. It also stamps the
# binaries (DATALIB_STAMP=1, i.e. `--config=release`, so `datalib-pipeline
# --version` names the tag rather than `dev`) and refuses a bundle whose
# binaries are not optimized and stamped
# (scripts/release/check_binaries.sh). Signing secrets come from
# Vault (restricted/datalib-release/*); they're under restricted/, so log
# in with the all-secrets role first:
#   vault login -method oidc role=employee_all_secrets
# It runs compile, sign and verify in turn; the release runs each on its
# own machine, so no build has the key in reach
# (docs/dev/release_steps.md §"Who holds what").
./build-signed-app.sh

# Compile-only inner loop (no bundling), for a fast type/borrow check —
# the shell has no backend deps, so this is seconds from cold. It does
# need the bundle resources staged (`binaries/`, `runtime/`), which the
# config's beforeBuildCommand does; a bare `cargo check` in a clean
# checkout fails with "resource path `binaries/…` doesn't exist" until
# then. Note: on macOS this bare binary has no app context, so the
# launcher's folder picker can't open under `cargo run` — launch the
# bundled .app instead, or pass a data root so boot skips the launcher,
# plus a backend to spawn since there's no bundle to find one in:
#   DATALIB_HTTP_BIN=$(bazelisk info bazel-bin)/datalib/backend/http/datalib_http_bin \
#     cargo run -- ~/root
cargo build
```

The window always points at the spawned backend serving its embedded
UI, so Tauri's own dev-server (`devUrl` / `beforeDevCommand`) is unused —
there is no `tauri dev` Vite workflow here, and `frontendDist` points at
`launcher-dist/`, which holds the shell's two bundled pages: the libraries
screen and the Settings window. The libraries screen opens first. A data root
named as the first positional arg or in `$DATALIB_DATA_ROOT` then opens
as one double-clicked in Finder would (below): at once if the screen
lists it, else once the person clicks Open.

## The libraries screen

It lists the recent libraries (`~/.datalib/recent-roots.json`), then
any other library in the libraries folder, `~/Datalib`, or in the
protected folder (below), by name. The libraries folder is not in
`~/Documents`, `~/Desktop` or `~/Downloads` because macOS asks before
an app reads those.
Each shows the source
count, size and last sync that `datalib-http` last wrote to its
`system/library-summary.json`; one whose folder is gone stays listed as
not found. A library is listed by its folder's name, less `.datalib`
(below). A folder icon at the end of each row opens the library's
folder in Finder (`launcher_open_folder`, for a library only), named
as the app to open it with, since left to macOS a `.datalib` folder
opens in Datalib. A
library outside the libraries folder, or one whose folder is gone, can be
forgotten, with an × left of the icon: it leaves the recent list and its folder is
left as it is. One in the libraries folder is always listed while it is
there, so it has no Forget; it has a Delete in the same place, a trash
can (`launcher_delete`). Delete asks first, in a native dialog the shell
raises so the page cannot skip it, then moves the library's folder to
the Trash and takes it off the recent list. On macOS it trashes through
`NSFileManager` rather than by scripting Finder, so it needs no
permission to control Finder; the cost is that Finder may not offer
"Put Back" for it. It is refused while a
server or a sync run holds the library (`launcher::in_use` asks the
library's `system/lock` and `system/runner-lock`). A library outside
the libraries folder is never deleted from this screen. Once `Default`
is deleted, "New library" offers that name again.

An earlier build put new libraries in `~/Documents/Datalib`. While the
recent list names a library there, each such library's row carries a
"Legacy location" tag and a banner under the list offers to move them
all to the libraries folder (`move_from_documents`: each such library is
renamed into the libraries folder under its own name, a library that is
`~/Documents/Datalib` itself becomes `Default`, and one whose name is
taken stays). Only the recent list says which libraries are there; the
app never lists `~/Documents/Datalib`, so a person with nothing there is
not asked by macOS for permission to read it. This is temporary: a TODO
in `src/launcher.rs` says when to remove it.

"New library" takes a name or a folder: a
name is a library in the libraries folder, the first one called
`Default`; `/…` and `~/…` are taken as they are. Either way the folder
made is named with `.datalib` (`launcher::resolve_new`), unless what
was typed already ends in it or is a library already, which a name for
one made before the extension still finds. "Create elsewhere…" picks
the folder to put it in and fills in the field's name there
(`launcher::library_in`). A folder that is already a library is opened
instead, and one with other files in it is refused. The new library's
server starts with `--init`, so it opens on the Dashboard.

**Open…** opens a library by its folder. On macOS its panel chooses a
folder or a file (`pick_library`, which calls `rfd` itself): a
`.datalib` folder is a package, and a panel that chooses folders alone
greys it out. A file is refused; any folder opens, and an empty one
gets the app's first-run screen.

The app's top bar leads back here: "Datalib ✊" closes the
library and opens this screen, and the library's name opens a menu of
the other libraries to switch to (`library_menu`, `library_switch`, `libraries_show`, granted to the
app's page by `capabilities/switch-libraries.json`).

The screen can delete a library, so it runs under a content security
policy of its own (`app.security.csp` in `tauri.conf.json`): its own
script and style and the shell's IPC, nothing else. A library's page is
served by the backend and has the policy the backend sends. The screen
calls the shell through `window.__TAURI_INTERNALS__.invoke`, the call
`@tauri-apps/api` makes too; `withGlobalTauri` stays off, so no page,
a library's included, gets `window.__TAURI__`.
`//datalib/tauri:webview_policy_test` checks both.

`src/launcher.rs` holds every decision the screen makes — which
libraries it lists, whether a directory is a data library at all,
where a new one goes and what is already there — and is
written **free of `tauri` and of every dependency but `serde_json`** on
purpose: it is compiled a second time, as its own crate, by
`//datalib/tauri:launcher_test`. `src/encrypted.rs` (what `hdiutil` is
run with for an encrypted library, below, and its unlock file) is kept
free of `tauri` the same way, for `//datalib/tauri:encrypted_test`;
`src/raw_store.rs` (what Browse does
with a raw store: open it read-only in DB Browser for SQLite or the
bundled doltlite shell) is kept free of `tauri` the same way, for
`//datalib/tauri:raw_store_test`, `src/protected.rs` (the protected
folder, below) for `//datalib/tauri:protected_test`,
`src/backend_output.rs` (the backend's URL and output) for
`//datalib/tauri:backend_output_test`, `src/deep_link.rs` (what a
`datalib:` link from another app opens) for
`//datalib/tauri:deep_link_test`, `src/navigation.rs` (where a window may go) for
`//datalib/tauri:navigation_test`, `src/updates.rs` (the update check, below)
for `//datalib/tauri:updates_test`, and `src/zoom.rs` (the zoom level) for
`//datalib/tauri:zoom_test`. Those
targets are the only way any of this crate's logic reaches `bazelisk
test //...`, since the shell is a standalone cargo workspace Bazel does
not build. Anything in those files that reaches for `tauri` breaks its
target.

Picking a folder that turns out to be *empty* is not an error here: the
shell opens it, and the app's own first-run screen
(`ui/src/views/FirstRunView.vue`) explains what initializing it will
write before writing anything. Two screens, one each side of the
backend boundary — the shell knows about folders, the app knows about
configs.

Backend resolution at runtime: `$DATALIB_HTTP_BIN`, read only by a
debug build (point it at a fresh Bazel build without rebundling), → the
bundled `Resources/binaries/datalib-http`. A release build ignores it,
and `$DATALIB_DOLTLITE_BIN` the same way: whoever launches the app
chooses its environment. The child finds the pipeline
binaries itself: `$DATALIB_BINARY_DIR` (inherited) → a sibling of its
own executable, which is exactly where
the bundle puts them. Once the spawned backend has taken its library,
the shell keeps the backend's output in the library, in
`system/server-output.log`, and the previous run's in
`system/server-output.previous.log`. That is the only record of a panic.
Startup failures quote the output's last lines in the error dialog. An
earlier build kept this output in `$TMPDIR/datalib-http-<pid>.log`, with
the token in it; the shell removes any such file, and any
`datalib-http-<pid>.url`, when it starts a backend.

`app-icon.png` is ✊ on a rounded tile: `app-icon/app-icon.html` drawn
at 1024×1024 by headless Chromium. The fist is "Raised fist" from
Microsoft's [Fluent Emoji](https://github.com/microsoft/fluentui-emoji)
(MIT, `app-icon/LICENSE-fluentui-emoji`; the notice ships in the .app's
`licenses/fluentui-emoji/`). `icons/` is generated from it with
`pnpm exec tauri icon app-icon.png -o icons` (delete the `android/` and
`ios/` folders it also writes).

## Settings, and updating the app

**Settings…** (⌘,) in the Datalib menu opens a small window of its own
(`launcher-dist/settings.html`), over the libraries screen or an open
library. It is for the app, not for a library, and only on a mac. It holds
lockdown's switches ("Lockdown", below). In the Apple Silicon app, the one
a release carries, it also checks for an update, downloads it, and holds
the "Check for updates when Datalib starts" box, off until
ticked and kept in `settings.json` in the app's config directory. With it
ticked, the app checks once per launch and opens the window only when there
is an update; a check that fails then goes to stderr alone.

`src/updates.rs` holds the decisions and `src/updater.rs` runs them:

1. **Check**: `/usr/bin/curl` asks GitHub's API for the latest release. Only
   a later version than the app's own is offered. The request names no
   version and no person.
2. **Download**: the release's dmg, from a URL made from the version, never
   one GitHub's answer gave, into `updates/` in the app's cache directory.
   What an earlier update left there is removed first.
3. **Verify**: the dmg must be signed by Imbue's Team ID, the app in it must
   be Datalib, signed by the same and notarized, and its version must be the
   one offered. The last keeps an old release, which is signed too, from
   being offered again as new. Anything else is deleted.
4. **Install**: the app opens the dmg in Finder and quits, and the person
   drags the new copy into Applications. The app never replaces itself.

A build from source has `tauri.conf.json`'s checked-in version, so it does
not know which release it is: it never checks at startup, and a check from
the window offers whatever release is latest.

## Lockdown

On a mac, two switches hold every library the app opens: they are the
app's, not a library's. Three places show them:

1. Settings, which says what each one costs;
2. the libraries screen, so a library can be locked before it ever starts;
3. an open library's status bar.

They are kept across launches in `lockdown.json` in the app's config
directory:

- **Network locked**: nothing in the library reaches anything but this
  machine. Connections to localhost and over unix sockets still work;
  every other connection and every name lookup is refused. The app does
  not check for updates either.
- **Writes in library**: nothing in the library writes outside its folder,
  but to two caches. One is Metal's, of compiled shaders (`com.apple.metal`
  in the user's cache folder), without which every start of a program that
  embeds on the GPU compiles them again, about 5 seconds. The other is the
  OpenStreetMap tiles every library shares
  (`~/Library/Caches/imbue/openstreetmap-tiles`), unless the library keeps
  its own (below).
  The temp folder and the file fingerprint cache move into it
  (`system/tmp`, `system/fingerprint_cache`).

The shell starts `datalib-http` under `/usr/bin/sandbox-exec` with a
profile that has the rules of whichever switches are on
(`src/lockdown.rs`). Every process the server starts inherits the profile:
the runner, each step, each applet, and what they run. So the switches hold
whatever the code does, ours or a dependency's.

Changing a switch shows a native dialog, which a page cannot answer. With
no library open it only saves the switches. In an open library it
then restarts the library, and a sync that is running stops. A switch file that
does not read opens the library with both switches on, and says so.

What a switch costs:

1. **Steps lose their own sandbox.** macOS refuses to start a sandbox
   inside one, so the runner starts every step unheld
   (`DATALIB_OUTER_SANDBOX`). With the write switch on, a step may write
   anywhere in the library, `config.toml` included
   ([`config_model.md`](../../docs/dev/config_model.md) §"What a step may
   write, on a mac" says what it may not, otherwise).
2. **Refusals are counted by the app, not by step.** The shell runs `log
   stream` for the profile's tag. The status bar counts what it read since
   the library opened, and its tooltip lists the latest 20. macOS drops
   the reports of a few refusals after it has refused nothing for some
   minutes, so the count can be low.
3. **Under the write switch, nothing else outside the library is
   written.** The machine's cache of models and runtimes (`~/.cache/datalib`) is read
   but not filled, so a model or runtime not yet fetched cannot be.
   latchkey's folder is not written either, so a sign-in that has to
   refresh its token fails.
4. **Under the network switch, every download fails**, as it should.

A TNG sync from scratch, under both switches, finished on macOS 26.7 with
nothing refused.

## A protected library

What a person sees and is asked, and what each library protects:
[Keeping your library private](../../docs/user/keeping_your_library_private.md).
Who it defends against, and who not:
[`security_posture.md`](../../docs/dev/security_posture.md) §"What we
defend".

On macOS 15 or later, "New library" can put the library in the app
group container
`~/Library/Group Containers/LDDYAR29MP.com.imbue.datalib/Libraries/`.
macOS makes any other app that reaches in ask first. An app gets into
its own group container without asking when the group's name starts
with the Team ID that signed it, so only the Imbue-signed app can use
this; a build from source is asked too, or refused.

> **The keychain does not protect a protected library's sign-ins. Only
> the folder does.** A library's keychain item lets in the app's Node,
> and macOS judges a program by who signed it, not by who started it, so
> any program running as you can run that Node and get the key without
> a prompt. Anything that lets a program reach `<library>/system/latchkey`
> gives it the sign-ins. That is why deleting a protected library skips
> the Trash. Check any change to where this store lives, or who may read
> it, against this.

- **Before macOS 15 the folder is not offered**: the shell refuses to
  make one (`make_protected_container`). A library already in the
  folder still opens with its own latchkey store, marked as not
  protected.
- **The server's output stays in the library** (`system/server-output.log`),
  since a log line can quote what a library holds. The URL with the token
  stays out of it. The server prints that URL to stderr only at a terminal,
  and hands it to the shell over a pipe.
- **Its temp files stay in the folder too.** The server of a protected
  library starts with `TMPDIR` naming `<library>/system/tmp`, and every
  program it runs inherits that: a web response on its way in, a decrypted
  database, a browser's sign-in state. The server empties the folder when it
  starts, since macOS only clears its own temp dir.
- **Its map tiles stay in the folder too**, as an encrypted library's do.
  Every other library shares one store of them under `~/Library/Caches`,
  but which tiles were drawn says where a library's data is. So the server
  starts with `DATALIB_MAP_TILES_DIR` naming `system/openstreetmap-tiles`.
- **Its pages stay out of the web view's disk cache.** That cache is under
  `~/Library/Caches`, outside the folder, where any program running as you
  can open it, so the server of a protected library answers everything but
  the app's own code (`/assets/`) `Cache-Control: no-store`. The shell empties
  the cache at launch for anyone with a protected folder, for what an earlier
  build stored; it is only a cache, so an ordinary library loses nothing.
- **What opens the library's servers stays in the folder too.** The API
  token and the applets' secret are each in a file in `system/`, and in
  no process's environment or arguments, where `ps eww` would show them
  to any program running as you. Neither file may ever move or be copied
  outside the library. Why, and what still reaches outside the folder:
  [`security_posture.md`](../../docs/dev/security_posture.md) §"Another
  program running as you". Read it before adding a secret, a log, a temp
  file or a cache that a protected library's server writes.
- **Only the app's own executable is entitled** (`Datalib.entitlements`,
  `bundle.macOS.entitlements` in `tauri.conf.json`). macOS counts the
  programs an app starts as that app, so `datalib-http` and everything
  it runs reach the library because the app started them. If macOS
  judged each program by its own signature instead, an entitled
  `datalib-doltlite` would let anyone who runs it in; unentitled, the
  library fails to open instead, which says so.
- **Once there is a protected folder, the app takes nothing from how
  it was launched.** Every program the app starts can read the folder,
  whichever library it serves, and any program can launch the app with
  an environment of its choosing (`open --env`, `launchctl setenv`).
  So, from the moment the folder exists:
  1. The server starts with an empty environment but for the variables
     `protected::server_inherits` names (language, time zone, `TMPDIR`,
     the user's name, Rust's logging), `PATH` set to
     `protected::SYSTEM_PATH` and `HOME` from the account database
     (`account_home`), not from `$HOME`.
  2. The shell does not run the login shell for its `PATH`
     (`inherit_shell_path`), since that runs the person's dotfiles.
  3. A library outside the folder opens only after the person clicks
     Open, in a dialog that says what it runs can read the protected
     libraries.

  A custom step that runs a Homebrew or nvm program names its full path,
  and a source's secret set with `launchctl setenv` no longer reaches its
  step. What any program can still do: change what an ordinary library's
  config runs, and wait for the person to open it
  ([`security_posture.md`](../../docs/dev/security_posture.md)).
- **macOS makes the folder**, the first time the app asks for it
  (`make_protected_container`, `NSFileManager`); the shell only ever
  creates libraries inside the one it names.
- **Each library has a latchkey store of its own, and starts empty.**
  The server of a protected library starts with `LATCHKEY_DIRECTORY`
  naming `<library>/system/latchkey` and
  `LATCHKEY_KEYRING_SERVICE_NAME` naming a keychain item of its own,
  `Datalib Latchkey - <library's folder name>`, and every latchkey it runs
  inherits both (`protected::server_env`). latchkey makes the item the
  first time it needs a key, and the program that makes an item is on
  its list, so macOS has no reason to ask. Because the item is named
  for the folder, a renamed folder looks for a new item.
- **The wizard offers no terminal command in one**, since a latchkey run
  from a terminal has neither variable. The server tells the wizard
  through `protected_library` in `/api/health`, set by
  `DATALIB_PROTECTED_LIBRARY`.
- **Deleting one** removes the folder, then the keychain item with
  `/usr/bin/security` (`launcher_delete`).
- **An earlier build copied `~/.latchkey` to `<container>/latchkey`.**
  Nothing reads that copy now.
- **Nothing hands it to another app**: the folder button is disabled on
  a protected row, and Browse refuses (`refuse_if_protected`).
- **The release checks the signed app starts** (`datalib-tauri
  --version` in `build-signed-app.sh`): macOS kills a program whose
  signature cannot back its entitlements, before any window.

Checked on a Mac with 0.51.0 (macOS 26.7.2): in a new protected library,
signing in to GitHub and starting its sync put up no keychain prompt,
and the login keychain then held `Datalib Latchkey - <folder name>`. To
check another Mac, read the library's log: a line at launch names the
store and the item, and a slow lookup says so (`docs/dev/latchkey.md`).

What is still to be checked, on a Mac
(#1525): the app makes and opens a protected library with no prompt; from
Terminal, `ls` of the folder and
each of `Resources/binaries/` run directly get a prompt naming
Terminal rather than getting in; one Allow for Terminal lets in
everything that Terminal runs until it quits, and an Allow given for another
app's folder lets it in too: Terminal, allowed into Docker's group container,
then listed this one with no second dialog (macOS 26.7.2). Run those checks from a
Terminal without Full Disk Access: one that holds it got in with no
prompt (macOS 26.7.2), so it proves nothing. A person can list what they have
granted with the query in
[Keeping your library private](../../docs/user/keeping_your_library_private.md#which-apps-have-you-let-in-macos).

## An encrypted library

What a person does with one, and what it protects:
[Keeping your library private](../../docs/user/keeping_your_library_private.md#an-encrypted-library-macos-experimental).
On macOS, "New library" can make the library encrypted. Its folder then
holds an encrypted disk image and the file that unlocks it:

```
<library>.datalib/
  library.sparsebundle/   the encrypted volume (APFS, AES-256)
  unlock.json             the Secure Enclave key and the sealed passphrase
  data/                   while open, the volume is attached here, and this
                          is the data root the server runs against
```

The plan it follows, with what was measured and what is not yet:
[`docs/dev/plans/encrypted_library.md`](../../docs/dev/plans/encrypted_library.md).

- **Making one** (`make_encrypted`): 20 random bytes, written as a
  32-letter recovery key (`encrypted::recovery_key`), are the volume's
  passphrase. The Mac's Secure Enclave makes a key that it uses only after
  Touch ID or the login password (`.userPresence`), and the passphrase is
  sealed to that key (`secure_enclave::seal_with_new_key`). `hdiutil`
  makes the volume with the passphrase on its stdin, and attaches it. The
  libraries screen shows the recovery key once, and opens the library only
  once the person says they saved it (`launcher_open_new`).
- **The key is in `unlock.json` and nowhere else.** What the Secure Enclave
  hands back is the key encrypted by the chip itself, usable on this Mac
  only; nothing goes in the keychain. The file holds no secret in the clear.
- **Opening one** (`unlock_encrypted`): after the prompt, `hdiutil`
  attaches the volume at `data/`, hidden from Finder (`-nobrowse`), and
  the server starts there. A volume already attached (a crash left it
  so) is used as it is.
- **Closing one** (`lock_encrypted`): the server is stopped, the shell waits
  until nothing holds the library's `system/lock` and `system/runner-lock`,
  then detaches the volume, retrying while `hdiutil` says a file on it is
  still open, for up to a minute. It never forces a detach, which could cut
  off a store's write. Quitting closes it the same way.
- **Deleting one** moves its folder to the Trash, and is refused while
  the volume is attached.
- **A library can be both protected and encrypted**: its folder, with
  the disk image, is in the protected folder, and the volume is attached
  at `data/` there. Its latchkey store and temp files are then on the
  volume (`data/system/`), and its keychain item is still named for the
  library's folder. **macOS makes Datalib itself ask** before its server
  reads the attached volume (macOS 26.7.3): `sandboxd` checks App Data
  (`kTCCServiceSystemPolicyAppData`) for the path, and the volume carries
  none of the container's records that say it is Datalib's. The form
  warns when both boxes are ticked (`both-note`). An Allow lets Datalib
  and all it runs into every app's data. Neither answer outlasts the
  app: macOS asked again at a launch 10 seconds after a Don't Allow, and
  a run of the app that had been open for two days was refused with no
  dialog (`EPERM`, nothing from `tccd`). So before the server starts,
  the shell writes a file in the library's `system/tmp`
  (`protected::reach`). That write brings up the dialog, and an `EPERM`
  from it becomes the dialog that offers Quit and Reopen
  (`macos_refused`) instead of the raw error. Options and what is still
  to measure: #2631. **Not measured:** whether macOS makes another app
  ask before it reads the attached volume.

## Behaviour worth knowing

- The full backend runs against the chosen data root, one at a time,
  in one window: the main window shows the libraries screen, then the
  library's page, and goes back to the libraries screen when the
  library closes. Switching library stops the open one's server and
  closes the windows it opened. The window's navigation rules
  (`app_window`, deciding by `src/navigation.rs`) read the open
  server's origin at each navigation, since each library's server has a
  port of its own. A window shows that server's pages, the libraries
  screen, and a frame's `about:srcdoc` or `about:blank`; a web, mail or
  phone link goes to the OS; every other scheme, a file dropped on the
  window among them, goes nowhere. A link asking for a new window gets a
  second window of the app only for one of the app's pages.
- View → Zoom In / Zoom Out / Actual Size (⌘= or ⌘+, ⌘−, ⌘0) zoom the
  page, as in a browser: the way to make text larger, since the status
  bar's density moves spacing only. The shell holds the level
  (`src/zoom.rs`), applies it to every window and again after each page
  load — so it survives the move from the libraries screen to a library
  — and keeps it in the app's config directory for the next launch.
  Tauri's `zoom_hotkeys_enabled` is not used: on macOS it injects a
  script whose count of the level starts again at 100% on every page.
- The main window reopens at the size (and maximized state) it was
  closed at, via `tauri-plugin-window-state`, which keeps it in
  `.window-state.json` under the app's config directory. It cannot be
  made narrower than 720px, so the toolbar's search box stays in view.
- No blocking model download at startup: the embedding model is fetched on
  first need by the steps and the search applet (`datalib_embedding_models`),
  the same as the web packaging — the shell passes nothing besides
  `--no-open` and the `--url-stdout` handshake.
- **A library's folder is named `<name>.datalib`, and Finder opens it
  here.** The bundle exports the type `com.imbue.datalib.library`, a
  package (`bundle.fileAssociations` in `tauri.conf.json`), so Finder
  shows such a folder as one item with no contents, and a double-click,
  a drop on the Dock icon or `open <library>.datalib` hands it to the
  app. Show Package Contents lists its files. macOS sends the folder as
  a `file:` URL, which `tauri-plugin-deep-link` passes on with the
  `datalib:` links, and `open_folder` opens it. It asks first, in a
  native dialog, when it would close another library
  (`launcher::opening`). A library the person has not trusted gets the
  trust dialog below. A library made
  before the extension is a plain folder and still opens from the
  libraries screen. Nothing renames one: a protected library's keychain
  item is named for its folder, `Datalib Latchkey - Mail.datalib` for a
  library made now.
- **A library opens only once the person has said they trust it**
  (`src/trust.rs`). A library runs the programs its config names, so
  every way into one (a row on the libraries screen, **Open…**, a typed
  name, Finder, `open`, the library menu, a `datalib:` link, a data
  root named on the command line, and a library just made) goes through
  `open_library`. It and `boot`, which starts a library's server, are
  alone in main.rs's `opening` module, and `boot` is private to it, so
  the compiler refuses any other way to start a library. A
  library that is not trusted is kept as the pending one, and the
  libraries screen shows a dialog instead: what opening a library
  risks, every command its `config.toml` names with Datalib's own
  (`datalib-step`, `datalib-applet`) told apart from the rest, the
  variables it sets, `binary_dir`, its `[[packages]]`, the files under
  its `system/bin/` and `system/packages/`, and the config itself.
  **Open** stays disabled until the person ticks "I trust this
  library"; `launcher_trust` takes no path, so the page can trust only
  the pending library. It stays pending until the answer is saved: a
  failure shows beside **Open**, which can be clicked again.
  - The list is `~/.datalib/trusted-libraries.json`, or once there is a
    protected folder, `trusted-libraries.json` in its container, which
    other programs cannot write. Each record is a canonical path and the
    id in the library's `system/library-id`. A copy or a move of a
    library is untrusted at its new path, and so is another library put
    at a trusted path.
  - A debug build (`./run-app.sh`) keeps its own list,
    `~/.datalib/trusted-libraries-debug.json`, with or without a
    protected folder. macOS asks before it lets a build that Imbue did
    not sign into the container, and after a Don't Allow it could not
    save an answer there. A release build never reads this list.
  - A library made here is trusted as it is made: **New library**, and
    **Open…** on a folder that is not a library yet. The first launch of
    a build with the list trusts the libraries already on the recent
    list, which have run here already. With a protected folder, only
    the libraries in it are trusted that way.
  - Forget and Delete drop the record. Nothing notices a config that
    changes after it is trusted, and the command line, Docker and
    Studio ask nothing.
- A `datalib:` link clicked in any other app opens here: the bundle
  registers the scheme (`tauri-plugin-deep-link`, `plugins.deep-link` in
  `tauri.conf.json`), and `src/deep_link.rs` finds the library the link
  names and sends the main window to its `/name/…` address. A link for a
  library that is not open asks first, in a native dialog, since any
  page can hand macOS one; `datalib/backend/uri/README.md` § "Opening a
  link from another app" has the cases.
