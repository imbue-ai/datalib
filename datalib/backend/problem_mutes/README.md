# Muting a problem row

A **problem** is one row saying what a step could not fully do to one
record (`datalib/backend/problems/`, and `etl/README.md` §"Problems stay
in the step that found them"). Many are true and cannot be fixed: a
corrupt PDF, a date written in a form nobody can parse, a file no source
reads. Counted toward the Dashboard's "Needs you" and the Manage row's
count for as long as they hold, they would keep "Needs you" from ever
emptying and hide a problem that does need someone (an expired
sign-in, a failed fetch) among them.

So a person can **mute** a problem row they have seen. In the problems
grid (the one "Review" and a Manage row's count open) they select rows,
right-click, and pick **Mute**; **Unmute** undoes it.

## What a mute does

- **The row stays.** It is still in the problems grid, faded, with a
  MUTED chip whose hover says who muted it and when, and still in the
  document's banner, marked muted. Nothing is hidden for good.
  `muted:no` (or `-muted:yes`) in the grid's search bar leaves the
  muted rows out; `muted:yes` shows only them.
- **It counts toward nothing.** It is left out of the count of the step
  that found it, so out of the Manage row and the group's sum. A source whose
  only problems are muted shows no count, and drops off "Needs you",
  which reads those counts (`needsYou` in `ui/src/cards/dashboard.ts`).
- **It lasts until the problem changes.** A mute is kept by the problem's
  id, which `datalib_id::problem_id` mints from what names the problem —
  the source, the stage, the record, the field, the reason, the rule —
  and never from its sample or its stamps. A run that finds the same
  problem again mints the same id, so the mute holds across syncs; a
  problem that changes into another (a different reason, another field)
  is a new id, and comes back unmuted.
- **It outlives the data.** A reset, "clear and redownload" or deleting
  a source rebuilds the problems, not the mutes: the store is under
  `datalib_curated/`, which nothing rebuilds (`docs/dev/app_stores.md`).
  A problem found again after a redownload has the same id and is still
  muted.

Muting a whole kind (every "file no feed reads" from one source) and a
mute that expires are not built.

## Where a mute lives, and who writes it

`<data_root>/datalib_curated/datalib_problem_mutes/mutes.doltlite_db`,
one table, `mutes`: the problem's id, who muted it (`decided_how`,
`manual` or `agent`, with the agent's name), and when (`muted_at_utc` and
`tz_offset`). The file is made by the first mute.

Its **one writer is the `unified_grid_and_search_index` applet**, which serves
the problems grid: `POST /problems/mute` there takes
`{"problem_uuids": […], "muted": true|false, "agent": "…"?}` and commits
each call. That applet is the one the app cannot run without, and the
one that already reads the problems, so the route sits beside the rows
it changes. It opens the store with `doltlite_raw::open_curated`, as the
contacts applet opens its store, climbing `datalib_problem_mutes::LADDER`,
and holds it, with the file's writer
lock, from its first mute (or its first read of a store an earlier run
made) for its life. `datalib-http` only reads it, at `main`'s head
(`read_published`), and refuses a store whose `_datalib_meta` records
another shape than `datalib_problem_mutes::shape()`; until the applet's
open climbs it, the Manage counts are not drawn.

## How a count is made, and why it is the list it opens

A red or yellow number on a Manage row is **the rows the problems grid
shows when it is double-clicked**, and nothing else. Both come from one
place, `datalib_problem_mutes`:

1. `datalib-http` reads the ids the mutes store has published, read-only
   at `main`'s head (`read_published`).
2. It counts every step's error and warning rows where its step keeps
   them, by whose each is and whether its id is muted: one
   `COUNT … GROUP BY` over each store's `problems`, the muted ids bound
   as one JSON array, so no row is read
   (`datalib_step_problems::counts_of_steps_but_writing`, summed by
   `count_tallies` over `counts`). A store is counted again only once
   its file has moved or the mutes have changed. Whose a row is, is `datalib_problems::CountedBy`: a
   fetch-stage row is the source's `ingest` step's, a `time_series` row
   its `render_time_series` step's, an `occurrences` row its
   `render_occurrences` step's, the index's own row about a render
   store it could not read is `unified_grid_and_search_index`'s, and every other row is
   the source's `render_markdown` step's. An `info` row is in no count.
   While a step is running, its `.doltlite_db` stores are not opened:
   a store being written changes at every seal, so every refresh would
   reopen it, and reopening a large store during a sync has taken
   seconds (`docs/dev/doltlite.md` §"Not yet measured"). The open does
   not hold up the writer's `COMMIT` (§"Locks and writers" there); what
   it costs is the refresh's time. Its count is then the
   whole-store `problems{severity=…}` it last reported in this run (a
   download sends it at each seal, a render at each checkpoint) less
   the rows of it that the last count found muted; before its first
   report this run, what that last count found. A plain `.sqlite`
   file is counted as usual. Once the step has ended, its stores are
   counted again (`count_steps`; the loop's `steps.state` says which
   steps are running).
3. The row's number is the unmuted rows; the muted ones are said on
   hover. With the number the row carries `problems_query`, the grid's
   query for exactly those rows (`query`, and `group_query` for a
   group), which "Review" and a double-click open. The search bar has
   no `OR`, so the render's query is the source's rows less the other
   steps' stages (`-stage:fetch -stage:time_series -stage:occurrences`),
   and a source group's is the source's rows less the stages of the
   steps it lacks.

A muted problem that was fixed is no longer in its step's store, so it
counts nothing. The count reads the stores, and the list reads the grid
index's copy of them, which the `unified_grid_and_search_index` step
makes at the end of each run (`etl/README.md` §"Problems stay in the
step that found them"). Once the index has run since a step last
sealed, the two hold the same rows, and the number is the rows the list
shows. `//datalib/backend/applets` checks it: for every counter over
rows of every stage and severity, the number is the rows its query
lists once the index has copied them. Until the index runs again, a
step's number can count rows the list does not show yet, and the other
way round.

What is not a row is not in those numbers. A step's process that
failed and was started again in the same run, and the count of a step
that writes no problem rows (a package's own program), are a grey
number beside them, and a double-click on that opens the step's log. The time-series and
calendar-occurrence renders write rows in their own stores, read like
any other step's (`etl/README.md` §"Problems stay in the step that found
them").

So `datalib-http` reads the mutes store and every step's `problems`,
each read-only, and holds none of them. The Manage rows and every chip
(`POST /api/entities`) ask for these counts on each refresh, often at
the same moment; a caller that asks while a read is being made waits
for it and takes it, so one refresh is one read.

While a step runs, its number and the list a double-click opens can
differ: a mute made during the run is taken off the number only once
the step ends, since its stores are not counted again until then, and
the list shows that step's rows as the index last copied them.

A mute is a commit to a store under `datalib_curated/`, which the app's
watch reports as `curated`; that, and the index moving, make the Manage
rows and an open problems grid read again.
