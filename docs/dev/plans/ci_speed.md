# CI: what could make it faster next

**Status: open (2026-12-15), moved out of [`../ci.md`](../ci.md),
nothing built.** In the order they are worth trying. The measurements
they rest on are in
[`audits/2026-12-15_ci_speed.md`](../audits/2026-12-15_ci_speed.md).
Once one is built, put what a reader of `ci.md` needs there and delete
the item here.

1. **The jobs that now set the time**: `e2e sandboxes` and `bazel build
   :dist (musl static)`, each about 830 s after a change to a shared
   crate. Each job added is another runner per run and
   another chance to lose DNS to BuildBuddy.
2. **BuildBuddy remote execution** (`--config=remote`): −34% on a cold
   run, measured in #324, and 496 s and 604 s against the runner's 1565
   s on #1139's `datalib_etl` change, once the executors' cache held the
   tree. Left dispatch-only: in every run
   `//datalib/backend/applets:applet_unittests` timed out at 300 s on
   the executors; on a runner it takes ~30 s. That is the thing to
   explain before this can gate anything.
3. **A warm runner.** GitHub-hosted runners are fresh VMs, so the
   image pull (55–90 s) and the analysis (16 s) are paid every job.
   BuildBuddy's hosted CI runners keep the bazel server and its caches
   between runs, which removes both; self-hosted runners do the same
   at the cost of a machine. Either is a cost decision, not a config
   change.
4. **Blast radius**: what a cold run has to rebuild, and a design
   question per crate (`ci.md` §"Reading a run" has the `rdeps`
   queries that count what each costs).
