#!/usr/bin/env -S uv run python
"""Scores the search box against a set of queries whose answers are known.

An eval set names target rows and, for each, queries a person might type to
find it: a few remembered words, search keys like `from:` and `after:`, or a
description in other words. `run` asks every query of the search applet once
per setting (`on`, the search as it opens; `off`, with `semantic:off`; or a
cutoff such as `0.3`, to weigh one against another), records where the target
ranked and how long each answer took, and prints hit rates at 1, 3 and 10, the
mean reciprocal rank and latency percentiles, by query style and by source.
`compare` says which queries moved between two runs; `show` prints what a
query found, for judging the rest of the list by eye; `audit-me` says, per
source, which rows `me` finds in each role and where it and the owner's name
disagree.

The eval set is JSON: {"targets": [{"id", "uuid", "document_uuid", "note",
"queries": [{"q", "style"}]}], "orderings": [{"q", "sort"}]}. A target that
is a whole document is found by any hit in it. A target inside a document, such
as one message of a chat, is found by a hit that lands on it or within
two items of it, about what is on screen when the hit opens; a hit on the
document's own row opens it at the top. A target marked "exact": true is found
only by a hit on the target itself, or on its passage (below). "on its page"
counts any hit in the target's document, however far off, which is how runs
were scored before 2026-12-18; `load` rescores those by where they landed, so
they compare. The
report also says where the first hit on a target's page lands: on the
message, how many messages off, and whether the snippet shown came from it.

A target that the library holds more than once, such as a message two Slack
sources both downloaded, lists its other copies in "also": [{"uuid",
"document_uuid", "source_id"}], and the first of them found is its rank. A
copy may be "exact" where its target is not. `run` first checks that every
target and copy is in the library, in the document it names, with its passage
on the page, and refuses to start when one is not: a target that has moved
would otherwise score as a search that missed.

A target may add
"region", a passage copied from its page, for a long section of a page (a
heading's part of a Notion page or a Google Doc) or one long message (an
email, an LLM's answer); its "uuid" is then the node whose text holds the
passage, the page itself only when the page has no headings. The report
then says whether the words shown came from within about
a screen of that passage and how far off they were, and, closer, whether the
quote itself overlaps the passage and how many characters lie between them.
These do not move its rank, unless the target is "exact" too: then only a hit
whose words came from there finds it, so the right chapter of a novel at the
wrong scene is a miss.
A target's "at", where it sits in its page from 0 to 1, splits the scores by
the page's first, middle and last third, so a search that finds the start of
a long page but not its end shows up. An optional "tz" (an IANA zone) is the
zone the applet runs in, so a bare date in a query (`after:2369-04-15`)
names the same day wherever the laptop is.

Every query searches the whole library, as the search box does, unless it
names a source itself; `--scope source` asks each one again narrowed to its
target's source. `--leave-out-source <id>`, repeatable, asks every query
whose target is in another source with `-source:<id>`: for a source that
quotes the eval set itself, such as the coding sessions that wrote it, whose
copy of a query would otherwise outrank its target. Either way `run` then
looks for the documents, in any source, that hold 20 or more of the set's
queries word for word, and the report gives the scores a second time with
them taken out of each answer. The document a target is in is never taken
out of that target's. A run records how many
rows the library held, since a larger library is a bigger haystack: compare
scores only between runs on the same clone.

`--modes app` sends each query the way the search card does, and is the
number to quote for how long a search takes. The card sends two requests at
once: the rows of the list (`limit=50`) and the groups behind the source
chips. `ms` is how long until the rows arrive; the report also gives each
request's time and how long until all of them answered. Run it on its own,
with `--http`: each answer leaves work cached for the next, so a time taken
after another answer of the same query says little, and the time in a plain
run is too low. What these times leave
out, measured against the real card in a browser: the card then loads the
first row's document into the preview, and a run asks one query straight
after another, which came out about 20% faster than the same requests three
seconds apart, the gap a person leaves.

Times move with whatever else the machine is doing. The report, `compare`
and `history` therefore also give each query's SQL work, which does not: the
steps SQLite's virtual machine took, and the rows its loops visited. Compare
those between two builds on the same clone. Neither is a time: the full-text
index scores a match, or skips along a word's list, inside one step.

A run also keeps what every SQL statement the applet ran for each query did
(by the name it carries: how often it ran, the rows it answered and walked,
the index each of its loops read, its time), and the applet's lines about a
statement that did much work for the rows it answered or took over a second
(docs/dev/logging.md), each under the query being asked when it was written,
in the result's `statements`. The report lists the queries whose statements
did the most work, so a query that ranks well but is slow points to a plan.
The applet `run` starts hands the lines over through its log; with `--http`
they are read from the root's run store afterwards. Lines written outside
any query, chiefly the warm-up's, are kept apart.

Every run records how much memory the search applet held: as it started, once
warm, at the end, the most at any time, and the most during each query. It
is read ten times a second from the applet `run` starts, as macOS's physical
footprint (what Activity Monitor shows: its own memory, compressed or not)
and as resident memory, which also counts the pages of files it has mapped,
memory the system can take back, and falls when the system is short. With
`--http` it is the resident memory `datalib-http` reads every five seconds
(`/metrics`), so a spike between two readings is missed. `history` shows
each run's peak.

`--rankings N` keeps, for each query, every ranking the search merged
(`/search`'s `rankings=`, docs/user/applets.md), so another way of merging
them can be scored offline without asking again. Run it with `--modes 0`:
meaning's rankings then go below the cutoff, and the search as it opens is
that run with meaning cut at 0.65. Asked for its first 1,000, which is as
deep as the search merges, the rankings reproduce the search's own order
exactly.

`first-pages` asks how long a person waits for the first page of a search
that sorts many rows with no index to help (by size, author or title, say).
It asks each of the eval set's `orderings` from a freshly started applet,
times its first page, its next page and the first page again, checks the
rows come in that order with blanks last and no row repeated, and exits 1
when one is wrong or takes over `--budget-ms` (a second). One whose sort or
keys the search does not know is a failure too, "not tested" and given no
time, since the search answers such a one in its default order. Like `run`, it
keeps what each request's statements did, and the report names each
search's costliest statement on its first page and the loop that walked the
most rows, which says whether it read the table or an index. It uses no
search by meaning, so it takes a minute, not half an hour, and needs no
models. Times on a busy machine move several times over between runs:
compare repeated runs, and read a wrong order as a failure and a slow page
as a question.

An eval set built from a real library is that library's data, so it never
goes in this repo: keep it beside the library (Thad's lives in the private
`data_liberation_manual_e2e_test_data` directory, under `search_eval/`, with
its kept runs in `search_eval/history/`). Run against a clone of the root
(`cp -cR` on APFS costs no disk), so a sync does not move the answers
between two runs:

    bazelisk build //datalib/backend:bin
    DATALIB_BIND=127.0.0.1:0 bazel-bin/datalib/backend/bin/datalib-http <clone> --no-open --url-file url &
    uv run python scripts/search_eval.py run --root <clone> --evals <evals.json> --http <base url> --out before.json
    uv run python scripts/search_eval.py run --root <clone> --evals <evals.json> --http <base url> --modes app --out app.json
    uv run python scripts/search_eval.py compare before.json after.json   # what moved
    uv run python scripts/search_eval.py show after.json --missed words   # what a query found
    uv run python scripts/search_eval.py audit-me --root <clone> --name "<owner>"  # where `me` is tagged

By default `run` starts its own `datalib-applet unified_grid_and_search_index`
on the root, which is the applet the app runs, minus the gateway. `--http`
asks a running `datalib-http` instead, through its gateway, the path the
app's requests take: use it for any time you mean to quote. Either way the
first answer of each kind loads what it reads (the applet, the embedding
model, the vectors) and is kept apart as the first search after a launch;
the rest are timed warm. Time binaries built `-c opt`: a plain build
compiles Rust unoptimized, and its SQLite sorts far slower than a
release's. A root last synced by an older build may have no index this
build can read; `run` refuses a root with no rows rather than score an
empty one.

A run is worth keeping when it measures a change or a new baseline. `keep`
cuts it to its scores and each query's rank and time per answer, without
the rows found, and files it in a history directory as
`<date>-<commit>-<note>.json`; `history` prints every kept run, oldest
first, marking where the eval set changed, since scores compare only within
one set. A run records the commit of the checkout it ran from, whether that
checkout was clean, the machine, its load average as the run started and
ended (times taken on a busy machine compare with nothing), and the eval
set's hash; build the applet from that same checkout, or the commit says
nothing:

    uv run python scripts/search_eval.py keep after.json --history <dir> --note "what this measured"
    uv run python scripts/search_eval.py history <dir>
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import ctypes
import datetime
import hashlib
import html
import http.client
import json
import os
import platform
import re
import secrets
import shutil
import socket
import sqlite3
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable, Iterable, Iterator
from pathlib import Path
from typing import Any

MODES = ["on", "off"]
APP = "app"
BUDGET_MS = 1000
DEFAULT_APPLET = "bazel-bin/datalib/backend/bin/datalib-applet"
REPO = Path(__file__).resolve().parent.parent


# macOS's `proc_pid_rusage`, asked for its version 0 (`<sys/resource.h>`):
# where in the answer the resident size and the physical footprint are.
RUSAGE_BYTES, RUSAGE_RESIDENT, RUSAGE_FOOTPRINT = 96, 64, 72


def memory_of(pid: int) -> dict[str, int]:
    """What a process holds in memory now, in bytes. `rss` is what it has in
    RAM, pages of files it has mapped included, less what a system short of
    RAM has compressed or swapped out. `footprint`, on a Mac, is the other
    way about, its own memory wherever it is and no file's pages, and is what
    Activity Monitor shows. Empty once the process is gone."""
    if sys.platform == "darwin":
        answer = ctypes.create_string_buffer(RUSAGE_BYTES)
        if ctypes.CDLL(None).proc_pid_rusage(pid, 0, answer) != 0:
            return {}
        rss, footprint = (
            struct.unpack_from("=Q", answer, at)[0]
            for at in (RUSAGE_RESIDENT, RUSAGE_FOOTPRINT)
        )
        return {"rss": rss, "footprint": footprint}
    try:
        status = Path(f"/proc/{pid}/status").read_text()
    except OSError:
        return {}
    held = re.search(r"^VmRSS:\s+(\d+) kB$", status, re.MULTILINE)
    return {"rss": int(held[1]) * 1024} if held else {}


class MemoryWatch:
    """Reads what the applet holds in memory on an interval, from when it is
    made until `stop`."""

    def __init__(self, read: Callable[[], dict[str, int]], every: float):
        self.read = read
        self.samples: list[tuple[float, dict[str, int]]] = []
        self.done = threading.Event()
        self.thread = threading.Thread(target=self.watch, args=(every,), daemon=True)
        self.sample()
        self.thread.start()

    def sample(self) -> None:
        held = self.read()
        if held:
            self.samples.append((time.time(), held))

    def watch(self, every: float) -> None:
        while not self.done.wait(every):
            self.sample()

    def stop(self) -> None:
        self.done.set()
        self.thread.join(timeout=30)
        self.sample()

    def peak(self, start: float = 0, end: float = float("inf")) -> dict[str, int]:
        """The most of each measure between two instants."""
        out: dict[str, int] = {}
        for at, held in self.samples:
            if start <= at <= end:
                for name, n in held.items():
                    out[name] = max(out.get(name, 0), n)
        return out

    def summary(self, warm_at: float) -> dict[str, dict[str, int]]:
        """What it held as it started, as the first timed query was asked
        and at the end, and the most it held."""
        before = [held for at, held in self.samples if at <= warm_at]
        return {
            "started": self.samples[0][1] if self.samples else {},
            "warm": before[-1] if before else {},
            "ended": self.samples[-1][1] if self.samples else {},
            "peak": self.peak(),
        }


def memory_size(held: dict[str, int] | None) -> str:
    """The footprint where there is one, else what is in RAM."""
    if not held:
        return "?"
    return f"{held.get('footprint', held.get('rss', 0)) / 1e6:.0f} MB"


def memory_lines(record: dict[str, Any]) -> list[str]:
    """How much memory the applet took; none for a run that did not say."""
    held = record.get("memory")
    if not held or not held["peak"]:
        return []
    peak = held["peak"]
    measure = "footprint" if "footprint" in peak else "resident"
    lines = [
        "",
        (
            f"the applet's memory ({measure}): {memory_size(peak)} at most, "
            f"{memory_size(held['started'])} started, {memory_size(held['warm'])} warm, "
            f"{memory_size(held['ended'])} at the end"
            + (
                f"; resident, with the files it has mapped, {peak['rss'] / 1e6:.0f} MB "
                "at most"
                if measure == "footprint"
                else ""
            )
        ),
    ]
    asked = [r for r in record.get("results") or [] if r.get("memory")]
    if asked:
        size = lambda r: r["memory"].get("footprint", r["memory"].get("rss", 0))
        most = max(asked, key=size)
        lines.append(f"most during {most['id']}: {most['q']}")
    return lines


class NotInLibrary(Exception):
    """The applet answered 404."""


class Applet:
    """A search applet this script started, asked directly on its unix
    socket, which is in a directory of its own under `/tmp` since a
    socket's path is limited to about 100 bytes."""

    def __init__(
        self, binary: str, root: Path, tz: str | None = None, patience: float = 300
    ):
        self.patience = patience
        self.secret = secrets.token_hex(16)
        fd, self.secret_file = tempfile.mkstemp(prefix="applet-secret-")
        with os.fdopen(fd, "w") as f:
            f.write(self.secret)
        env = dict(os.environ)
        if tz:
            env["TZ"] = tz
        env["DATALIB_DAG_DATA_ROOT"] = str(root)
        env["DATALIB_APPLET_SECRET_FILE"] = self.secret_file
        env.setdefault("RUST_LOG", "warn")
        env["DATALIB_LOG_FORMAT"] = "json"
        self.socket_dir = tempfile.mkdtemp(prefix="datalib-", dir="/tmp")
        self.socket = os.path.join(self.socket_dir, "s")
        self.proc = subprocess.Popen(
            [binary, "unified_grid_and_search_index", "--socket", self.socket],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        assert self.proc.stdout is not None and self.proc.stderr is not None
        self.logged: list[dict[str, Any]] = []
        self.worked: list[dict[str, Any]] = []
        self.reader = threading.Thread(
            target=read_log, args=(self.proc.stderr, self.logged), daemon=True
        )
        self.reader.start()
        for line in self.proc.stdout:
            if line.strip() == "DATALIB_APPLET_READY":
                break
        else:
            raise SystemExit(f"{binary} exited without saying it was ready")

    def get(self, path: str) -> Any:
        conn = UnixHTTPConnection(self.socket, timeout=self.patience)
        try:
            conn.request("GET", path, headers={"x-datalib-applet-secret": self.secret})
            r = conn.getresponse()
            body = r.read()
        except ConnectionError as e:
            time.sleep(1)
            raise SystemExit(
                f"GET {path}: {e}; applet exit code {self.proc.poll()}"
            ) from e
        finally:
            conn.close()
        if r.status == 404:
            raise NotInLibrary(path)
        if r.status != 200:
            raise SystemExit(f"GET {path}: {r.status} {body.decode()}")
        worked = sql_work_of(r.headers.get(SQL_WORK_HEADER))
        if worked:
            self.worked.append({"at": time.time(), "statements": worked})
        return json.loads(body)

    def statements(self, start: float, end: float) -> list[dict[str, Any]]:
        return [s for s in self.logged if start <= s["at"] <= end]

    def sql_work(self, start: float, end: float) -> list[dict[str, Any]]:
        return [w for w in self.worked if start <= w["at"] <= end]

    def watch_memory(self) -> MemoryWatch:
        return MemoryWatch(lambda: memory_of(self.proc.pid), 0.1)

    def close(self) -> None:
        self.proc.terminate()
        self.proc.wait(timeout=30)
        self.reader.join(timeout=30)
        os.unlink(self.secret_file)
        shutil.rmtree(self.socket_dir, ignore_errors=True)


class UnixHTTPConnection(http.client.HTTPConnection):
    """HTTP to an applet, which listens on a unix socket."""

    def __init__(self, path: str, timeout: float):
        super().__init__("applet", timeout=timeout)
        self.socket_path = path

    def connect(self) -> None:
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.socket_path)


class Gateway:
    """A running `datalib-http`, asked through its applet gateway."""

    def __init__(self, base: str, root: Path):
        self.base = base.rstrip("/")
        self.root = root
        self.token = (root / "system/api-token").read_text().strip()

    def get(self, path: str) -> Any:
        req = urllib.request.Request(
            f"{self.base}/applet/unified_grid_and_search_index{path}",
            headers={"Authorization": f"Bearer {self.token}"},
        )
        try:
            with urllib.request.urlopen(req, timeout=300) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            if e.code == 404:
                raise NotInLibrary(path) from e
            raise

    def statements(self, start: float, end: float) -> list[dict[str, Any]]:
        """What the server filed of its applets' lines about statements,
        from its run store; read after the run, since the server writes it."""
        runs = self.root / "system/runs/runs.sqlite"
        if not runs.exists():
            return []
        db = sqlite3.connect(f"file:{runs}?mode=ro", uri=True)
        try:
            rows = db.execute(
                "SELECT ts_utc, fields FROM log WHERE level = 'warn' AND "
                "ts_utc >= ? AND ts_utc <= ? AND fields LIKE '%applet_target%'",
                (utc_text(start), utc_text(end)),
            ).fetchall()
        finally:
            db.close()
        found = (statement_from_run_store(ts, fields) for ts, fields in rows)
        return [s for s in found if s]

    def sql_work(self, start: float, end: float) -> list[dict[str, Any]]:
        """What the server wrote on its request lines of the applet's
        answers: the statements each ran, from the applet's header."""
        runs = self.root / "system/runs/runs.sqlite"
        if not runs.exists():
            return []
        db = sqlite3.connect(f"file:{runs}?mode=ro", uri=True)
        try:
            rows = db.execute(
                "SELECT ts_utc, json_extract(fields, '$.sql') FROM log "
                "WHERE target = 'http.request' AND ts_utc >= ? AND ts_utc <= ? "
                "AND json_extract(fields, '$.path') LIKE '/applet/unified_grid_and_search_index%' "
                "AND json_extract(fields, '$.sql') IS NOT NULL",
                (utc_text(start), utc_text(end)),
            ).fetchall()
        finally:
            db.close()
        out = []
        for ts, text in rows:
            worked = sql_work_of(text)
            if worked:
                out.append({"at": stamp_seconds(ts), "statements": worked})
        return out

    def watch_memory(self) -> MemoryWatch:
        """As often as the server reads its applets' memory."""
        return MemoryWatch(self.memory, 5)

    def memory(self) -> dict[str, int]:
        req = urllib.request.Request(
            f"{self.base}/metrics", headers={"Authorization": f"Bearer {self.token}"}
        )
        with urllib.request.urlopen(req, timeout=300) as r:
            return applet_memory(r.read().decode())

    def close(self) -> None:
        pass


def applet_memory(metrics: str) -> dict[str, int]:
    """What the search applet holds, from the server's `/metrics`."""
    for line in metrics.splitlines():
        if line.startswith(
            'datalib_applet_rss_bytes{applet="unified_grid_and_search_index"} '
        ):
            return {"rss": int(float(line.split()[-1]))}
    return {}


# What an applet logs about a statement, by its target: one that did much
# work for the rows it answered (`datalib_sql_work`), or one that took over a
# second (sqlx). docs/dev/logging.md has both lines.
STATEMENT_TARGETS = {"datalib::sql_work": "heavy", "sqlx::query": "slow"}
STATEMENT_FIELDS = (
    "file",
    "params",
    "vm_steps",
    "fullscan_steps",
    "rows",
    "rows_returned",
    "elapsed_secs",
)


# The response header in which the applet says what its statements did to
# answer, by name (`datalib_sql_work::SQL_WORK_HEADER`).
SQL_WORK_HEADER = "x-datalib-sql-work"
WORK_SUMS = ("runs", "rows", "rows_scanned", "vm_steps", "micros")


def sql_work_of(text: str | None) -> dict[str, dict[str, Any]]:
    """One answer's statements by name, from the header's JSON."""
    if not text:
        return {}
    try:
        worked = json.loads(text)
    except json.JSONDecodeError:
        return {}
    return worked if isinstance(worked, dict) else {}


def add_work(
    into: dict[str, dict[str, Any]], worked: dict[str, dict[str, Any]]
) -> None:
    """`worked` added to `into`, name by name and loop by loop."""
    for name, w in worked.items():
        t = into.setdefault(
            name, {k: 0 for k in WORK_SUMS} | {"max_micros": 0, "loops": {}}
        )
        for k in WORK_SUMS:
            t[k] += int(w.get(k, 0))
        t["max_micros"] = max(t["max_micros"], int(w.get("max_micros", 0)))
        for loop, n in (w.get("loops") or {}).items():
            t["loops"][loop] = t["loops"].get(loop, 0) + int(n)


# What a query's statements did that a busy machine does not change, where
# its time does.
WORK_COUNTS = {"vm_steps": "SQL steps", "rows_scanned": "rows scanned"}


def work_of(result: dict[str, Any]) -> dict[str, int] | None:
    """What all of one query's statements did, in counts; None when the run
    did not measure it."""
    if "work" in result:
        return result["work"]
    worked = result.get("sql_work")
    if not worked:
        return None
    return {k: sum(int(w.get(k, 0)) for w in worked.values()) for k in WORK_COUNTS}


def millions(n: float) -> str:
    return f"{n / 1e6:.2f}M"


def work_table(results: list[dict[str, Any]]) -> list[str]:
    """The counts a query took, all of its answers together."""
    counted = [w for r in results if (w := work_of(r)) is not None]
    if not counted:
        return []
    lines = [
        "",
        "the SQL work a query took, which a busy machine does not change:",
        "",
        "| work | n | p50 | p90 | max | all of them |",
        "|---|---|---|---|---|---|",
    ]
    for k, name in WORK_COUNTS.items():
        ns = sorted(w[k] for w in counted)
        lines.append(
            f"| {name} | {len(ns)} | {millions(statistics.median(ns))} | "
            f"{millions(ns[min(len(ns) - 1, int(len(ns) * 0.9))])} | "
            f"{millions(ns[-1])} | {millions(sum(ns))} |"
        )
    return lines


def work_moved(
    pairs: list[tuple[dict[str, Any], dict[str, Any]]], top: int = 10
) -> list[str]:
    """The work of the queries two runs both measured, and the ones whose
    steps moved most."""
    both = [
        (r, b, a)
        for was, r in pairs
        if (b := work_of(was)) is not None and (a := work_of(r)) is not None
    ]
    if not both:
        return []
    cell = lambda s: str(s).replace("|", "\\|")
    lines = ["", f"the SQL work of the {len(both)} queries both runs measured:", ""]
    lines += ["| target | query | " + " | ".join(WORK_COUNTS.values()) + " |"]
    lines += ["|---" * (len(WORK_COUNTS) + 2) + "|"]

    def row(name: str, q: str, before: dict[str, int], after: dict[str, int]) -> str:
        moved = [f"{millions(before[k])} → {millions(after[k])}" for k in WORK_COUNTS]
        return f"| {name} | {cell(q)} | " + " | ".join(moved) + " |"

    total = [{k: sum(x[i][k] for x in both) for k in WORK_COUNTS} for i in (1, 2)]
    lines.append(row("all", "", *total))
    moved = [x for x in both if x[1]["vm_steps"] != x[2]["vm_steps"]]
    moved.sort(key=lambda x: -abs(x[2]["vm_steps"] - x[1]["vm_steps"]))
    lines += [row(r["id"], r["q"][:40], b, a) for r, b, a in moved[:top]]
    return lines


def statement_of(
    target: str | None, fields: dict[str, Any], at: float
) -> dict[str, Any] | None:
    kind = STATEMENT_TARGETS.get(target or "")
    if not kind:
        return None
    text = (
        fields.get("statement") or fields.get("db.statement") or fields.get("summary")
    )
    return {
        "at": at,
        "kind": kind,
        "statement": " ".join(str(text or "").split()),
        **{k: fields[k] for k in STATEMENT_FIELDS if k in fields},
    }


def attribute(
    logged: list[dict[str, Any]], windows: list[tuple[float, float]]
) -> tuple[list[list[dict[str, Any]]], list[dict[str, Any]]]:
    """Each statement line under the query that was being asked when it was
    written, one query at a time; the rest (the warm-up's, a search between
    queries) apart."""
    by_query: list[list[dict[str, Any]]] = [[] for _ in windows]
    outside = []
    for s in logged:
        i = next((i for i, (a, b) in enumerate(windows) if a <= s["at"] <= b), None)
        if i is None:
            outside.append(s)
        else:
            by_query[i].append(s)
    return by_query, outside


def stamp_seconds(stamp: str) -> float:
    return datetime.datetime.fromisoformat(stamp).timestamp()


def utc_text(seconds: float) -> str:
    """The run store's spelling of an instant, which sorts as text."""
    at = datetime.datetime.fromtimestamp(seconds, datetime.UTC)
    return at.isoformat(timespec="microseconds")


def statement_from_log_line(line: str) -> dict[str, Any] | None:
    """One line of the applet's own JSON log, if it is about a statement."""
    try:
        e = json.loads(line)
    except json.JSONDecodeError:
        return None
    if not isinstance(e, dict) or str(e.get("level", "")).upper() != "WARN":
        return None
    return statement_of(
        e.get("target"), e.get("fields") or {}, stamp_seconds(e["timestamp"])
    )


def statement_from_run_store(ts_utc: str, fields: str) -> dict[str, Any] | None:
    """One row of the server's log, where it files an applet's line with the
    applet's own target and fields beside its own."""
    outer = json.loads(fields or "{}")
    inner = json.loads(outer.get("applet_fields") or "{}")
    return statement_of(outer.get("applet_target"), inner, stamp_seconds(ts_utc))


def read_log(stream: Any, logged: list[dict[str, Any]]) -> None:
    """Keeps the applet's lines about statements; passes the rest on."""
    for line in stream:
        found = statement_from_log_line(line)
        if found:
            logged.append(found)
            continue
        try:
            e = json.loads(line)
            fields = e.get("fields") or {}
            line = f"applet {e.get('level')} {e.get('target')}: {fields.get('message', '')}\n"
        except (json.JSONDecodeError, AttributeError):
            pass
        sys.stderr.write(line)


def connect(
    args: argparse.Namespace, root: Path, tz: str | None = None
) -> Applet | Gateway:
    if args.http and tz:
        print(
            f"--http: the app reads dates in its own zone, not the eval set's {tz}",
            file=sys.stderr,
        )
    return Gateway(args.http, root) if args.http else Applet(args.applet, root, tz)


def search(
    get: Callable[[str], Any], q: str, mode: str, depth: int, rankings: int = 0
) -> dict[str, Any]:
    asked = q if mode == "on" else f"{q} semantic:{mode}"
    params = {"q": asked, "limit": str(depth)}
    if rankings:
        params["rankings"] = str(rankings)
    return read_answer(get, "/search?" + urllib.parse.urlencode(params))


def document_name(row: dict[str, Any]) -> str | None:
    if row.get("document_uuid") == row.get("uuid"):
        return row.get("name")
    above = row.get("above") or []
    return above[-1].get("name") if above else None


def read_answer(get: Callable[[str], Any], path: str) -> dict[str, Any]:
    started = time.perf_counter()
    try:
        answer = get(path)
    except (OSError, ValueError) as e:  # an answer that failed is a result to record
        return {"error": f"{type(e).__name__}: {e}", "ms": ms_since(started)}
    took = ms_since(started)
    echo = answer.get("query_echo") or {}
    problems = [*answer.get("refused", []), *answer.get("errors", [])]
    if echo.get("search_error"):
        problems.append(f"search: {echo['search_error']}")
    if echo.get("search_index_missing"):
        problems.append("no search index")
    rows = [
        {
            "uuid": r["uuid"],
            "document_uuid": r.get("document_uuid"),
            "source_id": r.get("source_id"),
            "kind": r.get("kind"),
            "title": (document_name(r) or "")[:80],
            "sender": (r.get("sender") or "")[:40],
            "score": r.get("score"),
            # The whole quote, which runs to some 240 characters, so the
            # report can find where on the page it was cut from.
            "snippet": " ".join((r.get("snippet") or "").split())[:400],
            "link": r.get("link"),
        }
        for r in answer.get("rows", [])
    ]
    out: dict[str, Any] = {"ms": took, "total": answer.get("total", 0), "rows": rows}
    if answer.get("rankings"):
        out["rankings"] = answer["rankings"]
    if problems:
        out["error"] = "; ".join(problems)
    return out


def ms_since(started: float) -> int:
    return round((time.perf_counter() - started) * 1000)


# How many items from its target a hit may land and still have found it.
NEAR_ITEMS = 2


def copies_of(target: dict[str, Any]) -> list[dict[str, Any]]:
    """The target, and the target as each of its other copies."""
    return [target, *({**target, **copy} for copy in target.get("also", []))]


def finds(landed: dict[str, Any] | None, exact: bool = False) -> bool:
    """Whether a hit on the target's page that landed there found the
    target. A whole document has no landing, and any hit in it finds it. An
    exact passage is found where the words shown came from near it."""
    if exact and landed is not None and "region_at" in landed:
        return landed["snippet"]
    if landed is None or landed["section"] is None or landed["section"]:
        return True
    return not exact and landed["off"] is not None and landed["off"] <= NEAR_ITEMS


def place(
    target: dict[str, Any], rows: list[dict[str, Any]], pages: Pages
) -> dict[str, Any]:
    """Where the target, or a copy of it, ranked: `rank`, the first row that
    found it; `page_rank`, the first row anywhere on its page; and where that
    first row landed."""
    out: dict[str, Any] = {"rank": None, "page_rank": None}
    for i, row in enumerate(rows, 1):
        for copy in copies_of(target):
            if row["document_uuid"] != copy["document_uuid"]:
                continue
            landed = landing(copy, row, pages)
            if out["page_rank"] is None:
                out["page_rank"] = i
                out["landing"] = landed
            if finds(landed, copy.get("exact", False)):
                return {**out, "rank": i}
    return out


def missing(
    targets: list[dict[str, Any]], get: Callable[[str], Any], pages: Pages
) -> list[str]:
    """What is wrong with each target or copy that this library does not
    hold as the eval set describes it."""
    wrong = []
    for target in targets:
        for copy in copies_of(target):
            named = f"{target['id']}: {copy['uuid']}"
            try:
                node = get(f"/node/{urllib.parse.quote(copy['uuid'])}")
            except NotInLibrary:
                wrong.append(f"{named} is not in this library")
                continue
            if node["document_uuid"] != copy["document_uuid"]:
                wrong.append(
                    f"{named} is in document {node['document_uuid']}, "
                    f"not {copy['document_uuid']}"
                )
                continue
            whole_document = copy["uuid"] == copy["document_uuid"]
            if whole_document and not copy.get("region"):
                continue
            order, text, whole = pages.of(copy["document_uuid"])
            if not whole_document and copy["uuid"] not in order:
                wrong.append(f"{named} is no item of its document's page")
                continue
            held = whole if whole_document else text[copy["uuid"]]
            if plain(copy.get("region", "")) not in held:
                wrong.append(f"{named} does not hold its passage")
    return wrong


WORD_RE = re.compile(r"[a-z0-9]{4,}")


TAG_RE = re.compile(r"</?[A-Za-z!][^>]*>")


def plain(html_text: str) -> str:
    return " ".join(html.unescape(TAG_RE.sub(" ", html_text)).lower().split())


class Pages:
    """Each target page's nodes in order, the text each node's pieces say,
    and the whole page's text, read once from the applet's
    `/chat/<page>?pieces=true`. A piece names the node it is the body of,
    as the document view draws it, so a node holds its own text even where
    the page draws it in no box: a Google Doc's text after a comment
    thread is its `Part`'s, not the thread's."""

    def __init__(self, get: Callable[[str], Any]):
        self.get = get
        self.read: dict[str, tuple[list[str], dict[str, str], str]] = {}

    def of(self, page: str) -> tuple[list[str], dict[str, str], str]:
        if page not in self.read:
            answer = self.get(f"/chat/{urllib.parse.quote(page)}?pieces=true")
            said: dict[str, list[str]] = {}
            everything: list[str] = []
            for uuid, md in pieces_of(answer["pieces"]):
                words = plain(md)
                everything.append(words)
                if uuid:
                    said.setdefault(uuid, []).append(words)
            text = {uuid: " ".join(parts) for uuid, parts in said.items()}
            self.read[page] = (list(said), text, " ".join(everything))
        return self.read[page]


def pieces_of(nodes: list[dict[str, Any]]) -> Iterator[tuple[str | None, str]]:
    """A page's pieces in order, each as the node it is the body of and its
    markdown; a fold's summary is a piece of no node."""
    for node in nodes:
        if "fold" in node:
            yield None, node.get("summary", "")
            yield from pieces_of(node["pieces"])
        else:
            yield node.get("uuid"), node.get("md", "")


# How far either side of a target passage the words shown may come from and
# still count as showing it: about a screen of text.
REGION_REACH = 1500


def from_there(shown: set[str], there: str) -> bool | None:
    """Whether the words shown came from `there`, judged only when enough
    words were shown to tell."""
    if len(shown) < 3:
        return None
    return len(shown & set(WORD_RE.findall(there))) / len(shown) >= 0.6


def best_stretch(
    shown: set[str], whole: str, reach: int
) -> tuple[int, int, int, int] | None:
    """The stretch of the page, no wider than `reach` from its first word's
    start to its last's, that holds the most of the words shown: its first
    word's start, its last word's start and end, and how many of them it
    holds. The first such stretch wins a tie."""
    hits = [
        (m.start(), m.end(), m.group(0))
        for m in WORD_RE.finditer(whole)
        if m.group(0) in shown
    ]
    best: tuple[int, int, int, int] | None = None
    lo, held = 0, {}
    for pos, end, word in hits:
        held[word] = held.get(word, 0) + 1
        while pos - hits[lo][0] > reach:
            gone = hits[lo][2]
            held[gone] -= 1
            if not held[gone]:
                del held[gone]
            lo += 1
        if best is None or len(held) > best[3]:
            best = (hits[lo][0], pos, end, len(held))
    return best


def shown_at(shown: set[str], whole: str) -> int | None:
    """Where in the page the words shown most likely came from: the middle
    of the stretch, REGION_REACH wide, that holds the most of them."""
    found = best_stretch(shown, whole, REGION_REACH) if shown else None
    return None if found is None else (found[0] + found[1]) // 2


ELLIPSIS_RE = re.compile(r"^(?:…|\.\.\.)\s*|\s*(?:…|\.\.\.)$")


def quote_span(snippet: str, whole: str) -> tuple[int, int] | None:
    """Where in the page the quote sits, as character offsets: the quote
    word for word, else the stretch no wider than it holding most of its
    words, since the quote is cut from markdown and the page is HTML. None
    when no stretch holds most of them."""
    text = ELLIPSIS_RE.sub("", plain(snippet))
    if not text:
        return None
    at = whole.find(text)
    if at >= 0:
        return at, at + len(text)
    shown = set(WORD_RE.findall(text))
    found = best_stretch(shown, whole, len(text)) if len(shown) >= 3 else None
    if found is None or found[3] / len(shown) < 0.6:
        return None
    return found[0], found[2]


def chars_apart(span: tuple[int, int], start: int, end: int) -> int:
    """How many characters lie between a span and [start, end): 0 when
    they overlap."""
    return max(0, start - span[1], span[0] - end)


def landing(
    target: dict[str, Any], row: dict[str, Any], pages: Pages
) -> dict[str, Any] | None:
    """Where a hit on the target's page landed, for a target that is a
    section of its page or a passage (`region`) of it: on the target
    section or not, how many sections off, and whether the words shown came
    from the target section, or from near the passage; for a passage, also
    how many characters lie between the quote and it."""
    region = target.get("region")
    whole_page = target["uuid"] == target.get("document_uuid")
    if whole_page and not region:
        return None
    order, text, whole = pages.of(target["document_uuid"])
    shown = set(WORD_RE.findall(row["snippet"].lower()))
    out: dict[str, Any] = {"section": None, "off": None}
    if not whole_page:
        section = row["uuid"]
        out["section"] = section == target["uuid"]
        at = {uuid: i for i, uuid in enumerate(order)}
        # A document with no text of its own still opens at its top.
        at.setdefault(target["document_uuid"], -1)
        out["off"] = (
            abs(at[section] - at[target["uuid"]])
            if section in at and target["uuid"] in at
            else None
        )
    if not region:
        return {**out, "snippet": from_there(shown, text.get(target["uuid"], ""))}
    at = whole.index(plain(region))
    # A page's title is often all a hit on a one-section page shows, and its
    # words recur all through the page: the words shown count as the passage
    # only where they best match the page near it, and a snippet too short to
    # place shows nothing of it.
    near = whole[max(0, at - REGION_REACH) : at + len(region) + REGION_REACH]
    seen = shown_at(shown, whole)
    close = (
        seen is not None
        and at - REGION_REACH <= seen <= at + len(region) + REGION_REACH
    )
    quoted = quote_span(row["snippet"], whole)
    apart = None if quoted is None else chars_apart(quoted, at, at + len(plain(region)))
    return {
        **out,
        "snippet": bool(close and from_there(shown, near)),
        "region_at": round(at / len(whole), 3),
        "shown_at": None if seen is None else round(seen / len(whole), 3),
        "on_region": None if apart is None else apart == 0,
        "region_chars": apart,
    }


# The list a search opens on asks for this many rows (`PAGE` in
# ui/src/cards/SearchList.ce.vue).
APP_PAGE = 50
# ui/src/grid/query.ts's `WORD`, ui/src/cards/search.ts's `SOURCE`.
QUERY_WORD = re.compile(r'-?[A-Za-z_][\w.]*:"(?:[^"\\]|\\.)*"?|"(?:[^"\\]|\\.)*"?|\S+')
SOURCE_WORD = re.compile(r"^(source|source_id):")


def app_requests(q: str) -> dict[str, str]:
    """What the search card sends for a new search, by what each is for: the
    rows of the list it opens on (ui/src/cards/SearchList.ce.vue), and the
    groups behind the source chips, which ignore the query's own source
    (`loadSources`)."""

    rows = urllib.parse.urlencode({"q": q, "limit": str(APP_PAGE)})
    others = [w for w in QUERY_WORD.findall(q) if not SOURCE_WORD.match(w)]
    chips = urllib.parse.urlencode({"q": " ".join(others), "by": "source_ref"})
    return {"rows": "/search?" + rows, "chips": "/search/groups?" + chips}


def ask_as_app(get: Callable[[str], Any], q: str) -> dict[str, Any]:
    """Every request at once, as the card sends them. `ms` is how long until
    the rows arrive, which is what a person waits for; `settled_ms` is how
    long until the chips have answered too."""
    asked = app_requests(q)
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(asked)) as pool:
        running = {
            name: pool.submit(read_answer, get, path) for name, path in asked.items()
        }
        answers = {name: f.result() for name, f in running.items()}
    times = {name: a["ms"] for name, a in answers.items()}
    return {**answers["rows"], "settled_ms": max(times.values()), "requests": times}


def run(args: argparse.Namespace) -> None:
    evals = json.loads(Path(args.evals).read_text())
    modes = args.modes.split(",")
    for m in modes:
        if m not in [*MODES, APP] and not re.fullmatch(r"0?\.\d+|0|1", m):
            raise SystemExit(
                f"--modes: {m!r} is not one of {', '.join(MODES)}, {APP}, or a cutoff"
            )
    if APP in modes and len(modes) > 1:
        raise SystemExit(
            f"--modes: ask {APP} on its own: an answer asked first leaves the next "
            "one's work cached, and its time would say nothing"
        )
    root = Path(args.root).expanduser()
    # Read before the first query: the checkout can move while a run takes
    # its half hour, and the applet was built from what it was at the start.
    made = provenance(args, evals.get("tz"))
    server = connect(args, root, evals.get("tz"))
    memory = server.watch_memory()
    pages = Pages(server.get)
    results: list[dict[str, Any]] = []
    asked_of: list[dict[str, Any]] = []
    windows: list[tuple[float, float]] = []
    started = time.time()
    try:
        # The first answer of each kind pays for loading what it reads
        # (the applet itself, behind a gateway; the embedding model; the
        # vectors): kept apart, and the rest are timed warm.
        first_ms = {
            m: (
                ask_as_app(server.get, "warm up")
                if m == APP
                else search(server.get, "warm up", m, 1)
            )["ms"]
            for m in modes
        }
        held = corpus(server.get)
        if not held:
            raise SystemExit(
                f"{root} has no rows this build can read: sync it with this build first"
            )
        only = set(args.only.split(",")) if args.only else None
        targets = [t for t in evals["targets"] if not only or t["id"] in only]
        wrong = missing(targets, server.get, pages)
        if wrong:
            raise SystemExit(
                f"{len(wrong)} targets are not where {args.evals} says; mend it first:\n"
                + "\n".join(wrong)
            )
        started = time.time()
        for t in targets:
            for query in t["queries"]:
                q = scoped(query["q"], t) if args.scope == "source" else query["q"]
                q = left_out(q, t, args.leave_out_source)
                by_mode = {}
                asked_at = time.time()
                for m in modes:
                    a = (
                        ask_as_app(server.get, q)
                        if m == APP
                        else search(server.get, q, m, args.depth, args.rankings)
                    )
                    by_mode[m] = {**a, **place(t, a.get("rows", []), pages)}
                asked_of.append(t)
                results.append(
                    {
                        "id": t["id"],
                        "source_id": t.get("source_id"),
                        "q": query["q"],
                        "asked": q,
                        "style": query.get("style", ""),
                        "at": t.get("at"),
                        "modes": by_mode,
                    }
                )
                windows.append((asked_at, time.time()))
                line = "  ".join(
                    f"{m}={fmt_rank(by_mode[m].get('rank'))} ({by_mode[m]['ms']}ms)"
                    for m in by_mode
                )
                print(f"{t['id']} {query['q'][:60]:<60} {line}", file=sys.stderr)
        ended = time.time()
        # After the last timed answer: these searches read what the queries do.
        quoted = quoting(
            server.get, (q["q"] for t in evals["targets"] for q in t["queries"])
        )
        aside = {d["document_uuid"] for d in quoted["documents"]}
        for t, r in zip(asked_of, results, strict=True):
            for a in r["modes"].values():
                a["aside"] = set_aside(t, a, aside, pages)
    finally:
        memory.stop()
        server.close()
    logged = server.statements(started, ended)
    by_query, outside = attribute(logged, windows)
    for r, found, (asked_at, answered_at) in zip(
        results, by_query, windows, strict=True
    ):
        r["statements"] = found
        r["memory"] = memory.peak(asked_at, answered_at)
    worked, _ = attribute(server.sql_work(started, ended), windows)
    for r, answers in zip(results, worked, strict=True):
        r["sql_work"] = {}
        for a in answers:
            add_work(r["sql_work"], a["statements"])
    record = {
        "root": str(root),
        "evals": str(args.evals),
        "depth": args.depth,
        "via": args.http or "applet",
        "scope": args.scope,
        "leave_out_source": args.leave_out_source,
        "corpus": held,
        "quoting": quoted,
        "memory": memory.summary(started),
        "first_ms": first_ms,
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "provenance": {**made, "load": [*made["load"], round(os.getloadavg()[0], 1)]},
        "results": results,
        "statements_outside_queries": outside,
    }
    Path(args.out).write_text(json.dumps(record, indent=1, ensure_ascii=False) + "\n")
    print(report(record))


# A document holding this many of the set's queries word for word is about the
# eval set, such as a coding session that ran it. A few it could hold by chance.
QUOTES_MANY = 20
# A shorter query is words any document could say together.
QUOTE_WORDS = 3
QUOTERS_LISTED = 200


def quoting(
    get: Callable[[str], Any], queries: Iterable[str], many: int = QUOTES_MANY
) -> dict[str, Any]:
    """The documents that hold at least `many` of `queries` word for word,
    the most first, and the queries whose search for them failed."""
    unanswered: list[str] = []
    held: dict[str, dict[str, Any]] = {}
    for q in sorted({" ".join(words_in(q)) for q in queries}):
        if len(q.split()) < QUOTE_WORDS:
            continue
        found = search(get, f'"{q}"', "off", QUOTERS_LISTED)
        if found.get("error"):
            unanswered.append(q)
            continue
        for document, row in {r["document_uuid"]: r for r in found["rows"]}.items():
            entry = held.setdefault(
                document,
                {
                    "document_uuid": document,
                    "source_id": row["source_id"],
                    "queries": 0,
                },
            )
            entry["queries"] += 1
    found_many = [d for d in held.values() if d["queries"] >= many]
    return {
        "documents": sorted(
            found_many, key=lambda d: (-d["queries"], d["document_uuid"])
        ),
        "unanswered": unanswered,
    }


def words_in(q: str) -> list[str]:
    return re.findall(r"[^\W_]+", q.lower())


def set_aside(
    target: dict[str, Any], answer: dict[str, Any], quoters: set[str], pages: Pages
) -> dict[str, Any]:
    """Where the target ranks among the rows read once those in `quoters` are
    taken out, and the highest place one of them had. A target's own
    document, or a copy's, stays."""
    aside = quoters - {copy["document_uuid"] for copy in copies_of(target)}
    rows = answer.get("rows", [])
    left = [row for row in rows if row["document_uuid"] not in aside]
    placed = place(target, left, pages)
    quoted_at = next(
        (i for i, row in enumerate(rows, 1) if row["document_uuid"] in aside), None
    )
    return {
        "rank": placed["rank"],
        "page_rank": placed["page_rank"],
        "quoted_at": quoted_at,
    }


def quoting_table(record: dict[str, Any], modes: list[str]) -> list[str]:
    """The scores again without the documents that quote the eval set. A run
    from before they were looked for has none."""
    if not record.get("quoting"):
        return []
    quoters, unanswered = (record["quoting"][k] for k in ("documents", "unanswered"))
    missed = f"{len(unanswered)} searches for documents that quote the set failed"
    failed = ["", missed] if unanswered else []
    if not quoters:
        return [*failed, "", f"no document quotes {QUOTES_MANY} of the set's queries"]
    by_source = collections.Counter(d["source_id"] for d in quoters)
    lines = [
        *failed,
        "",
        (
            f"with the {len(quoters)} documents set aside that hold {QUOTES_MANY} or "
            "more of the set's queries word for word ("
            + ", ".join(f"{n} in {s}" for s, n in by_source.most_common())
            + "), among the rows read:"
        ),
        "",
        "| answer | n | @1 | @3 | @10 | MRR | queries with one in the top 10 |",
        "|---|---|---|---|---|---|---|",
    ]
    for m in modes:
        answers = [r["modes"][m] for r in record["results"] if m in r["modes"]]
        if not all("aside" in a for a in answers):
            continue
        cleared = [{"modes": {m: {**a, **a["aside"]}}} for a in answers]
        s = scores(cleared, m)
        if s:
            crowded = sum((a["aside"]["quoted_at"] or 11) <= 10 for a in answers)
            lines.append(
                f"| {m} | {s['n']} | {s['@1']:.0%} | {s['@3']:.0%} | {s['@10']:.0%} | "
                f"{s['mrr']:.2f} | {crowded} |"
            )
    return lines


# The field of a row each sortable column shows, and how to read it.
def as_stamp(value: Any) -> datetime.datetime:
    stamp = datetime.datetime.fromisoformat(str(value))
    return stamp if stamp.tzinfo else stamp.replace(tzinfo=datetime.UTC)


SORT_FIELDS: dict[str, tuple[str, Callable[[Any], Any]]] = {
    "touched_at": ("touched_at", as_stamp),
    "created_at": ("created_at", as_stamp),
    "modified_at": ("modified_at", as_stamp),
    "size_bytes": ("size_bytes", int),
    "item_count": ("item_count", int),
    "author_ref": ("author", lambda v: str(v).lower()),
    "name_ref": ("name", lambda v: str(v).lower()),
    "kind": ("kind", lambda v: str(v).lower()),
}


def out_of_order(rows: list[dict[str, Any]], sort: str) -> str | None:
    """What breaks the order `sort`'s first column promises across `rows`, or
    None: a value on the wrong side of the one before, or a value after a blank,
    since a row with nothing to sort by comes last whichever way it runs. A
    column a row cannot show is not checked."""
    column, _, direction = sort.split(",")[0].partition(":")
    if column not in SORT_FIELDS:
        return None
    field, read = SORT_FIELDS[column]
    previous: Any = None
    blank_at: int | None = None
    for i, row in enumerate(rows):
        value = row.get(field)
        if value in (None, ""):
            blank_at = i if blank_at is None else blank_at
            continue
        if blank_at is not None:
            return f"row {i} has a value after the blank at row {blank_at}"
        shown = read(value)
        if previous is not None and (
            shown > previous if direction == "desc" else shown < previous
        ):
            return f"row {i} is on the wrong side of row {i - 1}"
        previous = shown
    return None


def ordered_page(
    get: Callable[[str], Any], q: str, sort: str, offset: int = 0
) -> tuple[dict[str, Any], int]:
    params = {"q": q, "sort": sort, "limit": str(APP_PAGE), "offset": str(offset)}
    started = time.perf_counter()
    answer = get("/search?" + urllib.parse.urlencode(params))
    return answer, ms_since(started)


def first_pages(args: argparse.Namespace) -> None:
    """Each ordering's first page as a person waits for it, the search not yet
    asked since the applet started; the next page, which should only slice what
    that listed; and the first page again. Keeps counts and times, never rows."""
    evals = json.loads(Path(args.evals).read_text())
    orderings = evals.get("orderings")
    if not orderings:
        raise SystemExit(f"{args.evals} has no `orderings`")
    root = Path(args.root).expanduser()
    made = provenance(args, evals.get("tz"))
    server = connect(args, root, evals.get("tz"))
    memory = server.watch_memory()
    results: list[dict[str, Any]] = []
    # One window per request, (entry, which page, start, end), so each
    # page's statements can be filed under it once the server has said.
    windows: list[tuple[int, str, float, float]] = []
    started = time.time()
    try:
        # Kept apart: the first request of all pays for opening the index.
        _, opening_ms = ordered_page(server.get, "is:document", "touched_at:desc")
        opened = time.time()
        for o in orderings:
            q, sort = o["q"], o["sort"]
            asked_at = time.time()
            first, first_ms = ordered_page(server.get, q, sort)
            unasked = refusals(first)
            if unasked:
                results.append({"q": q, "sort": sort, "unasked": unasked})
                print(f"{q or '(everything)'} by {sort}: {unasked}", file=sys.stderr)
                continue
            windows.append((len(results), "first", asked_at, time.time()))
            problems: list[str] = []
            rows = first.get("rows", [])
            entry: dict[str, Any] = {
                "q": q,
                "sort": sort,
                "total": first.get("total", 0),
                "first_ms": first_ms,
            }
            if first.get("next_offset") is not None:
                asked_at = time.time()
                following, entry["next_ms"] = ordered_page(
                    server.get, q, sort, first["next_offset"]
                )
                windows.append((len(results), "next", asked_at, time.time()))
                problems += refusals(following)
                more = following.get("rows", [])
                held = {r["uuid"] for r in rows}
                if any(r["uuid"] in held for r in more):
                    problems.append("the next page repeats a row")
                rows = [*rows, *more]
            asked_at = time.time()
            _, entry["again_ms"] = ordered_page(server.get, q, sort)
            windows.append((len(results), "again", asked_at, time.time()))
            wrong = out_of_order(rows, sort)
            if wrong:
                problems.append(wrong)
            entry["problems"] = problems
            results.append(entry)
            print(
                f"{q or '(everything)'} by {sort}: {entry['total']} rows, "
                f"first page {first_ms} ms",
                file=sys.stderr,
            )
    finally:
        memory.stop()
        server.close()
    worked, _ = attribute(
        server.sql_work(started, time.time()), [(a, b) for _, _, a, b in windows]
    )
    for (i, page, _, _), answers in zip(windows, worked, strict=True):
        work = results[i].setdefault("sql_work", {}).setdefault(page, {})
        for a in answers:
            add_work(work, a["statements"])
    record = {
        "root": str(root),
        "evals": str(args.evals),
        "via": args.http or "applet",
        "budget_ms": args.budget_ms,
        "opening_ms": opening_ms,
        "memory": memory.summary(opened),
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "provenance": {**made, "load": [*made["load"], round(os.getloadavg()[0], 1)]},
        "first_pages": results,
    }
    if args.out:
        Path(args.out).write_text(
            json.dumps(record, indent=1, ensure_ascii=False) + "\n"
        )
    print(first_pages_report(record))
    if any(failings(r, args.budget_ms) for r in results):
        raise SystemExit(1)


def refusals(answer: dict[str, Any]) -> list[str]:
    """Why an answer is not to the search asked: a term it refused, or a sort
    it does not know and answered in the default order instead."""
    return [*answer.get("refused", []), *answer.get("errors", [])]


def failings(r: dict[str, Any], budget_ms: int) -> list[str]:
    """What an ordered search did wrong, one that was never asked for first."""
    if r.get("unasked"):
        return [f"**not tested**: {why}" for why in r["unasked"]]
    slow = [f"over {budget_ms} ms"] if r["first_ms"] > budget_ms else []
    return [*r["problems"], *slow]


def first_pages_report(record: dict[str, Any]) -> str:
    budget = record["budget_ms"]
    unasked = sum(1 for r in record["first_pages"] if r.get("unasked"))
    lines = [
        (
            f"{len(record['first_pages'])} ordered searches via {record['via']}; "
            f"the first request of all, opening the index, took {record['opening_ms']} ms"
        ),
        *(
            [f"**{unasked} of them were not tested: mend the eval set**"]
            if unasked
            else []
        ),
        "",
        (
            "| search | sort | rows | first page ms | next page ms | again ms "
            "| problems | the first page's costliest statement |"
        ),
        "|---|---|---|---|---|---|---|---|",
    ]
    for r in record["first_pages"]:
        if r.get("unasked"):
            said = "; ".join(failings(r, budget)).replace("|", "\\|")
            lines.append(f"| `{r['q']}` | `{r['sort']}` | - | - | - | - | {said} | |")
            continue
        over = " **over**" if r["first_ms"] > budget else ""
        lines.append(
            f"| `{r['q']}` | `{r['sort']}` | {r['total']} | {r['first_ms']}{over} | "
            f"{r.get('next_ms', '-')} | {r['again_ms']} | {'; '.join(r['problems'])} | "
            f"{costliest((r.get('sql_work') or {}).get('first') or {})} |"
        )
    first_pages = [
        {"sql_work": (r.get("sql_work") or {}).get("first") or {}}
        for r in record["first_pages"]
        if not r.get("unasked")
    ]
    lines += memory_lines(record)
    lines += work_table(first_pages)
    lines += sql_work_table(first_pages)
    return "\n".join(lines)


def costliest(work: dict[str, dict[str, Any]]) -> str:
    """The statement that took the most time, its time, the rows it walked
    and the loop that walked most, which names the index it read."""
    if not work:
        return ""
    name, w = max(work.items(), key=lambda kv: kv[1]["micros"])
    text = (
        f"{name}: {w['micros'] / 1000:.0f} ms, {w['rows_scanned']} rows walked, "
        f"{busiest_loop(w)}"
    )
    return text.replace("|", "\\|")


def provenance(args: argparse.Namespace, tz: str | None) -> dict[str, Any]:
    """Where a run came from, so a kept run can be read beside another: the
    checkout the applet is meant to be built from, the machine and its load
    average as the run started and ended (times move with both), the zone
    its dates were read in, and which eval set."""

    def git(*a: str) -> str:
        return subprocess.run(
            ["git", *a], cwd=REPO, stdout=subprocess.PIPE, text=True, check=True
        ).stdout.strip()

    return {
        "commit": git("rev-parse", "HEAD"),
        "dirty": git("status", "--porcelain", "--untracked-files=no") != "",
        "applet": None if args.http else args.applet,
        "host": platform.node(),
        "machine": f"{platform.system()} {platform.machine()}, {os.cpu_count()} cpus",
        "load": [round(os.getloadavg()[0], 1)],
        "tz": tz if tz and not args.http else time.strftime("%Z"),
        "evals_sha256": hashlib.sha256(Path(args.evals).read_bytes()).hexdigest(),
    }


def scoped(q: str, target: dict[str, Any]) -> str:
    """`q` narrowed to the target's source, as a person who knew where it was
    would ask; a query that names a source already is asked as it is."""
    return q if "source:" in q else f"{q} source:{target['source_id']}"


def left_out(q: str, target: dict[str, Any], sources: list[str]) -> str:
    """`q` asked without each source in `sources` but the target's own, so a
    source that quotes the eval set (the sessions that wrote it) cannot rank
    above the target; a query that names a source already is asked as it is."""
    if "source:" in q:
        return q
    own = {copy["source_id"] for copy in copies_of(target)}
    return " ".join([q, *(f"-source:{s}" for s in sources if s not in own)])


def corpus(get: Callable[[str], Any]) -> dict[str, int]:
    """How many rows each source holds: the haystack every query searches,
    so a score is read beside the corpus it was measured on."""
    groups = get(
        "/search/groups?" + urllib.parse.urlencode({"q": "", "by": "source_ref"})
    )
    return {g["values"][0] or "": g["count"] for g in groups["groups"]}


def fmt_rank(r: int | None) -> str:
    return "-" if r is None else str(r)


def scores(results: list[dict[str, Any]], mode: str) -> dict[str, float] | None:
    answers = [r["modes"][mode] for r in results if mode in r["modes"]]
    if not answers:
        return None
    ranks = [a.get("rank") for a in answers]
    n = len(answers)
    ms = sorted(a["ms"] for a in answers)

    def found(k: int) -> float:
        return sum(1 for r in ranks if r is not None and r <= k) / n

    return {
        "n": n,
        "@1": found(1),
        "@3": found(3),
        "@10": found(10),
        "any": found(10**9),
        "page@10": sum(1 for a in answers if (a.get("page_rank") or 11) <= 10) / n,
        "over_budget": sum(1 for x in ms if x > BUDGET_MS),
        "mrr": sum(1 / r for r in ranks if r) / n,
        "errors": sum(1 for a in answers if a.get("error")),
        "p50_ms": statistics.median(ms),
        "p90_ms": ms[min(n - 1, int(n * 0.9))],
        "max_ms": ms[-1],
    }


def corpus_line(held: dict[str, int]) -> str:
    return f"corpus: {sum(held.values())} rows in {len(held)} sources"


def statement_work(s: dict[str, Any]) -> str:
    if s["kind"] == "heavy":
        return f"{s.get('vm_steps', 0) / 1e6:.1f}M steps for {s.get('rows', 0)} rows"
    return f"{s.get('elapsed_secs', 0):.1f} s"


def statements_table(results: list[dict[str, Any]], top: int = 20) -> list[str]:
    """The queries whose statements did the most work for what they found
    (`heavy`), then those with a statement over a second (`slow`): a plan to
    look at, beside a read that was merely slow."""
    asked = [r for r in results if r.get("statements")]
    if not asked:
        return []

    def weight(r: dict[str, Any]) -> tuple[float, float]:
        found = r["statements"]
        steps = sum(s.get("vm_steps", 0) for s in found if s["kind"] == "heavy")
        secs = sum(s.get("elapsed_secs", 0) for s in found if s["kind"] == "slow")
        return steps, secs

    lines = [
        "",
        (
            f"statements logged while a query was asked ({len(asked)} queries; "
            f"the {min(top, len(asked))} with the most work):"
        ),
        "",
        "| target | query | heavy | slow | the heaviest | its file | its statement |",
        "|---|---|---|---|---|---|---|",
    ]
    for r in sorted(asked, key=weight, reverse=True)[:top]:
        found = r["statements"]
        worst = max(
            found,
            key=lambda s: (
                s["kind"] == "heavy",
                s.get("vm_steps", 0),
                s.get("elapsed_secs", 0),
            ),
        )
        n_heavy = sum(s["kind"] == "heavy" for s in found)
        cell = lambda t: t.replace("|", "\\|")
        lines.append(
            f"| {r['id']} | {cell(r['q'][:40])} | {n_heavy} | {len(found) - n_heavy} | "
            f"{statement_work(worst)} | {Path(worst.get('file') or '').name} | "
            f"{cell(worst['statement'][:100])} |"
        )
    return lines


def busiest_loop(w: dict[str, Any]) -> str:
    loops = w.get("loops") or {}
    if not loops:
        return ""
    loop, n = max(loops.items(), key=lambda kv: kv[1])
    return f"{loop} ({n})"


def sql_work_table(results: list[dict[str, Any]], top: int = 25) -> list[str]:
    """Every statement the queries ran, by name, the ones that took the most
    time first: how often, the rows they walked for the rows they answered,
    and the loop that walked the most, which names the index it read."""
    total: dict[str, dict[str, Any]] = {}
    for r in results:
        add_work(total, r.get("sql_work") or {})
    if not total:
        return []
    cell = lambda s: str(s).replace("|", "\\|")
    lines = [
        "",
        (
            f"statements the queries ran ({len(total)} names; the {min(top, len(total))} "
            "that took the most time):"
        ),
        "",
        "| statement | runs | rows scanned | rows | ms | slowest ms | the loop that walked most |",
        "|---|---|---|---|---|---|---|",
    ]
    for name, w in sorted(total.items(), key=lambda kv: -kv[1]["micros"])[:top]:
        lines.append(
            f"| {cell(name)} | {w['runs']} | {w['rows_scanned']} | {w['rows']} | "
            f"{w['micros'] / 1000:.1f} | {w['max_micros'] / 1000:.1f} | "
            f"{cell(busiest_loop(w))} |"
        )
    return lines


def report(record: dict[str, Any]) -> str:
    results = record["results"]
    cutoffs = sorted({m for r in results for m in r["modes"]} - {*MODES, APP, "ui"})
    modes = [
        m
        for m in [*MODES, *cutoffs, APP, "ui"]
        if any(m in r["modes"] for r in results)
    ]
    lines = [
        (
            f"{len(results)} queries over {len({r['id'] for r in results})} targets, "
            f"top {record['depth']}, via {record['via']}"
            + (", each narrowed to its target's source" if record.get("scope") else "")
            + "".join(
                f", without {s} but for its own targets"
                for s in record.get("leave_out_source") or []
            )
        ),
        corpus_line(record.get("corpus") or {}),
        "",
        f"| answer | n | @1 | @3 | @10 | found | MRR | on its page @10 | errors | p50 ms | p90 ms | max ms | over {BUDGET_MS} ms |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for m in modes:
        s = scores(results, m)
        if s:
            lines.append(
                f"| {m} | {s['n']} | {s['@1']:.0%} | {s['@3']:.0%} | {s['@10']:.0%} | "
                f"{s['any']:.0%} | {s['mrr']:.2f} | {s['page@10']:.0%} | {s['errors']} | {s['p50_ms']:.0f} | "
                f"{s['p90_ms']:.0f} | {s['max_ms']:.0f} | {s['over_budget']} |"
            )
    lines += quoting_table(record, modes)
    lines += memory_lines(record)
    lines += requests_table(results)
    lines += work_table(results)
    lines += statements_table(results)
    lines += sql_work_table(results)
    if record.get("first_ms"):
        lines += ["", f"the first answer, cold, in ms: {record['first_ms']}"]
    lines += [
        "",
        "where a hit on the page lands, for targets that are a section of a page:",
        "",
        "| answer | hits | on the section | within 2 | median off | snippet from it |",
        "|---|---|---|---|---|---|",
    ]
    for m in modes:
        landed = [x for x in landings(results, m) if x["section"] is not None]
        if not landed:
            continue
        offs = [x["off"] for x in landed if x["off"] is not None]
        n = len(landed)
        lines.append(
            f"| {m} | {n} | {sum(x['section'] for x in landed) / n:.0%} | "
            f"{sum(1 for o in offs if o <= 2) / n:.0%} | "
            f"{f'{statistics.median(offs):g}' if offs else '-'} | "
            f"{share([x['snippet'] for x in landed])} |"
        )
    lines += region_table(results, modes)
    lines += position_table(results, modes)
    for split in ("style", "source_id"):
        lines += ["", f"found in the top 10, by {split}:", ""]
        lines.append("| " + split + " | n | " + " | ".join(modes) + " |")
        lines.append("|---" * (len(modes) + 2) + "|")
        for value in sorted({str(r.get(split)) for r in results}):
            subset = [r for r in results if str(r.get(split)) == value]
            cells = []
            for m in modes:
                s = scores(subset, m)
                cells.append("" if s is None else f"{s['@10']:.0%}")
            lines.append(f"| {value} | {len(subset)} | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def landings(results: list[dict[str, Any]], mode: str) -> list[dict[str, Any]]:
    return [
        r["modes"][mode]["landing"]
        for r in results
        if r["modes"].get(mode, {}).get("landing")
    ]


def share(judged: list[bool | None]) -> str:
    told = [x for x in judged if x is not None]
    return f"{sum(told) / len(told):.0%} of {len(told)}" if told else "-"


def region_table(results: list[dict[str, Any]], modes: list[str]) -> list[str]:
    """For targets that are a passage of a long page: whether the words a
    hit shows came from near that passage, and how far off they were; and
    whether the quote itself overlaps the passage, and how many characters
    lie between them. A run from before the quote was placed shows `-`.
    Each answer is split again by where its hit landed: on the item that
    holds the passage, or on another item of its page, whose quote cannot
    show the passage whatever it quotes."""
    lines = [
        "",
        "where the words shown come from, for targets that are a passage of a page:",
        "",
        (
            "| answer | hits | from near the passage | median distance, share of page "
            "| quote on the passage | median chars off |"
        ),
        "|---|---|---|---|---|---|",
    ]
    rows = 0
    for m in modes:
        landed = [x for x in landings(results, m) if "region_at" in x]
        if not landed:
            continue
        rows += 1
        lines.append(region_row(m, landed))
        for where, on_item in (("on its item", True), ("elsewhere on its page", False)):
            split = [x for x in landed if (x["section"] is not False) == on_item]
            if split:
                lines.append(region_row(f"{m}, {where}", split))
    return lines if rows else []


def region_row(answer: str, landed: list[dict[str, Any]]) -> str:
    apart = [
        abs(x["shown_at"] - x["region_at"])
        for x in landed
        if x.get("shown_at") is not None
    ]
    chars = [x["region_chars"] for x in landed if x.get("region_chars") is not None]
    return (
        f"| {answer} | {len(landed)} | {share([x['snippet'] for x in landed])} | "
        f"{f'{statistics.median(apart):.0%}' if apart else '-'} | "
        f"{share([x.get('on_region') for x in landed])} | "
        f"{f'{statistics.median(chars):g}' if chars else '-'} |"
    )


POSITIONS = (("start", 0.0), ("middle", 1 / 3), ("end", 2 / 3))


def position_of(at: float) -> str:
    return [name for name, lo in POSITIONS if at >= lo][-1]


def position_table(results: list[dict[str, Any]], modes: list[str]) -> list[str]:
    """For targets that say where they sit in their page (`at`): found, and
    landed where the target is, by the page's first, middle and last third.
    Landed means on the target section, or for a passage of a one-section
    page, words shown from near it."""
    placed = [r for r in results if r.get("at") is not None]
    if not placed:
        return []
    lines = [
        "",
        "by where the target sits in its page (found in the top 10 · landed on it, of hits):",
        "",
        "| third | n | " + " | ".join(modes) + " |",
        "|---" * (len(modes) + 2) + "|",
    ]
    for name, _ in POSITIONS:
        subset = [r for r in placed if position_of(r["at"]) == name]
        if not subset:
            continue
        cells = []
        for m in modes:
            s = scores(subset, m)
            if s is None:
                cells.append("")
                continue
            landed = [
                x["section"] if x["section"] is not None else x["snippet"]
                for x in landings(subset, m)
            ]
            cells.append(f"{s['@10']:.0%} · {share(landed)}")
        lines.append(f"| {name} | {len(subset)} | " + " | ".join(cells) + " |")
    return lines


def requests_table(results: list[dict[str, Any]]) -> list[str]:
    """How long each request the app sends took, for a run of `app`."""
    taken: dict[str, list[int]] = {}
    for r in results:
        for name, ms in r["modes"].get(APP, {}).get("requests", {}).items():
            taken.setdefault(name, []).append(ms)
    settled = [
        r["modes"][APP]["settled_ms"]
        for r in results
        if "settled_ms" in r["modes"].get(APP, {})
    ]
    if not taken:
        return []
    taken["all of them answered"] = settled
    lines = [
        "",
        "what the app asks at once, and how long each took:",
        "",
        f"| request | n | p50 ms | p90 ms | max ms | over {BUDGET_MS} ms |",
        "|---|---|---|---|---|---|",
    ]
    for name, ms in taken.items():
        ms = sorted(ms)
        lines.append(
            f"| {name} | {len(ms)} | {statistics.median(ms):.0f} | "
            f"{ms[min(len(ms) - 1, int(len(ms) * 0.9))]} | {ms[-1]} | "
            f"{sum(1 for x in ms if x > BUDGET_MS)} |"
        )
    return lines


def load(path: str) -> dict[str, Any]:
    """A results file, its merged answer as `on`: older files call it `fused`,
    `default` or `hybrid`. One whose `rank` is the first hit anywhere on the
    target's page is rescored by where that hit landed; the few that did not
    record a landing keep their rank."""
    record = json.loads(Path(path).read_text())
    for r in record["results"]:
        modes = r["modes"]
        for old in ("fused", "default", "hybrid"):
            if old in modes and "on" not in modes:
                modes["on"] = modes.pop(old)
        for a in modes.values():
            if "page_rank" not in a:
                a["page_rank"] = a.get("rank")
                if not finds(a.get("landing")):
                    a["rank"] = None
    return record


KEPT_ANSWER_KEYS = (
    "rank",
    "page_rank",
    "ms",
    "error",
    "landing",
    "tab",
    "total",
    "settled_ms",
    "requests",
    "aside",
)


def keep(args: argparse.Namespace) -> None:
    """A run, cut to what a history needs: its scores and each query's rank
    and time per answer, without the rows it found. `report` and `compare`
    read a kept run as they read a whole one; `show` needs the rows."""
    record = load(args.results)
    made = record.get("provenance") or {}
    commit = args.commit or made.get("commit")
    if not commit:
        raise SystemExit(
            f"{args.results} does not say what it was built from; pass --commit"
        )
    kept = {
        "note": args.note,
        "at": record["at"],
        "provenance": {**made, "commit": commit},
        **{
            k: record.get(k)
            for k in (
                *("depth", "via", "scope", "leave_out_source", "corpus"),
                *("quoting", "memory", "first_ms"),
            )
        },
        "results": [
            {
                **{
                    k: r.get(k)
                    for k in (
                        *("id", "source_id", "q", "asked", "style", "at"),
                        "memory",
                    )
                },
                "work": work_of(r),
                "modes": {
                    m: {k: a[k] for k in KEPT_ANSWER_KEYS if k in a}
                    for m, a in r["modes"].items()
                },
            }
            for r in record["results"]
        ],
    }
    day = record["at"][:10]
    slug = re.sub(r"[^a-z0-9]+", "-", args.note.lower()).strip("-")[:60].strip("-")
    out = Path(args.history) / f"{day}-{commit[:9]}-{slug}.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(kept, indent=1, ensure_ascii=False) + "\n")
    print(out)


def ran_at(at: str) -> datetime.datetime:
    return datetime.datetime.strptime(at, "%Y-%m-%dT%H:%M:%S%z")


def history(args: argparse.Namespace) -> None:
    """Every kept run, oldest first: found in the top 10, mean reciprocal
    rank and median time per answer. Scores compare only between runs on
    the same eval set; a change of set is marked where it happens."""
    answers = [*MODES, APP]
    print(
        "| at | commit | note | rows | load | peak memory | SQL steps p50 | "
        + " | ".join(answers)
        + " |"
    )
    print("|---" * (len(answers) + 7) + "|")
    evals = None
    kept = [load(str(path)) for path in Path(args.history).glob("*.json")]
    for record in sorted(kept, key=lambda r: ran_at(r["at"])):
        made = record.get("provenance") or {}
        note = record.get("note", "")
        if evals is not None and made.get("evals_sha256") != evals:
            note = f"**new eval set** {note}"
        evals = made.get("evals_sha256")
        commit = made.get("commit", "?")[:9] + ("+" if made.get("dirty") else "")
        cells = []
        for m in answers:
            s = scores(record["results"], m)
            cells.append(
                ""
                if s is None
                else f"{s['@10']:.0%} · {s['mrr']:.2f} · {s['p50_ms']:.0f} ms"
            )
        rows = sum((record.get("corpus") or {}).values())
        busy = " to ".join(str(x) for x in made.get("load", [])) or "?"
        held = memory_size((record.get("memory") or {}).get("peak"))
        steps = [w["vm_steps"] for r in record["results"] if (w := work_of(r))]
        worked = millions(statistics.median(steps)) if steps else ""
        print(
            f"| {record['at'][:16]} | {commit} | {note} | {rows} | {busy} | {held} | {worked} | "
            + " | ".join(cells)
            + " |"
        )


def compare(args: argparse.Namespace) -> None:
    before = load(args.before)
    after = load(args.after)
    old = {(r["id"], r["q"]): r for r in before["results"]}
    print("before:\n" + report(before) + "\n\nafter:\n" + report(after) + "\n")
    pairs = [(old[k], r) for r in after["results"] if (k := (r["id"], r["q"])) in old]
    print("\n".join(work_moved(pairs)) + "\n")
    print("| target | query | answer | before | after |")
    print("|---|---|---|---|---|")
    for r in after["results"]:
        was = old.get((r["id"], r["q"]))
        if not was:
            continue
        for m, a in r["modes"].items():
            b = was["modes"].get(m)
            if b is None or b.get("rank") == a.get("rank"):
                continue
            print(
                f"| {r['id']} | {r['q']} | {m} | {fmt_rank(b.get('rank'))} | {fmt_rank(a.get('rank'))} |"
            )


def show(args: argparse.Namespace) -> None:
    record = load(args.results)
    for r in record["results"]:
        if args.id and r["id"] not in args.id.split(","):
            continue
        if args.missed and all(
            a.get("rank") is not None and a["rank"] <= 10
            for m, a in r["modes"].items()
            if m in args.missed.split(",")
        ):
            continue
        print(f"\n=== {r['id']} [{r['style']}] {r['q']}")
        for m, a in r["modes"].items():
            if m == "ui":
                print(f"  ui opens {a['tab']}: rank {fmt_rank(a['rank'])}")
                continue
            print(
                f"  {m}: rank {fmt_rank(a.get('rank'))} of {a.get('total')} in {a['ms']} ms"
                + (f"  ERROR {a['error']}" if a.get("error") else "")
            )
            for i, row in enumerate(a.get("rows", [])[: args.top], 1):
                print(
                    f"    {i:2} {row['source_id']:<22} {row['kind'] or '':<20} "
                    f"{row['title'][:40]:<40} | {row['snippet'][:90]}"
                )


def audit_me(args: argparse.Namespace) -> None:
    """Whether `me` is tagged where it should be. For each source: its
    rows, and how many `from:me`, `to:me` and `with:me` find. With
    `--name`, also the rows written under that name that `from:me` misses,
    and the rows `from:me` finds under another name, a few of each shown."""
    root = Path(args.root).expanduser()
    server = connect(args, root)

    def ask(q: str, limit: int = 0) -> dict[str, Any]:
        answer = search(server.get, q, "off", limit)
        if answer.get("error"):
            raise SystemExit(f"{q!r}: {answer['error']}")
        return answer

    try:
        groups = server.get(
            "/search/groups?" + urllib.parse.urlencode({"q": "", "by": "source_ref"})
        )
        sources = sorted(g["values"][0] for g in groups["groups"] if g["values"][0])
        header = "| source | rows | from:me | to:me | with:me |"
        if args.name:
            header += f' from "{args.name}", not me | me, not "{args.name}" |'
        print(header)
        print("|---" * (header.count("|") - 1) + "|")
        shown: list[str] = []
        for source in sources:
            scope = f"source:{source}"
            cells = [str(ask(scope)["total"])]
            cells += [
                str(ask(f"{role}:me {scope}")["total"])
                for role in ("from", "to", "with")
            ]
            if args.name:
                for q in (
                    f'from:"{args.name}" -from:me {scope}',
                    f'from:me -from:"{args.name}" {scope}',
                ):
                    found = ask(q, args.samples)
                    cells.append(str(found["total"]))
                    for row in found["rows"]:
                        shown.append(
                            f"{q}\n    {row['sender']} | {row['title'][:50]} | {row['snippet'][:80]}"
                        )
            print(f"| {source} | " + " | ".join(cells) + " |")
        if shown:
            print("\nsamples:")
            print("\n".join(shown))
    finally:
        server.close()


def main() -> None:
    p = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = p.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run", help="ask every query and score the answers")
    r.add_argument("--root", required=True, help="the data root to search")
    r.add_argument("--evals", required=True, help="the eval set (JSON)")
    r.add_argument("--out", required=True, help="where to write the results (JSON)")
    r.add_argument(
        "--modes",
        default=",".join(MODES),
        help=f"settings to ask with, of {','.join(MODES)} or a cutoff; or {APP} alone",
    )
    r.add_argument(
        "--depth", type=int, default=20, help="rows to read from each answer"
    )
    r.add_argument(
        "--rankings",
        type=int,
        default=0,
        help="also keep each ranking the search fused, its first this many "
        "documents with their places and scores, for trying other fusions",
    )
    r.add_argument("--only", help="target ids to run, comma-separated")
    r.add_argument(
        "--scope",
        choices=["source"],
        help="narrow every query to its target's source, as `source:` would",
    )
    r.add_argument(
        "--leave-out-source",
        action="append",
        default=[],
        metavar="SOURCE",
        help="ask every query whose target is elsewhere with `-source:SOURCE`; "
        "repeatable",
    )
    r.add_argument(
        "--applet", default=DEFAULT_APPLET, help="the datalib-applet binary to start"
    )
    r.add_argument(
        "--http", help="a running datalib-http's base URL, to ask through its gateway"
    )
    r.set_defaults(func=run)
    f = sub.add_parser(
        "first-pages", help="time the eval set's ordered searches and check their order"
    )
    f.add_argument("--root", required=True, help="the data root to search")
    f.add_argument("--evals", required=True, help="the eval set (JSON)")
    f.add_argument("--out", help="where to write the results (JSON)")
    f.add_argument(
        "--budget-ms",
        type=int,
        default=BUDGET_MS,
        help="the most a first page may take; over it, the command exits 1",
    )
    f.add_argument(
        "--applet", default=DEFAULT_APPLET, help="the datalib-applet binary to start"
    )
    f.add_argument(
        "--http", help="a running datalib-http's base URL, to ask through its gateway"
    )
    f.set_defaults(func=first_pages)
    c = sub.add_parser("compare", help="what moved between two runs")
    c.add_argument("before")
    c.add_argument("after")
    c.set_defaults(func=compare)
    k = sub.add_parser("keep", help="add a run to a history of runs, cut to its scores")
    k.add_argument("results")
    k.add_argument("--history", required=True, help="the history's directory")
    k.add_argument("--note", required=True, help="what this run measured, a few words")
    k.add_argument(
        "--commit", help="the Datalib commit, for a run that did not record one"
    )
    k.set_defaults(func=keep)
    h = sub.add_parser("history", help="the kept runs, oldest first")
    h.add_argument("history", help="the history's directory")
    h.set_defaults(func=history)
    s = sub.add_parser("show", help="print what each query found")
    s.add_argument("results")
    s.add_argument("--id", help="target ids, comma-separated")
    s.add_argument(
        "--missed", help="only queries that missed the top 10 in any of these answers"
    )
    s.add_argument("--top", type=int, default=5)
    s.set_defaults(func=show)
    a = sub.add_parser(
        "audit-me",
        help="per source, the rows `me` finds in each role, and where it and the owner's name disagree",
    )
    a.add_argument("--root", required=True, help="the data root to search")
    a.add_argument(
        "--name", help="a name the owner writes under, to check `from:me` against"
    )
    a.add_argument(
        "--samples", type=int, default=3, help="rows to show of each disagreement"
    )
    a.add_argument(
        "--applet", default=DEFAULT_APPLET, help="the datalib-applet binary to start"
    )
    a.add_argument(
        "--http", help="a running datalib-http's base URL, to ask through its gateway"
    )
    a.set_defaults(func=audit_me)
    args = p.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
