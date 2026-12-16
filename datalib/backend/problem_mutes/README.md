# Muting a problem

A **problem** is a node saying what a step could not fully do to one
record, filed under what it is about (`etl/README.md` §"Problems stay in
the step that found them"). Many are true and cannot be fixed: a
corrupt PDF, a date written in a form nobody can parse, a file no source
reads. Counted toward the Dashboard's "Needs you" and the Manage row's
count for as long as they hold, they would keep "Needs you" from ever
emptying and hide a problem that does need someone (an expired
sign-in, a failed fetch) among them.

So a person can **mute** a problem they have seen. In any search's table
("Review" and a Manage row's count open one listing problems) they select
problems, right-click, and pick **Mute**; **Unmute** undoes it.

## What a mute does

- **The problem stays.** A search still finds it and the document's
  banner still lists it, both faded. `muted:no` leaves the muted ones
  out; `muted:yes` finds only them. Anything that is no problem is in
  neither.
- **It counts toward nothing**: not its source, not the step that found
  it. A source whose only problems are muted shows no count, and drops
  off "Needs you", which reads those counts (`needsYou` in
  `ui/src/cards/dashboard.ts`).
- **It lasts until the problem changes.** A mute is kept by the uuid of
  the problem's node, minted (`datalib_id::problem_node_id`) from the
  problem's id, and that from what names the problem — the source, the
  stage, the record, the field, the reason, the rule — and never from its
  message or its stamps. A run that finds the same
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
one table, `mutes`: the problem's node, who muted it (`decided_how`,
`manual` or `agent`, with the agent's name), and when (`muted_at_utc` and
`tz_offset`). The file is made by the first mute.

Its **one writer is the `unified_grid_and_search_index` applet**, which serves
the search: `POST /problems/mute` there takes
`{"uuids": […], "muted": true|false, "agent": "…"?}` and commits each
call. It opens the store with `doltlite_raw::open_curated`, climbing
`datalib_problem_mutes::LADDER`, and holds it, with the file's writer
lock, for its life. A store an earlier run made is opened when the applet
starts, before it tells the gateway it is ready, so an upgrade brings the
store to this build's shape as soon as the server has started its
applets; a root with no store gets one at its first mute. A search from
the command line (`datalib-applet search`) only reads it, at `main`'s
head (`read_published`), and refuses a store whose `_datalib_meta`
records another shape than `datalib_problem_mutes::shape()`.

## How a count is made, and why it is the list it opens

A red or yellow number is **how many problems a search finds**, and
double-clicking it opens that search (`ui/src/cards/problems.ts`):

- on a source, `kind:Problem source:<its id> muted:no`: the problems in
  its data, whichever step found them;
- on a step, `kind:Problem step:<its id> muted:no`: the problems it found.

The UI asks `GET /search/groups` once for how many problems each source,
step and severity has, and adds them up for every row and chip; a second
ask, for the muted ones, is what the hover says. The applet turns a
`muted:` term into the uuids its store holds
(`applets/src/unified_grid_and_search_index/mutes.rs`), so every search
takes it. `every_count_is_the_problems_its_search_lists` there checks
that each number is the rows its search lists.

The nodes are the index's, so both the number and the list are as of the
last time the index ran: a problem a download finds is counted once its
render, and then the index, have read it. A mute is a commit to a store
under `datalib_curated/`, which the app's watch reports as `curated`; that,
and the index moving, make the counts and every open search read again.

What is no problem is in neither. A step's process that failed and was
started again in the same run is a grey number beside them, counted from
the run's metrics (`http/src/manage/problems.rs`).
