# Whether two stores hold the same thing

One answer, for every test that asks:

| test | compares |
|---|---|
| `//datalib/backend/dag:manual_e2e_live_sync_golden` (the live bake) | each raw store before a reset and after the re-download; its `problems` across an unchanged second sync |
| `//datalib/backend/dag:sample_upgrade_test` | a sample library a release published, synced by this build, with the same library this build makes from nothing ([`sample_library.md`](../../../docs/user/sample_library.md)) |

## A doltlite store: `content`

`content_drift` runs doltlite's own diff over a store's **content
tables**: every table but the `*_bookkeeping` sidecars and
`NON_CONTENT_TABLES`, which hold what a sync records about itself (its
runs, cursors and scans, the raw commit each document was rendered
from). Every column is compared, `payload` through `json()`, except:

- `KNOWN_STAMP_LEAKS`, a stamp a store mints inside a content row, kept
  as a list of named exceptions whose goal is to be empty;
- `volatile::COMMIT_COLUMNS`, a doltlite commit hash of another store,
  which differs between any two runs whatever the content.

`left_out_upstream` passes over one more thing, and only for the bake,
which compares two downloads: a row Google left out of one answer, a
Drive file's first revision (`UPSTREAM_LEAVES_OUT`). Such a row may be
there or missing; one that changed is still a finding.

It finds a table one side has and the other does not, and for each
table the rows added, removed and modified, the columns that moved and
one example (`Drift`). `table_drift` does the same for one table and
passes over the columns the caller names, which the upgrade test uses
for `problems` and their wall-clock stamps; `keys_moved` names each row
of a table that moved, by a key, which the bake uses for `problems`.
`rows_moved` reads what each row of one table held at the first commit
and of another at the second, by an expression over each side's columns
(`json(payload)`, or `json_array(id, etag)` against `json_array(id,
version)` where the rung renamed a column too), which the upgrade test
compares for a table a rung renamed (its `RENAMED`).

The two commits may be of one file, compared there, or of two: a diff
resolves a commit only in its own chunk store, so both files are
fetched as `file://` remotes into an empty scratch store and compared
there (`dirtree_diff::store::unify`, and `dirtree_diff/README.md`
§"Can doltlite's prolly diff work across two separate files?"). Neither
is opened for writing.

## A plain SQLite file: `plain`, `grid_index`

`plain::view` reads every table as `store_dump` does, with the stamps a
sync mints redacted (`volatile`): the same redaction the bake's goldens
use. `plain::differences` names each table of two views that differs.

The grid index numbers its rows, values, contact records and searched
documents in the order it loads them, so two indexes of one library
agree on everything but those numbers. `grid_index::view` reads each
numbered table with its own number left out and every number it refers
to replaced by what it stands for (a row's uuid, a value's text, a
record's source and key). Each of the index's tables is in exactly one
of its lists (read as it stands, numbered, SQLite's full-text tables,
or bookkeeping); a table in none is refused, so a new one is placed
before it is compared.
