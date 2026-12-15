# Doltlite: what is still to be measured

**Status: open questions (2026-12-15), moved out of
[`../doltlite.md`](../doltlite.md), nothing built.** Each item below was
true on an older doltlite, or was seen only in a shell probe, and
nothing in the tree checks it. Once one is measured through sqlx and the
real `commit_run`, put the fact in `doltlite.md` with its test and
delete the item here.

- **Two writers, each on a branch of its own, through `commit_run`.**
  A shell probe with a 5 s busy timeout saw none fail. Measuring it
  needs a role in `doltlite_two_process_test` that seals on a named
  branch. Our one-writer rule does not rest on the answer
  ([`../doltlite.md`](../doltlite.md#locks-and-writers)).
- **An open reader after a peer's `dolt_gc()`.** A shell probe saw an
  open read-only connection stay on the pre-gc state for good, even
  across transactions, and an already-open connection keep reading a
  commit a fold had deleted. Nothing runs gc on a store a reader holds
  open, but confirm through sqlx before relying on either answer.
- **How long a large store takes to open while it is being written.**
  On a real library during a sync, with a 1–5 GB render store, the
  first statement on each reopen took 1.1–2.8 s on 0.51.13, whose open
  held the read lock through its replay; not measured on 0.51.16. The
  Manage counts skip a running step's stores on the strength of that
  number (`datalib/backend/problem_mutes/README.md`).
- **Full-size numbers.** The 1.3 GB read-transaction measurement and
  the multi-GB open time were taken on 0.50.3 and earlier against real
  stores, and re-checked only on synthetic ones since. A 197 MB store
  opens in 0.01 s on the shipped build, and a synthetic 2.6 GB one (one
  table, 15 million rows in 300 commits, its writer still open) in
  about 2 ms on 0.51.13 and 0.51.16 alike: a writer saves a checkpoint
  every 8 MB of log, which keeps the replay short. Whether a real
  store's open grows with its size is not known.
