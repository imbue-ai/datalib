# Running a library's programs only once the person trusts it

**Status: proposed 2026-12-19, nothing built.** It builds on two other
plans:

- [`read_only_library.md`](read_only_library.md), whose step 1 is built:
  `datalib-http --read-only` refuses every route but its reads.
- [`file_hold.md`](file_hold.md): a step may write only its own folder.

## 1. The problem

A library is a program as well as data. Its `config.toml` names the
programs that sync it, and opening it runs them:

1. **Every `[[applets]]` entry starts as the server boots**
   (`AppletRegistry::from_data_root`), before anyone clicks anything.
2. **The runner starts the steps of any request it finds open.** When it
   takes `runner-lock` it closes the invocations a dead loop left, but not
   the requests (`supervisor/host.rs`, `take_over`). So a library that
   comes with an open request in `system/supervisor.sqlite` syncs as it
   opens. Read from source; not tried.
3. **`GET /api/packages` fetches every package the config pins that is
   not installed here** (`packages.md`), and the UI calls it as it loads.
   The person who added the package saw a review; the person who opens a
   copy of the library sees none.
4. **The server writes as it boots**: the config upgrade rewrites
   `config.toml`, and `library_bin` copies programs from `~/.datalib/bin`
   into `system/bin/`.

What a command runs cannot be listed from the config alone. A step runs
with the data root as its working directory, a first word with a `/` in it
is a path inside the library, a bare name is looked up in `system/bin/`
second, and an argument can be a script an interpreter runs, which can
load other files. So **anything that can write to a library's folder can
run code as the person** the next time the library opens
([`security_posture.md`](../security_posture.md) §"A library is a
program, not a document"). Who can write there:

1. Whoever made a library the person downloaded or was sent.
2. Anyone else who can write to a folder it is synced or shared through.
3. An agent or a tool given the library's folder and nothing else.
4. One of the library's own steps or applets: a step held to
   `network = "none"` can add an `[[applets]]` entry, which the server
   starts with the network.
5. Anyone who can read the library: `system/api-token` is in it, and
   `PUT /api/config` takes any command.

Today the desktop app asks before it opens a library its libraries screen
does not list (`launcher::opens_unasked`). "Open…", the command line,
Docker and Studio do not ask, and nothing asks again when a listed
library's config changes.

## 2. The rule

1. **A library runs nothing of its own until the person trusts it.**
   Untrusted, it opens read-only and runs no step, no applet the config
   names, no package and no program from `system/bin/`. Search, documents
   and the Library tree work, since they only read.
2. **Trust is for a library at a path, recorded outside the library.**
   A flag inside the library would come with a downloaded one. The path is
   the key, not the library id: `datalib:` links carry the id, so anyone
   sent a link knows it.
3. **Trust names what the person agreed to run**, as a fingerprint (§4).
   When the fingerprint changes, the library is untrusted again until the
   person agrees again. A change the person made in the app (§5) updates
   the fingerprint as it is saved.
4. **The server and the runner enforce it**, not the desktop app, so the
   app, `datalib-http`, `datalib-pipeline`, Docker and Studio all hold to
   it.

A library the app or `datalib-http --init` creates is trusted as it is
created.

## 3. What "untrusted" does, and how it differs from `--read-only`

`--read-only` was built for a demo on the web: it guards a library from
its visitors. Untrusted guards the person from the library. Untrusted is
`--read-only` and more:

| | `--read-only` today | untrusted |
|---|---|---|
| The server's own routes | reads only | reads only |
| Applets | every `[[applets]]` entry starts, with `--read-only`; the gateway proxies only to one whose ready line says `read_only` | only the applets Datalib ships start (below); no other entry starts at all, since starting it is what runs it |
| The runner | runs; no one can ask it for a sync | does not start, so no request left in `supervisor.sqlite` runs |
| Packages | listing fetches | nothing is fetched |
| Boot | upgrades `config.toml`, copies into `system/bin/` | applies the config upgrade's rewrites in memory and writes neither file |

**An applet Datalib ships** is an entry whose command resolves to the
bundled `datalib-applet` and whose first argument is an id that binary
serves. Started with `--read-only`, these give search, contacts,
annotations, photos and time series. Before relying on that, each one's
params are read for anything that names a path or a program (§9).

A store in an older shape than this build reads is refused while the
library is untrusted, as one is while an upgrade runs
([`dag/README.md`](../../../datalib/backend/dag/README.md) §"Upgrading a
root"): rebuilding it is a sync, and syncing is for a trusted library.

## 4. The fingerprint

A BLAKE3 hash over the parts of the library that decide what runs:

1. `config.toml`, as bytes.
2. Every file under `system/bin/` and `system/packages/`, by relative path
   and content.
3. Every other file in the library that is **not** in a folder a step or
   an applet of this config writes: not `<step id>/`, `datalib_curated/`,
   the index folders, or `system/` beyond `bin/` and `packages/`. That
   takes in a script the person keeps in the library, wherever it is,
   without trying to work out which files a command reaches.

Item 3 needs the list of folders steps and applets write, which is what
`file_hold.md` stage 1 makes exact. Until then, item 3 is left out, and
the gap is said in `security_posture.md`: a script outside `system/bin/`
that the config runs by path can change unseen.

Hashing is at every server start and runner start, and whenever the
config watcher sees `config.toml` move. Item 2 is small; item 3 is the
person's own files and should be too. Measure both on the TNG library and
a real one before deciding the hash runs at every start rather than on a
change of the folders' modification times.

## 5. Changes the person makes in the app

Most config changes come from the app: Add source, Manage's editor, a
package added after its review. They must not leave the person to agree
twice. But the API token cannot tell the person from an agent that read
`system/api-token` (§1, item 5). So:

1. **A change that runs only what Datalib ships** (entries whose commands
   resolve to bundled programs, removals, params) updates the fingerprint
   as the server saves it. This is what Add source writes.
2. **A change that adds a program from elsewhere** (a path inside the
   library, a package, an absolute path, a name not bundled) is saved,
   and leaves the library untrusted until the person agrees in a dialog
   the server cannot answer for them: a native dialog in the desktop app,
   or `datalib-http trust` at a terminal. The package review already in
   the UI becomes the step before that dialog, not a replacement for it.

## 6. Where trust is recorded

| who starts the server | where | why |
|---|---|---|
| the desktop app, with no protected folder | `~/.datalib/trusted-libraries.json` | any program running as the person can write it, which is no worse than today: it can write the library itself |
| the desktop app, with a protected folder | a file inside the protected folder | everything the app starts can read that folder, so a program that could write a trust record outside it could start code inside it |
| `datalib-http`, `datalib-pipeline` | `~/.datalib/trusted-libraries.json` | whoever runs them already runs code as the person |
| Docker | the same file in the container's home, which the entrypoint fills for the library it creates | the image's own library is trusted as created; a mounted one needs `datalib-http trust` once (§9) |

A record holds the library's real path, its id (for display) and the
fingerprint. One file, one writer: the server and `datalib-http trust`,
holding a lock file beside it. The desktop app links nothing of the
backend's, so it records trust by running `datalib-http trust --yes`.

## 7. What a person sees

1. **The desktop app** opens an untrusted library read-only, with a line
   under the toolbar: "This library has not run on this computer. It runs
   the programs its settings name." and a button, Review. Review shows
   each program the config runs (bundled ones collapsed into one line),
   each package with its source, the files in `system/bin/`, and Trust and
   Cancel. Trust is a native dialog, not the page.
2. **A trusted library whose fingerprint changed** shows the same line,
   saying what changed: "`config.toml` now runs `scripts/sync.sh`".
3. **`datalib-http <root>`** serves an untrusted library read-only and
   prints how to trust it: `datalib-http trust <root>`, which lists what
   it would run and asks yes or no at a terminal, or takes `--yes`.
4. **`datalib-pipeline sync <root>`** refuses an untrusted library, naming
   the same command. A sync cannot do anything read-only.
5. `launcher::opens_unasked` and its dialog go: an untrusted library runs
   nothing, so opening one needs no question.

## 8. Stages

1. **Untrusted opens run nothing.** The trust file, the fingerprint's
   items 1 and 2, `datalib-http trust`, the server's untrusted boot (§3),
   and the runner's refusal. Tests:
   - a library with an `[[applets]]` entry that writes a file, a
     `system/bin/` program and an open request: opened untrusted, none of
     the three runs; trusted, all do;
   - a changed `config.toml` makes a trusted library untrusted;
   - each test seen failing with the check taken out.
2. **The desktop app's Review**, and the move of every library it lists
   into the trust file on its first launch of this build (§10).
3. **Changes made in the app** (§5): the server sorts a save into the two
   kinds, and the native dialog.
4. **The fingerprint's item 3**, once `file_hold.md` stage 1 names the
   folders steps write.
5. **`file_hold.md` stage 1 for every step and applet**, with `config.toml`,
   `system/bin/`, `system/packages/` and `system/supervisor.sqlite` outside
   every default. This closes §1 item 4: a step cannot add an applet.

Each stage changes `security_posture.md` (the rows for a `.datalib` folder
and for the network hold), `keeping_your_library_private.md`, and
`tauri/README.md` in the same change.

## 9. Open questions

1. **Do the shipped applets take a param that names a path or a
   program?** If one does, a config could steer it, and untrusted must
   start it with no params from the config.
2. **Docker and Studio.** Docker mounts a library from the host; Studio
   (Minds) starts `datalib-http` itself. Does each run `datalib-http
   trust` as it creates a library, and does a mounted library need the
   person to trust it at a terminal?
3. **A library moved or renamed.** Trust is keyed by path, so a moved
   library is untrusted until the person agrees again. Is that acceptable,
   or should the record also accept the same id at a new path when the
   fingerprint is unchanged? That would let anyone who knows an id and the
   fingerprint of a trusted library make a copy that is trusted, which
   needs both to be secret; the fingerprint is not.
4. **`trusted_schema`.** Neither the doltlite build nor any connection
   turns off SQLite's `trusted_schema`, and nothing sets
   `SQLITE_DBCONFIG_DEFENSIVE`. A store in a library from elsewhere could
   put a view where a table is expected, and a view may call any
   function, doltlite's own among them, one of which writes a file
   (`dolt_dump('--file-name', …)`, `security_posture.md`). Read from
   source; not tried. Turning `trusted_schema` off for every connection is
   small and is worth doing on its own, before this plan.

## 10. Upgrading

A library that syncs today must sync after the upgrade.

1. **The desktop app** writes a trust record, with the current
   fingerprint, for every library its libraries screen lists, on the
   first launch of this build. With a protected folder, only the libraries
   inside it: any program could have added one to the recent list.
2. **`datalib-pipeline sync` from cron or a script** stops, with a message
   naming `datalib-http trust <root>`, until the person runs it once. That
   is a visible break, and the release notes must say so. The alternative,
   trusting any library with a run history, would trust every downloaded
   sample library, since those are made by syncing.
3. **Nothing in a library changes shape.**
