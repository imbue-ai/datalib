# Doltlite: looking inside a store, and what the engine does

How to look inside a store by hand, and the engine facts our rules —
one writer per file, readers pinned — rest on.
`datalib-doltlite --version` names the doltlite a build carries.

**The facts are tests** (in a checkout):
`//datalib/backend/doltlite_facts:doltlite_facts_test` checks every
single-process fact below, one test each, in a module named for its
section here, and the one about a reader's open, with the pinned CLI
as the second process; `//datalib/backend/etl:doltlite_two_process_test` checks
the ones about a writer and a reader in two processes;
`//datalib/backend/doltlite_facts:python_package_test` and
`:python_reader_test` the ones in
[Reading a store from Python](#reading-a-store-from-python); and
`:vec1_facts_test` the ones in [Vector search: vec1](#vector-search-vec1).
After a doltlite bump, run all five. A fact that moved fails by name:
fix it here, then the test, then whatever leaned on it.

> **GUI option:** a macOS sqlite-browser build patched to load
> doltlite is at <https://github.com/thadd3us/sqlitebrowser/releases>.
> In the desktop app, Browse on a download step opens its
> `entities.doltlite_db` read-only: in that build when it is what opens
> `.doltlite_db` files, otherwise in the bundled shell in Terminal.

Every store the pipeline writes — the raw stores under
`<data_root>/<group>/ingest/` and each source's render store — is a
[doltlite](https://github.com/dolthub/doltlite) database: SQLite with
content-addressed prolly-tree storage and a `git`-shaped commit history
exposed through SQL. Our binaries link doltlite in; the
**`doltlite` CLI**, a SQLite shell with the dolt extensions built in,
is the tool for looking at one of these files by hand.

**Where to get it.** A release install has it as
**`datalib-doltlite`**, next to `datalib-pipeline` (in `~/.local/bin` for the
install script). The docker image has it on `PATH` as `doltlite`. From
a checkout, `bazelisk build //third-party/doltlite:doltlite` builds the
one pinned to the tree; prefer it over any other `doltlite` you have,
so it cannot disagree with what the pipeline wrote.

Whichever you run, the argv is identical to `sqlite3`:
`datalib-doltlite [OPTIONS] DBFILE [SQL...]`. Dot-commands, `-json`,
`-csv`, `-box` and the interactive REPL all work, plus the `dolt_*` SQL
surface. The recipes below are written with the `doltlite` name for
brevity; type `datalib-doltlite` if that is what you installed.

> **Always pass `-readonly`** when you're just exploring. A writable
> CLI session does **not** get a branch of its own — it lands on the
> file's default branch, `main`, which is the one every reader reads.
> Its commits land on `main`, and the sync's next seal (a commit on the
> writer's branch, `datalib_writer`, then `main` moved to it:
> [`etl/README.md` §"A writer works on its own branch and publishes when it seals"](../../datalib/backend/etl/README.md#a-writer-works-on-its-own-branch-and-publishes-when-it-seals))
> moves `main` over them, so they vanish without an error. While it holds a
> transaction open, the sync's writes wait on it and can fail with
> `database is locked` ([Locks and writers](#locks-and-writers)). The
> writer lock in `datalib_etl::doltlite_raw` keeps a second *Rust*
> writer out; nothing keeps the CLI out but you.

## Getting the data out: export to plain SQLite

A `.doltlite_db` is not a SQLite *file*. It is a prolly-tree store, and
stock `sqlite3` opens one with `Error: file is not a database`. That is
a fact about the on-disk format, not about lock-in — the shell above
dumps any store to ordinary SQL, which stock SQLite loads:

```sh
datalib-doltlite -readonly slack/render_markdown/indexed_markdown.doltlite_db .dump \
  | sqlite3 render.sqlite
```

That is the whole export: a 16 MB store takes well under a second each
way, and its tables arrive with their schemas, primary keys and indexes
intact. BLOB columns come through as hex literals. (A source's
`blobs.sqlite` is plain SQLite already; stock `sqlite3` opens it.)

What crosses and what doesn't:

- **Crosses:** every user table, its schema, its indexes, its rows — the
  current state of the checked-out branch.
- **Doesn't:** the version history. The commit chain that lets you
  ask what upstream deleted last month stays behind in the
  `.doltlite_db`; the `dolt_*` tables are virtual and are not in the
  dump. The export is a snapshot for tools that speak only SQLite.

Two variants worth knowing:

- **One table:** `.dump datalib_nodes` (the dot-command takes a table name,
  or a `LIKE` pattern).
- **No pipe, one session:** an `ATTACH` of a `file:` URI with
  `doltlite_engine=sqlite` writes a real SQLite file from inside the
  shell ([Plain SQLite files](#plain-sqlite-files-and-sqlite-compatibility)):

  ```sh
  datalib-doltlite copy.doltlite_db \
    "ATTACH 'file:grid.sqlite?doltlite_engine=sqlite' AS out;
     CREATE TABLE out.datalib_nodes AS SELECT * FROM main.datalib_nodes;"
  ```

  The result is a file `sqlite3` opens directly. Two caveats.
  `-readonly` is missing from that command on purpose — under it the
  `ATTACH` cannot create the output and the next line fails with
  `unknown database out` — so run this against a **copy** of the store
  rather than adding a second writer to a live one. And
  `CREATE TABLE … AS SELECT` copies rows and column types but not
  primary keys or indexes, which leaves `.dump` the higher-fidelity
  route.

## Reading a store from Python

A program that runs many small queries should not start the shell for
each one. There are two ways to keep a store open from Python:

- **`imbue-datalib-reader`, which calls the library directly.** Reach
  for this one. It works under every Python we have tried, the ones
  `uv python install` fetches included, and it restarts nothing, changes
  no environment variable and leaves no temp file.
- **`import doltlite`**, which makes Python's own `sqlite3` module run on
  doltlite. It is for code that needs that module itself, or SQLAlchemy,
  and it does not work under uv's Python
  ([below](#making-the-sqlite3-module-run-on-doltlite)).

### Calling the library directly

The engine is also a library, `libdoltlite`, with SQLite's C API, so
`ctypes` can call it and no module has to be replaced. The
**`imbue-datalib-reader`** package carries the library and a short module that
calls it:

```sh
uv add imbue-datalib-reader==<version>   # or pip install; the version `datalib-pipeline --version` prints
```

[Reading the raw stores](../user/raw_stores.md) shows it in use; its
PyPI page, <https://pypi.org/project/imbue-datalib-reader/>, has the
whole API, its errors and which wheels exist. Where no wheel fits (an
Intel Mac, say), use the shell: `datalib-doltlite -readonly -json`.
`Store(path, commit)` is the [detached open](#opening-a-revision-by-path)
our own readers use. Beyond that page:

- **A connection kept open sees later seals**, and the one opened on a
  commit stays on that commit.
- **The `sqlite3` module stays as it was**, stock, beside it, whichever
  was imported first. So `sqlite3` still cannot read a store, and a child
  process inherits nothing. The library opens plain SQLite files too,
  such as a source's `blobs.sqlite`.
- **A program that stays up across an upgrade keeps the old library.**
  If that upgrade changed the storage format, the store is refused until
  the program restarts.

**From another language**, call the library a release install
carries, at `lib/libdoltlite.so` (`.dylib` on a mac) beside
`datalib-doltlite` in the unpacked tree, and in the docker image. The
musl tarballs and the desktop app do not carry it. The package's one
module, `datalib_reader.py`, which the wheel installs, shows which calls
a reader needs.

`python_reader_test` runs the package under the Python build uv fetches
(python-build-standalone), on Linux x86_64 and on a mac;
`python_package_test` runs it under the host's `python3`, which loads
SQLite as a shared library. A release installs the wheels themselves on
glibc 2.17, a current Debian, Alpine and a Mac, with `pip` and with `uv`.

Measured on a mac against real stores: a lookup by primary key on an open
connection took about 0.01 ms. The same lookup cost about 15 ms when each
one ran in a new `doltlite -readonly -json` process.

### Making the `sqlite3` module run on doltlite

This route always needs the wheel, at the version your shell prints.

```python
import doltlite  # first, before anything imports sqlite3
import sqlite3

conn = sqlite3.connect(f"file:{store}?mode=ro", uri=True)    # main, read-only
conn = sqlite3.connect(f"file:{store}@{commit}?mode=ro", uri=True)  # one commit
```

The second form is read-only even without `?mode=ro`. What the package
needs, and what it leaves behind:

- **A Python that loads SQLite as a shared library**: Homebrew, the
  system Python, pyenv or Conda. The python-build-standalone builds that
  `uv python install`, mise and Rye fetch compile SQLite in, and the
  package cannot replace it there. On Linux the import fails with
  `DoltliteLoadError: Could not activate DoltLite as Python's sqlite3
  engine`. On macOS it fails with `AttributeError: module '_sqlite3' has
  no attribute '__file__'`. To use it with uv, name the interpreter:
  `uv venv --python /opt/homebrew/bin/python3.13`.
- **On macOS, a script to restart.** The import restarts the interpreter
  with doltlite preloaded, so whatever ran before it runs twice. It works
  for `python script.py` and `python -m pkg`, and fails under `python
  -c`, the REPL and Jupyter.
  The first start copies a 3.9 MB library into
  `$TMPDIR/doltlite-shim-*`, and later starts reuse it
  (dolthub/doltlite-python#2). On Linux the import loads doltlite in
  place, so `python -c` works there.
- **On macOS, clean up before starting a child process.** The restart
  leaves `DYLD_INSERT_LIBRARIES` in the environment, so every child
  process inherits doltlite preloaded; remove it from the child's
  environment. On Linux the import leaves nothing there. A child
  `python` started with `_DOLTLITE_BOOTSTRAPPED=1` and no preload skips
  loading doltlite, and its `import doltlite` fails with the same
  `DoltliteLoadError`.

`//datalib/backend/doltlite_facts:python_package_test` checks each of
these, with the pinned wheel against a store the pinned CLI wrote. It
runs under the host's `python3`: CI's Ubuntu one, and on a mac the
`/usr/bin/python3` that Xcode's command line tools install.
`python_reader_test` checks the two failures under python-build-standalone.

## Recipes

### `git log` for the current branch

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT commit_hash, committer, date, message
     FROM dolt_log()
    ORDER BY date DESC
    LIMIT 20;"
```

The app shows the same thing: right-click a row on the Manage screen
and pick **Show commit history**, or ask `GET
/api/pipeline/history?tree=<group or step id>` for it as JSON — every
store under that tree, each commit with its per-table row counts and
what the commit added, deleted and modified.

Each row is one `dolt_commit()` call from the ETL — e.g.
`download slack: msgs=29 replies=51 media[...]` for a successful Slack
sync, or `checkpoint slack: entities` for a seal partway through one.
A cancelled download stops at its next consistent point and commits
there under the same `download …` message; whatever a *killed* run
wrote after its last commit is discarded by the next writer's `open`.
`dolt_log()` walks back from `HEAD` on the active branch
(use `active_branch()` to check which one that is); `dolt_log('<branch>')`
walks another branch's commits without switching to it.

### Which branch is checked out / what branches exist

```sh
doltlite -readonly slack/ingest/entities.doltlite_db "SELECT active_branch();"
doltlite -readonly slack/ingest/entities.doltlite_db "SELECT * FROM dolt_branches;"
```

Every connection lands on the file's stored default branch, `main`
([Branches, HEAD and the working set](#branches-head-and-the-working-set)).
So `dolt_log()` and a plain `SELECT` show you `main`: sealed state, not
whatever a run has in flight on `datalib_writer`, the branch every
writer works on until it seals.

**To look at another branch or an old commit, open it by path**, still
read-only ([Opening a revision by path](#opening-a-revision-by-path)):

```sh
doltlite -readonly 'slack/ingest/entities.doltlite_db/datalib_writer'   # a branch, uncommitted rows included
doltlite -readonly 'slack/ingest/entities.doltlite_db/<40-hex hash>'   # one commit, pinned
```

Use `/` in the shell, not `@`. For committed rows you can also stay on
`main` and name the ref: `dolt_at_<table>('<branch or hash>')`.

### Uncommitted changes (`git status`)

```sh
doltlite -readonly slack/ingest/entities.doltlite_db "SELECT * FROM dolt_status;"
```

Columns are `(table_name, staged, status)`. A read-only connection
lands on `main`, whose working set a writer never touches (it works on
`datalib_writer`), so what you see there is rows someone wrote on `main`
without committing — a writable CLI session, say. What a writer has in
flight on its own branch, or left there when it died, the next writer's
`doltlite_raw::open` discards — see
[A writer's open discards the working set](#a-writers-open-discards-the-working-set).

With `-readonly` it is safe against a store a sync is writing right
now (doltlite 0.50.10 and later;
[What a read-only connection may do](#what-a-read-only-connection-may-do)).
Check `doltlite --version` before pointing an older shell at a live
store.

### What changed between two commits

**Per-table summary** — which tables differ, and is it a data or schema change:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT from_table_name, to_table_name, diff_type, data_change, schema_change
     FROM dolt_diff_summary
    WHERE from_ref = 'HEAD^1' AND to_ref = 'HEAD';"
```

`HEAD`, `HEAD^1`, `HEAD~N`, branch names, tags and full commit hashes
all work as refs; a short hash prefix does not. The cheapest "git
status between commits" view. A table added between the two has `''`,
not NULL, as its `from_table_name` and `diff_type` `added`; a dropped
one has `''` as its `to_table_name` and `dropped`
(`a_summary_names_an_added_or_dropped_table_with_an_empty_string`).

**Per-table row counts.** Two forms, and the vtab is usually the one
you want — it covers every table that changed in one query:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT table_name, rows_added, rows_deleted, rows_modified
     FROM dolt_diff_stat
    WHERE from_ref = 'HEAD^1' AND to_ref = 'HEAD';"
```

The table-valued form answers for one named table:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT * FROM dolt_diff_stat('HEAD^1', 'HEAD', 'messages');"
```

Returns `(table_name, rows_unmodified, rows_added, rows_deleted, rows_modified,
cells_added, cells_deleted, cells_modified, old_row_count, new_row_count,
old_cell_count, new_cell_count)`.

**Row-level diffs of one table** — each `dolt_diff_<table>` vtab has
`from_<col>` / `to_<col>` columns paired with a `diff_type` of
`added` / `removed` / `modified`:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT to_id, to_ts, diff_type
     FROM dolt_diff_messages('HEAD^1', 'HEAD')
    LIMIT 20;"
```

The two refs can also go in as `WHERE from_ref = … AND to_ref = …`.
Either way the result's `from_commit` / `to_commit` columns hold
resolved hashes ([Diffs](#diffs)).

### What the upstream deleted on you

The reason to run the diff the other way around: a `removed` row is one
the *provider* no longer has, and the raw store still does — what a
versioned store buys that a plain mirror can't. It shows only for a
source whose download lists upstream again and drops what is gone;
otherwise this diff is empty whatever happened upstream.

```sh
doltlite -readonly claude/ingest/entities.doltlite_db \
  "SELECT from_id, diff_type
     FROM dolt_diff_conversations('HEAD^1', 'HEAD')
    WHERE diff_type = 'removed';"
```

To read back what a deleted row actually said, ask the commit where it
still existed — the table is in the vtab's name and the ref is its one
argument:

```sh
doltlite -readonly claude/ingest/entities.doltlite_db \
  "SELECT * FROM dolt_at_conversations('HEAD^1') WHERE id = '<the id>';"
```

A short download makes one commit, at the end
(`download <name>: <summary>`), so `HEAD^1` is usually the previous
sync. A long one also seals checkpoints on the way
(`checkpoint <name>: entities`), so check `dolt_log` messages before
trusting `HEAD^1`, and walk further back (`HEAD~10`, or a hash from
`dolt_log`) for a wider window.

### Which commits changed one row

`dolt_history_<table>` answers it by key, and it is fast on our text
keys too:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT commit_hash, commit_date FROM dolt_history_messages WHERE id = '<the id>';"
```

It lists the row at every commit it *existed* in, changed or not.
`dolt_blame_<table>` names the last commit that changed each row; its
`commit` column has to be quoted because it is a keyword:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT \"commit\", commit_date, message
     FROM dolt_blame_messages
    WHERE id = '<uuid>';"
```

To see *how* the row changed at each step, leave the refs off
`dolt_diff_<table>` and it walks every adjacent commit pair on the
branch, one row per row that changed between them:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT to_commit, to_commit_date, diff_type
     FROM dolt_diff_messages
    WHERE coalesce(to_id, from_id) = '<the id>';"
```

That walk costs the table's whole churn over its life, and the `WHERE`
is applied after it ([Diffs](#diffs)). To bound it, name the commits:
`AND to_commit IN (SELECT commit_hash FROM dolt_log('<old>..HEAD'))`.
Not `from_ref = '<old>..HEAD'`: in a diff a range is one comparison, so
the commits in between disappear.

Which commits touched which tables at all is the commit-level
`dolt_diff` vtab, and costs nothing:

```sh
doltlite -readonly slack/ingest/entities.doltlite_db \
  "SELECT commit_hash, date, table_name FROM dolt_diff WHERE table_name = 'messages';"
```

### Pretty output

`-box` / `-table` / `-markdown` all work and match `sqlite3`'s
behavior. Handy for one-off queries on the terminal:

```sh
doltlite -readonly -box slack/ingest/entities.doltlite_db "SELECT * FROM dolt_log() LIMIT 5;"
```

## Inventory: what `dolt_*` symbols exist

Doltlite registers a few dozen scalar functions and virtual tables on
every connection. To enumerate them against your binary:

```sh
doltlite :memory: "SELECT name FROM pragma_function_list WHERE name LIKE 'dolt_%' ORDER BY name;"
doltlite :memory: "SELECT name FROM pragma_module_list WHERE name LIKE 'dolt_%' ORDER BY name;"
```

The per-table modules (`dolt_at_<table>`, `dolt_diff_<table>`,
`dolt_history_<table>`) are registered the first time a statement names
them, so the second list leaves them out until something has.

The common-use subset:

| Symbol | Kind | Notes |
|---|---|---|
| `dolt_version()` | scalar fn | doltlite build string. Sanity check. |
| `active_branch()` | scalar fn | current branch name; NULL on a [detached open](#opening-a-revision-by-path). |
| `dolt_commit('-Am', msg)` | scalar fn | stage + commit; returns hash. **Don't** run by hand against a live DB. |
| `dolt_log()` | table-valued fn | `(commit_hash, committer, email, date, message)`; takes a branch or a range. |
| `dolt_branches` | vtab | all branches with their head commit. |
| `dolt_status` | vtab | uncommitted-changes summary. |
| `dolt_schemas` | vtab | the views and triggers in the database (`type`, `name`, `fragment`). A schema diff between two commits is `dolt_schema_diff(from, to)`. |
| `dolt_diff_stat` | vtab + table-valued fn | per-table row/cell counts. As a vtab, filter with `from_ref` / `to_ref` and get every changed table; as a 3-arg call, one named table. |
| `dolt_diff` | vtab | which tables each commit on the branch changed. |
| `dolt_diff_summary` | vtab | which tables differ, data vs schema. Filter with `from_ref` / `to_ref`. |
| `dolt_diff_<table>` | vtab | row-level diff for one table. Pass two refs, or leave them off for every adjacent pair on the branch. |
| `dolt_merge(branch)` | scalar fn | merge a branch into the active one; returns the commit, or `Already up to date`. `'--squash'` first makes it one commit with one parent. See [Merging a branch](#merging-a-branch). |
| `dolt_merge_base(a, b)` | scalar fn | the commit two branches split at. |
| `dolt_conflicts_resolve('--ours' \| '--theirs', table)` | scalar fn | resolves a merge's conflicts in one table, inside the merge's transaction, a whole row at a time; see [Merging a branch](#merging-a-branch). |
| `dolt_revert(hash)` | scalar fn | a new commit undoing one; see [Reverting a commit](#reverting-a-commit). |
| `dolt_at_<table>(ref)` | table-valued fn | one table as it was at a commit. |
| `dolt_history_<table>` | vtab | every committed version of every row in one table; a primary-key equality seeks per commit. |
| `dolt_blame_<table>` | vtab | per-row `git blame`: the last commit that changed each row. |
| `dolt_conflicts_<table>` | vtab | a merge's conflicts, visible only inside the transaction that made them; a conflicted merge never commits. |
| `dolt_commit_ancestors` | vtab | the commit DAG. |
| `dolt_hashof_db(ref)`, `dolt_hashof_table(t, ref)` | scalar fn | the hash of a commit's tree, or of one table in it; content, not history. See [Trees](#trees-and-keeping-one-through-a-fold). |
| `dolt_tag(name, ref)` | scalar fn | a tag; `dolt_tags` lists them, `'-d'` deletes one. |

## How doltlite behaves

Checked on the pinned doltlite (0.51.16) by the tests named at the top
of this page; a number measured on an older release names it. The
two-process facts are measured with a writer that seals through the
real `commit_run`, since a shell probe has been wrong about contention
before; "shell probe" below marks a fact seen only in the `doltlite`
shell on a scratch store. Upstream's own contract is
`doc/doltlite/concurrency.md` and `doc/doltlite/refs.md` in the
doltlite repo, at the pinned tag.

### Branches, HEAD and the working set

- **A connection has its own active branch and HEAD. The working set —
  the rows written and not yet committed — belongs to the branch and
  lives in the file**, shared by every connection on that branch in any
  process. So two writers on one branch sweep each other's rows into
  their `dolt_commit('-Am', …)`, and a connection on another branch
  sees none of them. (Shell probes, two processes.)
- **A fresh connection lands on the file's stored default branch**,
  `zDefaultBranch` in the persisted refs block. `dolt_default_branch(x)`
  moves it for every later connection; nothing in the tree calls it.
  A connection's own branch is never written into the file.
  `a_fresh_connection_starts_on_main` guards the default.
- **`dolt_connect_branch(x)` switches a session without writing
  anything; `dolt_checkout(x)` persists a working set for the branch it
  leaves and the one it enters**, about 500 bytes a call. `dolt_checkout
  ('-b', x)` is what creates a branch. `reopening_an_untouched_store_does_not_grow_it`
  checks the first.
- **A missing branch fails loudly**: `branch not found` from
  `dolt_connect_branch`, `no such branch or table: x` from
  `dolt_checkout`. (Doltlite 0.50.3 let a failed checkout through
  silently, #691; the writer's pool still reads its branch back.)
- **The version-control procedures are functions**: `SELECT
  dolt_checkout(…)`. `CALL DOLT_CHECKOUT(…)` is a syntax error.
- **`dolt_checkout` refuses a commit hash or a tag** ("dolt does not
  support a detached head state"). To read one commit, open it by path.
- **Re-pointing a branch at the commit it already names still writes a
  ref chunk**, a few hundred bytes. `publish_to_main` skips the move
  when nothing changed for that reason.
- **A fast-forward `dolt_merge` costs under a millisecond; a real
  merge costs the tables' size.** On 74k synthetic rows, a branch that
  added five indexes of its own merged `main` in about half a second.

### Locks and writers

- **Doltlite's own lock is a sidecar file, `.<name>-lock`** (for
  `entities.doltlite_db`, `.entities.doltlite_db-lock`), taken through
  SQLite's file-locking layer for the length of each write transaction.
  The fork-inherited `flock` of doltlite 0.11.x, where a forked child's
  copy of the lock made the parent's writes fail, is gone: its
  reproducer saw 0 `SQLITE_BUSY` on 0.50.13 against ~200,000 on 0.11.5.
- **One write at a time per file.** A connection that tries to write
  while another holds a write transaction waits in the busy handler
  (sqlx sets a 5 s busy timeout by default) and then fails with
  `database is locked`. `dolt_commit`, `dolt_merge` and `dolt_branch`
  wait the same way, and `dolt_branch` then fails with `database is
  busy: another connection holds the write lock`; both are
  `SQLITE_BUSY`, so code that retries matches the code, not the words.
  A commit that loses a race for its branch's HEAD
  fails with `cannot commit: database is busy or branch HEAD changed.
  Please retry your transaction.`
- **A read-only open holds the store's read lock only to find where
  the log ends.** It takes SQLite's SHARED lock on the store file, reads
  the header and the last record written, and releases the lock before
  it loads the chunk index saved at the last checkpoint and replays
  everything written since (dolthub/doltlite#5257). A commit publishes
  under EXCLUSIVE on that file, so it still waits for that first step,
  but no longer for the replay. If a commit lands while it replays, the
  open starts again under the lock and reads the new commit. Once open,
  a connection takes the lock again only to catch up with a file that
  has grown since.
  `locks::a_read_only_open_replays_without_the_lock_and_a_commit_goes_through`
  checks it, with a reader in a second process stopped between the two
  at doltlite's own hook, `DOLTLITE_PAUSE_READONLY_OPEN_REPLAY`. Before
  0.51.16 the open held the lock for the whole replay, so a writer
  waited for every open in progress and failed with `database is
  locked` once its busy timeout ran out: a 6.8 GB raw store took 7 to
  19 s to open, and a migration of it failed while the server re-read
  the store's problems for each Manage refresh. On a 490 MB log with no
  checkpoint in it (the CLI built with the checkpoint threshold raised,
  so the replay is long), an open took 1.7 s on 0.51.13 and held the
  lock all that time, and a writer's `COMMIT` waited 1.75 s; on 0.51.16
  the open took 1.3 s, held the lock for under 0.1 ms, and the `COMMIT`
  took 2 ms.
- **Doltlite does not refuse a second writer**; it only takes turns.
  Refusing one is our job, done by the per-file lock in `doltlite_raw`
  (`etl/README.md` § "One writer per file, by construction").
- **A process that moves a ref is a writer.** A reader that kept its
  own branch and fast-forwarded it with `dolt_merge('main')` every 1 to
  100 ms, beside the writer sealing through `commit_run`, cost the
  writer nothing: 0 of 1,500 seals refused on 0.50.12 and 0.50.13, where
  0.50.3 refused up to 100 of 500. But each refresh waits behind any
  transaction the writer holds open, grows the file 1–2 KB, and a reader
  refreshing with no pause at all starved the writer (no seal in 60 s).
  The `branch-read` scenarios in `doltlite_two_process_test` measure it.
- **Two writers on branches of their own** take turns under the same
  lock. On 0.50.3 about three quarters of their operations failed;
  on 0.50.13 a shell probe with a 5 s busy timeout saw none fail, but
  that has not been measured through `commit_run`
  ([Not yet measured](#not-yet-measured)). Our reason for one writer
  per file does not rest on it: `main` moves only by force-move, which
  is right only while one process moves it.
- **A pool of more than one connection** lands statements on
  connections that disagree about the tree: a `dolt_commit` whose hash
  never appears in `dolt_log`, or a commit refused as conflicting.
  Observed on 0.50.3 and in Dolt itself; not re-measured since.

### What a read-only connection may do

- **It refuses every write** with `attempt to write a readonly
  database` — including `dolt_checkout` and `dolt_connect_branch`, so it
  cannot switch branches in SQL (0.50.12 and later). It opens a branch
  or a commit by path instead.
- **Once open, no statement it issues fails a writer.** Its open holds
  up the writer's commit for as long as the open takes, and so does
  catching up with a file that has grown
  ([Locks and writers](#locks-and-writers)). No statement:
  `dolt_status` included, since doltlite
  0.50.10 (before that, a read-only `dolt_status` failed the writer's
  commit and lost its rows: dolthub/doltlite#2832, our #400).
  `a_reader_asking_dolt_status_never_makes_the_writers_commit_fail`
  checks it. The statements a reader here may issue are the allowlist in
  `etl/README.md` § "A reader opens read-only and pinned".
- **On a branch, a plain `SELECT` reads that branch's working set**:
  committed rows plus anything uncommitted on the branch. Our readers
  land on `main`, where our writers never leave anything uncommitted,
  so they see sealed state; a writable CLI session on `main` is the
  exception. On a [detached open](#opening-a-revision-by-path) a plain
  `SELECT` reads the commit and nothing else.
- **A scalar function sees another connection's commit at once.** A
  bare `dolt_hashof('HEAD')` on a connection that is not in a
  transaction names the newest HEAD, with no table read before it
  (0.51.x; 0.50.16 kept answering from the connection's last view).
- **The per-table modules are registered the first time a statement
  names them** (0.50.12 and later). So `pragma_module_list` is no census
  of what a commit holds, and a table another process commits after this
  connection opened reads through `dolt_at_<table>` without a reopen.
- **A per-table module is named as its table is**: case-insensitively,
  and as a quoted identifier when the table's name needs quoting
  (`"dolt_at_odd ""name"""('HEAD')`). A missing one is `no such table:
  dolt_at_<table>` either way. `datalib_pin::Pin::table` always quotes,
  so upstream names a mirror keeps, such as Lightroom's
  `Adobe_AdditionalMetadata`, read like any other.
- **A `BEGIN` on a read-only connection holds one commit** for the whole
  transaction: plain tables read that commit, use their indexes, and the
  writer seals underneath untouched.
  `a_held_read_transaction_is_a_snapshot_while_the_writer_seals`; also
  measured on a 1.3 GB store on 0.50.3.

### Three ways to read one commit

| | `dolt_at_<table>('<hash>')` | a held read transaction | a detached open, `<file>@<hash>` |
|---|---|---|---|
| which commit | any, named in each query | `main` as of `BEGIN` | any, named at open |
| indexes | primary-key equality only; no secondary index, no `ORDER BY` | all | all |
| writes to the file | none | none | none |
| a table committed later | readable by name | at the next transaction | open the newer commit |
| what checks it | `datalib_pin` tests | `a_held_read_transaction_is_a_snapshot_while_the_writer_seals` | `detached_readers_are_snapshots_while_the_writer_seals` |

A reader in the tree that pins a commit uses the third
(`doltlite_raw::open_reader`, `datalib_pin::open_at`); `dolt_at_` is for
reading one table at another commit on a connection already open (the
history reader). The grid index's readers hold a transaction, but that
file is plain SQLite. The detached open works on our `.doltlite_db` names
from 0.50.13 and runs every query from 0.50.14: three detached readers beside 500
flat-out seals saw 0 errors, each open read one sealed commit, opens
took ~1–10 ms even while the writer held a transaction, and the file
came out byte-identical to the writer's alone.

### Opening a revision by path

`sqlite3_open` — and so sqlx — takes a revision after the file name:
`<file>@<rev>` or `<file>/<rev>`. A name that does not begin `file:` is
otherwise literal: a `%`, a `?`, a `#` or an `@` in a directory is that
character on disk.
`revision_by_path::a_name_without_file_is_literal_and_still_takes_a_revision`.

- **A branch** opens that branch, working set and all; opened read-only,
  it refuses writes.
- **Anything else** — a 40-hex commit hash, a tag, `main~2` — opens
  **detached**: read-only whatever the flags, `active_branch()` NULL,
  pinned even if a peer moves or deletes the ref. `dolt_diff_<table>`,
  `dolt_log()` and `dolt_hashof('HEAD')` work there.
- **A missing revision fails the open**: `branch or revision "x" not found`.
- **Every query runs on a detached open**, including those that need a
  temporary table (`IN (…)`, `DISTINCT`); through 0.50.13 those were
  refused as writes (dolthub/doltlite#3392).
  `revision_by_path::a_detached_open_runs_queries_that_need_an_ephemeral_table`.

Doltlite decides where the file name ends by looking for the longest
prefix that is a doltlite store. Before 0.50.13 it looked only at
prefixes whose name held `.db` or `.sqlite`, so a `.doltlite_db` store
failed with `unable to open database file` (dolthub/doltlite#3231).

**In the shell, use `/`.** The shell splits `@` off a `.doltlite_db`
name itself and then switches branches in SQL, so `doltlite -readonly
'<file>@<rev>'` fails with `attempt to write a readonly database`;
`doltlite -readonly '<file>/<rev>'` works.
`revision_by_path::the_shell_opens_a_revision_with_a_slash_not_an_at`.

### Diffs

- **`dolt_diff_<table>` takes its two refs as arguments,
  `dolt_diff_t('<from>', '<to>')`, or as filters on `from_ref` /
  `to_ref`**; both give the same rows, and every ref spelling works.
  **A filter on `from_commit` / `to_commit` filters the walk of
  adjacent pairs**, so a non-adjacent pair matches no row; to compare
  two commits, name them as refs. (0.50.14 answered that filter like
  the refs; 0.50.3 and 0.50.16 do not.)
- **With no refs it walks every adjacent commit pair on the branch.**
- **A range as a ref, `'<a>..<b>'`, is one comparison of `a` with
  `b`**, not a walk: every row has `to_commit` = `b`.
- **No column predicate is pushed into `dolt_diff_<table>`**, not even
  a primary-key equality: a filter saves transfer, never the walk.
- **`diff_type` is `added`, `modified` or `removed`**; there is no
  `unchanged`.
- **`dolt_history_<table>` and `dolt_blame_<table>` seek a primary-key
  equality in each commit, text keys included** (0.50.12 and later): on
  a 200k-row table with 42 commits, under 10 ms against ~0.8 s for the
  `dolt_diff_<table>` walk.
- **A composite key diffs one row per key, with every key column on
  both sides.** A row whose key changes, such as a row moved to another
  document under `PRIMARY KEY (doc, id)`, reads as one `removed` and one
  `added`, so `coalesce(to_doc, from_doc)` names both documents
  (0.51.13; `a_composite_key_diffs_each_row_and_a_move_is_a_remove_and_an_add`).
- **A keyless table's rows are keyed by a hidden rowid, and the diff
  pairs rows by rowid, not by content.** Drop and refill it in a
  different order, or with one row gone, and the diff reads as a run of
  `modified` rows; delete and re-insert and every row reads as removed
  and added. Identical rows in the same order are no change.
- **An unchanged row is no change.** Re-writing a table with the same
  rows — upsert, delete and re-insert, or drop and recreate with the
  same schema — leaves `dolt_status` clean and the next `dolt_commit`
  fails with `nothing to commit, working tree clean`. So does the first
  `dolt_commit` of a new store with nothing in it.
- **The diff follows a rename.** Rename `t` to `u` and `u`'s diff
  from before the rename shows no rows: none of them changed. Swap a
  staging table in (`DROP TABLE t` and `ALTER TABLE t_staging RENAME TO
  t` in one transaction) and `t`'s diff shows only the rows that
  differ. (0.51.3 diffed by name, so a renamed table's rows all read as
  added.)
- **A diff reads only the main database.** A commit hash from an
  `ATTACH`ed store is `ref not found`; `datalib/backend/dirtree_diff/README.md`
  has the fetch-into-scratch way to compare two files.

### Merging a branch

How a draft works: edits go to a branch of their own, uncommitted, and
saving merges that branch into the one readers see. `datalib_etl::draft`
is the recipe in code.

- **A branch's uncommitted rows outlive the connection that wrote
  them**, and `dolt_reset('--hard')` / `dolt_clean()` on another branch
  leave them alone. `dolt_diff_<table>('<commit>', 'WORKING')` on that
  branch reads them as a diff.
- **A connection on a branch reads another branch without leaving its
  own**: `dolt_at_<table>('main')`, `dolt_merge_base('draft', 'main')`
  and `dolt_diff_<table>('<base>', 'main')` all work from it, and its
  uncommitted rows stay as they were.
- **A merge takes a branch's commits, not its uncommitted rows**: a
  branch that only has those merges as `Already up to date`. A merge
  *into* a branch with uncommitted rows is refused (`uncommitted
  changes`).
- **Merges are cell by cell, until a cell conflicts.** Two branches
  that change different columns of one row merge cleanly, into a
  commit with two parents. When both change the same cell, the whole
  row is in conflict.
- **A conflict outside a transaction changes nothing** (`conflicts
  detected`, rolled back). Inside `BEGIN`, `dolt_merge` still returns
  an error (`Merge has 1 conflict(s)`), but the transaction stays open:
  `dolt_conflicts_<table>` holds each row's `base_`, `our_` and
  `their_` columns for every column, the table itself holds our side,
  and `dolt_commit` commits the merge. A squash conflicts and resolves
  the same way, into one commit with one parent.
- **`dolt_commit` inside `BEGIN` leaves the transaction open**: the
  commit is made and stays made, and the statements after it are in the
  same transaction until a `COMMIT` or `ROLLBACK` ends it. A `BEGIN`
  there is accepted, so it is no test of whether one is open; a
  `ROLLBACK` is. (0.50.16 ended the transaction at the `dolt_commit`.) A
  draft's save ends its own with `COMMIT`.
- **`dolt_conflicts_resolve('--theirs', '<table>')` takes the whole
  row from the merged branch**, so a change on our side to another
  column of that row is lost. To keep it, write the cells you want
  from `their_<col>` into the table and `DELETE FROM
  dolt_conflicts_<table>`; the commit then holds both sides' changes.
- **`dolt_merge('--squash', b)` commits at once when the branch it
  lands on has moved since `b` was cut**, one commit whose one parent
  is the old head; the branch's own commits never reach the log. When
  it has not moved, the squash stops with the rows applied and
  uncommitted. With `'--no-commit'` it stops uncommitted either way, so
  the commit that follows carries the caller's message.
- **A branch name may hold a slash** (`draft/riker`).
- **A merge commit and a squash both revert** with `dolt_revert`.
- **`dolt_branch('-d', b)` refuses a branch with unmerged commits**
  (`branch is not fully merged`) **but drops one whose only change is
  uncommitted rows**, rows and all (0.51.3 refused it with `branch has
  uncommitted changes`). `-D` drops either, so a branch made again
  under the same name starts clean. A draft is thrown away with `-D`.

### Reverting a commit

- **`dolt_revert('<hash>')` makes a new commit that undoes the named
  one, on the active branch, and returns its hash.** The commit need
  not be HEAD; the ones after it stay. The message is
  `Revert "<original message>"`, a blank line, and `This reverts commit
  <hash>.`; the working set is clean after it.
- **It is a merge, and is refused with `conflicts detected` when a
  later commit changed a row the commit touched.** Nothing is
  committed or changed then. A row still exactly as the commit left it
  reverts cleanly, so a revert of a commit that deleted a row puts it
  back even after later commits elsewhere.
- **Reverting the same commit twice is `nothing to commit`**; reverting
  the revert restores what the original did.
- **An uncommitted change refuses it** (`Your local changes would be
  overwritten by revert`), through the library we link; a probe through
  the shell went ahead and left the change uncommitted.

### Query plans and indexes

- **Plain tables plan as in SQLite**: on a read-only connection, inside
  a read transaction and on a detached open alike. No store runs
  `ANALYZE`, so between two one-column indexes the planner may take the
  unselective one; how we pin and test a plan instead is in the repo's
  `datalib/backend/etl/README.md` § "Indexes: the planner has no
  statistics, so test the plan".
- **`dolt_at_<table>` seeks only a primary-key equality** (text keys
  included, 0.50.12 and later). It never uses a secondary index, a
  primary-key range on a text key, or an `ORDER BY`: those scan the
  table and sort.
- **A filter on a column with no index, ordered by an indexed one,
  scans the table and sorts what matches** (0.50.13). 0.50.12 walked the
  order's index and tested each row. For the grid's listing, which has
  no `LIMIT`, the new plan is faster: 3–6 ms against 32–35 ms over 74k
  synthetic rows. `every_filter_key_is_served_by_an_index` checks which
  keys have an index.
- **A `VIRTUAL` generated column with an index plans as an ordinary
  index search, not a covering one**; an expression index is covering.
- **An expression index over a payload field lists that field's values
  by seeks, reading no payload.** `CREATE INDEX … ON t
  (json_extract(payload, '$.f'))`, made on a table that already holds
  rows, serves a recursive `min()` past the value before, `INDEXED BY`
  it, as one `SEARCH … USING COVERING INDEX` per value
  (`plans::an_expression_index_lists_a_payload_fields_values_by_seeks`).
  ChatGPT's and Claude's renders list the projects their conversations
  are in this way.
- **`rowid` on a table keyed by text is a hash of the key** and carries
  no order; a keyless table's rowids count up from 1. The rows
  themselves are stored in key order ([What a write costs](#what-a-write-costs)).
- **A table keyed by its document, `PRIMARY KEY (doc, id)`, reads and
  deletes one document's rows by searching the key**
  (`SEARCH ... sqlite_autoindex_<t>_1 (doc=?)`), and an upsert can
  conflict on a unique secondary index instead: `INSERT ... ON CONFLICT
  (id) DO UPDATE ... WHERE <t>.doc IS excluded.doc` writes nothing for
  an `id` another document holds, and one that sets `doc` moves the row
  (0.51.13;
  `a_document_keyed_table_searches_its_key_and_upserts_on_a_unique_index`).
- **`dbstat` is not supported**: the chunk store has no page layout.

### What a write costs

A doltlite file is a bag of content-addressed chunks. A table is a
prolly tree — a B-tree whose pages are chunks named by their hash —
and a chunk is never edited in place: a write produces a new leaf page
holding the changed rows *and every unchanged row that shared the
page*, plus a new copy of each page on the path to the root. The old
pages stay in the file until `dolt_gc()` finds nothing that reaches
them. A commit is a small chunk naming one root; it makes that root's
pages reachable, forever, and does nothing else.

Three consequences, each measured with `scripts/doltlite_commit_cost.py`
(100k rows of ~100 bytes; the table is in `hack/doltlite_commit_cost/`;
0.50.3 and 0.50.13 agree after gc):

- **A SQL transaction rewrites each page it touched once, at
  `COMMIT`.** 200 statements in 200 transactions wrote 439 MB of pages
  for 15 MB of rows; the same 200 statements in one transaction wrote
  25 MB.
- **The pages a transaction touches are the pages its keys fall in.**
  The tree is sorted by primary key. Rows whose keys are adjacent land
  in one or two leaves; the same number of rows with random keys land
  in one leaf each (400 rows: 39 KB against 1.75 MB written). Which of
  our keys are which: the repo's `datalib/backend/etl/README.md`
  § "What a write costs".
  The order is the whole key's, a text composite key included: with a
  document leading the key, rewriting every row of 400 documents (3,148
  rows of 320k) wrote 756 bytes a row, against 4,771 with the same rows
  keyed by their own id and spread through the table (0.51.13;
  `rows_keyed_by_their_document_sit_together`). On rows modelled on a
  Slack render store, whose ids are time-ordered so most of a thread's
  rows already sit together, keying by document still read 5,000
  documents of 930k rows 2.5× faster cold and re-rendered them in
  2.25 s against 5.84 s, writing 55 MB against 96 MB, with the upsert
  conflicting on the key; with a unique index on `uuid` to conflict on
  instead, the re-render took 3.90 s. Those are rewrites of existing
  documents; replaying a real incremental render that was 96% new
  documents, keying by document was only 10–13% faster and wrote 2–17%
  less (`scripts/doltlite_key_by_document.py`; results in
  `hack/doltlite_key_by_document/README.md`).
- **A row is stored whole.** Changing one small column rewrites the
  row and the leaf it sits in, whatever else the row holds: in 400
  rows, one integer changed on a 4 KB row grew the file by 15 KB, and
  50 changed beside 1 KB payloads by 235 KB, against 9 KB for the same
  50 in a table of `(id, mark)` alone. A value that changes often and
  on its own, such as a read mark, belongs in a narrow table of its
  own (`a_small_column_change_rewrites_its_whole_row`).
- **A commit pins whatever its transaction wrote.** Commit once at the
  end and `dolt_gc()` reclaims every intermediate page (439 MB → 15 MB).
  Commit after each of 200 transactions and gc reclaims nothing
  (→ 419 MB), because each intermediate tree is now history.

The time is small either way: a statement outside a transaction costs
well under a millisecond, and a `dolt_commit` after the transaction has
written its pages takes about a fifth of a millisecond, whatever it
seals. Sealing on a branch and then moving `main` costs about 0.8 KB
more per seal than committing on `main`. A transaction holds its writes
in memory at about twice their size, and splitting it buys little: 150
MB of rows peaked at 323 MB RSS in one transaction and 239 MB in ten,
and 456 MB of rows at about 570 MB in one or thirty.

A diff costs what changed, not the table's size: one changed row in a
million-row table diffs in under 10 ms. And branches in one file share
every chunk they have in common: a second branch holding 999k of the
same 1M rows added 3.5 MB to a 133 MB store after gc.

Creating and dropping a table in one open still appends chunks, though
`dolt_status` ends clean.

### Disk space and `dolt_gc`

- **Doltlite does not compress chunks** (dolthub/doltlite#655, open).
- **A store's file can be up to 1 MiB larger than what it holds, and
  shrink while it gains rows.** After two small commits in a row (each
  under 64 KB) that grow the file, doltlite writes zeros out to 1 MiB
  past the commit's start, so the commits after it overwrite blocks
  instead of growing the file. A writer's close gives the zeros back:
  four small commits read 1,050,662 bytes open and 8,671 closed, and a
  later writer's close gives back what an earlier one left (0.51.13).
  The close skips it, silently, when another process holds the file's
  lock or the handle has reloaded the file since its last commit
  (`csTrimZeroTail` in the amalgamation; read there, not measured). So
  a size is not a count of what a store holds: two PDFs' render store
  was 377 KB after a bare `datalib-pipeline sync` and 1.05 MB after the
  same sync in the app on CI, and the next sync there, which added a
  document, left it at 422 KB. To ask whether a store gained something,
  count its rows.
- **A deleted row stays reachable from the commits before it**, so a
  `DELETE` and a commit reclaim nothing, even after `dolt_gc()`.
  Rewriting history does: `dolt_reset('--soft', <base>)` then
  `dolt_commit` folds the commits after `<base>` into one, and the next
  gc reclaims what only they reached (419 MB → 15 MB). It deletes commit
  hashes, so a consumer whose cursor named one falls back to a full
  pass, and a later read at one of them has nothing to read. (An
  already-open connection kept reading its commit in a shell probe;
  see [Not yet measured](#not-yet-measured).)
- **On a real render store most of the file is history.** A Slack render
  store of 12.15 GB, after 84 commits over three weeks, three of them
  full re-renders, came to 9.00 GB after `dolt_gc()` alone (296 s) and
  1.78 GB after its history was folded into one commit and gc ran (49 s);
  exported to plain SQLite it is 1.91 GB. So doltlite holds the live rows
  in about what SQLite does, and gc alone gives back only the pages no
  commit reached (0.51.13, measured on copies, 2026-11-19).
- **`dolt_gc()` may run before or after `dolt_commit`**; at a million
  uncommitted rows both orders work.
- **A pinned commit survives gc**: a `dolt_at_` read of an old commit
  still answers after a peer's gc (`hack/doltlite_concurrent_reader/`).
- **gc writes a compacted copy before it drops the original**, so it
  needs about the store's size again in free disk (upstream
  `doc/doltlite/dolt_gc.md`; not measured here).
- `sqlite_mirror` and `file_inventory` run gc, and so does `datalib-pipeline
  compact` on every step's doltlite store
  (`doltlite_raw::collect_garbage`). With `--drop-old-versions-on-derived-data` it folds
  the render stores' history into one commit first
  (`doltlite_raw::fold_history`), and so does the compaction the loop
  opens once an upgrade has rendered sources again
  ([`dag/README.md`](../../datalib/backend/dag/README.md#upgrading-a-root)).

### Trees, and keeping one through a fold

A commit is a tree (every table's rows and schema) plus a parent and a
message. `dolt_hashof_db(<rev>)` answers the tree's hash, and
`dolt_hashof_table('<t>', <rev>)` one table's.

- **A tree hash is the content, not the commit.** Two commits holding
  the same rows and schema share one, and a fold leaves `main`'s tree
  hash as it was though every commit hash changes.
- **No read takes a tree hash**: `dolt_at_<t>`, `dolt_diff_<t>` and
  `<file>@<rev>` take a branch, a tag or a commit, and a tree hash is
  "ref not found". So is a commit a fold dropped, once gc has run;
  `dolt_hashof` says "invalid ref spec" for one. To read where a tree
  is, find a commit that holds it: `dolt_log()` filtered on
  `dolt_hashof_db(commit_hash)`.
- **A tree outlives a fold if a tag holds a commit of it that is not on
  `main`'s history.** Branch at the commit, `dolt_reset('--soft',
  <first commit>)`, `dolt_commit`, tag the new commit (say
  `tree/<hash>`), delete the branch. The new commit has the same tree
  and the first commit as its parent, so it pins that tree and nothing
  between it and the fold. After the fold and gc it reads through
  `dolt_at_<t>('tree/<hash>')`, a detached open of `<file>@tree/<hash>`,
  and `dolt_diff_<t>('tree/<hash>', 'main')`.
- **A read-only connection that reads each request in a transaction of
  its own reads on through a fold and gc in another process**: a
  transaction begun before finishes on the tree it began on, and the next
  one reads the folded `main`.
- **A fold must not drop a commit a reader is open on.** A detached
  `<file>@<commit>` reader in another process, whose commit a fold and
  gc dropped, gets `revision '<hash>' is no longer available` on its
  next read of history; a table scan may still answer from pages it
  already had.
  A tag on the commit keeps the reader whole. Render and `unified_grid_and_search_index`
  read this way, so a fold tags what they are pinned to, or waits.
- **Doltlite has no verb that drops history**: no `dolt_squash_history`,
  no orphan branch, no shallow history, and `dolt_gc` takes no options.
  A fold, a tag and gc are the only tools. Dolt, the separate DoltHub
  database whose SQL doltlite follows, added `dolt_squash_history` in
  July 2026; it is our fold as one call. Doltlite has not
  (`there_is_no_verb_that_drops_history`).

### Full-text search (FTS5)

The layout these were checked on: a plain table of terms keyed by an
`INTEGER PRIMARY KEY` (`term_id`), indexed by document, and an FTS5
index over the term's text alone, `content=''` and
`contentless_delete=1`, linked by rowid. Doltlite embeds SQLite 3.54.0.

- **The tokenizer can keep an id or an address whole.** With
  `tokenize="unicode61 tokenchars '@.-_+:'"`, a uuid, `email:…` or
  `slack:T…/U…` is one token, matched exactly as a phrase:
  `email:ann@example.com` does not match `email:ann@example.com.au`,
  and a uuid's first group alone matches nothing.
- **`word*` matches by prefix**, and only at a word's start.
- **An FTS5 table is matched by its own name, never by an alias**
  (`no such column`).
- **The join from a hit back to its term seeks the key**
  (`SEARCH … USING INTEGER PRIMARY KEY`), so filtering on a term's
  other columns costs nothing beyond the match.
- **A contentless-delete index deletes a row by rowid**, so replacing a
  document's terms is: delete their rowids from the index (found
  through the plain table's index), delete them from the table, insert
  the new ones.
- **An `INTEGER PRIMARY KEY` is the rowid and counts up** from the
  largest, unlike a text key's rowid.
- **A reader of one commit matches that commit's terms**, through a
  detached `<file>@<hash>` open and through a held read transaction
  alike.

**What it costs to write, measured** (shell, 0.50.14, 732k synthetic
terms for 122k rows; not a test). One transaction built the table and
its index in 2.2 s into a 375 MB store; the same build into a plain
SQLite file took 1.1 s and 97 MB. Then 200 one-document replaces, each
its own transaction and, in the store, its own commit: about 1 ms each
in both, but the store grew 35.5 MB (about 180 KB a commit, every one
pinning the index pages it rewrote) and the plain file 0.7 MB.
`dolt_gc()` took the store to 144 MB. An exact address matched in
0.3 ms in the store and 0.1 ms in the plain file; a prefix with the
join back, 27 ms and 6 ms.

### Vector search: vec1

The amalgamation carries SQLite's `vec1` extension (version 0.8,
<https://sqlite.org/vec1>), compiled only with `-DDOLTLITE_VEC1=1`.
**Nothing we ship has it**; the test-only
`//third-party/doltlite:doltlite_vec1` shell does, and the tests are
`vec1_facts_test`, mostly on a plain SQLite file. It builds on an arm64
mac (NEON).

A table is `CREATE VIRTUAL TABLE v USING vec1(embedding, source_id, …)`:
a vector column (a float32 blob, `vec1_from_json('[…]')`) and up to
256 more columns. A query passes the query vector as the hidden column
`cmd` and K as `arg`, either a number or JSON such as
`'{"K":10,"nprobe":8}'`, or else a `LIMIT`. With neither, it is refused.
`rowid` and the hidden `distance` come back nearest first.
`vec1_l2_distance` is the *squared* distance.

A table answers one of three ways. It starts **untrained**: a scan of
every row, exact. `INSERT INTO v(cmd, arg) VALUES ('rebuild',
'{"index":"flat"}')` makes it **flat**: still every row, still exact.
A model from the aggregate `vec1_train(embedding, '{"nbucket":…,
"codesize":…}')`, passed to `rebuild`, makes it **trained**: vectors
split among `nbucket` buckets (IVF), stored as product-quantization
codes, and a query reads only the `nprobe` buckets nearest it (default
5% of them, at least one).

- **A filter on one of the vec1 table's own columns runs before the K
  nearest are chosen.** `=`, `IN`, `<`, `>`, `IS NULL` and the like
  are handed to vec1 (the plan shows `INDEX 5:PA00`), so K rows from
  source `b` come back even when every nearer row is source `a`. Same
  in a doltlite store.
- **A filter on `rowid`, or a join to another table, runs after.**
  vec1 takes no `rowid` constraint into the search, so `rowid IN
  (SELECT doc_id FROM docs WHERE source_id = ?)` and a join on `rowid`
  both filter the K nearest overall, and return nothing in that case.
  A filter that is to cut the search has to be a column of the vec1
  table.
- **Exact ranking over a set found by an ordinary index works**, by
  ordering on the distance instead of asking vec1 for neighbours:
  `SELECT … FROM docs d JOIN v ON v.rowid = d.doc_id WHERE d.source_id
  = ? ORDER BY vec1_l2_distance(?, v.embedding) LIMIT k` searches
  `docs` by its index and reads each vector by rowid. It costs one
  vector read per row of the set.
- **Untrained and flat tables rank by exact distance.**
- **A trained table ranks by the approximate distance and never
  re-ranks**: `distance` is the code's distance, not the vector's, and
  the order can differ from the exact one. The raw vector is still kept,
  so a query can re-rank its candidates itself with `vec1_l2_distance`.
- **A trained table filters only within the buckets it probes.** If the
  rows that pass sit in other buckets, fewer than K come back, none at
  the default `nprobe` in the test. `"nprobe"` set to every bucket
  finds them all; so does `"streaming":1`, which keeps opening the next
  nearest bucket until the `LIMIT` is met.
- **A row inserted after training is indexed with the existing model**
  and found at once, without retraining.
- **Product quantization needs 512 training vectors; buckets alone
  need 4 each.**

### Plain SQLite files and SQLite compatibility

- **Stock `sqlite3` cannot open a `.doltlite_db`**: `file is not a
  database`. Doltlite reads and writes plain SQLite files, though, with
  its default engine.
- **`doltlite_engine=sqlite` makes a new file plain SQLite** — only in
  a `file:` URI, only for a file that is new or empty; an existing
  store keeps its format. Without `file:` the `?…` is part of a literal
  file name. `VACUUM INTO` takes no URI and writes the source's own
  format: a doltlite store's copy is a doltlite file, a plain SQLite
  file's copy is plain.
- **`VACUUM INTO` of a live SQLite file in WAL mode includes the WAL's
  rows**, which is how the SQLite mirrors snapshot a source in use.
- **On a doltlite store `journal_mode` is inert**: any mode is
  accepted and reads back `wal`, and doltlite makes no `-wal` or `-shm`
  sidecar. **A plain SQLite file takes the mode it is asked for**, as
  stock SQLite does: `wal` marks its header WAL, `delete` keeps a
  rollback journal (dolthub/doltlite#3740, fixed in 0.50.16; before
  that a plain file always kept a rollback journal). The run store
  asks for `wal`, because in a rollback journal its readers waited out
  every commit (measured in [`logging.md`](logging.md#one-store)), and
  so do the grid index's file, the inference cache and a step's
  `problems.sqlite`, which are read while they are written; our other
  plain stores ask for `delete`. On a WAL file, doltlite's
  reset (`SQLITE_DBCONFIG_RESET_DATABASE`, then `VACUUM`) waits for
  every other connection to close, where stock SQLite resets with an
  idle one open. `synchronous`
  at anything above `OFF` syncs every commit (upstream
  `doc/doltlite/pragmas.md`).
- **A plain file's WAL is checkpointed by itself**, as stock SQLite
  does, once a commit leaves it past `wal_autocheckpoint` pages (1000).
  The checkpoint runs in the process that commits, so another process
  that holds the file open between reads does not stop it (one inside a
  read holds back the frames it may still read, as in stock SQLite). The `-wal` file keeps its
  largest size, though, which one large transaction sets, until a write
  after a checkpoint finds `journal_size_limit` set, or a `wal_checkpoint
  (TRUNCATE)`; our plain stores in WAL mode (the run store, the grid
  index's file and the inference cache) set it to
  `plain_sqlite::WAL_SIZE_LIMIT_BYTES`, 64 MB. Doltlite 0.51.3 never
  checkpointed by itself
  (dolthub/doltlite#4402): a live root's run store reached 4 GB in eight
  days, and a grid index's `-wal` 4 GB in one re-index.
- **A writer waiting on a plain WAL file gets in between another
  process's transactions**, as with stock SQLite, after about one of
  them. Under 0.51.3 it waited until the other process stopped writing
  altogether.
- **Doltlite reads a WAL another program wrote.** A plain SQLite
  file another program keeps in WAL mode reads through doltlite with
  the rows only its `-wal` holds, so a reader sees what that program
  wrote before any checkpoint. The test reads a pair
  stock SQLite wrote (`scripts/make_doltlite_wal_fixture.py`). A
  shell probe saw a row written while the reader ran, too.
- **`:memory:` works**, commits and diffs included, which is what unit
  tests use.
- **A primary key that is not `INTEGER` is `NOT NULL`**
  (`pragma_table_info` says so, where stock SQLite says nullable), and
  its index is `sqlite_autoindex_<table>_1`.
- **A quoted type name keeps its affinity**, and a quoted `"INTEGER"`
  primary key is still a rowid alias.
- **FTS3/4/5 and R-tree are compiled in**; foreign keys are off unless
  a connection turns them on.
- **Every new file starts with an `Initialize data repository (<id>)`
  commit**, the id 32 hex digits of its own, stamped with the wall
  clock, so two fresh stores differ; match it by prefix;
  `dolt_commit('--date', …)` pins a commit's date. `dolt_log().date`
  has one-second resolution.
- **`dolt_reset('--hard')` restores tracked tables and keeps an untracked
  one; `dolt_clean()` removes it.** That holds at the initialization
  commit too, where the pair leaves `dolt_status` empty (0.50.16 dropped
  `sqlite_sequence` there and `dolt_clean()` then failed).
- **Through sqlx, a NULL read as a bare `String` or `i64` is `""` or
  `0`, not an error.** sqlx's `try_get` skips its type check for a NULL
  and its SQLite decoders return the default, so only an `Option<T>`
  read tells NULL from empty. A nullable column is read as `Option<T>`;
  `scripts/lint_repo.py` check 17 refuses a `try_get(..)` followed by
  `.ok()` or `.unwrap_or(..)`, which hid this and also reads a missing
  column as empty.

## Versions: the storage format, and what each pin brought

Upstream freezes chunk-store format 12 for the DoltLite beta: every
version-12 file stays readable and writable by later version-12 builds,
so a bump that stays on 12 needs no store migration. A file whose
format differs is refused at open (`SQLITE_NOTADB`, "written by an
incompatible doltlite version"). The procedure for a bump is the
repo's `third-party/doltlite/README.md` § "Upgrading doltlite".

What each pin was taken for, newest first:

| version | what it brought us |
|---|---|
| 0.51.16 | a read-only open replays the store without holding its read lock (dolthub/doltlite#5257), so a writer's commit no longer waits for a reader to finish opening a large store. Its PyPI wheel's `import doltlite` checks that it took over the `sqlite3` module and raises `DoltliteLoadError` where it did not, and leaves no marker in the environment on Linux. Three facts moved ([Locks and writers](#locks-and-writers), [Making the `sqlite3` module run on doltlite](#making-the-sqlite3-module-run-on-doltlite)). |
| 0.51.13 | the amalgamation compiles BLAKE3's SIMD kernels itself (dolthub/doltlite#4956), so ours are gone. No fact moved. |
| 0.51.12 | a plain SQLite file in WAL mode is checkpointed by itself (dolthub/doltlite#4402), and a writer waiting on one gets in between another process's transactions; under 0.51.3 the grid index's `-wal` reached 4 GB and a second writer could not open the file. Seven facts moved (each named in its section). |
| 0.51.3 | upstream fixes to concurrent writes, merges and recovery; a `<store>@<commit>` open that finds the store busy waits under the busy timeout. None of our tables has a `DESC` key, so 0.51.0's change to how one is encoded touched no store of ours. Five facts moved. |
| 0.50.16 | upstream fixes to concurrent writes and to recovery after an interrupted `VACUUM` or `dolt_gc()`; a plain SQLite file honours `journal_mode` (dolthub/doltlite#3740). Three facts moved. It does not reuse chunks 0.50.14 or earlier wrote: refilling such a table with the same rows appends about a copy of it once, which `datalib-pipeline compact` takes back. (0.50.17 was passed over: its read lock on a `<store>@<commit>` open gives up after about 100 ms, and our readers open that way.) |
| 0.50.14 | a detached open runs `IN` and `DISTINCT` (dolthub/doltlite#3392), so readers open `<store>@<commit>` directly |
| 0.50.13 | a revision opened by path works on any file name (dolthub/doltlite#3231); an unindexed filter plans as scan + sort |
| 0.50.12 | per-table modules registered on first use; `dolt_at_` and `dolt_history_` seek a text primary key; a ref-moving reader no longer refuses the writer's seals |
| 0.50.10 | a read-only `dolt_status` no longer fails a writer's commit (dolthub/doltlite#2832, our #400) |
| 0.50.0 | the beta, a renumbering of 0.11.57 with no code change; its point is the frozen format |
| 0.11.54–0.11.57 | index corruption fixes in merges and reverts, and `VACUUM INTO` |
| 0.11.53 | large values read from a plain SQLite file no longer collapse onto the first row's bytes (dolthub/doltlite#2327; `hack/doltlite_blob_bug/run.sh` checks it) |
| 0.11.13 | chunk-store format 12 |
| 0.11.4 | the amalgamation builds doltlite, not stock SQLite, so the build is one file |

## Operational notes

### Build doltlite at `-O2`

For contributors: `third-party/doltlite/BUILD.bazel` compiles doltlite
at `-O2` whatever `--compilation_mode` says. At Bazel's `-O0` default a
3.5 GB raw store once took ~60 s to open, past sqlx's 30 s acquire
timeout, against 2.4 s for the upstream CLI. Don't add
`-DSQLITE_DEFAULT_FOREIGN_KEYS=1`: the upstream CLI builds without it,
and a caller that wants foreign keys turns them on after connect (sqlx
does).

### A writer's open discards the working set

`doltlite_raw::open` checks `dolt_status` at every open and, if
non-empty, runs `dolt_reset --hard` and then `dolt_clean()`, before
applying any DDL. Both halves are needed, and they split the way git's
do: reset restores the tracked tables and leaves an untracked one
alone, clean takes the untracked one. A writer that died after a
`CREATE TABLE` and before its first commit leaves exactly that. Every
commit is `-Am`, so anything left dirty here would be committed with
the schema commit a moment later; that is why the untracked tables go too.

The rows it throws away were written after the last seal and never
committed, so no reader — every reader pins a commit — was ever
promised them. Keeping them would have meant committing a state the
writer never chose to commit: an entity row whose blobs never arrived, half
a channel. The next run owes them again.

The other thing a dead writer can leave is a `dolt_commit` on its own
branch that it never published: the kill landed between `commit_run`'s
two halves. The run made that commit as the first half of a seal, so
`open` publishes it to `main` rather than discarding it.
`doltlite_two_process_test` kills a writer at each of the three points
— inside the transaction, after its SQL commit, after its `dolt_commit`
— and reads what the next open makes of each.

`commit_run` is tolerant of "nothing to commit, working tree clean": a
run that fetched nothing new leaves the working set clean.

If the `discard_dirty_working_tree` warning shows up in the run log
often, something is crashing between seals. Look upstream for the
cause (network timeout, panic, OOM, etc.).

## When not to use the CLI

- **Writably, on a store a sync may write.** Every writer Datalib runs
  takes the store's writer lock; the CLI takes none, so a writable CLI
  session is exactly the second writer that lock exists to keep out.
- **For routine reads from a program.** Open the file through sqlx, or
  from Python through `imbue-datalib-reader`
  ([Reading a store from Python](#reading-a-store-from-python)); the
  CLI is for ad-hoc inspection.
- **To "fix" a store a writer left half-written.** The next writer's `open` discards the
  uncommitted state itself. Only reach for `dolt_reset` /
  `dolt_checkout` against a copy of the file, never against the live
  one.

## Not yet measured

Claims that were true on an older doltlite, or seen only in a shell
probe, and that nothing in the tree checks:

- **Two writers, each on a branch of its own, through `commit_run`.**
  Needs a harness role that seals on a named branch.
- **An open reader after a peer's `dolt_gc()`.** A shell probe saw an
  open read-only connection stay on the pre-gc state for good, even
  across transactions. Nothing runs gc on a store a reader holds open,
  but confirm through sqlx before relying on either answer.
- **How long a large store takes to open while it is being written.**
  On a real library during a sync, with a 1–5 GB render store, the
  first statement on each reopen took 1.1–2.8 s on 0.51.13, when the
  open held the read lock through its replay, so the reopens and the
  writer's commits waited on each other; how much of the time was
  waiting is not known. On 0.51.16 the open holds the lock only to find
  where the log ends, and a synthetic 2.6 GB store opens in about 2 ms. The
  Manage counts skip a running step's stores on the strength of the
  first number (`datalib/backend/problem_mutes/README.md`).
- **Full-size numbers.** The 1.3 GB read-transaction measurement and
  the multi-GB open time were taken on 0.50.3 and earlier against real
  stores, and re-checked only on synthetic ones since. A 197 MB store
  opens in 0.01 s on the shipped build, and a synthetic 2.6 GB one (one
  table, 15 million rows in 300 commits, its writer still open) in
  about 2 ms on 0.51.13 and 0.51.16 alike: a writer saves a checkpoint
  every 8 MB of log, which keeps the replay short. Whether a real
  store's open grows with its size is not known.
