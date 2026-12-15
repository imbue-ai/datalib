# `datalib-pipeline` — the runner

Reads a `config.toml`, builds a DAG from it, and runs the steps. This file
holds the rules you cannot recover by reading the code; the contract a
step author needs is
[`docs/dev/step_protocol.md`](../../../docs/dev/step_protocol.md). A
step that *discovers* downstream work (a fan-out per conversation, say)
does it inside one step rather than adding steps: the graph changes only
when the config does (§"What the loop runs, and what makes a step
stale").

**The runner knows no program by name.** Everything it does with a step
follows from that step's config entry and from facts every step has,
never from which program the step runs. `datalib-step`,
the step program Datalib ships, is one program among others: a Datalib
config spells out in its own entries what the runner should do with it
(its `reads`, its `locks`, the verbs its `[[programs]]` entry lists).

## A step is an id and a command

A `[[steps]]` entry's `id` is the tree the step writes, the key its
state is recorded under, and what another step's `inputs` name. Its
`command` is required: the program the step runs and every argument it
needs, split shell-style. A step's id never changes; renaming it is a
new step, with a new tree.

The id's first `/`-separated part is the step's **group**. A
`[[groups]]` entry with that id is the container a person thinks of as
one thing — "Work Slack" — with an `id`, a `name`, and optionally a
`type` and a `description`. A step whose first part names no
`[[groups]]` entry is a step outside any group. A group is used for
these things only:

- the Manage screen files the group's steps under it, and labels them
  with its `name`;
- `POST /api/requests` opens one request per group its roots belong to,
  so each source's sync has a Stop of its own (§"The record");
- a purge deletes the tree of a group the config no longer names
  (§"Resets and purges");
- a group whose entry is dropped drops every step under it
  (§"Diagnostics: severity is blast radius, not mood").

None of a group's keys is handed to a step or fingerprinted. A rename
re-runs nothing. The `type` is opaque to the runner: it is for whoever
shows the pipeline, and a program that needs it takes it on its command
line, as `datalib-step run ingest slack` does. Changing a `type` alone
re-runs nothing; changing the command that carries it does.

## The graph is declared, not derived

Step A → step B iff B names A's id in its `inputs`. A step's id is also the
one tree it writes, so an input is simultaneously a step reference and an
artifact path, and nothing has to be matched against anything.

One input may name many steps: `*/render_markdown` is every step whose id has
two parts, the second `render_markdown`. The loader expands it to those ids before anything
else sees the step (`datalib/backend/config/src/input_pattern.rs`), so the graph, the fingerprint and
the step's `DATALIB_DAG_INPUTS` hold ids only, and a source added to the file is read
without its readers being edited. A pattern is still written in the config:
the edges stay where a person can read them, and `check` prints what each
pattern stood for.

Validation is correspondingly small: group ids are one segment and
unique, every part of a step id is a usable directory name, step ids
are unique and un-nested, no step writes under `system/` or
`datalib_curated/`, every lock a step holds is declared, every input
names a declared step, no step consumes its own output, no cycles.

**A step that breaks one of those is left out of the graph, not carried in
it with a failed status.** The scheduler's invariant is that every artifact
in the graph has exactly one producer; a step whose input names nothing
would make the runner invent a version for a tree nobody wrote. Excluding it
keeps the invariant without touching the scheduler.

Dropping cascades. A step whose input names a step that was itself
dropped is `Blocked`, not `Rejected` — nothing is wrong with it, and
sending the reader to its line would send them to the wrong line. Graph
assembly is told what the config pass already threw out so its message
can tell "you named a step that does not exist" from "the step you named
is broken"; the commonest case of all is a render step whose fetch step
was rejected for a bad key.

A pattern does not cascade. It stands for the steps that can run, so a step
dropped for its own reasons, or for an input it names by id, falls out of
every pattern that would have named it (`without_broken_matches` in
`datalib/backend/step_graph/src/config_check.rs`). One broken source then costs its own steps and not the grid
that reads every render by pattern; named by id, it still blocks the step
that names it.

Cycle reporting separates the ring from what merely hangs below it. Kahn's
algorithm cannot: it leaves behind everything it could not order, ring and
tail alike, and telling someone a step three hops below a cycle is *in* it
sends them looking for an `inputs` entry that isn't there.

## What the loop runs, and what makes a step stale

The loop runs what open **requests** want. A request is a row in
`system/supervisor.sqlite` naming its **roots** — the steps a Sync was
pressed on, or every step with no inputs for a `datalib-pipeline sync`
that names no step — and who opened it (`opened_by`). Its **scope** is the roots and everything
downstream of them. Anyone may open one, or ask one to stop, or turn a
step off: that is a row too. Only the process holding `runner-lock` runs the
loop, and it hears of new rows because whoever writes one announces it:
writes a line to every FIFO in `system/supervisor-listeners/` (below,
"What wakes the loop"). An **invocation** is one process the loop
starts for one step (a retry is an invocation of its own, the next
attempt); it is started for every open request whose scope wants the step,
and the run store files it under each of them. What the app calls a
**run** is one request (or one job: a reset, a compaction, the prepare
pass) with the invocations started for it (§"History: invocations and
requests").

Scope is reachability in the graph, deliberately independent of run-time
state. That is what makes "sync yolink" mean the same thing every time — the
set of steps that can move is a property of the config, readable off the
DAG. The cost is that pending work elsewhere stays pending until a request
reaches it, and in exchange a per-source sync never does surprising work on
someone else's chain. A step in scope that reads one outside it reads that
step's recorded version. A step no open request wants is never started,
and nothing is recorded for it: its `last_invocation` stays as it was,
so a sync of Slack never moves email's "last synced".

**Which step does what is one pure function**, `supervisor/tick.rs`: from
the graph, the open requests, the steps turned off and the facts (each sink's
version, what each step last read, what is running), it gives every step
a state, and the starts, stops and request closures to make.
`supervisor/round.rs` is the loop that feeds it and acts on it. The
states, as the `steps` table's `state` column stores them and a Manage
row shows them:

| state | meaning |
|---|---|
| `running` | an invocation is live |
| `waiting` | wanted and due, and not started; `waiting_for` says for what kind of thing, `state_detail` for which. Also a streaming consumer whose process exited while a producer it reads still runs (below) |
| `fresh` | wanted, and up to date |
| `off` | someone turned it off; `turned_off_by` says who |
| `blocked` | wanted, but a producer it reads has never published and is not going to run |
| `failed` | its last run failed; for a wanted step, after the request opened and on what it reads and its definition now (rule 4) |
| `idle`, `stale` | no open request wants it; up to date, or not |

The tick is level-triggered: every wake-up, whatever caused it,
recomputes every step from the state as it is, so a burst of wake-ups is
one look and a lost one costs latency, never a wrong start. **A step
starts** in a tick, visited in topological order, iff:

1. **it is not running**: one instance of a step at a time;
2. **it is not turned off**;
3. **an open request wants it**: some request's scope (its roots and
   everything downstream) holds it, and that request is not held for
   an upgrade (§"Upgrading a root"). A step only held requests want
   waits for the upgrade, and nothing below it waits on it;
4. **it has not failed for every request that wants it**: its last run
   failed, after that request opened, on the inputs and definition it has
   now. A run the loop sent SIGINT to, and that stopped, is neither a
   failure nor a run: turned on while a request wants it, the step runs
   again. One that says it failed has failed, whatever it was sent;
5. **it is due**: it is **stale** (it has never succeeded, an input's
   version differs from the one it read at its last success, its
   fingerprint — its id, argv, params, env, declared inputs and
   `code_version` — differs from the one recorded then, or its
   `--prepare` run at the loop's start reported `needs_rerun` and it
   has not succeeded since), or it declares no inputs and has not run since the
   request opened, since a source's real input is outside the graph. A
   fan-in whose `inputs` are patterns that match no step yet (`*/embed`
   where no source is searched by meaning) reads nothing too, but it
   declared inputs, so it is no source: it runs only when stale;
6. **no producer it reads keeps it waiting**: none is running without
   streaming (or with this step reading its files), and none is about to
   run, waiting only for a lock or a reader, since that one would
   rewrite what this step reads. A producer waiting on its own upstream
   keeps nobody waiting, so a fan-in never waits for its slowest source.
   A step that says `start = "after_inputs_settle"` waits for more:
   while any step upstream of it is running or waiting, streaming or
   not, it waits, so it runs once on what they ended with rather than
   once per seal. So does a step that, or a step upstream of which,
   still has the `needs_rerun` an upgrade's pass gave it: what it reads
   is being rewritten whole, and a pass over half of it is thrown away;
7. **it has something to read**: a step with inputs none of whose
   producers ever published is `blocked`, or waits if one is about to run;
8. **every lock it would take is free** (below, "What keeps steps apart");
9. **the data root's disk has room**: it is not under the config's
   `[disk_space]` floor (below, "When the disk runs low").

A step that waits says why twice in its row. `waiting_for` is the
kind, one word a program can test (`WaitKind` in
`datalib_supervisor_store::state`):
`upstream`, `reader`, `lock`, `disk_space`, `config` for a step a
request names that the config the loop runs does not have yet,
`prepare` for a step the prepare pass has not yet reached, `upgrade`
for a step only requests held for an upgrade want, or `backoff` for a
step whose last attempt failed in a way that is retried, until the
wait before its next attempt is over.
`state_detail` is the sentence a person reads: `waiting for a`,
`waiting for c, which reads what this writes`, `waiting for lock gpu,
held by trainer`, `waiting for disk space: 3.2 GB free on the data
root's disk; steps pause under 10.0 GB and run again from 15.0 GB`, `waiting to retry after a transient failure: attempt 2 of 3 starts at 2026-11-27T14:03:05+00:00`. Each step writes only the tree its id names, so
no two steps ever wait on each other as writers of one sink.

A consumer of a streaming producer can run as several invocations in
one sync, each started on the seals published so far. Once one has
exited having read every seal so far, no process is running, but the
step is not finished either, because what it reads is still being
written. Its `steps` row says it is `waiting` on the first producer it
reads that is still running or waiting, or is itself in this state below
one that is (`waiting for garmin/ingest`), and the Manage row reads
Waiting rather than Queued, since it has already started. So the index
behind a render waits for as long as the download runs. Each invocation
ends with an `invocation_end` event as its process exits, and its
`steps` row says how it ended (`last_status`) at once; there is no
separate "the step finished" for a step that may run again on the next
seal.

**A failed invocation is reported even when the next one succeeds.** A
consumer invocation that fails while what it reads is still moving runs
again once it moves (rule 4), and the request then reports the
invocation that ran last: a consumer whose first invocation crashed and
whose second worked has succeeded. The failed one stays failed in the
run store, with its error as the last `error` line of its log (the exit
status and the end of its stderr). Each invocation, as it ends, reports
how many invocations of the step failed before it for the requests it
served as the step's `failed_passes` metric (a name older builds' rows
hold), zero included, so each replaces the last one's: the Manage row
adds it to the step's warnings. The request's row for the step says it
too (`failed_before`, below). An invocation that fails and is not run
again is the step's last, and its failure is the step's.

**A request closes with a row for each step it reached**, in
`system/supervisor.sqlite`'s `request_steps`, written in the same
transaction: how the step ended for it (`outcome`, a `RunState` word:
`succeeded`, `skipped_up_to_date`, `blocked`, `failed` or `stopped`),
why it failed, its last invocation's attempts, how many of its
invocations for the request failed before the last (`failed_before`),
and whether one of them moved what it writes (`changed`). A step that ran
nothing for the request is `skipped_up_to_date` when up to date,
`blocked` when blocked, and `stopped` when the request was stopped
before it ran; a step turned off has no row. The loop sends the same
rows as a `request_end` event, and `datalib-pipeline sync` prints them
as its report, one line a step: the step's id, the `RunState` word,
then what else there is to say (`slack/ingest  succeeded, changed its
output`, `slack/render_markdown  skipped_up_to_date`, `mail/ingest
failed (transient, 3 attempts): connection reset`).

A failed step does not stop its dependents. Whatever it committed and
reported is a version like any other, and a dependent reads it; a fan-in
reads every source that worked. A step whose inputs have *never* been
published — a first download that failed — has nothing to read and is
`blocked`. Failure kinds map to a retry policy; the step only classifies.

**A retry is the tick's decision** (`RetryPolicy` in `supervisor/tick.rs`:
`transient` and `rate_limited` failures get 3 attempts, 1 s before the
second and 2 s before the third; every other kind gets 1). A failed
invocation is one attempt. While attempts are left, and what the step
reads is what that attempt read, the step has not failed for any
request: it is `waiting` with `waiting_for` `backoff` until the wait is
out, then starts as the next attempt, handed its number in
`DATALIB_DAG_ATTEMPT`. While it waits it has no process, so it holds no
lock; the steps that read it wait for it as for a producer about to run
(rule 6), so none reads its tree between two attempts. That is safe
because each attempt is a process of its own and steps promise
idempotency. An invocation the loop sent SIGINT to that fails in a way
that is retried is recorded as stopped, not retried. Once the attempts
run out the step has failed, and is not started again for that request
unless something it reads moves. A retried failure is an attempt of
the same run, so a request's `failed_before` does not count it.

**A request closes** when nothing in its scope is running or waiting:
`failed`, naming the first step in topological order that failed for it
or was blocked, or `done`. **A stop** closes it at once as `stopped`, and
a running step no open request wants any more gets SIGINT; it
checkpoints and exits, and until it has, its row's button reads
Stopping. **Turning
a step off** keeps it from starting and stops it if it is running; a
step turned off that a request skipped takes no part and records no run.
A run the loop stopped is not a failure (rule 4); one that reported
`cancelled` on its own is. A step turned off or on while nothing is
open reaches its `steps` row the same way: the loop does not exit when
the last request closes, and every wake is a tick, with or without a
request. A request naming a step the config lacks is closed
`failed` if the loop read it with nothing open, or at its first tick
after taking work on; one that arrives while the loop is busy waits for
a config that has the step, and is closed or run by the config file as it
is once the loop has nothing else open.

**The loop re-reads the config while it runs**: when told it changed
(below, "What wakes the loop"), and whenever it finds a request or a job
it has not seen. The second is what a sync relies on: the server hears of
an edit made in an editor from the operating system's file events, which
can come after the request the edit was made for, or never. A source added
mid-sync
starts beside the sync already going, and a step edited mid-sync runs
under its new definition from its next start. A running step keeps the
definition it started with and records that one, so the edit leaves it
stale and it runs again if a request still wants it. A config that drops
a step still running, or still named by an open request, is put in use
once the loop is done with that step: a config saved mid-edit must not
cost a long download. The step environment (`PATH`, log level, the
config's `[env]`) is built again from the config as it is in each tick
that starts something, so an edit to `log_level` or `[env]` reaches the
next invocation; while the config cannot be read, the last one built
stands, as the graph does.

A reset, a purge and a compaction are carried out by the loop too
(§"Resets and purges").

## When the disk runs low

Every config has a floor on the free space of the disk the data root
lives on, with two lines: under the **pause** line the steps are paused
(none starts, and those running are stopped), and they stay paused until
the disk is back to the **resume** line. The gap keeps a disk hovering at one line from stopping and
restarting the same steps over and over. The defaults are 10 GB and
15 GB; a config moves them in a `[disk_space]` table, as bytes or with
a unit (the grammar is `source_common`'s `byte_size`):

```toml
[disk_space]
pause_below_bytes = "10 GB"
resume_at_bytes = "15 GB"   # left out: 5 GB above the pause line
```

A resume line under the pause line refuses the config, and
`pause_below_bytes = 0` turns the floor off. While the steps are paused:

- **nothing starts**, and every step that is due reads `waiting for disk
  space` (rule 9) and says so once on its log, the only place a one-shot
  `datalib-pipeline` shows it;
- **everything running is stopped**, as a stop is: SIGINT, then a
  checkpoint and an exit. That is neither a failure nor a run (rule 4),
  so the step runs again once there is room, and each stopped step's log
  says why;
- **the requests stay open**, since their steps are waiting, and the
  sync carries on where it was once space is freed or the floor is
  lowered. A request whose scope has nothing due still closes.

The loop logs the crossing once each way (`WARN` going under the pause
line, `INFO` reaching the resume line). Which side of the gap a disk is
on is remembered while the loop has work open, so a sync started anew,
once the loop has had nothing open, runs with the disk between the lines. "Free" is what an unprivileged process may
still write (`statvfs`'s `f_bavail`); on APFS that leaves out purgeable
space, so it can read lower than Finder. A disk that cannot be measured
pauses nothing, and says so once at ERROR. An edit to the floor
reaches a loop already running. The app's status bar draws the same
number beside the root's size, raises a toast while the steps are paused,
and keeps the samples in `system/disk_stats.sqlite`.

## Upgrading a root

A new build of a program can change the shape of what its steps wrote:
for `datalib-step`, a raw store's tables, a render store's, the grid
index's. The runner knows none of those shapes, nor when a program
changed; each step's program is responsible for its own. **Each time
the loop starts**, it runs every step whose program's `[[programs]]`
entry lists the `prepare` verb once, with `--prepare` appended to its
command (`docs/dev/step_protocol.md` § Prepare). Those runs, and the
`jobs` row that says how far they have got, are the **prepare pass**. In a
host's loop (`Runner::run_forever`: the http server's `datalib-pipeline
serve`) the pass runs as the loop starts. A step's `--prepare` starts once the
`--prepare` of every step upstream of it has exited, and up to four run
at once (`round::PREPARES_AT_ONCE`). A step whose `--prepare` has not
exited, and every step downstream of one, does not start a normal run
(`waiting_for = "prepare"`), and any other request waits until the
upgrade is over (below). A
`datalib-pipeline sync` that finds no loop running runs the same loop
until it is idle (`Runner::run_until_idle`), with the same pass. Since
`--prepare` runs at every start, a step should exit quickly when there
is nothing to do. What the process reports is one of four things:

1. **Nothing to do.** `system/supervisor.sqlite` is left as it was.
2. **Brought up to date in place.** The step reports its output's new
   version, which the loop records as its sink's version while keeping
   the step's last success, so what reads the output is stale. A `datalib-step` raw
   store is migrated this way, and so is a render store at a lower rung
   of its ladder (`indexed_markdown::LADDER`, `etl/README.md`).
3. **`needs_rerun`.** What the step wrote can only be rebuilt by running
   it. The loop sets `steps.needs_rerun`, the tick treats the step as
   due until it next succeeds (rule 5), and
   `LoopState::rerun_offer` lists it. The pass's job then stays open until
   every step on that list has run again or been turned off (below).
   A host's loop (`Runner::run_forever`) opens one request rooted at
   that list, by `upgrade` (`serve::UPGRADE_REQUESTER`), unless one it
   opened is still open, and names it on the job (`jobs.request`) in
   the same commit (`Store::open_reruns`): nothing reads a store in
   another shape, and none of these steps downloads, so it opens the
   request without asking a person. A `datalib-pipeline` verb running
   the loop on its own does what it was asked: if that did not run
   every step on the list, it leaves the job open for the next loop and
   prints the `datalib-pipeline sync` command that runs them
   (`upgrade::unfinished`). A `datalib-step`
   render store in a shape its ladder does not reach, or the grid index
   in another shape, reports this, and so
   does `unified_grid_and_search_index` when a source it reads was drawn
   into the search index by another version of the index text or its
   chunking (`INDEX_TEXT_VERSION`), which no render moved, or when a
   render store it read, at the commit it read, is in a shape this build
   does not read (the document viewer reads each document at that
   commit, `grid_index::sources_read_in_another_shape`). Unlike any
   other request, it reaches only those steps and the steps between them
   (`tick::Request::ends_at_roots`), not what reads the last of them: the
   library is in this build's shape once they have run, which is when the
   app's warning that results may be incomplete goes and the syncs held
   for the upgrade start, and an `embed` below the index adds nothing to
   that. A step at or below one
   still marked `needs_rerun` waits for its inputs to settle (rule 6), so
   the index runs once, over every finished render, rather than over each
   render's first seals. Once that request is done, the loop opens two
   things (`round::after_upgrade`): a sync, by `the loop`, rooted at the
   steps that read what the upgrade re-ran, which runs as any sync does
   while the library is open; and a compaction (§"Resets and purges"),
   by `upgrade`, of every re-run step that takes `--compact`. A full
   rewrite leaves a render store's old version beside the new, which
   slows every later read until it goes, and leaves a grid index filled
   anew with its tables' pages interleaved through the file, which slows
   every later scan of one until it is rewritten in order. The
   compaction is opened first, so it runs before the sync starts the
   steps it keeps from running (an `embed` reads the grid index), a
   minute or two on a large library. It is a job of its own, not part of
   the upgrade: the upgrade's job closes as it opens, and the library
   reads as usual while it runs.
4. **Refused** (`failure: incompatible`). What the step wrote is in a
   shape its program cannot use, such as a newer build's. The runner
   turns the step off, as turned off by `the runner, because the step
   refused --prepare` (`scheduler::REFUSED_PREPARE`), and a later
   start whose `--prepare` does not refuse turns it back on. A step a
   person turned off keeps its switch.

Beside its outcome, a step's `--prepare` may name files its runs read,
one `needs_file` line each (`docs/dev/step_protocol.md` § "Files your
runs read"). The loop keeps what each step named for as long as it
runs, and before each of the step's runs it puts every file in the
models folder, downloading what is missing (`needed_files.rs`). A run
whose files cannot be put in place, because the line names a pin the
runner refuses or the download failed, fails without starting.

A step whose `--prepare` fails costs that step only, and the other
steps' `--prepare` still run. For `datalib-step`'s own steps, a store is read only in this
build's shape (`datalib/backend/store_meta/README.md`). A store whose
indexes alone moved is brought up to date in place: prepare opens it as
its owner, which makes them. So is a grid index some of whose parts
moved (`grid_index::Part`): prepare empties those parts' tables, copies
what is left to a compacted file that takes the old one's place, and
reports `needs_rerun`, so the run that fills them follows, writing in
order at the file's end, and the parts that did not move stay readable
meanwhile. So is an inference cache in smaller pages
than this build's, or one whose vectors are still in its table from
before the vectors file, which `unified_grid_and_search_index`'s prepare
rewrites, keeping every vector: minutes on a large library, once. Until
a store in another shape is rebuilt, nothing reads it, and the refusal
names the step to run. The grid index leaves such a source's rows as it
had them, with a warning; while the grid index itself is in another
shape, the grid and documents answer with that refusal. A rebuild of the
index has nothing to keep, so a source whose render step stays turned
off then has no rows until it re-renders. Its documents stay in the
search index with their vectors, and a search reads only the sources the
grid holds, so it leaves search too and costs a search nothing.

**The upgrade is one job.** The pass's `prepare` job is opened as the
loop starts and closed when the upgrade is over: the pass is over, no
request the loop opened by `upgrade` is open, and every step the pass
marked `needs_rerun` has run again or been turned off. A re-run that
fails or is stopped leaves the job open until a later sync runs the step
or a person turns it off, and a loop that stops leaves it to the next
loop, which closes it and runs a pass of its own. A reader asks whether
the upgrade is over by whether the job is closed, and nothing else.

**While the upgrade runs, nothing else does.** From the loop's start
until the pass is over and the request it opened is closed, every
other request, a person's Sync and a schedule's
alike, is held (`Request::held`): it stays open, each step only held
requests want reads `waiting_for = "upgrade"`, and none of them starts
until the upgrade is over. Such a step is not counted as moving, so
nothing the upgrade runs waits on it. The app stays open meanwhile,
and what it shows may be incomplete: a store still in another shape
is refused, and the index answers from what it holds so far (AGENTS.md
§"While an upgrade runs, the app may show less"). From the end of the
pass until the job closes, a line under the toolbar says so, and
turns red, listing them, for the errors the app would otherwise have
toasted meanwhile; every
launch runs a pass, mostly finding nothing to do, and the line would
only flash. A pill where the
sync indicator sits says how far it has got: amber with how
far the pass has got, then each source of the re-run, from the Sources
card's rows: how much its running step has queued, and when the source
is done at its recent pace. Once nothing is left running for the
upgrade and a step the pass marked `needs_rerun` still has not run,
a re-run that failed or was stopped, it offers a button that runs them
and Sources. After the job closes, it stays red for a step the pass
could not prepare until it is dismissed. The job is in `system/supervisor.sqlite`, of kind `prepare`, with a row
per step the pass runs `--prepare` for (`job_steps`) and the request it
opened (`jobs.request`); `/api/config`'s `upgrade` says from it whether
the upgrade is on (`upgrading`), whether the pass still runs
(`migrating`) and the request while it is open (`request`), and reads
the steps the pass marked `needs_rerun` from the same store
(`rerender`). Every commit to
`system/supervisor.sqlite` is announced as `pass_changed` on
`/api/sync/stream`, so the pill goes as soon as that request closes. A compaction is drawn by the same pill
(§"Resets and purges").

Before any of that, the http server moves each tree a config rewrite
renamed to its new path, with its steps' rows in
`system/supervisor.sqlite`
(`http/src/config_upgrade.rs`): the index under an earlier group name,
the index step's `grid_index/` tree, and a folder an older config
spelled with capitals.
[`config_model.md`](../../../docs/dev/config_model.md#the-retired-shapes)
has each rewrite and its move. In the repo,
`datalib/backend/datalib_step/raw_shapes/` holds the raw shape every
release left, and a test migrates each one to this build. How long an
upgrade takes on a real library, phase by phase, is measured on a clone
of it by `scripts/upgrade_timing.py`
([`upgrade_timing.md`](../../../docs/dev/upgrade_timing.md)).

## What keeps steps apart: locks

What keeps steps apart is locks, and every one is in the config or
follows from it:

- **A sink is a read/write lock.** Its writer holds `write`. A step that
  reads it off disk (`reads = "files"`, the default) holds `read`: no
  writer of what it reads runs beside it, in either order. A step that
  says `reads = "pinned"` holds nothing: it promises to read only the
  commit `DATALIB_READS` names, and the writer may go on writing.
  Whether a consumer may *start* on a producer that is still running is
  not a lock but rule 6: only on a producer that declares
  `streams_output`, so a seal it reads is a whole one.
- **A named lock** is a `[[locks]]` entry: a `name` and `slots` (default
  1, a mutex). A step names what it holds: `locks = ["quota"]` takes one
  slot, `locks = { gpu = "exclusive" }` takes them all. For what the
  graph does not show: two sources on one account's rate limit, a GPU,
  several steps writing one file. A step that holds a lock no
  `[[locks]]` entry declares is dropped.
- **Every config has two default locks** (`datalib/backend/step_graph/src/locks.rs`):
  `network` (4 slots) and `cpu` (4). A step that names no locks holds
  one of them: `network` for a step that declares no inputs, `cpu` for
  any other, a fan-in whose patterns match nothing yet among them, so a
  download waiting out a rate limit never keeps a render from starting.
  A `[[locks]]` entry of the same name resizes one, and `--parallelism
  N` sets both to N, over the config.

A Datalib config declares two more, and its `datalib-step` entries name
them:

| lock | slots | held by | why |
|---|---|---|---|
| `embedder` | 1 | every `embed` | each loads the embedding model and writes the search index's inference cache, which the runner cannot see as shared |
| `index` | 2 | the index steps (`unified_grid_and_search_index`, `time_series_index`, `embedding_map`) | a budget of its own, apart from the renders' `cpu` |

The index step, `unified_grid_and_search_index`, needs no lock of its
own: it is the one writer of the grid index's file, and an `embed` reads
that file off disk, so the two never run together.

None of `locks`, `reads` and `start` is in the fingerprint: they change
when a step may run, not what it makes. A config edit that changes only
them still reaches the loop mid-sync, like any other. A Datalib config
writes `reads = "files"` on the `datalib-step` steps that read their
inputs off disk (`embed`, which reads the search index as it is;
`embedding_map`, which reads the search index and its inference cache;
and perseus's render, which reads its TEI files) and `reads = "pinned"`
on the rest that have inputs.

## What a sink owes its consumers

A step's sink is whatever it writes: a doltlite store, a plain SQLite
file such as the grid index, a directory of files. A consumer relies on
two separate properties, and conflating them produces a contract that is
false for half the sinks.

**P1. "Absent" is not "empty."** A sink never reports "there is nothing
here" when it means "I could not read this." Every sink owes this,
streaming or not, because a consumer that reads an empty sink concludes
the source holds nothing — and render then deletes every document it
had. For a doltlite store the line is the *schema commit*: a store that
has one is readable, possibly empty, and zero rows means zero rows; a
store with no file, only doltlite's "Initialize data repository" commit,
or tables and no committed schema is unreadable, `pin::head` refuses
it, and the consumer skips without sweeping.

**P2. Readable while it is being written.** A consumer can take a
stable view of a producer still writing only if the sink's engine gives
one. A doltlite store does: a reader pins a commit, and the producer
seals commits beside it
([`docs/dev/doltlite.md`](../../../docs/dev/doltlite.md#three-ways-to-read-one-commit)).
A plain SQLite file rewritten in place, a directory being emitted and
an appended file do not. So P2 is the step's to declare — a `capabilities` event
with `streams_output` — and its default is no: an undeclared output
keeps its edge a barrier (rule 6 above;
`a_producer_that_does_not_declare_streams_output_dispatches_nobody_early`).
The step declares it, not the config, because only the sink's author
knows, and a wrong "yes" is a torn read nobody sees.

A producer that streams seals as it goes: it commits at a consistent
point and says so with a `checkpoint` event
([`step_protocol.md`](../../../docs/dev/step_protocol.md)), and
`datalib_etl::checkpointer` decides when.

## How the loop is proven

`//datalib/backend/dag:supervisor_harness_test` asks one question: does
the loop manage processes correctly? A puppet step (`tests/puppet`)
does only what it is told over a FIFO and acks each instruction; the
harness (`tests/supervisor_harness`) writes a real `config.toml` of
puppets, runs the loop in-process with `Runner::run_forever` as `datalib-pipeline
serve` does, and plays a person through the store. It waits only on what it
can observe (an ack, a loop event, an announcement), each under a
deadline, and asserts only what the loop owns: processes started and
ended, never two of one step at once (checked on every start), each
request's outcome, each step's recorded outcome, the versions recorded
and handed on, the queues. Nothing about what a step wrote. Product
timers a scenario depends on (stop grace, retry backoff, backstop) are
parameters it sets; no test sleeps.

Beside the scenarios, a seeded random walk over all of it keeps the
invariants after every episode. A failure prints its seed and the last
40 things seen; `HARNESS_SEED=<n>` replays one walk,
`HARNESS_SEEDS=<n>` runs that many (32 by default). From a checkout:

```sh
bazelisk test //datalib/backend/dag:supervisor_harness_test --test_env=HARNESS_SEED=27
```

## Versions: reported by the step

**The loop never opens a step's output.** It takes the version a step
reports, on each seal and in its outcome, and compares it for equality,
nothing more. That is what keeps it agnostic to what the steps run: a
doltlite store, a directory of files, or anything else.

**A version should be a function of the output's content**, so that two
runs over the same data report the same string and "unchanged" is
something the loop *derives* rather than something a step asserts. A
doltlite store has two: its head commit, which moves only when a commit
changed something ([`doltlite.md`](../../../docs/dev/doltlite.md#diffs)),
and the hash of that commit's tree, which also stays put when the
store's history is folded into fewer commits
([Trees](../../../docs/dev/doltlite.md#trees-and-keeping-one-through-a-fold)).
`render_markdown` reports the tree, since nothing reads its history;
`unified_grid_and_search_index`, whose index is plain SQLite, reports its generation, a
count it raises only when a reader would see a change; the time-series
steps report the head commit, since the time-series index reads each
store at the commit it recorded. An ingest reports a commit too, so a
consumer can pin a read to it, but not its head: every sync commits its
own record and stamps, so the head moves even when nothing upstream
changed. It reports the last commit at which a table its readers read
moved, rows or shape (`doltlite_raw::moves_version`: every content table,
`problems`, `ingested_files`; never a `*_bookkeeping` sidecar,
`sync_runs`, the cursors, `coverage` or `coverage_checked`). The writer
keeps that commit on
a branch, `datalib_content`, moved at each seal
(`doltlite_raw::CONTENT_BRANCH`). Each spells its version the same
way on a seal and in the outcome, so finishing on the commit last
sealed moves nothing downstream.

**A step that reports no version gets a new one on every success**
(`<fingerprint>:run-<invocation id>`), so everything that reads it runs
again, as `make` would with no timestamps to compare. That is always safe
and sometimes wasteful; the loop says so on the event stream when it
happens, and a step that wants its readers to skip reports a version.

**A failed or stopped step's reported version stands**: what it
committed before it ended, its consumers read. `datalib-step` reports
its store's version however it ends. One that reports nothing moves
nothing, since its tree may be half-written. A step killed outright
after publishing and before saying so reaches its consumers at its next
run, not at once.

A step that did not run contributes the version recorded for its output
last time, or `UNKNOWN`, which compares equal to itself so two runs that
both know nothing agree.

**The step's fingerprint is folded into every version.** A step
reports on its content and cannot know its own definition changed;
without folding, a bumped `code_version` would re-run the step while its
version stayed the same, so its consumers would skip and keep what the
old definition produced. A real version therefore always contains a
colon (`<fingerprint>:<version>`) and never equals `UNKNOWN`.

## Diagnostics: severity is blast radius, not mood

The loader returns a list of diagnostics rather than an `Err`, so that one
stray key in one step cannot take down the grid, search, the document view
and every applet — the applets are declared in the same file. The loader is
two parts: `datalib_config` (`datalib/backend/config/`) reads the file and
checks each entry, and `datalib_step_graph` (`datalib/backend/step_graph/`)
builds the graph from what it kept and adds what the graph drops. The
runner, the server, `datalib-step` and `datalib-migrate-config` all read
a config through it.

The four severities say what a problem *costs*:

| severity | meaning | cost |
|---|---|---|
| `Fatal` | the file is not a config | nothing runs; the only one that blocks the app |
| `Rejected` | this entry is unusable | that entry is dropped, every other loads |
| `Blocked` | this entry is fine and cannot run anyway | dropped too, but the fix is elsewhere in the file |
| `Warning` | valid, probably not what was meant | nothing is dropped |

`Rejected` and `Blocked` have the same consequence for the scheduler and
deliberately different consequences for what the reader is told. Merging
them would be the cheaper code and the worse error message.

A group whose id is bad costs the group *and* every step under it, and
those steps are `Blocked`, not `Rejected`: nothing is wrong with them,
and the fix is on the group's line. The warnings: a group nothing is
filed under, an applet filed under a group that does not exist, a verb
a `[[programs]]` entry lists that the runner does not know, and each
warning a step's `--check` reports (`src/check.rs`).
The Manage screen's System row counts the warnings and shows their
words on hover. A config in the shape from before the runner stopped
knowing `datalib-step` is refused entry by entry, each refusal naming
the rewrite (`datalib_config::RETIRED_SHAPE_HELP`): a step that writes `group`
or `function`, or has no `command`, is `Rejected`, and so is a
`[[groups]]` entry with `source`; a top-level `checkpoint_cadence`,
`render_pages`, `[modal]`, `embed_contexts` or `embed_search_index` is
`Rejected` and the steps still load. The app rewrites such a config when it next reads it, and
`datalib-migrate-config` does from a terminal
([`config_model.md`](../../../docs/dev/config_model.md) §"The retired
shapes").
The full list of what the loader drops is in
[`config_model.md`](../../../docs/dev/config_model.md) § "What the loader checks". A warning passes the strict door too
(`datalib_config::parse`, and the `PUT /api/config` behind the editor): it
changes nothing about what runs, and refusing it would make the editor
unable to save a config the app is happily running on.

Every located diagnostic carries a **byte span** into the config text, not a
line number: the terminal wants `file:line:col` plus an excerpt and the UI
editor wants a selection range. Deriving a span from a line loses the column
and the length; deriving line and column from a span is exact. Diagnostics
raised during graph assembly know a step id but not where it sits in the
file, so the loader — which holds both — lends them the location rather than
threading the config text through graph assembly.

The excerpt is drawn by us rather than taken from the TOML parser's own
rendering, so a diagnostic the parser never saw (a duplicate id, an input
naming no step) looks exactly like one it did.

## Two locks, two files

- **One loop per data root** (`system/runner-lock`,
  `datalib_supervisor_store::lock`). The loop is the
  only writer of the `steps`, `sinks` and `invocations` tables in `system/supervisor.sqlite` (§"The record"),
  and the steps it spawns write raw stores
  whose doltlite working set is shared across every connection on the
  branch, in any process ([`doltlite.md`](../../../docs/dev/doltlite.md#branches-head-and-the-working-set)); two loops on one root would interleave both. While `datalib-http` is up it keeps
  `datalib-pipeline serve` (`supervisor/serve.rs`) running as a child, which
  holds this lock and runs the loop, so every other
  `datalib-pipeline` sync is a client of it. A `datalib-pipeline` is never refused for the lock: a sync is a request
  row in `system/supervisor.sqlite`, so it writes its row and follows it
  while whoever holds the lock runs it, trying the lock again whenever
  anything is announced, its release included, in case that loop ends
  first. With `--no-follow` it writes its row, prints the request's id
  and exits, leaving the request to the lock's holder; it checks that
  someone holds the lock first (`lock::runner_is_held`), and is refused
  when nobody does. `reset` and `compact` do the same with a job (§"Resets
  and purges"), which whichever loop holds the lock carries out, the
  app's included. With no other loop, each runs one in its own process
  (`serve::run_until_idle`, the host `datalib-pipeline serve` runs) until
  nothing is open, and exits.
- **One server per data root** (`system/lock`), which `datalib-http`
  takes for its own reasons (the API token, the disk-stats and
  remote-media stores).

They must be *different* files: a server that starts while a
`datalib-pipeline` runs the loop holds the root as a server, and its
child waits for `runner-lock` — the UI's syncs, resets and purges are
rows that loop serves meanwhile — and takes the loop over when it ends.

The server restarts a child that dies, after one second, doubling to a
minute, each time logged at ERROR; after three deaths in a row, each
quicker than a minute, every Sync button says the runner keeps stopping,
until a child holds the lock again. With no `datalib-pipeline` to start
(`$DATALIB_PIPELINE_BIN`, `$DATALIB_BINARY_DIR`, beside the server, then
`PATH`), the server serves everything else and every Sync button says
why. The child is handed the server's environment but the server's own
token and address and the protected-library flag
(`datalib_env::inherit_for_runner`): it is the runner that hands each
step only what the step protocol allows. At shutdown the server sends it
SIGTERM; one that outlives the server's wait sees its parent pipe
close, and stops its steps the same way.

Whoever runs the loop owns its steps' processes. Each step holds a pipe
from that process (`DATALIB_PARENT_PIPE`) and stops itself when the pipe
closes, however the process died. A step the loop stops gets SIGINT on
its process group and SIGKILL on it fifteen seconds later if it, or
anything it left in the group, is still there (`subprocess::stop_ladder`,
`step::STOP_GRACE`), so one that ignores its SIGINT cannot hold its
store for good, and a child it left behind cannot hold the sync open. A loop that died
holding the lock leaves its invocations open in
`system/supervisor.sqlite` and the run store; the next process to take
the lock closes them as stopped
(`supervisor::host::take_over`). Its requests are still open rows, and
the next loop runs them.

`flock(2)` rather than a pid file, because the kernel releases it when the
holder dies — a crashed process leaves no stale lock to reason about. The
file's contents are advisory: they exist so a refusal can name the holder,
and are never trusted to decide whether it is held.

`FileLock::is_held` (`datalib_flock`) is a **read-only** probe, separate
from `FileLock::acquire`, which creates the file and rewrites its
contents: a caller asking on a timer must not rewrite the file, and a
root that never ran must not sprout one. It is racy by nature (the
holder may let go a microsecond later), so build no invariant on it.
Nor is it invisible: `flock(2)` cannot ask without taking, so the probe
holds the lock for an instant. A `reset` that finds the lock held
therefore keeps trying for two seconds before it refuses, and a probe
that found the lock free announces that it let go, so a sync that met
the probe takes the lock at once.

## Progress: the store takes positions, never deltas

The run store (`system/runs/runs.sqlite`, written through `runs_sink.rs`)
coalesces — of the ticks between two flushes only the newest is written —
and coalescing deltas silently loses work, turning "347 of 900" into
whatever fraction of the increments happened to land on a flush boundary.

So `Event::Metric` carries an **absolute value**, and the one event that
still carries a delta, `Event::ProgressInc`, is summed per step in
`runs_sink.rs` before anything reaches the store. Dropping a position is
lossless, which is what makes the coalescing correct rather than merely
cheap.

### One bar per step, and why a download must use `RunBar`

From those two events the sink derives the pair a reader actually wants:
`done`, the increments so far, and `queued`, what the announced total
leaves. `queued` is the Manage screen's Queue, and `done` (the series
`done_total`) the pace its
ETA reads. The scheduler keeps a pair of its own per producer for each
consumer (`ConsumerQueues`): `queued{from=…}`, the rows sealed and not
yet read, which rises seal by seal and falls to zero when the
consumer's process ends, and `dequeued_total{from=…}`, the rows taken off so far, which only
grows — the pace a sampled sawtooth can lose the bottoms of.

A consumer whose one process reads a large seal for a long time says
how far it has got with a `read{from=<producer>}` metric
(`datalib_metrics::READ`): the rows of that producer's seals this
process has read, from zero each process. `subprocess.rs` hands it to
the scheduler as a `StepSignal::Read` as well as to the event stream,
and `ConsumerQueues` takes that many off `queued{from=…}` and adds them
to `dequeued_total{from=…}` at once, never more than the queue holds
and never taking any back when the figure is smaller than the last.
When the process ends having read its inputs, it takes off only the
rest of the seals it read; when it fails or is stopped, its seals go
back on the queue for the next process, and what it read stays counted
as come off. So the grid index, which reports each source's documents
loaded page by page, shows its queue falling and an ETA during a pass
over 86,418 Lightroom documents, rather than "measuring" until the
pass ends.

When a
step ends, however it ended — succeeded, failed, stopped, turned off —
the sink sets every `queued` series of that step to zero, its own and
each `queued{from=…}`: an invocation that has ended has nothing ahead
of it.

When the step ended short of done (stopped, turned off, failed, or
`incomplete`), what its own `queued` held at that moment is what it
still owes: the conversations, threads and files a Slack sync saw
waiting and did not get to. The sink writes it first as the step's
`owed` (`datalib_metrics::OWED`), which nothing zeroes. A step that
succeeded owes nothing, whatever its bar still showed: a render or an
embed often ends a successful invocation with work announced that it
then had no need to do, and a download that cannot finish says so by
ending `incomplete`. So every invocation gets an `owed` as it ends, zero
when it succeeded or never counted, and the step's next invocation to
end replaces it (`runs_sink::owed_at_end`). A `queued{from=…}` is not
owed: those are the producer's seals the step has not read, which its
next invocation reads anyway. The Manage row of a step at rest draws it ("412
owed"), and `datalib-pipeline status` lists it. A record the step reached and
failed is usually counted done, so the count can fall short of what the
store owes by the records that failed, which are errors on the row.

The trap is that `done` accumulates across **everything** the step
reported, while `total` is simply whichever length it announced last —
and the runner relabels every event to the step that emitted it, so a
step cannot have two independent bars even if its code looks like it
does. Two bars each announcing their own size therefore pin `queued` at
zero from the second one onward: `done` already carries the first bar's
work, and the subtraction saturates.

So a download reports through one `datalib_etl::progress::RunBar` for
the whole run, whose total only grows — each phase adding what it
has learned it will do — but for work the run takes back
(`RunBar::forgo`): what a cap in the config leaves out, what upstream
refuses to show, what the store turned out to hold already. What is
still on the bar when the step ends is read as owed, so a tick
announced has to be done, owed or taken back. Announcing no total at
all is fine and means "size unknown"; the sink then publishes no
`queued`, which is not the same as publishing zero, because zero means
finished.

**Count only work the run can see waiting.** Something announced in the
same breath as it is done — a page's messages, when upstream names no
count ahead — adds to the pace and never to the queue, so the ETA,
which is one over the other, reads seconds while the real work is
hours. Slack counts conversations, threads and files for that reason,
and leaves messages to its status line.

## What wakes the loop

Nothing on a timer. **Whoever commits to `system/supervisor.sqlite`
announces it.** To **announce** is to write one line saying what moved
to every FIFO in `system/supervisor-listeners/`, and to delete each FIFO
no process holds open (below). `Store` does, after
every commit it makes (`request opened <id>`, `turned off <step>`, `record
saved`, …), and so do the two writers that are not the store: the
server, when it writes `config.toml` itself or its watch sees someone
else's write (`config changed`, which makes the loop re-read its config),
and whoever lets go of `runner-lock`. [`announce.rs`](../supervisor_store/src/announce.rs) in
`datalib_supervisor_store` is all of it.

A listener is a FIFO in `system/supervisor-listeners/`, named
`<pid>-<n>.fifo`. An announcement is one line, shorter than a pipe
writes at once, written to every FIFO there. A FIFO nobody holds open
belongs to a process that is gone, and the next announcement removes it.
A listener is made before the state it guards is read, so a line
announced in between waits in the pipe. The loop, the idle host, the CLI
following its request, `POST /api/requests` waiting for the loop to
start serving its request, and the UI's change stream each hold one.

**Why not watch the database file.** A file watch fires on writes, not
commits: in rollback-journal mode SQLite writes the database file during
a commit, and a large transaction can spill pages before it commits.
FSEvents says nothing about writes to a file a process holds open, which
the loop always does. And it needs code per OS. Why FIFOs and not Unix
sockets: a socket's path is limited to about 104 bytes, and a Bazel
test's temporary directory is longer than that.

**The backstop.** A listener that has heard nothing for 30 seconds reads
the store's `PRAGMA data_version`. If the store moved and nothing is
announced for it by the next look, a writer bypassed `Store` (a `sqlite3`
shell, an older build): that is logged at ERROR and counted
(`announce::missed_announcements`), and tests assert the count is zero.
It is the only timer that wakes an idle loop, and it exists to catch
that bug. The other, while the loop has work open, is a look at the disk
every five seconds for the `[disk_space]` floor: nothing announces a disk
filling or being freed.

A `datalib-pipeline` running the loop with no server up, a sync or a
`serve`, has nobody watching the config, so it starts using an edit
when the next request or job is opened.

A host holding the lock runs one loop until it is told to stop,
`Runner::run_forever` (`supervisor/round.rs`). Idle is a tick that starts
nothing: a request asked to stop before the loop started serving it is
closed as `stopped`, and a switch or a config edit reaches the `steps`
table. The loop asks its host (`supervisor::loop_host::LoopHost`) for
the steps' environment, built from the config as it is, before each
tick that starts something, and tells it when it takes work on with
none open and when it has none left (`busy`). Nothing records that
stretch: its end is only when `datalib-pipeline sync` prints its report.
`supervisor::serve::run` runs that loop after taking the lock and the
prepare pass; `datalib-pipeline serve` calls that, and the harness runs
`run_forever` itself. `Runner::serve`, which the tests call, serves until
nothing is open, then returns.

`datalib-pipeline serve` says on stderr, one NDJSON line each
(`datalib_supervisor_store::serve_event::ServeEvent`), what its parent needs and no store
holds: that it holds the lock (`holding`), when it takes work on and
when it has none left (`busy`, `idle`; the run store has every
invocation's end written before `idle` is said), and every write it
makes to the run store (`run_store_written`), which a filesystem watch
would report late. Its own log lines go to the run store, as a `dag`
process about no invocation, which the log card offers under "The
runner". SIGINT or SIGTERM
stops it: its steps are interrupted and their requests stay open. A root
with no config, or one it cannot read, is served all the same, and
nothing runs until the file holds a config.

## Resets and purges

A **job** is a row in the `jobs` table of `system/supervisor.sqlite`,
which anyone may write. A **wipe** is a job of one of four kinds:

- a reset: empty what these steps wrote;
- a purge: delete the trees of groups the config no longer names, and
  delete their steps' rows;
- a compaction: fold away the history nothing reads and collect the
  rest;
- a collection: delete only what no commit reaches
  ([`step_protocol.md`](../../../docs/dev/step_protocol.md#compact-and-collect)).

The table's other kind of row, `prepare`, is the prepare pass the loop
runs at its start (§"Upgrading a root"), which no one else opens. The
loop carries a wipe out as
soon as the steps it touches have stopped, whatever else is syncing; it
does not wait for the sync to end. What it decides is in
`supervisor/wipe.rs`, and the loop does it (`round.rs`,
`carry_out_wipes`):

- **Its steps do not run.** A step being wiped is treated as turned off
  for as long as the wipe is open: stopped if it runs, not started, and
  its row says `being reset`, `being deleted`, `being compacted` or
  `collecting unused space`. A compaction or a collection does this to
  each step it runs with `--compact` or `--collect` and to every step
  that reads one, since a reader on a commit the fold drops would be
  left reading nothing, and either rewrites the file under a reader;
  with no targets it runs every step whose program takes the verb
  (`StepSpec::takes`). It leaves the requests that
  named it as a root, so a reset does not refill a download, and a purged
  group's config change is not waited on; a request left with nothing is
  stopped.
- **It says how far it has got.** A compaction or a collection writes
  every step it runs into the `job_steps` table, waiting, then
  each as it runs and ends: done with the store's size before and after
  (its outcome's `store_bytes`), or failed with why. Each write is
  announced, which the server turns into `pass_changed`, and
  `/api/config`'s `compaction` is the newest one since the server
  started. The toolbar draws it with the prepare pass's pill: amber with
  "Compacting · 7 of 20 · 5.2 GB freed" while it runs, then green
  with what it freed (red with a source it could not shrink) until
  dismissed. Its invocations are filed under the job's id in the run
  store (`invocation_requests`), each with its `verb`.
- **Then it does it, in the loop.** A reset invokes each step whose
  program takes the verb with `--reset`, deletes the tree of any other,
  and replaces each step's `steps` row with one that keeps only the
  version the reset reported and who turned it off, then opens a request
  for what reads it (`wipe::after_reset`). A purge waits until the loop
  is running the config without the group, then deletes
  `<root>/<group>/` and the `steps` rows of the group's steps.
- **Refused, with why**, against the config on disk: a reset of a step it
  lacks, a purge of a group it still has or of anything that is not a
  group id. The row closes with the reason in `error`.

The server's `POST /api/reset`, `POST /api/purge` and `POST
/api/compact` (a compaction with `drop_old_versions_on_derived_data`,
else a collection) write the row and wait
up to ten seconds for it to close: 204 once done, 202 when its steps
have not stopped yet or it is still going, 409 with the reason when refused. A compaction or a
collection opens nothing downstream: each keeps every store's content, so
no version moves.

From the command line, `datalib-pipeline compact` (with
`--drop-old-versions-on-derived-data`, a compaction) writes the same job
as the app's button, and `datalib-pipeline reset` a reset's, so a reset
from the command line also runs what reads what it emptied. Each follows
its job while another loop runs, the app's included, or runs the loop
itself until nothing is open. `compact` measures each step's tree
as a directory before and after, never its store, and prints what it gave
back.

## The record

The loop keeps what it knows in `system/supervisor.sqlite`, in two
sets of tables. The store is its own crate, `datalib_supervisor_store`
(`datalib/backend/supervisor_store/`), with the announcements,
`ServeEvent` and `runner-lock`: the loop and the server both link it,
and it holds nothing of the loop. Anyone may write the first set
([`store.rs`](../supervisor_store/src/store.rs)):
`requests` (its `roots`, `opened_by`, a
`stop_requested_by`, and once closed its `outcome` — `done`, `failed`
or `stopped` — and `failed_step`), `turned_off` (`step`,
`turned_off_by`), `jobs` (`kind`, `targets`, `opened_by`, the
`request` a prepare pass opened to re-run what it marked, and once
closed the `error` that stopped it, if any) and `job_steps` (a
compaction's, collection's or prepare pass's steps in order, each
`state`, `error` and `before_bytes`/`after_bytes`). Only the holder of
`runner-lock` writes the second set, in the table below
([`record.rs`](../supervisor_store/src/record.rs)). The file is plain SQLite in rollback-journal
mode, so any `sqlite3` reads it. `supervisor_contention_test`
(`//datalib/backend/supervisor_store`) runs seven
processes on one store (people opening requests, the loop saving, the
server reading) and checks that every write lands and that the file's
header says rollback-journal:

| table | one row per | what it holds |
|---|---|---|
| `steps` | step | its state now (`state`, `waiting_for`, `state_detail`, `turned_off_by`, and `requests`, the open requests it still has work in: a JSON array, NULL once it has none, which is when its Manage row offers Sync again), what it read at its last success (`reads`), under which definition (`fingerprint`), and what happened the last time a request reached it (`last_*`: its last invocation's id, the requests that invocation served in `last_requests`, how and when it ended) |
| `sinks` | tree a step writes | the version it last published |
| `invocations` | process the loop started | its step, when, and how it ended (`outcome` is NULL while it runs); the run store's `invocations` has the same id and what it did |
| `request_steps` | step a closed request reached | how the step ended for that request, written as the request closes (§"What the loop runs, and what makes a step stale") |

The store's shape moves by the rungs of
`store.rs`'s `LADDER`: an open runs the rungs from the
version the store records to this build's before it runs the DDL, and a
store a newer build migrated further is refused, so two builds sharing a
root run the newer one.

A step a request reached records how that went, including when it was
skipped or blocked and never "ran" (its last invocation's id stays, so
its log is still found). The loop keeps a copy of the second set of
tables in memory (`record::LoopState`) and saves only what changed since
its last save (`record::changes`), after every tick and every event, not
only on terminal states; a Manage row's Status is `steps.state`, read
straight from it.

### History: invocations and requests

The invocation id is `DATALIB_DAG_INVOCATION_ID`, a UUID v7 the loop
mints as it starts the step (`scheduler::new_invocation_id`), and the
same string is the `invocations.id` of `system/supervisor.sqlite`, the
step's `last_invocation_id`, the `invocation_start` event's
`invocation`, and the run store's key for the invocation's rows. The
step is handed it again under its old name, `DATALIB_DAG_RUN_ID`, for a
program that still reads that. The event names the requests the
invocation serves (every open request whose scope wants the step) or
the job that started it, and the run store keeps that as
`invocation_requests`; so "what this sync ran", "this sync's log" and
"this step's log" are queries over the run store's `invocations` and
`invocation_requests` with the request rows of
`system/supervisor.sqlite` (`datalib_runs::invocations_of`,
`log_query`'s `run:` and `invocation:`). `datalib-pipeline` takes
`--request-id` (`--run-id` is the old spelling) to give its request or
job an id of its own, for a fixture that looks it up.

`DATALIB_DAG_NOW` is the time the oldest open request an invocation
serves was opened, to the second, or for one a job started (a
`--prepare`, a reset's `--reset`, a compaction's `--compact`), the time
the job was opened. So every output a sync stamps agrees on its time,
and a sync opened while another runs gets its own. `--now` replaces it
for every invocation. The runner's own stamps for an invocation and its
log lines stay on the wall clock.

Before invocations the loop recorded a **busy period** — from taking a
request on while idle to having none left — as a run: a row in the
run store's `runs`, every step's row in it in `step_runs`, its metrics
and log lines filed under the run's id, and every step handed that id as
`DATALIB_DAG_RUN_ID` and the period's start as `DATALIB_DAG_NOW`. The
run store keeps those rows as they were and reads them beside the
invocations (`datalib/backend/runs/`), and a step's last outcome from
then keeps its status and times but names no invocation.

`system/supervisor.sqlite` is the only way a reader who did not start
the sync learns what it did, and the loop saves its state there before
it closes a request, whether its work is done or it was
stopped, so a reader that sees a request closed never finds a step still
serving it. A step stopped with its request reads Stopping until its
process has exited. `POST /api/requests`
opens one request per group its roots belong to, so each source's sync
has a Stop of its own, and answers only once some step's `requests`
column names each new request or it has closed (`Store::serving_started`), so the rows read
after a Sync already show them.
