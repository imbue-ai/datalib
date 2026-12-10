# Windows

Datalib builds for 64-bit Windows on x86 (`x86_64-pc-windows-gnullvm`),
and the desktop app builds as an NSIS installer. Neither is part of a
release yet: `release.yml` makes no Windows asset, and the installer is
not signed. This page says how the Windows build is made, what each
part of the program does differently there, and what does not work yet.

## How it is built

The binaries are cross-built on Linux, by the same Bazel build as every
other target:

```sh
bazelisk build -c opt --config=windows-x86_64 //datalib/backend:bin
```

1. `--config=windows-x86_64` (`.bazelrc`) selects
   `//platforms:windows_x86_64`: Windows, x86_64, and the `gnullvm` ABI
   of the hermetic LLVM toolchain (`@llvm`), whose MinGW runtime the C
   and C++ code (doltlite, llama.cpp) links against.
2. Rust's `x86_64-pc-windows-gnullvm` standard library comes from the
   `rust_linux_x86_64` repository set in `MODULE.bazel`.
3. Third-party crates resolve their `cfg(windows)` dependencies through
   crate_universe's `x86_64-pc-windows-msvc` triple, which matches the
   platform by OS and CPU.

Its outputs go under `bazel-out/k8-*-windows/`, apart from the host
build's (`--platform_suffix=windows`).

`//datalib/backend:bin` then holds `datalib-*.exe` and `git-hash`. The
curl shims (`curl-impersonate`, the router) are not built for Windows,
and the `select`s in `datalib/backend/BUILD.bazel` and
`third-party/latchkey-curl-shims/BUILD.bazel` leave them out.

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
2. **`smoke`**, on a Windows runner, runs
   `scripts/release/smoke_windows.sh` on those binaries: each starts; a
   `datalib-pipeline sync` of the contacts source over the two-vCard
   TNG fixture writes doltlite stores and grid rows; `datalib-http`
   serves the library and answers `/api/health`; and the unpacked
   runtime passes `scripts/check_runtime.sh`, `datalib-step
   pull-runtime` finds it and runs its Node, and latchkey prints its
   version.
3. **`app`**, on a Windows runner, builds the installer and uploads it
   as the run's `windows-installer` artifact.

The Linux test suite does not build for Windows; no test in it runs
the Windows code paths below. The smoke job is what runs them.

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
5. **Applets.** tokio has no Unix sockets on Windows. An applet given
   `--socket <path>` listens on `127.0.0.1` at a port the system picks
   and writes `127.0.0.1:<port>` into the file at `<path>`; the
   gateway reads that file and refuses any address that is not
   loopback (`http/src/applets.rs`). The applet secret is checked on
   every request as on Unix, and it is what keeps another local
   program out, since a TCP port has no file permissions.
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

## What does not work yet

1. **No network sandbox.** `datalib_step_sandbox` has no Windows
   implementation: every step and applet may reach the network,
   whatever its `network` says, and `DATALIB_STEP_SANDBOX=on` is an
   error. `datalib-pipeline` says so where it says the sandbox is off
   (`Holds::OFF_NOTE`). See
   [`security_posture.md`](security_posture.md).
2. **Web sign-in is untested.** latchkey starts from the Windows
   runtime, but no sign-in has been run on Windows: not a browser
   login, not a request through a stored credential. Three things
   differ from a mac:
   1. No curl shims are pinned for Windows, so latchkey runs the
      system's `curl.exe`, and Cloudflare-fronted services (Claude,
      ChatGPT, Slack, GitHub, GitLab) will likely refuse it.
   2. latchkey hides a credential from other processes by handing it
      to curl through `/dev/fd`; Windows has none, so latchkey passes
      it on curl's command line, which any process of the same user
      can read ([`latchkey.md`](latchkey.md) §"Credentials stay off
      command lines").
   3. latchkey's own CI does not run on Windows.
3. **Stopping an `embed` on Modal** ends the local `modal` process; the
   Sandboxes it started stop at their own `timeoutMs` rather than at
   once.
4. **Deleting a store another process has open.** A reset, or a
   rebuild of the grid index in a new shape, removes the old file and
   makes a new one under its name, which a reader notices by its
   `FileId`. Windows refuses to delete a file that another process has
   open without `FILE_SHARE_DELETE`, and SQLite opens it without. The
   smoke test runs no reset while the app is reading, so what happens
   then on Windows is untested.
5. **Not released.** No Windows tarball, published runtime asset,
   `libdoltlite` for the Python reader, or signed installer; the
   installer carries no runtime either. The installer's
   `licenses/` is assembled on Linux, so it lists curl-impersonate and
   Node, which the Windows build does not ship.
