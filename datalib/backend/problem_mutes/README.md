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

- **The row stays.** It is still in the problems grid and the document's
  banner, marked muted. `muted:no` in the grid's search bar leaves the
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
  a source rebuilds the problems, not the mutes, which are a curated
  store ([`app_stores.md`](../../../docs/dev/app_stores.md#the-curated-stores)).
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
and holds it, with the file's writer lock, for its life. A store an
earlier run made is opened when the applet starts, before it tells the
gateway it is ready, so an upgrade brings the store to this build's shape
as soon as the server has started its applets; a root with no store gets
one at its first mute. `datalib-http` only reads it, at `main`'s head
(`read_published`), and refuses a store whose `_datalib_meta` records
another shape than `datalib_problem_mutes::shape()`. Until the applet's
open climbs it, or if that open fails, the Manage counts are not drawn,
and the server logs `could not count the problems in the index`.

## How a count is made, and why it is the list it opens

A red or yellow number on a Manage row is **the rows the problems grid
shows when it is double-clicked**, and nothing else. Both come from
`datalib_problem_mutes`:

1. `datalib-http` reads the published mutes (`read_published`) and
   counts each step's error and warning rows where the step keeps
   them: one `COUNT … GROUP BY` over each store's `problems`, the muted
   ids bound as one JSON array, so no row is read
   (`datalib_step_problems::counts_of_steps_but_writing`, summed by
   `count_tallies`). A store is counted again only once its file or the
   mutes have moved. Which step a row counts toward, by its stage, is
   `datalib_problems::CountedBy`. An `info` row is in no count.
2. The row's number is the unmuted rows; the muted ones are said on
   hover. The row also carries `problems_query`, the grid's query for
   exactly those rows (`query`, and `group_query` for a group), which
   "Review" and a double-click open. The search bar has no `OR`, so a
   query is the source's rows less the stages of the steps it is not
   about (`-stage:fetch -stage:time_series -stage:occurrences` for the
   render).

**A running step's `.doltlite_db` stores are not opened** (a plain
`.sqlite` is): reopening a large store at every seal has taken seconds
(`docs/dev/plans/doltlite_unmeasured.md`). Its count is the
`problems{severity=…}` it last reported this run less the rows the last
count found muted (before its first report, the last count). Its stores
are counted again once it ends (`count_steps`, by the loop's
`steps.state`), so a mute made meanwhile comes off the number only then.

The list reads the grid index's copy of the rows, made at the end of
each run (`etl/README.md` §"Problems stay in the step that found
them"), so it can differ from the count until the index has run since a
step last sealed. `//datalib/backend/applets` checks, for every counter
over rows of every stage and severity, that the number is the rows its
query lists.

A process that failed and was started again in the same run, and the
count of a step that writes no problem rows (a package's own program),
are not rows: they are a grey number beside the others.

The Manage rows and every chip (`POST /api/entities`) ask for the
counts on each refresh; one that asks while a read is under way takes
that read. A mute is a commit, which the app's watch reports as
`curated`; that, and the index moving, make the Manage rows and an open
problems grid read again.
