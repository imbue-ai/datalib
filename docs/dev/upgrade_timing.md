# What an upgrade costs on a real library

When a new build of Datalib first starts on a library an older build
wrote, it runs the prepare pass and then re-runs what that pass could not
bring up to date in place (`datalib/backend/dag/README.md` §"Upgrading a
root"). On a large library that can take the better part of an hour, and
no test notices when it grows: the fixtures are too small. This page says
how to measure it on a real library with `scripts/upgrade_timing.py`, and
what each number in its report means.

The script does one of three things:

1. **`run`** clones a library, starts a newer build's `datalib-http` on
   the clone, waits until the upgrade is over, stops it and reports.
2. **`report`** reports on an upgrade that already happened, from copies
   of a library's run store and request store. The live library's last
   upgrade is the "before" for a clone's "after".
3. **`compare`** prints two reports' headline numbers side by side.

## The rules it keeps

- **It never runs a binary against the library you name.** Any Datalib
  binary migrates the stores it opens, `datalib-pipeline status`
  included, and a store a newer build migrated cannot be read by the
  app's older one. `run` makes an APFS clone (`cp -c -R`), which is
  instant and costs no disk until something writes it, and runs the new
  build there. `report` clones the three SQLite files it reads and opens
  only the clones.
- **It refuses to clone a library a Datalib process is running on**,
  since the clone could hold half of a write. Quit the app first. If the
  app is idle and you accept the risk, `--allow-busy-source` clones
  anyway.
- **What it writes stays out of the repo.** The clone, the server's log
  and the report go in the directory `--out` names. The report has step
  ids (a source's id is its folder name), sizes and times; it quotes no
  record, but it is still that library's (AGENTS.md §"Real data stays
  out of the repo"). Counts, sizes and times are fine to quote in a PR.

## Running an upgrade on a clone

Build the newer binaries optimized: an unoptimized build's render and
index are several times slower, and the times mean nothing.

```bash
bazelisk build -c opt //datalib/backend:bin
```

They land in `bazel-out/darwin_arm64-opt/bin/datalib/backend/bin`,
which is `run`'s default `--bin`. (`bazel-bin` points at whichever build
ran last, so a later test run turns it back into the unoptimized one;
the explicit path does not move.)

Then, with the app quit:

```bash
uv run python scripts/upgrade_timing.py run ~/datalib/stay_alive_1 --out ~/datalib/upgrade_timing/after_1
```

What `run` does, in order:

1. Clones the library to `<out>/root`.
2. Closes what the library's own loop left open in the clone's
   `system/supervisor.sqlite`: a sync request someone asked for, which
   would download, and a compaction or collection, which would rewrite
   stores. The upgrade's own request (`opened_by = 'upgrade'`) stays
   open. The report names what it closed.
3. Sets up `embed` as `--embed` says (below).
4. Measures every file under the clone, by step tree.
5. Starts `<bin>/datalib-http <clone> --no-open` on a free port, with its
   output in `<out>/http.log`. This is the server the app starts, so the
   clone goes through what an app start does: the config rewrites and
   directory moves at boot, then `datalib-pipeline serve`, whose loop
   runs the prepare pass and opens the upgrade's request. The server
   opens a request only when asked through its API, and nothing asks, so
   nothing else runs. It runs with a pipe on stdin that the script never
   writes, so if the script dies the server stops too.
6. Every five seconds reads the clone's `system/supervisor.sqlite` and
   `system/runs/runs.sqlite`, and prints how far it has got every 30
   seconds. The upgrade is over once the prepare pass opened after the
   start is closed, no request is open, no run is open and no step is
   running, and this has held for 15 seconds (the upgrade's request
   opens just after the pass closes, so one quiet moment is not the
   end). It gives up after `--timeout-min` (six hours) and reports what
   ran, marked not complete. Ctrl-C (SIGINT to the script) does the
   same at once: on a busy machine, stop it and run it again later.
7. Stops the server (SIGTERM), measures the clone again and writes
   `report.txt` and `report.json` in `<out>`.

The clone stays, so you can look closer (`datalib-doltlite -readonly`
on a store, the run store in `sqlite3`). Delete `<out>/root` when done:
the stores the upgrade rewrote are real disk.

### Embedding

The library's config may send `embed`'s work to Modal
(`embed_on_modal_from_n_chunks`), which spends money and sends text off
the machine. `--embed` decides what the clone does:

| `--embed` | what happens |
|---|---|
| `local` (default) | Removes `embed_on_modal_from_n_chunks` from the clone's config, so every chunk is embedded on this machine. |
| `modal` | Leaves the config as it is: chunks go to Modal as they would from the app, and it costs what the app's would. |
| `off` | Turns every `embed` step off in the clone, so the report times everything but the embedding. |

A clone holds the vectors its library had, so only chunks whose text
the new build changed are embedded again.

## Reporting on an upgrade that already happened

```bash
uv run python scripts/upgrade_timing.py report ~/datalib/stay_alive_1 --out ~/datalib/upgrade_timing/before
```

This reads the newest prepare pass that ran a step (`--job <id>` picks
another; the ids are in the `jobs` table). It clones
`system/runs/runs.sqlite`, `system/supervisor.sqlite` and
`system/disk_stats.sqlite`, with their WAL or journal but not the
shared-memory file, into `<out>/stores`, and reads only those, so it is
safe while the app runs. Two things it cannot know about an upgrade read
after the fact:

- **The load on the machine.** It says so.
- **Which runs were the upgrade's.** Every step process that started
  between the pass opening and the upgrade's request closing is counted.
  If someone asked for a sync in that time, its steps are in the report
  too; the report lists every other request that was open then.

Sizes come from `system/disk_stats.sqlite`, where the app records a
path's size each time it moves: a path's size at an instant is its
newest row by then.

## Comparing two reports

```bash
uv run python scripts/upgrade_timing.py compare before/report.json after_1/report.json --a-label before --b-label after
```

## Reading the report

The times are from the run store's `processes` table (a step process's
start, end and peak RSS) and from the lines each step logs to `log`.

- **Total** runs from the prepare pass opening to the upgrade's request
  closing (`run`: to when the loop went quiet).
- **Upgrade screen up** runs from the pass opening to the upgrade's
  end, the later of the `prepare` job's close and its request's: as long
  as what the app shows may be incomplete.
- **Prepare pass**: from the `prepare` job's open to the upgrade's
  request opening, which the loop does as the pass ends (to the job's
  close when nothing needed a re-run), and for each step
  in `job_steps`, its `--prepare` process. A step's first process after
  the pass opened is its `--prepare`, because no run of a step starts
  before its `--prepare` has exited. "Needs a re-run" is the step's
  `prepare: … it needs a rerun` line. Each migration rung is a pair of
  `datalib_store_meta::ladder` lines: `migrating the store …`, with the
  store's size, then `migrated`, with how long it took.
- **render_markdown re-runs**: every later process of a `render_markdown`
  step, with its `documents_rendered_total` metric. "Wall time" runs from
  the first one's start to the last one's end; "summed" adds them up.
- **Grid and search index**: every run of
  `unified_grid_and_search_index` after its `--prepare`. How many there
  were is the number to watch: each one is a pass over the index. Each
  run's time is split at the lines it logs as each phase ends:

  | phase | from | to |
  |---|---|---|
  | read+write rows | the process's start | `the index is built`, less the next phase |
  | search indexes | | the `took_ms` of every `built the search indexes over the new index` and `remade the search indexes` line: building the SQL indexes over the rows (`x2` when it built them twice) |
  | keywords | `the index is built` | the last `the source's keywords are done` |
  | sweep | the last keywords line | `vectors no chunk names left the inference cache`; the pass that removes the sources no longer searched is in here too |
  | close | the last of those lines | the process's end (counting what search holds, then the WAL checkpoint and close) |

  The index step's lines for its passes after the keywords each carry
  their own `took_ms` ([`logging.md`](logging.md)), which splits these
  two further. An older build writes the sweep's line only when the
  sweep deleted something, and then its time is under "close".

  A phase whose line is missing shows `-`. A build that rewords one of
  these lines leaves it blank, so a change to one of them should change
  `MSG_*` in the script. The run's slow-statement summary line follows.
- **embed**: every later process of an `embed` step, and on Modal, the
  chunks it sent and the step's estimate of their cost.
- **Peak RSS by step**: the largest `processes.peak_rss_bytes` of each
  step, over its `--prepare` and its runs.
- **Sizes before and after**: every path whose size moved by a megabyte
  or more.

### Load

The machine this runs on is often shared with other builds, and a busy
machine stretches every phase. `run` samples the one-minute load average
every five seconds and prints its start, mean and largest value. Compare
two runs only when their loads are alike, or run each more than once.
