# Windows

Datalib builds for 64-bit Windows on x86 (`x86_64-pc-windows-gnullvm`),
and the desktop app builds as an NSIS installer. Neither is part of a
release yet: `release.yml` makes no Windows asset, and the installer is
not signed. This page says how the Windows build is made, what each
part of the program does differently there, and what does not work yet.

## How it is built

The binaries are cross-built on Linux, or on an Apple Silicon Mac, by the
same Bazel build as every other target:

```sh
bazelisk build -c opt --config=windows-x86_64 //datalib/backend:bin
```

1. `--config=windows-x86_64` (`.bazelrc`) selects
   `//platforms:windows_x86_64`: Windows, x86_64, and the `gnullvm` ABI
   of the hermetic LLVM toolchain (`@llvm`), whose MinGW runtime the C
   and C++ code (doltlite, llama.cpp) links against.
2. Rust's `x86_64-pc-windows-gnullvm` standard library comes from the
   `rust_linux_x86_64` repository set in `MODULE.bazel`, or the
   `rust_macos_aarch64` one on a Mac.
3. Third-party crates resolve their `cfg(windows)` dependencies through
   crate_universe's `x86_64-pc-windows-msvc` triple, which matches the
   platform by OS and CPU.

Its outputs go under a folder ending in `-windows`, apart from the host
build's (`--platform_suffix=windows`).

`//datalib/backend:bin` then holds `datalib-*.exe` and `git-hash`, and
one program no other platform has, `datalib-sandbox-exec.exe`
(§"The sandbox"). The curl
shims (`curl-impersonate.exe`, `latchkey-curl-router.exe`) are the ones
their own release builds for Windows
([`curl_impersonate.md`](curl_impersonate.md)).

The desktop app is built on Windows itself, by `cargo` through
`pnpm exec tauri build`, as on a mac: `datalib/tauri/stage-windows.sh
<bin dir> <licenses dir>` copies the cross-built binaries into
`datalib/tauri/binaries/`, and `tauri.windows.conf.json` names them as
the bundle's resources and asks for an NSIS installer.

## The Node runtime

latchkey is a Node program, run from a runtime of Node and its package
tree ([`runtime_fetch.md`](runtime_fetch.md)). The Windows runtime is
staged on Linux:

```sh
scripts/stage_runtime.sh <dest> --windows
```

1. The Node is `node/bin/node.exe`, the Windows build of the one pinned
   version, which rules_nodejs fetches as `@nodejs_windows_amd64`;
   `//datalib/tauri:bundled_node` picks it when the target is Windows.
2. latchkey's and Modal's package trees are built with
   `--config=windows-x86_64`, so a package with a native module per
   platform (latchkey's keyring, `@napi-rs/keyring`) comes as its
   `win32-x64-msvc` build.
3. The trees are rewritten without symlinks, as `--no-symlinks` does
   for the .app.

The build host cannot run `node.exe`, so the checks that run the
runtime's Node (`scripts/check_runtime.sh`) run on Windows, in the CI
below. The resolver looks for `node/bin/node.exe` there (`NODE_REL` in
`runtime/src/node_runtime.rs`). Nothing ships the Windows runtime yet:
a person running the Windows build sets `DATALIB_RUNTIME_DIR` to an
unpacked one.

## CI

`.github/workflows/windows.yml` runs on every pull request and on
`main`:

1. **`cross-build`**, on Linux, runs the build above, stages the Node
   runtime as the release asset `runtime-x86_64-pc-windows-gnullvm.tar.gz`
   would be (`scripts/release/stage_runtime_asset.sh`), and assembles
   the third-party notices.
2. **`smoke`**, on a Windows runner, runs the cross-built tests of the
   sandbox and of the applets' pipes (`step_sandbox_unittests`,
   `sandbox_exec_unittests`, `applet_socket_unittests`), then
   `scripts/release/smoke_windows.sh` on those binaries, with `HOME`
   unset as on a person's machine: each starts; a
   `datalib-pipeline sync` of the contacts source over the two-vCard
   TNG fixture writes doltlite stores and grid rows, its render and
   index held with no network; `datalib-http` serves the library and
   answers `/api/health`; the search applet finds a contact and the
   Annotations app keeps a label, both held; and the unpacked
   runtime passes `scripts/check_runtime.sh`, `datalib-step
   pull-runtime` finds it and runs its Node, and latchkey prints its
   version.
3. **`app`**, on a Windows runner, builds the installer and uploads it
   as the run's `windows-installer` artifact.

The rest of the Linux test suite does not build for Windows; the smoke
job is what runs the Windows code paths below.

## What is different on Windows

Each item names what Unix does, what Windows does instead, and where.

1. **A step's process tree.** On Unix a step leads its own process
   group, and its children notice the runner is gone because the pipe
   on fd 3 closes (`parent_watch`). On Windows the runner starts a step
   suspended, assigns it to a Job Object made with
   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, and then resumes it
   (`dag/src/job.rs`). Everything the step starts is in the job, and
   the job, so every process in it, ends when the runner closes the
   job's last handle, including when the runner itself dies.
2. **Stopping a step.** On Unix the runner sends SIGINT to the step's
   process group, waits, then sends SIGKILL. On Windows both rungs
   call `TerminateJobObject`: a step is ended at once, with no chance
   to seal what it had written. A store's last commit is still whole;
   the step's next run redoes what was not committed.
3. **Stopping the runner.** On Unix `datalib-http` sends SIGTERM to
   `datalib-pipeline serve`. On Windows it closes the runner's stdin,
   which the runner watches through `parent_watch` (only fd 0 is
   accepted there), and the runner also stops on Ctrl-Break and on its
   console closing (`stop_signals` in `dag/src/bin/datalib_pipeline.rs`).
4. **The supervisor's announcements.** On Unix a listener is a FIFO
   under `system/`. On Windows it is a named pipe,
   `\\.\pipe\datalib-listener-<pid>-<n>-<nanos>`, and the file under
   `system/` (ending in `.pipe`) holds that name
   (`supervisor_store/src/announce.rs`).
5. **Applets.** tokio has no Unix sockets on Windows, so an applet
   listens on a named pipe, whose name the gateway gives it in `--socket`
   (`datalib_applet_socket`). Unlike a port on 127.0.0.1, a program with
   no network may serve one.
6. **File locks.** `datalib_flock` takes std's `File::try_lock`, which
   is `LockFileEx` on Windows. That lock is mandatory: while it is
   held, no other process can read the lock file, so a refusal there
   does not name the holder.
7. **File identity.** Where the grid index compares two opens of one
   file, `datalib_runtime::file_id::FileId` is the volume serial number
   and file index on Windows, (device, inode) on Unix.
8. **The embedder's CUDA module** is loaded with `LoadLibraryA` rather
   than `dlopen` (`embedder/csrc/embedder.cpp`), but no CUDA module is
   built for Windows, so embedding runs on the CPU.

9. **The home folder** is `USERPROFILE` (`datalib_env::HOME`). Windows
   sets no `HOME`; Git Bash does, so a program that asks for `HOME` works
   there and nowhere else.

## The sandbox

On a mac each step and applet runs under a `sandbox-exec` profile
([`config_model.md`](config_model.md) §"What a step may reach:
`network`"). Windows has no profiles, but two of its own mechanisms do
most of the same, and neither needs an administrator. Both are on by
default, as on a mac:

| `network` | what holds it | reaches the network | writes | reads |
|---|---|---|---|---|
| `"none"` | an AppContainer allowed nothing but the library's own files | nothing, not even 127.0.0.1 or a name lookup | its library, Datalib's cache folders, its own temp folder | those, Datalib's programs and models, Windows, Program Files |
| `"any"` | an integrity level just under the one a person's programs run at | anything | the same | what the person can |

As on a mac, neither writes `config.toml`, `system/bin`,
`system/packages`, the supervisor's store, or the server's token and
secret; no step or applet reads the token; and a step does not read the
gateway's secret.

How it is done (`datalib/backend/step_sandbox/`):

1. Windows puts a hold on a process only as it creates it, which Rust's
   standard library cannot ask for. So the runner starts
   `datalib-sandbox-exec.exe`, shipped beside it, which starts the program
   held, in a Job Object of its own, and ends as it ends. Killing it kills
   the program.
2. Windows keeps permissions on the files, not in a profile. Before each
   start the runner puts them there where they are missing (`plan.rs` says
   what gets which, `windows.rs` writes them): a folder a held process
   writes gets the "low" integrity label and, for a container, an entry for
   a capability SID only that container is started with. There is one per
   library and per kind of process, so one library's offline steps read
   nothing of another's.
   The server and the runner take turns at this, by a lock file in the
   person's temp folder: each adds its entries to those already there.
3. A permission given to a folder reaches what is put in it later, a new
   `config.toml` included. So the library's own folder and `system/` are
   never given whole, and **a held process can make no new file or folder
   directly in either**. The runner makes a step's own folder before it
   starts, and the folder of the search index; the gateway makes
   `datalib_curated/`.

Measured on GitHub's `windows-2025` runner:

- An AppContainer can create no file in a folder labelled above "low"
  (error 1314), which is why both kinds use that label.
- It ignores a label that refuses reading, and an entry that denies its
  own container, so a secret is kept from it only by never being given.
- A process below medium integrity is refused every file that has an entry
  for a container's own SID, whatever its other entries say. An online
  step is such a process, and works in the folders an offline one does, so
  the entry names a capability, to which this does not apply.
- Windows starts nothing in a container without `LOCALAPPDATA` in the
  environment (error 203).
- A token with restricted SIDs (`WRITE_RESTRICTED`), the other candidate,
  does not stop a socket and breaks Windows' own TLS, so it is not used.

What a mac has and Windows does not:

1. **No report of what was refused.** Windows tells no unprivileged
   program. The refused call fails with "Access is denied. (os error 5)",
   or a connection with error 10013, and there is no `network_refused` or
   `write_refused` problem.
2. **Other low-integrity programs of the same person may write the
   library.** Few run at that level: a browser's own sandboxed processes,
   mostly, which have holds of their own.
3. **No Lockdown, no protected folder, no encrypted library** in the
   desktop app. Lockdown would hold the server itself, which has to listen
   on 127.0.0.1, and a container can do that only with an exemption an
   administrator makes. The other two are macOS's own features.
4. **A drive that keeps no permissions** (exFAT, FAT32) can hold nothing,
   so a step on one does not start. `DATALIB_STEP_SANDBOX=off` starts
   every step as it is.
5. Uninstalling leaves each library's container on the account. An empty
   one gives nothing any access.

## What does not work yet

1. **Web sign-in is untested.** latchkey starts from the Windows
   runtime, and an impersonated request through the router reaches a
   Cloudflare-fronted host in the smoke test, but no sign-in has been run
   on Windows: not a browser login, not a request through a stored
   credential. Two things differ from a mac:
   1. latchkey hides a credential from other processes by handing it
      to curl through `/dev/fd`; Windows has none, so latchkey passes
      it on curl's command line, which any process of the same user
      can read ([`latchkey.md`](latchkey.md) §"Credentials stay off
      command lines").
   2. latchkey's own CI does not run on Windows.
2. **Stopping an `embed` on Modal** ends the local `modal` process; the
   Sandboxes it started stop at their own `timeoutMs` rather than at
   once.
3. **Deleting a store another process has open.** A reset, or a
   rebuild of the grid index in a new shape, removes the old file and
   makes a new one under its name, which a reader notices by its
   `FileId`. Windows refuses to delete a file that another process has
   open without `FILE_SHARE_DELETE`, and SQLite opens it without. The
   smoke test runs no reset while the app is reading, so what happens
   then on Windows is untested.
4. **Not released.** No Windows tarball, published runtime asset,
   `libdoltlite` for the Python reader, or signed installer; the
   installer carries no runtime either. The installer's
   `licenses/` is assembled on Linux, so it lists Node, which the installer
   does not carry.
