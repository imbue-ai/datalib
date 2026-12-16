"""How long a read-only doltlite open holds the store's SHARED lock.

usage: python3 scripts/doltlite_open_lock.py <doltlite-cli> <scratch_dir> <commits> <rows_per_commit> <opens>

A writer process creates a store and commits <commits> batches, then stays
open. A reader process opens the store read-only <opens> times; for each
open this polls F_GETLK on SQLite's SHARED byte range and records how long
the reader held it, beside the open's wall time. Then, <opens> times, the
writer holds a pending insert, a reader starts opening, and the writer's
COMMIT is timed. Linux x86_64 only (the `struct flock` layout).
"""

import fcntl
import os
import statistics
import struct
import subprocess
import sys
import time

SHARED_FIRST = 0x40000000 + 2
SHARED_SIZE = 510
FLOCK = "hhqqi4x"


def shared_lock_holder(fd: int) -> int | None:
    req = struct.pack(FLOCK, fcntl.F_WRLCK, os.SEEK_SET, SHARED_FIRST, SHARED_SIZE, 0)
    l_type, _, _, _, pid = struct.unpack(FLOCK, fcntl.fcntl(fd, fcntl.F_GETLK, req))
    return None if l_type == fcntl.F_UNLCK else pid


class Writer:
    def __init__(self, cli: str, store: str) -> None:
        self.proc = subprocess.Popen(
            [cli, "-batch", store],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
        self.n = 0

    def run(self, sql: str) -> list[str]:
        assert self.proc.stdin and self.proc.stdout
        self.n += 1
        marker = f"done{self.n}"
        self.proc.stdin.write(f"{sql}\nSELECT '{marker}';\n")
        self.proc.stdin.flush()
        out = []
        while (line := self.proc.stdout.readline()).strip() != marker:
            if not line:
                raise SystemExit("the writer exited: " + "".join(out))
            out.append(line)
        return out


def summary(xs: list[float]) -> str:
    return f"median {statistics.median(xs) * 1e3:.1f} ms, max {max(xs) * 1e3:.1f} ms"


def main() -> None:
    cli, scratch = sys.argv[1], sys.argv[2]
    commits, per, opens = (int(a) for a in sys.argv[3:6])
    os.makedirs(scratch, exist_ok=True)
    store = os.path.join(scratch, "s.doltlite_db")
    for p in (store, os.path.join(scratch, ".s.doltlite_db-lock")):
        if os.path.exists(p):
            os.remove(p)
    w = Writer(cli, store)
    w.run(".timeout 5000\nCREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT, w TEXT);")
    for b in range(commits):
        lo, hi = b * per + 1, (b + 1) * per
        w.run(
            f"WITH RECURSIVE n(i) AS (SELECT {lo} UNION ALL SELECT i+1 FROM n WHERE i<{hi}) "
            "INSERT INTO t SELECT i, printf('row %d', i), hex(randomblob(64)) FROM n; "
            f"SELECT dolt_commit('-Am', 'batch {b}');"
        )
    size_mb = os.path.getsize(store) / 1e6
    print(
        f"{commits} commits, {commits * per} rows, {size_mb:.0f} MB; the writer stays open"
    )

    probe = os.open(store, os.O_RDONLY)
    reader = [cli, "-readonly", store, "SELECT COUNT(*) FROM t"]
    held, wall = [], []
    for _ in range(opens):
        start = time.perf_counter()
        r = subprocess.Popen(reader, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        first = last = None
        while r.poll() is None:
            if shared_lock_holder(probe) == r.pid:
                last = time.perf_counter()
                first = first or last
        wall.append(time.perf_counter() - start)
        held.append(0.0 if first is None or last is None else last - first)
        assert r.stdout and r.stdout.read().decode().strip() == str(commits * per)
    print(f"reader open and query:        {summary(wall)}")
    print(f"reader holding the read lock: {summary(held)}")

    commit = []
    for k in range(opens):
        w.run(f"BEGIN; INSERT INTO t VALUES (-{k + 1}, 'new', '');")
        r = subprocess.Popen(
            reader, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        while shared_lock_holder(probe) != r.pid and r.poll() is None:
            pass
        start = time.perf_counter()
        out = w.run("COMMIT;")
        commit.append(time.perf_counter() - start)
        assert not out, out
        r.wait()
    print(f"writer COMMIT during an open: {summary(commit)}")
    os.close(probe)


if __name__ == "__main__":
    main()
