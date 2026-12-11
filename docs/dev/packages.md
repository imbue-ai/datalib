# Packages

A **package** is a set of programs from outside Datalib that a library
runs as steps and applets: a source type Datalib doesn't ship, with the
cards that show it. A package is published as one manifest file at a URL, usually an
asset of a GitHub release. There is no server of ours in between: anyone
who knows the link can add the package, and the gallery of packages Datalib
suggests is one more file listing links (§"The gallery").

Which packages a library uses is part of the library, not of the app. The
library's `config.toml` lists them, pinned by hash, and their programs are
unpacked under the library's own `system/packages/`. A copied library
brings its packages along, and a library opened on another machine
fetches the build for that machine.

The code: `datalib/backend/packages/` (the manifest, the lookup, the
fetch), `http/src/packages.rs` (the routes), `[[packages]]` in
`datalib/backend/config/src/lib.rs`, and in the UI
`config/packages.ts`, `components/PackageReview.vue` and
`components/PackagesDialog.vue`. The example package is
`datalib/backend/packages/example/hello/`.

## The manifest: `datalib-package.toml`

```toml
schema = 1
name = "Weather"
version = "1.2.0"
description = "Hourly observations from a NOAA station."
homepage = "https://github.com/alice/datalib-weather"
step_protocol = 1                 # the step protocol it was written against

[artifacts]                       # one .tar.gz per platform, or `any`
aarch64-apple-darwin     = { url = "weather-1.2.0-aarch64-apple-darwin.tar.gz", sha256 = "…", size = 3141592 }
x86_64-unknown-linux-gnu = { url = "weather-1.2.0-x86_64-unknown-linux-gnu.tar.gz", sha256 = "…" }

[locks]                           # locks its steps hold, and their slots
noaa = 1

[[sources]]                       # a source type it adds to "Add source"
type = "weather"                  # the group `type` such a source gets
probe = "bin/probe-weather"       # answers "Check connection"; optional
[sources.commands]                # the command each function's step runs
ingest = { command = "bin/fetch-weather", locks = ["noaa"], network = "any" }
render_markdown = "bin/render-weather"
[sources.wizard]                  # its add-source form
label = "Weather station"
blurb = "Hourly observations from a NOAA station."
sections = [{ heading = "Which station?", fields = ["station"] }]
fields = [{ kind = "text", target = "station", label = "Station", required = true }]

[[sources.applets]]               # an applet each source of this type gets
id = "chart"
command = "bin/weather-chart"
```

- **`artifacts`**: a key is a target triple Datalib is released for, or
  `any` for a build that runs everywhere (a script). A URL is relative to
  the manifest's own and stays in its directory once parsed (no `..`,
  spelled or percent-encoded), or is an absolute `https` link. A
  `file://` build is taken only from a `file://` manifest, so a
  published manifest cannot name a file on the machine that fetches it.
  The platform Datalib runs on takes its own build first, then `any`.
- **`sources`**: `commands` maps a function to the command its step
  runs. `ingest` is required. `render_markdown` and `render_time_series`
  are optional; each is a step that reads the ingest's tree and writes
  the store the indexes read, exactly as a built-in source's does
  (§"Rendering"). The first word of a command is a path inside the
  unpacked archive. What each program must do is the step protocol
  (`step_protocol.md`). A command is either the command alone or a
  table: `command`, `reads` (`"pinned"` or `"files"`, as in a
  `[[steps]]` entry, `config_model.md`), `locks`, the names of the
  locks the step holds, and `network`, `"any"` for a step that reaches
  the network. The wizard writes `reads`, `locks` and `network` on the
  step as the table gives them; with no `reads`, a step that has inputs
  gets `reads = "pinned"`, and with no `network` it gets `"any"`; a
  table that says `network = "none"` has its program held to no
  internet socket (`config_model.md` §"What a step may reach").
- **`locks`**: each lock a command names, with its slots. A lock a
  command names and `locks` does not is refused. Adding a source writes
  a `[[locks]]` entry with these slots for each lock its steps hold that
  the config does not declare yet; a config that already declares one
  keeps its own slots.
- **`sources.probe`**: the command that answers "Check connection" and a
  picker's "Load" for a source of this type (`step_protocol.md`
  §"Probe"), its first word a path inside the package. Without one the
  form has no "Check connection".
- **`sources.wizard`**: the add-source form, written as a `CatalogEntry`
  (`datalib/ui/src/config/catalog.ts`) without `type`: the same
  `label`, `blurb`, `sections`, `fields`, `before` and the rest that a
  built-in source declares. The "Add source" dialog draws it with the
  same code, so `wizard_design.md` applies to it unchanged. A form can
  only ask for what a field kind can ask for; a package cannot bring its
  own form code. A token its program needs is a field of kind `secret`
  (`step_protocol.md` § "A secret your step needs").
- **`sources.applets`**: the applets a source of this type brings. An
  applet belongs to a source: it is written into the config when a
  source of the type is added, filed under the source's group, and
  removed with it. A package has no applets of its own. `id` is the
  applet's name within the source (letters, digits, `_`); the config's
  id is `<group>_<id>` in lower case. The applet gets `source = "<group>"` in its
  params, so it knows which source's trees to read. `network` is
  written on its entry as on a step's, `"any"` when left out, so an
  applet that fetches nothing may say `network = "none"`. `applets.md` is
  the contract, which an applet now answers on a unix socket rather
  than a port; the command's first word is a path inside the package,
  as for a step.

The platforms Datalib is released for (`.github/workflows/release.yml`),
and so the keys `artifacts` may use:

| key | platform |
|---|---|
| `aarch64-apple-darwin` | macOS on Apple silicon |
| `x86_64-unknown-linux-gnu` | Linux, x86-64, glibc |
| `aarch64-unknown-linux-gnu` | Linux, ARM64, glibc |
| `x86_64-unknown-linux-musl` | Linux, x86-64, musl (what Minds installs) |
| `aarch64-unknown-linux-musl` | Linux, ARM64, musl |
| `any` | every platform |

`datalib_packages::platform::TARGETS` is the same list; a manifest naming
anything else is refused.

## Publishing one

```sh
scripts/pack_datalib_package.py <package dir> <out dir>
```

The script needs Python 3.11 or newer. The package dir holds
`datalib-package.toml` without `[artifacts]`, and
`build/<key>/` for each build. The script packs each build, then writes
the manifest with `[artifacts]` naming each archive by its sha256. Upload
everything in the out dir as the assets of one GitHub release. People add
the package with:

| they type | the manifest fetched |
|---|---|
| `github:alice/datalib-weather` | the latest release's `datalib-package.toml` |
| `github:alice/datalib-weather@v1.2.0` | that release's |
| `https://…/datalib-package.toml` | that file, from any host |
| `file:///…/datalib-package.toml` | a package being developed, on this machine |

Nothing else is fetched: a pin whose `url` is `http://` or any other
scheme is refused, whether it came from the config or from
`POST /api/packages/fetch`.

## What a library records

```toml
[[packages]]
id = "weather"
source = "github:alice/datalib-weather"
url = "https://github.com/alice/datalib-weather/releases/download/v1.2.0/datalib-package.toml"
sha256 = "…"   # the manifest's

[[steps]]
id = "sfo/ingest"
command = "system/packages/3f9a1c2e3f9a1c2e/bin/fetch-weather"
network = "any"
```

- `source` is what the person typed, and what "Check for update" looks
  up again. `url` is where the manifest was found after the redirects
  that stay on the host asked, so it names a release, not `latest`, and
  not the expiring download link GitHub then redirects to. `sha256` is the manifest's hash. The
  manifest names each archive's hash, so the manifest's hash pins every
  byte the package unpacks.
- A package is unpacked in `system/packages/<the first 16 hex digits of
  sha256>/`. A step or applet runs one of its programs by that path in
  its `command`, followed by the manifest's command for it. A relative
  path with a `/` is relative to the data root, as for any step
  (`step_protocol.md` §"The config entry"), so this is not a
  rule of its own. The loader refuses a command whose program is in a
  directory under `system/packages/` that no `[[packages]]` entry pins
  (`datalib/backend/config/src/lib.rs`, `unlisted_package`).
- The pin is part of the step's argv, so it is part of the step's
  fingerprint: updating a package makes its steps run again on the next
  sync.

## Rendering

A package source's `render_markdown` and `render_time_series` programs
write what Datalib's own render steps write, in the same place:

- **`<group>/render_markdown/indexed_markdown.doltlite_db`**, which
  keeps every document. `unified_grid_and_search_index` reads the store into the grid,
  and its keyword pass and the source's `embed` draw what search sees
  from its `sections` table alone: a document whose pieces it does not
  keep there is found by its title and nothing else. The viewer reads
  each document from what the store keeps (`sections`, `folds` and,
  for a chat, its heading in `node_renders`), laying a chat out as it
  reads; a
  search's quote reads the one item a hit landed on. The step reports the
  store's tree hash as its version.
- **`<group>/render_time_series/time_series.doltlite_db`**, which
  `time_series_index` lists and the Time series card charts. The step
  reports the store's commit hash as its version.

`unified_grid_and_search_index`, `embedding_map` and `time_series_index` read these
steps by pattern (`*/render_markdown` and the like), as they read a
built-in source's; where a config names its inputs one by one, the
wizard adds them (`setTimeSeriesStep` in `config/sourceSteps.ts`). Nothing in
the indexes asks a store which type or provider wrote it.

These stores are Datalib's own formats, not a published interface. A
writer has to match them exactly:

1. **The tables and indexes, byte for byte.** `unified_grid_and_search_index` reads a
   render store only when the shape its `_datalib_meta` records
   (`schema_hash`, blake3 over the `CREATE TABLE` statements;
   `index_hash`, over its lookup indexes; and its ladder positions)
   equals the one this build computes
   (`datalib/backend/etl/render/src/indexed_markdown.rs`, `shape`). A release
   that changes a render table or index therefore hides every package's
   documents until the package ships a build with the new shape.
2. **The doltlite writer rules.** Write on the `datalib_writer` branch
   and move `main` to it when a run ends; readers only look at `main`
   (`datalib/backend/etl/src/doltlite_raw.rs`, `commit_run`).
3. **`_datalib_meta.datalib_version`.** A store naming a newer Datalib
   than the one running makes the app refuse the whole data root
   (`datalib/backend/store_meta/src/guard.rs`). A package should write a value that is
   not a Datalib version.
4. **The time-series chunk encoding** (`time_series.md` §"The chunk
   encoding"). A time-series store the index cannot read fails
   `time_series_index` for every source, not only that one.

The runner sends `--prepare`, `--reset`, `--compact` and `--collect`
only to a program a `[[programs]]` entry lists them for
(`step_protocol.md` §"Verbs"), and the wizard writes no such entry for
a package's programs. So a package's stores are never prepared or
compacted in place, and a reset of one of its steps deletes the step's
tree.

The Hello package (`github:qi-imbue/datalib-hello`) writes both stores
from a separate repo, with a copy of these formats kept in its own
`datalib-sdk` crate.

## Adding, updating and removing one

The UI writes the config; the server only fetches.

1. **Look it up.** `POST /api/packages/lookup {source}` fetches the
   manifest and answers what it says, with the `url` and `sha256` that
   adding it would pin. It writes nothing.
2. **Review.** The person sees the name, version, where it comes from,
   what it adds, which programs it runs, the download for this
   platform, and that a package runs as them (§"Trust").
3. **Fetch.** `POST /api/packages/fetch {url, sha256}` fetches the
   manifest again and refuses it unless it still hashes to the pin. It
   then downloads this platform's archive, checks its sha256, and
   unpacks it into `system/packages/<pin>/`. An archive with a symlink
   that is absolute, or that climbs out of the package with `..`, is
   refused (`datalib_fetch::unpack_tar_gz`). A `.datalib-installed`
   stamp there names the platform; a stamp for another platform
   (a library copied from a Mac to Linux) means not installed. The
   stamp and the copy of the manifest beside it are new files Datalib
   writes in place of anything the archive had at those names. One
   fetch unpacks at a time, holding `system/packages/.lock`, so the
   listing below and an add of the same package do not undo each
   other.
4. **Write.** Only then does the UI add the `[[packages]]` entry to the
   config. Adding a source of one of its types then writes the source's
   steps and applets, which run at once.

`GET /api/packages` lists the config's packages and their state:
`installed`, `fetching` or `failed`. Listing starts a fetch for any
package not installed here. That covers a library copied from another
machine, or a config edited by hand. A failed fetch is shown above the
Sources table with the sources that wait on it; nothing else stops.

An update is the same review, then the same fetch, then a new `url` and
`sha256` on the entry. Every step that ran the old directory gets the
new version's command for its function, under the new directory. Each
source's applets follow the new version: one it no longer has is
removed, a new one is added, and one it still has (matched by its
program) moves to the new directory and is otherwise left as the config
has it. A function the new version adds reaches a source when it is
added again. Removing a package removes its entry. Removal is refused
while a step still runs one of the package's programs; remove the
source first, which takes its applets with it. The unpacked directory stays until the
library is cleaned up by hand.

## Where it is in the UI

- **"Add source"** lists the sources of every installed package first,
  under "From packages in this library". Below the list, "Not listed?
  Add a package from a link" looks a package up, reviews it, adds it, and
  opens its form when it adds exactly one source.
- **Packages** on the Sources card lists the library's packages, offers
  "Check for update" and "Remove", and has the same box for adding one.
- Both show the gallery (§"The gallery") above the link box.

## Trust

A package's programs run as the person, with everything their account
can read: there is no sandbox. The review says so, in the warning colour,
before anything is fetched. The pin is what makes that confirmation
mean something: the bytes that run are the bytes the person agreed to,
until they review and accept an update.

## The gallery

The gallery is the list of packages Datalib suggests:
`datalib/ui/src/config/packageGallery.ts`, one entry per package with its
`source`, a name and a one-line description. It ships in the app, so a
change to it reaches people with the next release. Both places that add
a package show it above the link box. Choosing one looks its `source` up
and shows the same review as a pasted link: the gallery vouches for
nothing, and the person still decides. A package already in the library
is marked as such.

To list a package, publish it as above and add an entry.
