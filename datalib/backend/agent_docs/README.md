# The docs `datalib-step help` prints

An agent setting Datalib up has a release and a shell, not the repo.
Every doc it is sent to is compiled into `datalib-step`, listed in
`src/lib.rs` (`DOCS`), and printed whole by `datalib-step help
<topic>`; `datalib-step help docs` lists them. A release writes each
beside the binaries, at its path in the repo
(`scripts/release/stage_tarball.sh`).

## Links

A doc is printed for a reader with no repo, so its links change:

- A link to another doc here prints as the command that prints it:
  ``[the runner's README](../../datalib/backend/dag/README.md)`` reads
  ``the runner's README (`datalib-step help runner`)``. An anchor names
  its heading. A link to a source's page prints as `datalib-step help
  <type>`, and on that page itself as the heading alone.
- A link to any other file in the repo prints as the raw file at the
  build's commit (`raw.githubusercontent.com`), never as a GitHub page,
  which is many times the file's size.
- A URL is left as written.

An agent in a network sandbox reaches neither GitHub URL, so a doc here
says what its reader needs to act and links out only for more: a
contributor's file, a place to file an issue or download a release.

A **guide** (`Kind::Guide`, a doc written for someone using Datalib)
links only to docs here, or to a contributor file named in
`GUIDE_LINKS_SERVED_RAW` in `src/tests.rs`. A doc an agent needs goes
in `DOCS` instead. A **reference** (written for contributors too) may
link anywhere. Every anchor into a doc here must name a heading.

## Examples are checked

- A ` ```toml ` block must load and plan as a config, the way `datalib-pipeline
  check` would, with a stand-in step for each input it names and does
  not declare and datalib-step's `[[locks]]` where it declares none
  (`datalib_step`'s `agent_docs_test.rs`). Part of a config
  (one params table, say), or TOML that is not a config (a step's
  `Cargo.toml`), is marked ` ```toml fragment `, and is only parsed as
  TOML.
- A command in a shell block (` ```sh `, ` ```bash `, or no language)
  that runs `datalib-pipeline`, `datalib-step`, `datalib-applet`,
  `datalib-migrate-config` or `datalib-http` is put through that
  program's own parser by its crate's tests, wherever on the line it
  starts. `datalib-doltlite` is not: its argv is sqlite3's. A
  `datalib-step help <topic>` a doc names must be a page.

## Adding a doc

Add a `Doc` to `DOCS`, the file to `compile_data` in `BUILD.bazel`, and
the file to its package's `exports_files`. Its topic must not be a
source type, a function or a command (a test says so).

## A source's page

Each source type has one page, `docs/user/sources/<type>.md`, listed in
`SOURCES` (`src/sources.rs`) and printed by `datalib-step help <type>`,
whole or a part at a time. Every page has one shape, which
`sources::parse` checks and is the only code that reads:

- `# <title> (`<type>`)`, and nothing more before the first `##`;
- one `##` section per way in, alphabetical, each with a `` `type =
  "<type>"` `` line and a `### Limitations`; one of them has the page's
  `### Reading the copy`;
- `## The raw store` last: ids, example queries, an optional `### Is
  the copy complete?`, then a `` ### `<table>` `` per table with its
  columns, which `datalib_step`'s `raw_stores_doc_test.rs` holds to what
  the code creates.

Each fact has one of those places. A way in's opening text says what it
copies, how to sign in (a fenced `latchkey …` block, which an auth
failure's hint prints, `sources::sign_in`) and each option; Limitations
say what is missing and why, without restating an option; Reading the
copy is the nodes and documents; the raw store is everything about
tables. The provider's `INGEST.md` links the page and does not repeat
it.

A new source type needs its page, its line in `SOURCES` and in
`docs/user/getting_your_data.md` § "Sources", and a README grid cell
for each way in; `datalib_step`'s tests name whichever is missing.

