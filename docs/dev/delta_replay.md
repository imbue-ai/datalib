# Checking incremental renders and the index against full ones

A render step and the index step each redo only what changed. When that
goes wrong nothing fails: a page keeps an old value, or stays after its
rows are gone, until something renders the whole source again. A new
`render_version` does that, so a library whose renderers change often
hides these bugs.

`scripts/delta_replay.py` looks for them in a real library. It takes the
source through many states, runs the incremental step at each, runs the
same step from nothing at the same state, and compares the two stores.
They should hold the same rows.

`render_contract_test` and the engine's own tests
([`etl/organize`](../../datalib/backend/etl/organize/README.md)) do the same
in CI, on small libraries. This is for the shapes only a real library has.

## Running it

Work on a copy, never on a library an app has open. The tool only reads
the copy, and writes everything under `--work`:

```sh
cp -cR ~/datalib/mine ~/datalib/replay/root
bazelisk build -c opt //datalib/backend/datalib_step //third-party/doltlite:doltlite
scripts/delta_replay.py render ~/datalib/replay/root --work ~/datalib/replay/run
scripts/delta_replay.py index  ~/datalib/replay/root --work ~/datalib/replay/run
```

`--only <source> …` narrows it, and `--checkpoints N` makes a full
render at N commits of each source where the default makes one at every
commit that brought new content. A finished source is read back, not run
again, so delete its directory under `--work` after building a new step
binary.

The work directory holds the library's own data. Keep it, and the row
keys in the report, out of the repo and off GitHub.

## What it does

1. **Bring the raw history to one shape.** Each raw commit is checked out
   and given the step's own `--prepare`, which runs the migration ladder.
   The results are written as one line of commits, the branch `migrated`
   of `<source>/timeline`. A commit that will not migrate is reported.
2. **Render it both ways.** One store is rendered at each commit from the
   cursor the last run left; the other is reset before every run.
3. **Compare.** `compare-<order>.doltlite_db` holds both histories, as the
   branches `computed_from_delta` and `computed_from_full`. Two equal
   tables have one hash, so only a table that differs is diffed.

`index` does the same with the render commits as its input. The index
numbers its rows in the order it met them, so both indexes are first
copied into a doltlite store as rows keyed by uuid, with a hash of the
words each full-text index holds for each thing.

## Choosing the states

Upstream mostly adds, so replaying history as it happened tests few
removals. `--order` picks how the incremental runs go through it:

| order | what each run covers |
|---|---|
| `forward` | one commit, as it happened |
| `strides` | one to five commits at once |
| `backward` | one commit undone, so whatever was added is taken away |
| `shuffled` | a jump between two commits, a large mixed change |
| `found` | the library's own render store, brought up to date once |

`mutate` makes states the source never had: for each raw table it deletes
some rows, then gives others another row's value for each column and
each field of the payload, and goes there and back.
`index --order mutated` then feeds those renders to the index.

A mutation can make rows that no source would send, such as an
attachment whose id and name disagree. Before calling a difference a
bug, say which upstream change would cause it.

## Reading a difference

`report` prints every difference again. Then ask doltlite for the rows:

```sh
datalib-doltlite -readonly compare-forward.doltlite_db \
  "SELECT * FROM dolt_diff_node_renders('<delta commit>', '<full commit>')"
```

The commits are in `pairs` in `compare-<order>.json`, and
`dolt_patch('<delta commit>', '<full commit>')` lists every difference in
every table as SQL.

These differ in two right stores and are left out:

- the cursor's stamp and commit;
- when a problem was first found, which only the incremental store knows;
- a node whose unit failed to build (`organize_problems`): the
  incremental store kept the last good one, and says so on it.

## What it cannot see

- **A bug both ways share.** The index's `orphans` table checks a few
  things that must hold of any tree: every parent exists, no node is
  under itself, every document named is there.
- **An upgrade.** Every commit is in this build's shape, so a cursor from
  before a schema change is never diffed across it.
- **A source that never changed.** Equal means little where every state
  rendered the same; count the documents that moved.
- **A field the diff ignores, under `mutate`.** It leaves the
  `_bookkeeping` tables alone, so a page that shows a volatile field is
  caught going stale only by the source's own history.
- `embed`, and the two outputs made whole on every run (the time series
  and the occurrences).
