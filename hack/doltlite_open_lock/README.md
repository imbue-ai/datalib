# How long does a read-only open hold a store's read lock?

A writer's commit publishes under EXCLUSIVE on the store file, so it
waits for every reader that holds SHARED on it. Up to doltlite 0.51.13 a
read-only open held SHARED while it replayed everything written since
the last checkpoint; 0.51.16 (dolthub/doltlite#5257) holds it only to
find where the log ends. What that means is
[`docs/dev/doltlite.md`](../../docs/dev/doltlite.md) § "Locks and
writers", checked by
`locks::a_read_only_open_replays_without_the_lock_and_a_commit_goes_through`;
this directory measures how long the lock is held.

A writer saves a checkpoint every 8 MB or 2,048 chunks of log by
default, which keeps a replay, and so the old lock hold, to milliseconds
on a synthetic store. `build.sh` raises that threshold, so the open has
the writer's whole log to replay. `scripts/doltlite_open_lock.py` asks
`fcntl` which process holds the lock, and assumes Linux x86_64.

```sh
hack/doltlite_open_lock/build.sh 0.51.13 /tmp/dl
hack/doltlite_open_lock/build.sh 0.51.16 /tmp/dl
python3 scripts/doltlite_open_lock.py /tmp/dl/doltlite-0.51.13-nockpt /tmp/dl/w13 60 50000 10
python3 scripts/doltlite_open_lock.py /tmp/dl/doltlite-0.51.16-nockpt /tmp/dl/w16 60 50000 10
```

## Results — 2026-11-28, a 4-core Linux container

60 commits of 50,000 rows, a 490 MB store, ten opens each:

| | 0.51.13 | 0.51.16 |
|---|---|---|
| reader's open and query | 1,710 ms | 1,271 ms |
| reader holding the read lock | 1,706 ms | under 0.1 ms |
| writer's `COMMIT` issued during an open | 1,746 ms | 2.0 ms |

With the default threshold, on a 2.6 GB store (300 commits of 50,000
rows), both versions open in about 2 ms and hold the lock for under
0.3 ms.
