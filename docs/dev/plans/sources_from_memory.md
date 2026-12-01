# The Manage rows are held in memory and rebuilt only when their inputs move

*Proposal (2026-11-27), rewritten 2026-12-01. Built from the first
version, in #2069: every move of `system/supervisor.sqlite` is announced
as `pass_changed`; a busy group's Status names its step and counts its
steps ("Running: Download · 1/3 complete", `manage/group.rs`); and the
server names an ingest step "Download" or "Import"
(`manage/ingest_word.rs`). Nothing else is built. The rewrite follows
three things that happened since: chips now draw every source's and
step's status (#2132), the Library tree is taking over the Sources card
([`library_tree.md`](library_tree.md)), and the runner redesign is
replacing what the run store records (#2085 and #2090, open on
2026-12-01; [`decoupling_followups.md`](decoupling_followups.md) §10).
The timings below were measured on 2026-11-27, before #2085; they are
to be measured again once it lands. Facts about the tree were read on
2026-12-01; check one before relying on it.*

## The problem

`datalib-http` answers two requests with the Manage rows, one row per
group, step and applet:

1. `GET /api/manage/rows`, which the Sources table and six other
   readers fetch whole (listed below).
2. `POST /api/entities`, which every source and step chip asks through
   (`cards/entities.ts`), a batch of names at a time. It builds the
   whole table to answer a few of them (`manage/mod.rs`,
   `post_entities`).

**Every answer is built from scratch.** Both run `manage_rows`
(`http/src/manage/mod.rs`), which reads every input again on each call:

- the loop's store (`system/supervisor.sqlite`);
- the run store (`system/runs/runs.sqlite`): the run in flight, and
  the newest value of each metric for Items, Modal spend, owed records
  and problems (`dag_snapshot` in `http/src/lib.rs`);
- every step's problems, from the step's own stores and the mutes
  store (`datalib_problem_mutes::counts`);
- the config, parsed twice;
- the requests its steps name, one lookup each.

Then it joins them. On one real library (21 sources, 88 steps, a 400 MB
run store), on 2026-11-27:

| part | time |
|---|---|
| the loop's store | 1–6 ms |
| requests | 0–19 ms |
| joining the rows | 2–6 ms |
| the run store's metrics (Problems, Items, Modal spend, owed) | up to 1.2 s |
| the run store's progress for the run in flight | up to 1.9 s |

A slow answer took 1.1–2.5 s, nearly all of it in the run store. Its
slowest statements were `runs.list_metrics_of_run`,
`runs.newest_metric_per_series_by_name` (five times per answer),
`runs.count_problem_lines_per_step` and `runs.metric_history_since`.

**Each change is paid for several times.** A write to the loop's store,
and most writes to the run store, send a `manage.rows` frame on
`/api/sync/stream`, at most one a second. A write to the run log is one
of them (`watch.rs`, `StorePart::RunLog`). Each reader then asks on its
own:

- `GET /api/manage/rows`: the Sources table (`sourcesCardModel.ts`), a
  source's card (`SourceCard.ce.vue`), the dashboard
  (`useDashboard.ts`), a chip's menu (`chipActions.ts`), the Perseus
  view, the sync pill (`SyncProgressChrome.vue`) and the upgrade's
  re-run rows (`upgradeRows.ts`, every 5 s and on each `dag` frame).
- `POST /api/entities`: every chip, wherever it is drawn: the grid,
  documents, the Library tree, the person card, the log panel and the
  search box. #2120 holds these to one rebuild every 5 s, so a chip's
  status can trail the Sources table by up to 5 s.

**Three smaller problems come with it:**

1. **A failed read comes back as less.** A problem count that cannot be
   read draws no counts (`problem_rows`, logged as a warning). A prepare
   pass that cannot be read reads as none (`get_config`). An unreadable
   config reads as empty text.
2. **Facts from the loop's store travel on other endpoints.**
   `/api/config` carries the steps left to re-run (`upgrade.rerender`,
   `rerun_offer`), read from the loop's store; #2069 made the page fetch
   it again on every move of that store, which is the stopgap step 6
   removes. `library-summary.json` is written as a side effect of the
   GET (`summary::record`), so it only moves while something asks for
   the rows.
3. **The browser works out what the server already knows.** It parses
   the TOML itself to count sources, and `emptyTableDiagnosis`
   (`config/sourceSteps.ts`) exists only because that count can
   disagree with the server's.

## What changed since the first version

1. **The rows are read far more widely.** The first version was about
   the Sources page. Every source and step chip now draws its status and
   problem counts from its row (#2132), and the Library tree draws its
   source and step nodes as chips. The Library tree plan says the
   Sources table stays only until the tree shows what people read it
   for; then it is the pane of *Manage › Sources* and nothing else. So
   the readers that matter most are the chips, not the Sources card.
2. **The runner redesign replaces the run store's runs.** #2085 records
   history per invocation (one process of one step) and per request (one
   sync someone asked for), instead of per run (a stretch the loop was
   busy). It removes `current_run` from the loop's record and writes new
   tables to the run store (`invocations`, `invocation_metrics`,
   `invocation_metric_samples`), with new write counters
   (`StorePart::Invocations`, `InvocationLog`). The first version's
   plan for re-reading only the metrics of the run in flight is written
   against tables #2085 stops writing, so it is dropped here, to be
   designed against what #2085 leaves.
3. **#2090 records how each step ended for each request**, in
   `request_steps` in `system/supervisor.sqlite`, written when the
   request closes.

## The design

**The server keeps the rows in memory and rebuilds them when an input
moves; nothing else builds them.** The watcher (`http/src/watch.rs`)
already learns when each input moves:

- the loop's store, from its announcements;
- the run store, from its write counter for each part
  (`datalib_runs::versions`, `StorePart`);
- the config file;
- a commit to `datalib_curated/` (the problem mutes);
- the disk-usage sampler.

Today it turns those into frames, and each reader rebuilds the rows for
itself. Instead, the watcher hands each move to one owner of the rows,
`ManageTable`, kept in `AppState`. The owner reads again only the input
that moved, joins the rows again (`Snapshot::rows`, already pure, 2–6
ms), and serializes them once. If the bytes differ from what it holds,
it keeps them with a new version and one `manage.rows` frame goes out;
if not, no frame goes out, so a log line that changes nothing on the
rows wakes no reader. `GET /api/manage/rows` returns the held bytes and
runs no SQL.

Which run-store reads the owner makes, and on which counter, is decided
after #2085 lands and is measured (step 3 of the order of work). Two
things decide it:

- **How the newest value per step is found.** #2085 keeps the newest
  value of each series per invocation (`invocation_metrics`), but
  "newest per step" is still a search across every invocation the store
  keeps, plus the runs an older build left. That may or may not be
  cheaper than today's `runs.newest_metric_per_series_by_name`.
- **How often each counter moves during a sync.** If the metrics
  counter moves on every progress tick, even a cheap read of it may
  want its own once-a-second limit.

**A failed read keeps the last good value, and says so.** Each input
holds its last good value and its last error. The response gains
`stale: [{input, error, since}]`, and the screens that draw the rows
name it in a banner. This replaces the three silent defaults above.

### One copy of the rows in the browser

`cards/entities.ts` already holds what chips draw, keyed by name. It
becomes the one copy of the rows: one subscription to `manage.rows`, one
`GET /api/manage/rows` per frame, and the version it last drew. Every
reader in the list above takes its rows from it, and a chip resolves a
`datalib:group/…` or `datalib:step/…` name against the same rows. So:

- `POST /api/entities`, its batching and #2120's 5 s limit go; a chip
  and the Sources table always show the same thing at the same moment;
- the seven `fetchManageRows` callers, each with its own guard against
  an older answer landing after a newer one, go.

### The facts the loop's store holds go on the rows

- **"Needs re-run" is a row status**, read from the step's row in the
  loop's store like every other status. The upgrade's pill and its rows
  read it from the one copy. `/api/config`'s `upgrade.rerender`,
  `rerun_offer` and `pass.ts`'s `rerenderSources` go, and so does
  #2069's announcement of every move as `pass_changed`.
- **`library-summary.json` is written when the rows are rebuilt**, not
  when someone fetches them.
- **The source count comes from the server.** The browser's TOML parse
  and `emptyTableDiagnosis` go.

### A busy group's count after #2085

The count in "Running: Download · 1/3 complete" is worked out today
from `CurrentRun.states` (`manage/mod.rs`, `group::InSync`), which #2085
deletes. Whoever merges `main` into #2085 has to say it another way.
What it should mean: of the group's steps that are on and that an open
request reaches, how many have finished their part in it.

- **With #2090**, that is a read of `request_steps`: a step has finished
  its part once the request's row for it holds how it ended.
- **With #2085 alone**, a step counts if it names an open request
  (`StepRow::requests`) or its last invocation served one; it has
  finished once that invocation has ended and the step names no open
  request.

The label's tests (`group.rs`, `manage_rows.rs` and the paused-sync
test in `data-sources-sync.spec.ts`) say what it should read; only how
the count is worked out changes.

## What goes

- `POST /api/entities`, `post_entities`, `entity_view`, and the fetch,
  batching and 5 s limit in `entities.ts`.
- `fetchManageRows` in seven readers, each with its own guard against
  an older answer.
- `/api/config`'s `upgrade.rerender`, `rerun_offer`, `pass.ts`'s
  `rerenderSources`, and #2069's `pass_changed` on every move of the
  loop's store.
- The run-store reads `dag_snapshot` makes on every request. `/api/dag`
  answers from the held rows too.
- The three silent defaults listed under the problem.
- `summary::record` on the GET path.
- The browser's TOML parse for the source count, and
  `emptyTableDiagnosis`.
- `StorePart::RunLog → ManageRows` in `watch.rs` (or its successor
  after #2085): the owner decides whether a log line moved the rows.

## What stays

- **`Snapshot::rows`** and the pure status functions (`step_status`,
  `group_status`, the queue cells). The owner calls them as
  `manage_rows` does now.
- **The column spec**, which declares the columns the UI draws.
- **The watcher's pipeline and its throttle.** The owner sits between
  working out which tables moved and sending the frames.
- **`POST /api/manage/rows/refresh`**, whose one job is to measure the
  disk now. It then answers from the held rows like the GET.

## Order of work

Done in #2069: announcing every move of the loop's store; a busy
group's step and count; the Download and Import names.

1. **Make the busy label fit the Status column.** In the TNG library,
   one second into "Sync everything", the longer labels ("Queued:
   Semantic indexing · 2/3 complete") were cut off at the column's
   edge, and the time and the queue after them were pushed out of view.
   Shorten the label, widen the column, or both, and look at it in
   `//datalib:dev_tng`. Stands alone.
2. **When `main` is merged into #2085: the busy count** is worked out
   as §"A busy group's count after #2085" says. It belongs to that PR,
   since that PR deletes what the count reads.
3. **Measure, once #2085 has landed.** On a `cp -c` clone of a real
   library, during a sync: how long `manage_rows` takes and which
   statements cost it, how often each run-store counter moves, and how
   many `/api/manage/rows` and `/api/entities` the server answers a
   minute. This settles §"The design"'s two open points and the
   questions below.
4. **The owner on the server.** `ManageTable` holds the inputs and the
   serialized rows; the GET, `/api/dag` and the refresh POST answer from
   it; the silent defaults become `stale`. Tests: a GET after nothing
   moved runs no statement (the `sql_work` counters can show it); each
   move reads only its own input.
5. **One copy in the browser**, in `entities.ts`, and every reader takes
   its rows from it. Delete `POST /api/entities` and the 5 s limit.
6. **The loop's facts on the rows**: needs re-run, the summary file, the
   source count. Delete `rerender`, `rerun_offer` and the `pass_changed`
   stopgap.
7. **Measure again**, as in step 3, and write the numbers here.

## Questions to answer before step 4

- **Does `runs.count_problem_lines_per_step` (about 180 ms) belong in
  the rows at all?** It counts the warning and error lines in the run
  log per step. That count could be a metric the runner writes as it
  logs.
- **Should the held rows be pushed on the stream instead of fetched?**
  The stream carries no payloads today (`watch.rs`, `RootEvent`), and a
  fetch of held bytes is cheap, so the plan keeps fetching.

## What a person notices

- The Sources table, and *Manage › Sources* once the tree has it,
  opens at once, because nothing is read to open it.
- A chip shows the same status as the Sources table at the same
  moment, instead of up to 5 s behind it.
- During a sync the app stops re-reading the same data several times a
  second; the server rebuilds the rows about once a second at most.
- A store that cannot be read is named in a banner, instead of a row
  showing no counts or "Never run".
- The "to re-run" pill and the upgrade's rows read the same rows as
  everything else.
