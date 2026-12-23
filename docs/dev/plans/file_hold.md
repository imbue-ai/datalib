# Holding a step's files to what it is declared to touch

**Status: proposed 2026-12-04; stage 0 and a coarser stage 1, mac only,
built 2026-12-23** ([`config_model.md`](../config_model.md) §"What a step
may write, on a mac"). What the measurement changed:

- A step cannot be held to its own folder: reading a store writes beside
  it (doltlite's lock file, SQLite's `-shm` and `-wal`), so a render
  writes in its ingest's folder and the index step in every render's.
  A mac holds every step and applet to its whole library instead, less
  `config.toml`, `system/bin`, `system/packages` and the server's own
  files, so no `files.write` key was needed.
- §6 was half right about macOS: after a few idle minutes it drops the
  reports of the next 8 refusals by programs that are not Apple's, then
  reports every one (`config_model.md` §"A refused attempt is
  reported"). A reported refusal is a `write_refused` or `read_refused`
  problem.

Not built: Linux (Landlock), and reads (stages 2 to 4).

This follows the network hold:

- #2277 holds a step whose `network` is `"none"` to no internet socket.
- #2289 does the same for applets, and reports each refused attempt.

This plan does the same for the file system. A step may write only its
own folder, and read only what it is declared to read. Its config entry
may list more.

## 1. The problem

Today a step's process can read and write every file its user can:
`~/.ssh`, another source's store, the binaries, the config. Nothing but
our own code keeps a step to `<data_root>/<step id>/`.

The cases this guards against are the same as the network hold's: our
own code by a bug, a dependency's author, a package's author. Holding
writes stops one step from corrupting another's store or the person's
files. Holding reads matters most for a step that also has the
network, which could send what it read.

## 2. The rule

For a step:

1. **It writes** its own folder `<data_root>/<step id>/`, a temp folder
   of its own inside it (`TMPDIR` points there), and what its entry's
   `files.write` lists. Nothing else.
2. **It reads** what it writes, the folders of the steps in its
   `inputs`, the program and what the program runs on (§4), and what its
   entry's `files.read` lists. Nothing else.

For an applet:

1. **It writes** its store under `datalib_curated/` and what
   `files.write` lists.
2. **It reads** the whole data root, the program and what it runs on,
   and what `files.read` lists. The search applet reads every step's
   problems and the whole index, so a narrower default would only move
   that list into every config.

How it looks in a config:

```toml
[[steps]]
id = "texts/ingest"
command = "datalib-step run ingest apple_messages"
network = "any"
files = { read = ["~/Library/Messages"] }
```

The key is `files`, not `reads`: `reads = "files" | "pinned"` already
names how a step reads its inputs (`config_model.md`). A relative path
is relative to the data root, as a package's program is; `~` is the
person's home. `files` is not in the fingerprint, like `network`.

A refused write or read fails with "Operation not permitted" (`EPERM`)
on a mac and "Permission denied" (`EACCES`) under Landlock. The program
carries on however it handles that, as with the network.

## 3. How each platform holds it

| | macOS | Linux |
|---|---|---|
| Mechanism | the same `sandbox-exec` profile, with `(deny file-write*)` and `(deny file-read*)` and an `(allow … (subpath …))` per folder | Landlock: a ruleset made in the child between fork and exec, one rule per folder, then `landlock_restrict_self` |
| Privilege | none | none; needs `PR_SET_NO_NEW_PRIVS`, which the seccomp hold already sets |
| Inherited, cannot be undone | yes | yes |
| Kernel | any macOS we support | 5.13 for reads and writes; 5.19 for moving a file between folders (`refer`); 6.2 for `truncate` |
| Inside Bazel's test sandbox | nothing held, as now (`DATALIB_OUTER_SANDBOX`) | held |

Seccomp cannot do this: a path is a pointer, and a seccomp filter sees
only the pointer, not the string it points at.

**Where Landlock is missing**, a held step is refused, with a message
naming the kernel it needs. This is the same as a missing seccomp
listener today. There is no silent fallback to running unheld.
Landlock is on in Ubuntu's and Fedora's kernels; Docker Desktop's
kernel must be checked before stage 1 lands.

## 4. What a step touches beyond its folder and its inputs

Known so far, each to be confirmed by the measurement in stage 0:

1. **The program and what it runs on** (read only):
   - the system's libraries and data: on a mac `/System`, `/usr/lib`,
     `/usr/share`, the dyld cache, `/private/etc`, `/dev`; on Linux
     `/usr`, `/lib*`, `/etc`, `/dev`, `/proc/self`;
   - the folder of `datalib-step` and the other binaries
     (`binary_dir`), and the bundled runtime (`DATALIB_RUNTIME_DIR`:
     node, curl-impersonate);
   - a package's program, under `system/packages/`.
2. **The embedding model**, read by `embed`, by perseus's
   `render_markdown`, and by the search applet. It lives in
   `<root>/unified_grid_and_search_index/models` when that folder exists,
   else in the cache every root shares, `~/.cache/qmd/models`
   (`embedding_models::models_dir_for`). The first use also writes it
   there.
3. **`embed` writes into the index's folder**: the vectors go to
   `unified_grid_and_search_index/search_index/inference_cache.sqlite`.
   That is the one known write by one step into another step's folder.
   `embed` and the index step's `--prepare` both touch it.
4. **An ingest that signs in** runs `latchkey curl`, which reads and
   refreshes latchkey's own store and the keychain
   ([`latchkey.md`](../latchkey.md)).
5. **A source that reads local files** reads what its params name.
   Several name it under a key of their own (`path` for email, signal,
   whatsapp, linkedin, google_takeout, airvisual; `files` for perseus).
   Others read a default the code chooses when the params name none:
   Messages' `chat.db`, Claude Code's `~/.claude`, a Lightroom catalog.
6. **The temp folder.** Today a step uses the `TMPDIR` it inherits. It
   would get its own, emptied before each run.

## 5. Where a source's paths come from

Item 5 above is the hard one. The config cannot hold a default path it
never wrote down, and each source names its paths differently. There
are two ways to handle it:

- **A. The config is the only authority.** The wizard writes
  `files.read` when it writes the source, using a function in
  `datalib-step` for each source type that turns the params into the
  paths they read, defaults included. An existing config gets the same
  list from an upgrade rewrite. A person sees every path a step may read
  in their config, and edits it there.
- **B. The program declares what it reads.** The runner asks with a new
  verb, `--paths`, before the run, and adds the answer to `files.read`.

**Recommended: A.** B lets a package's program declare `/` and be
believed. With A, what a step may read is what the person's config
says, as with `network`. A has one cost: the upgrade rewrite needs
`datalib-step`'s knowledge of each source type. So it runs in
`datalib-http`'s config upgrade, which can call `datalib-step`, rather
than in `datalib-migrate-config`, which edits text alone.

## 6. Reporting a refusal

The step's log and `sandbox.sqlite` take a refused read or write as
they take a refused network attempt (#2289): reason `file_refused`,
with the path as the `field` where the platform gives it. How much each
platform can report:

- **macOS** logs a refused file call as it logs a refused network call.
  Every refusal by an Apple program is logged; for our own programs,
  only some repeats are, so a single refused read is often never
  logged.
- **Linux**: Landlock writes its refusals only to the kernel's audit
  log, from Linux 6.15, and only root can read that. The other way is to
  hand every `open` to the parent, as #2289 does for `socket`. That
  would report everything, but every file a step opens would wait on
  the parent, and it can report but not enforce. So on Linux a refusal
  is enforced and, as a rule, not reported. The step's own error ("could
  not open …: Permission denied") is what a person sees.

This is weaker than the network's reporting, and the plan accepts it:
the hold is the protection, and the report is a help.

## 7. Stages

0. **Measure.** Sync the TNG library (`//datalib:dev_tng`) with every
   step under a profile that allows every file call and reports it
   (`(allow file-write* (with report))` on a mac, if the log keeps
   those; `strace -f -e trace=%file` on Linux otherwise). Write down
   every path outside the step's folder and inputs, per step function
   and source type. This replaces §4's list with a measured one. It also
   says whether `(with report)` on an allow rule escapes the gap in what
   a mac logs for our own programs.
1. **Writes only.** Every held step writes only its folder, its temp
   folder and `files.write`, on both platforms. `embed` and the index's
   models get `files.write` lines from the starter config, the wizard
   and an upgrade rewrite. Writes are the part that is easy to get
   right: few steps write outside their folder, and stage 0 lists them.
   Tests:
   - `step_sandbox_unittests` writes inside and outside the allowed
     folders under each platform;
   - the TNG e2e runs with the hold on, on a mac and on Linux.
2. **Reads for steps whose `network` is `"any"`.** These are the steps
   that could send what they read: ingest, embed, packages' steps. This
   stage brings §5's per-source-type paths function, the wizard writing
   `files.read`, and the upgrade rewrite.
3. **Reads for applets**: the data root read-only by default.
4. **Reads for steps whose `network` is `"none"`.** They cannot send
   what they read anywhere but their own folder, so this protects least
   for the most path-finding. It may not be worth doing.

Each stage changes `config_model.md` §"What a step may reach",
`security_posture.md`'s row, and `step_protocol.md`'s table of keys in
the same change.

## 8. Upgrading an existing library

- **A config written before `files` existed** loads as today. Each held
  step gets the `files` lines it needs to keep working, by the upgrade
  rewrite of stages 1 and 2. A source the rewrite cannot work out is
  refused by name rather than run without a hold.
- **A step that writes into another step's folder and is not listed**
  fails its next run with "Operation not permitted", naming the path.
  Stage 0 is there so that list is empty when stage 1 lands.
- **Nothing on disk changes shape.** A reset is never needed.

## 9. Open questions

1. Should an applet's default read be the whole data root, or its
   declared stores alone? (§2 recommends the data root.)
2. Should the temp folder be emptied before each run, or kept for a
   step that resumes work in it? None is known to do that.
3. Is Landlock on in Docker Desktop's kernel, and in the kernels of the
   hosts people run the image on? If not, does the image refuse to run
   held steps, or run them under the network hold alone?
4. Should a package's manifest declare its `files`, to be shown to the
   person when they add it, as with `network`?
