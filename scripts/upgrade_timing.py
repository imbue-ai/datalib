#!/usr/bin/env -S uv run python
"""Times what an upgrade costs on a real library.

`run` clones a data root with `cp -c` (an APFS clone: instant, and it costs
no disk until written), starts a newer build's `datalib-http` on the clone,
which runs the prepare pass and the re-runs that pass asks for exactly as
the app does, waits until the loop is idle with nothing open, stops the
server and reports where the time went. `report` writes the same report for
an upgrade that already happened, from copies of a root's run store and
request store: the live library's last upgrade is the "before" to a clone's
"after". `compare` sets two reports side by side.

A report names a library's step ids, sizes and times, and quotes no record.
It is still that library's, so it goes in the directory given with `--out`,
never in this tree. How to run it and what each phase means:
docs/dev/upgrade_timing.md.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import platform
import re
import shutil
import signal
import sqlite3
import subprocess
import sys
import time
import tomllib
from collections.abc import Iterable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parent.parent
DEFAULT_BIN = REPO / "bazel-out/darwin_arm64-opt/bin/datalib/backend/bin"
INDEX_FUNCTION = "unified_grid_and_search_index"
UPGRADE_REQUESTER = "upgrade"
EMBED_FUNCTIONS = ("embed", "embed_images")
# What sends a step's work to Modal, where it costs money.
MODAL_PARAMS = ("embed_on_modal_from_n_chunks", "embed_on_modal_from_n_pictures")
TURNED_OFF_BY = "upgrade_timing.py, measuring an upgrade on this clone"
POLL_SECONDS = 5.0
QUIET_SECONDS = 15.0

# The log lines the report reads, as the code that writes them spells them.
# A build that rewords one leaves that phase blank in the report rather than
# wrong.
MSG_BUILT = "built the search indexes over the new index"
MSG_REMADE = "remade the search indexes"
MSG_INDEXED = "the index is built"
MSG_KEYWORDS = "the source's keywords are done"
MSG_SWEPT = "vectors no chunk names left the inference cache"
MSG_EMPTIED_PARTS = "the grid index's tables of these parts were in another shape"
MSG_NEEDS_RERUN = "it needs a rerun"
LADDER_TARGET = "datalib_store_meta::ladder"
PREPARE_TARGET = "datalib_step::prepare"
RUNNER_TARGET = "datalib_dag::runner"


# --- reading the stores ---------------------------------------------------


def parse_ts(text: str) -> datetime.datetime:
    return datetime.datetime.fromisoformat(text)


def now_utc() -> str:
    return datetime.datetime.now(datetime.UTC).isoformat()


def seconds(a: str | datetime.datetime, b: str | datetime.datetime) -> float:
    start = parse_ts(a) if isinstance(a, str) else a
    end = parse_ts(b) if isinstance(b, str) else b
    return (end - start).total_seconds()


def connect(path: Path, read_only: bool = False) -> sqlite3.Connection:
    if read_only:
        con = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=30)
    else:
        con = sqlite3.connect(path, timeout=30)
    con.row_factory = sqlite3.Row
    return con


@dataclass
class Line:
    ts: datetime.datetime
    target: str
    msg: str
    fields: dict[str, Any]


@dataclass
class Proc:
    process_id: str
    step: str
    run_id: str | None
    started: datetime.datetime
    finished: datetime.datetime | None
    exit_code: int | None
    signal: int | None
    peak_rss: int | None
    git_hash: str | None
    lines: list[Line] = field(default_factory=list)

    @property
    def function(self) -> str:
        return self.step.rsplit("/", 1)[-1]

    def took(self, end: datetime.datetime) -> float:
        return ((self.finished or end) - self.started).total_seconds()


def read_procs(runs: sqlite3.Connection, since: str, until: str) -> list[Proc]:
    rows = runs.execute(
        "SELECT process_id, step, run_id, started_at_utc, finished_at_utc, exit_code, "
        "signal, peak_rss_bytes, git_hash FROM processes "
        "WHERE process = 'step' AND started_at_utc >= ? AND started_at_utc <= ? "
        "ORDER BY started_at_utc",
        (since, until),
    ).fetchall()
    procs = [
        Proc(
            process_id=r["process_id"],
            step=r["step"],
            run_id=r["run_id"],
            started=parse_ts(r["started_at_utc"]),
            finished=parse_ts(r["finished_at_utc"]) if r["finished_at_utc"] else None,
            exit_code=r["exit_code"],
            signal=r["signal"],
            peak_rss=r["peak_rss_bytes"],
            git_hash=r["git_hash"],
        )
        for r in rows
    ]
    for p in procs:
        for r in runs.execute(
            "SELECT ts_utc, target, msg, fields FROM log WHERE process_id = ? "
            "AND level IN ('info', 'warn', 'error') ORDER BY seq",
            (p.process_id,),
        ):
            try:
                fields = json.loads(r["fields"]) if r["fields"] else {}
            except json.JSONDecodeError:
                fields = {}
            p.lines.append(
                Line(parse_ts(r["ts_utc"]), r["target"] or "", r["msg"], fields)
            )
    return procs


def metric(
    runs: sqlite3.Connection, run_id: str | None, step: str, name: str
) -> int | None:
    if run_id is None:
        return None
    row = runs.execute(
        "SELECT sum(value) FROM metrics WHERE run_id = ? AND step = ? AND name = ?",
        (run_id, step, name),
    ).fetchone()
    return row[0] if row and row[0] is not None else None


# --- the pure part: what the rows say ---------------------------------------


def split_prepares(
    procs: Iterable[Proc], prepared: Iterable[str]
) -> tuple[dict[str, Proc], list[Proc]]:
    """Each step in the pass ran `--prepare` first: no run of a step starts
    before its `--prepare` has exited. So its first process in the window is
    the `--prepare`, and every later one is a run."""
    want = set(prepared)
    prepares: dict[str, Proc] = {}
    runs: list[Proc] = []
    for p in procs:
        if p.step in want and p.step not in prepares:
            prepares[p.step] = p
        else:
            runs.append(p)
    return prepares, runs


def rungs(lines: Iterable[Line]) -> list[dict[str, Any]]:
    """Each migration rung a `--prepare` climbed: the store's size as it
    began, the versions, and how long it took."""
    out: list[dict[str, Any]] = []
    for line in lines:
        if line.target != LADDER_TARGET:
            continue
        f = line.fields
        if line.msg.startswith("migrating the store"):
            out.append(
                {
                    "name": f.get("name"),
                    "ladder": f.get("ladder"),
                    "from": f.get("from"),
                    "to": f.get("version"),
                    "store_bytes": f.get("store_bytes"),
                    "ms": None,
                }
            )
        elif line.msg == "migrated":
            for rung in reversed(out):
                if rung["ms"] is None and rung["name"] == f.get("name"):
                    rung["ms"] = f.get("ms")
                    break
    return out


def slow_summary(lines: Iterable[Line]) -> str | None:
    """The runner's one line on the statements that were slow in a process."""
    for line in lines:
        if line.target == RUNNER_TARGET and "slow statement" in line.msg:
            return line.msg
    return None


def index_phases(
    start: datetime.datetime, end: datetime.datetime, lines: list[Line]
) -> dict[str, Any]:
    """Where one run of the grid and search index spent its time, from the
    lines it logs at each phase's end. A phase whose line is missing (a run
    that failed, or a build that rewords it) is `None`."""
    built_ms = sum(
        int(line.fields.get("took_ms", 0))
        for line in lines
        if line.msg in (MSG_BUILT, MSG_REMADE)
    )
    indexed = next((line for line in lines if line.msg == MSG_INDEXED), None)
    keywords = [line for line in lines if line.msg == MSG_KEYWORDS]
    swept = next((line for line in lines if line.msg == MSG_SWEPT), None)
    total = (end - start).total_seconds()
    phases: dict[str, Any] = {
        "total_s": total,
        "read_and_write_s": None,
        "search_indexes_s": built_ms / 1000 if indexed or built_ms else None,
        "keywords_s": None,
        "sweep_s": None,
        "close_s": None,
        "rows": None,
        "documents_read": None,
        "keyword_sources": len(keywords),
        "keyword_documents_put": sum(int(k.fields.get("put", 0)) for k in keywords),
        "vectors_swept": swept.fields.get("swept") if swept else None,
        "search_index_builds": sum(
            1 for line in lines if line.msg in (MSG_BUILT, MSG_REMADE)
        ),
    }
    if indexed is None:
        return phases
    phases["rows"] = indexed.fields.get("rows")
    phases["documents_read"] = indexed.fields.get("read")
    phases["read_and_write_s"] = (indexed.ts - start).total_seconds() - built_ms / 1000
    mark = indexed.ts
    if keywords:
        phases["keywords_s"] = (keywords[-1].ts - mark).total_seconds()
        mark = keywords[-1].ts
    if swept is not None:
        phases["sweep_s"] = (swept.ts - mark).total_seconds()
        mark = swept.ts
    phases["close_s"] = (end - mark).total_seconds()
    return phases


def screen_seconds(
    job_closed: str | None,
    request_closed: str | None,
    asked_for_reruns: bool,
    t0: datetime.datetime,
    end: datetime.datetime,
) -> float:
    """The app's upgrade screen stands from the pass opening until the
    upgrade is over: its job closed, and the upgrade's request too when the
    pass asked for re-runs. A build that keeps the job open until they are
    done closes it last; an earlier one closed it with the pass. One still
    open stood until the end of what was read."""
    closes = [job_closed] + ([request_closed] if asked_for_reruns else [])
    if all(closes):
        return seconds(t0, max(c for c in closes if c))
    return (end - t0).total_seconds()


def proc_row(p: Proc, t0: datetime.datetime, end: datetime.datetime) -> dict[str, Any]:
    return {
        "step": p.step,
        "start_s": (p.started - t0).total_seconds(),
        "took_s": p.took(end),
        "peak_rss_bytes": p.peak_rss,
        "exit_code": p.exit_code,
        "signal": p.signal,
        "finished": p.finished is not None,
    }


# --- the report ------------------------------------------------------------


def pick_job(
    sup: sqlite3.Connection, job_id: str | None, after: str | None
) -> sqlite3.Row | None:
    if job_id:
        return sup.execute("SELECT * FROM jobs WHERE id = ?", (job_id,)).fetchone()
    if after:
        return sup.execute(
            "SELECT * FROM jobs WHERE kind = 'prepare' AND opened_at_utc >= ? "
            "ORDER BY opened_at_utc LIMIT 1",
            (after,),
        ).fetchone()
    # The newest pass that ran a step: every start runs one, mostly empty.
    return sup.execute(
        "SELECT j.* FROM jobs j WHERE j.kind = 'prepare' AND EXISTS "
        "(SELECT 1 FROM job_steps s WHERE s.job_id = j.id) "
        "ORDER BY j.opened_at_utc DESC LIMIT 1"
    ).fetchone()


def analyze(
    runs_db: Path,
    sup_db: Path,
    *,
    job_id: str | None = None,
    after: str | None = None,
    until: str | None = None,
) -> dict[str, Any]:
    sup = connect(sup_db)
    runs = connect(runs_db)
    job = pick_job(sup, job_id, after)
    if job is None:
        raise SystemExit(f"{sup_db}: no prepare pass that ran a step")
    opened = job["opened_at_utc"]
    pass_steps = sup.execute(
        "SELECT step, state, error FROM job_steps WHERE job_id = ? ORDER BY ord",
        (job["id"],),
    ).fetchall()
    request = sup.execute(
        "SELECT * FROM requests WHERE opened_by = ? AND opened_at_utc >= ? "
        "ORDER BY opened_at_utc LIMIT 1",
        (UPGRADE_REQUESTER, opened),
    ).fetchone()
    closes = [job["closed_at_utc"]] + ([request["closed_at_utc"]] if request else [])
    complete = all(closes)
    # The loop opens the upgrade's request as the pass ends. A build that
    # keeps the job open until the re-runs are done closes the job last;
    # an earlier one closed it with the pass, and the request last.
    pass_ended = request["opened_at_utc"] if request else job["closed_at_utc"]
    if until:
        end_text = until
    elif complete:
        end_text = max(closes)
    else:
        # Still open, or left open by a loop that stopped: up to the last
        # thing a step did.
        last = runs.execute(
            "SELECT max(coalesce(finished_at_utc, started_at_utc)) FROM processes "
            "WHERE process = 'step' AND started_at_utc >= ?",
            (opened,),
        ).fetchone()[0]
        end_text = max([c for c in closes if c] + ([last] if last else [])) or now_utc()
    t0 = parse_ts(opened)
    end = parse_ts(end_text)

    procs = read_procs(runs, opened, end_text)
    prepares, step_runs = split_prepares(procs, [r["step"] for r in pass_steps])

    prepare_rows: list[dict[str, Any]] = []
    for r in pass_steps:
        p = prepares.get(r["step"])
        row: dict[str, Any] = {
            "step": r["step"],
            "state": r["state"],
            "error": r["error"],
            "took_s": p.took(end) if p else None,
            "peak_rss_bytes": p.peak_rss if p else None,
            "needs_rerun": bool(p)
            and any(
                line.target == PREPARE_TARGET and MSG_NEEDS_RERUN in line.msg
                for line in (p.lines if p else [])
            ),
            "rungs": rungs(p.lines) if p else [],
            "emptied_parts": None,
            "slow": slow_summary(p.lines) if p else None,
        }
        for line in p.lines if p else []:
            if line.msg.startswith(MSG_EMPTIED_PARTS):
                row["emptied_parts"] = {
                    "parts": line.fields.get("parts"),
                    "took_ms": line.fields.get("took_ms"),
                }
        prepare_rows.append(row)

    renders: list[dict[str, Any]] = []
    index_runs: list[dict[str, Any]] = []
    embeds: list[dict[str, Any]] = []
    others: list[dict[str, Any]] = []
    for p in step_runs:
        row = proc_row(p, t0, end)
        if p.function == "render_markdown":
            row["documents_rendered"] = metric(
                runs, p.run_id, p.step, "documents_rendered_total"
            )
            renders.append(row)
        elif p.function == INDEX_FUNCTION:
            row["phases"] = index_phases(p.started, p.finished or end, p.lines)
            row["slow"] = slow_summary(p.lines)
            index_runs.append(row)
        elif p.function in EMBED_FUNCTIONS:
            row["modal_chunks"] = metric(runs, p.run_id, p.step, "modal_chunks_total")
            row["modal_pictures"] = metric(
                runs, p.run_id, p.step, "modal_pictures_total"
            )
            cost = metric(runs, p.run_id, p.step, "modal_cost_estimate_micro_usd_total")
            row["modal_cost_usd"] = cost / 1e6 if cost is not None else None
            embeds.append(row)
        else:
            others.append(row)

    other_requests = [
        {
            "opened_by": r["opened_by"],
            "roots": len(json.loads(r["roots"])),
            "opened_s": seconds(t0, r["opened_at_utc"]),
            "closed": r["closed_at_utc"] is not None,
            "outcome": r["outcome"],
        }
        for r in sup.execute(
            "SELECT * FROM requests WHERE opened_by != ? AND opened_at_utc <= ? "
            "AND (closed_at_utc IS NULL OR closed_at_utc >= ?)",
            (UPGRADE_REQUESTER, end_text, opened),
        )
    ]

    peaks: dict[str, int] = {}
    for p in procs:
        if p.peak_rss is not None:
            peaks[p.step] = max(peaks.get(p.step, 0), p.peak_rss)

    def span(rows: list[dict[str, Any]]) -> dict[str, float] | None:
        if not rows:
            return None
        first = min(r["start_s"] for r in rows)
        last = max(r["start_s"] + r["took_s"] for r in rows)
        return {
            "first_start_s": first,
            "last_end_s": last,
            "wall_s": last - first,
            "sum_s": sum(r["took_s"] for r in rows),
        }

    report: dict[str, Any] = {
        "upgrade": {
            "job": job["id"],
            "opened": opened,
            "prepare_closed": job["closed_at_utc"],
            "prepare_error": job["error"],
            "request": request["id"] if request else None,
            "request_roots": len(json.loads(request["roots"])) if request else 0,
            "request_closed": request["closed_at_utc"] if request else None,
            "request_outcome": request["outcome"] if request else None,
            "ended": end_text,
            "complete": complete,
        },
        "builds": sorted({p.git_hash for p in procs if p.git_hash}),
        "total_s": (end - t0).total_seconds(),
        "screen_s": screen_seconds(
            job["closed_at_utc"],
            request["closed_at_utc"] if request else None,
            request is not None,
            t0,
            end,
        ),
        "prepare": {
            "took_s": seconds(t0, pass_ended) if pass_ended else None,
            "steps": prepare_rows,
        },
        "renders": renders,
        "renders_span": span(renders),
        "index_runs": index_runs,
        "embeds": embeds,
        "embeds_span": span(embeds),
        "other_runs": others,
        "other_requests": other_requests,
        "peak_rss_by_step": dict(sorted(peaks.items(), key=lambda kv: -kv[1])),
    }
    sup.close()
    runs.close()
    return report


# --- sizes -----------------------------------------------------------------


def tree_sizes(root: Path) -> dict[str, int]:
    """Bytes of every file under the root, by `.`, by top-level directory and
    by `<group>/<function>`: the same paths `system/disk_stats.sqlite` keeps."""
    sizes: dict[str, int] = {}
    for dirpath, _dirs, files in os.walk(root):
        rel = Path(dirpath).relative_to(root).parts
        keys = ["."] + ["/".join(rel[: i + 1]) for i in range(min(len(rel), 2))]
        for name in files:
            try:
                n = os.lstat(os.path.join(dirpath, name)).st_size
            except FileNotFoundError:
                continue
            for k in keys:
                sizes[k] = sizes.get(k, 0) + n
    return sizes


def disk_stats_sizes(db: Path, before: str, after: str) -> dict[str, Any]:
    """Each path's size as the app last measured it before the upgrade
    began, and before it ended. The app writes a path's row only when its
    size moved, so a path's size at an instant is its newest row by then."""
    con = connect(db)
    out: dict[str, Any] = {}
    for key, stamp in (("before", before), ("after", after)):
        out[key] = {
            r["path"]: r["bytes"]
            for r in con.execute(
                "SELECT d.path, d.bytes FROM disk_usage d JOIN "
                "(SELECT path, max(measured_at_utc) AS at FROM disk_usage "
                "WHERE measured_at_utc <= ? GROUP BY path) m "
                "ON d.path = m.path AND d.measured_at_utc = m.at",
                (stamp,),
            )
        }
    con.close()
    return out


# --- text ------------------------------------------------------------------


def dur(s: float | None) -> str:
    if s is None:
        return "-"
    if s < 60:
        return f"{s:.1f}s"
    m, sec = divmod(round(s), 60)
    if m < 60:
        return f"{m}m {sec:02d}s"
    h, m = divmod(m, 60)
    return f"{h}h {m:02d}m"


def at(s: float | None) -> str:
    if s is None:
        return "-"
    m, sec = divmod(round(s), 60)
    return f"+{m}:{sec:02d}"


def size(n: int | None) -> str:
    if n is None:
        return "-"
    x = float(n)
    for unit in ("B", "KB", "MB", "GB"):
        if abs(x) < 1000:
            return f"{x:.0f} {unit}" if unit == "B" else f"{x:.1f} {unit}"
        x /= 1000
    return f"{x:.1f} TB"


def exit_note(row: dict[str, Any]) -> str:
    if not row["finished"]:
        return " (still running)"
    if row["exit_code"] == 0:
        return ""
    if row["signal"] is not None:
        return f" (signal {row['signal']})"
    if row["exit_code"] is None:
        return " (stopped)"
    return f" (exit {row['exit_code']})"


def table(rows: list[list[str]], indent: str = "  ") -> list[str]:
    if not rows:
        return []
    widths = [max(len(r[i]) for r in rows) for i in range(len(rows[0]))]
    return [
        indent + "  ".join(c.ljust(w) for c, w in zip(r, widths)).rstrip() for r in rows
    ]


def render_text(report: dict[str, Any]) -> str:
    out: list[str] = []
    up = report["upgrade"]
    run = report.get("run")
    if run:
        out.append(f"Upgrade of a clone of {run['source']}")
        out.append(f"  clone: {run['clone']}")
        out.append(f"  binaries: {run['bin']}")
        out.append(f"  embed: {run['embed']}")
        if run["closed_before_start"]:
            out.append(f"  closed before the start: {run['closed_before_start']}")
    else:
        out.append(f"Upgrade recorded in {report.get('root', '?')}")
    out.append(
        f"  build(s) that ran steps: {', '.join(h[:9] for h in report['builds']) or '-'}"
    )
    out.append(
        f"  {up['opened']} to {up['ended']}: {dur(report['total_s'])} in all"
        + (
            ""
            if up["complete"]
            else "  (NOT COMPLETE: the pass or the request was still open)"
        )
    )
    out.append(
        f"  upgrade screen up (pass opened to the upgrade ended): {dur(report['screen_s'])}"
        + ("" if up["complete"] else ", and still up when the run stopped")
    )
    out.append(
        f"  upgrade request: {up['request_roots']} roots, outcome {up['request_outcome'] or '-'}"
    )
    if run and run.get("load"):
        load = run["load"]
        out.append(
            f"  load average (1 min) on {load['cpus']} cores: {load['start']:.1f} at the start, "
            f"mean {load['mean']:.1f}, max {load['max']:.1f}"
        )
    elif not run:
        out.append("  load average: not recorded for an upgrade read after the fact")
    out.append(
        f"  steps run: {len(report['renders'])} render_markdown, "
        f"{len(report['index_runs'])} grid and search index, {len(report['embeds'])} embed, "
        f"{len(report['other_runs'])} other"
    )
    out.append("")

    prep = report["prepare"]
    steps = prep["steps"]
    rerun = sum(1 for s in steps if s["needs_rerun"])
    failed = [s for s in steps if s["state"] == "failed"]
    out.append(
        f"Prepare pass: {dur(prep['took_s'])}, {len(steps)} steps ran --prepare, "
        f"{rerun} asked for a re-run, {len(failed)} failed"
    )
    rows = [["step", "took", "peak RSS", "what it did"]]
    for s in sorted(steps, key=lambda s: -(s["took_s"] or 0))[:12]:
        did: list[str] = []
        for r in s["rungs"]:
            did.append(
                f"rung {r['from']}->{r['to']} on {size(r['store_bytes'])}: "
                f"{dur(r['ms'] / 1000 if r['ms'] is not None else None)} ({r['name']})"
            )
        if s["emptied_parts"]:
            e = s["emptied_parts"]
            did.append(
                f"emptied index parts {e['parts']} in {dur((e['took_ms'] or 0) / 1000)}"
            )
        if s["needs_rerun"]:
            did.append("needs a re-run")
        if s["error"]:
            did.append(f"FAILED: {s['error']}")
        rows.append(
            [s["step"], dur(s["took_s"]), size(s["peak_rss_bytes"]), "; ".join(did)]
        )
    out += table(rows)
    all_rungs = [(s["step"], r) for s in steps for r in s["rungs"]]
    if all_rungs:
        out.append(f"  {len(all_rungs)} migration rung(s) in all:")
        out += table(
            [["step", "rung", "store", "took", "name"]]
            + [
                [
                    step,
                    f"{r['from']}->{r['to']}",
                    size(r["store_bytes"]),
                    dur(r["ms"] / 1000 if r["ms"] is not None else None),
                    str(r["name"]),
                ]
                for step, r in all_rungs
            ],
            indent="    ",
        )
    for s in steps:
        if s["slow"] and (s["took_s"] or 0) > 30:
            out.append(f"  {s['step']}: {s['slow']}")
    out.append("")

    sp = report["renders_span"]
    if sp:
        out.append(
            f"render_markdown re-runs: {len(report['renders'])}, {at(sp['first_start_s'])} to "
            f"{at(sp['last_end_s'])} ({dur(sp['wall_s'])} of wall time, {dur(sp['sum_s'])} summed)"
        )
        rows = [["step", "start", "took", "peak RSS", "documents rendered"]]
        for r in sorted(report["renders"], key=lambda r: -r["took_s"]):
            rows.append(
                [
                    r["step"] + exit_note(r),
                    at(r["start_s"]),
                    dur(r["took_s"]),
                    size(r["peak_rss_bytes"]),
                    str(
                        r["documents_rendered"]
                        if r["documents_rendered"] is not None
                        else "-"
                    ),
                ]
            )
        out += table(rows)
    else:
        out.append("render_markdown re-runs: none")
    out.append("")

    out.append(
        f"Grid and search index: ran {len(report['index_runs'])} time(s) after its --prepare"
    )
    if report["index_runs"]:
        rows = [
            [
                "run",
                "start",
                "took",
                "read+write rows",
                "search indexes",
                "keywords",
                "sweep",
                "close",
                "documents read",
                "peak RSS",
            ]
        ]
        for i, r in enumerate(report["index_runs"], 1):
            ph = r["phases"]
            rows.append(
                [
                    str(i),
                    at(r["start_s"]),
                    dur(r["took_s"]),
                    dur(ph["read_and_write_s"]),
                    dur(ph["search_indexes_s"])
                    + (
                        f" x{ph['search_index_builds']}"
                        if ph["search_index_builds"] > 1
                        else ""
                    ),
                    dur(ph["keywords_s"]),
                    dur(ph["sweep_s"]),
                    dur(ph["close_s"]),
                    str(
                        ph["documents_read"]
                        if ph["documents_read"] is not None
                        else "-"
                    ),
                    size(r["peak_rss_bytes"]),
                ]
            )
        out += table(rows)
        for i, r in enumerate(report["index_runs"], 1):
            if r["slow"]:
                out.append(f"  run {i}: {r['slow']}")
    out.append("")

    sp = report["embeds_span"]
    if sp:
        chunks = sum(r["modal_chunks"] or 0 for r in report["embeds"])
        pictures = sum(r["modal_pictures"] or 0 for r in report["embeds"])
        cost = sum(r["modal_cost_usd"] or 0 for r in report["embeds"])
        out.append(
            f"embed: {len(report['embeds'])} runs, {at(sp['first_start_s'])} to "
            f"{at(sp['last_end_s'])} ({dur(sp['wall_s'])} of wall time, {dur(sp['sum_s'])} summed)"
            + (
                f"; on Modal {chunks} chunks and {pictures} pictures, about ${cost:.2f} at list price"
                if cost or chunks or pictures
                else ""
            )
        )
        rows = [["step", "start", "took", "peak RSS"]]
        for r in sorted(report["embeds"], key=lambda r: -r["took_s"])[:8]:
            rows.append(
                [
                    r["step"],
                    at(r["start_s"]),
                    dur(r["took_s"]),
                    size(r["peak_rss_bytes"]),
                ]
            )
        out += table(rows)
    else:
        out.append("embed: no runs")
    out.append("")

    if report["other_runs"]:
        out.append(f"Other step runs: {len(report['other_runs'])}")
        rows = [["step", "start", "took", "peak RSS"]]
        for r in sorted(report["other_runs"], key=lambda r: -r["took_s"])[:10]:
            rows.append(
                [
                    r["step"],
                    at(r["start_s"]),
                    dur(r["took_s"]),
                    size(r["peak_rss_bytes"]),
                ]
            )
        out += table(rows)
        out.append("")

    out.append("Peak RSS by step (largest 10)")
    out += table(
        [[step, size(b)] for step, b in list(report["peak_rss_by_step"].items())[:10]]
    )
    out.append("")

    sizes = report.get("sizes")
    if sizes and sizes.get("before") and sizes.get("after"):
        before, after = sizes["before"], sizes["after"]
        out.append(f"Sizes before and after ({sizes.get('how', '')})")
        rows = [["path", "before", "after", "change"]]
        keys = sorted(
            (k for k in set(before) | set(after) if k == "." or "/" in k),
            key=lambda k: -abs(after.get(k, 0) - before.get(k, 0)),
        )
        for k in keys:
            change = after.get(k, 0) - before.get(k, 0)
            if k != "." and abs(change) < 1_000_000:
                continue
            rows.append(
                [
                    "(whole root)" if k == "." else k,
                    size(before.get(k)),
                    size(after.get(k)),
                    ("+" if change >= 0 else "-") + size(abs(change)),
                ]
            )
        out += table(rows[:26])
        out.append("")

    if report["other_requests"]:
        out.append(
            "Other requests were open during the upgrade; the step runs above include theirs:"
        )
        out += table(
            [["opened by", "roots", "opened", "outcome"]]
            + [
                [
                    r["opened_by"],
                    str(r["roots"]),
                    at(r["opened_s"]),
                    r["outcome"] or "open",
                ]
                for r in report["other_requests"]
            ]
        )
    return "\n".join(out) + "\n"


# --- run: an upgrade on a clone ---------------------------------------------


def busy_with(source: Path) -> list[str]:
    """The processes of a Datalib server or loop running on `source`. A clone
    taken while one writes may hold half a write."""
    want = str(source.resolve()).lower()
    ps = subprocess.run(
        ["ps", "-axo", "pid=,command="], stdout=subprocess.PIPE, text=True, check=True
    ).stdout
    hits = []
    for line in ps.splitlines():
        low = line.lower()
        i = low.find(want)
        if "datalib-" in low and i >= 0:
            rest = low[i + len(want) : i + len(want) + 1]
            if rest in ("", " ", "/"):
                hits.append(line.strip()[:160])
    return hits


def close_leftovers(sup_db: Path) -> list[str]:
    """Close what the source's loop left open, but the upgrade's own request:
    a sync someone asked for would download, and a compaction would rewrite
    stores, neither of which the upgrade does."""
    con = connect(sup_db)
    closed: list[str] = []
    stamp = now_utc()
    tables = {
        r[0] for r in con.execute("SELECT name FROM sqlite_master WHERE type='table'")
    }
    for r in con.execute(
        "SELECT id, opened_by FROM requests WHERE closed_at_utc IS NULL AND opened_by != ?",
        (UPGRADE_REQUESTER,),
    ).fetchall():
        con.execute(
            "UPDATE requests SET closed_at_utc = ?, outcome = 'stopped', "
            "stop_requested_by = ?, stop_requested_at_utc = ? WHERE id = ?",
            (stamp, TURNED_OFF_BY, stamp, r["id"]),
        )
        closed.append(f"a request opened by {r['opened_by']}")
    for name in ("jobs", "wipes"):
        if name not in tables:
            continue
        for r in con.execute(
            f"SELECT id, kind FROM {name} WHERE closed_at_utc IS NULL AND kind != 'prepare'"
        ).fetchall():
            con.execute(
                f"UPDATE {name} SET closed_at_utc = ?, error = ? WHERE id = ?",
                (stamp, f"closed by {TURNED_OFF_BY}", r["id"]),
            )
            closed.append(f"a {r['kind']}")
    con.commit()
    con.close()
    return closed


def embed_steps(config: Path) -> list[str]:
    with config.open("rb") as f:
        cfg = tomllib.load(f)
    out = []
    for step in cfg.get("steps", []):
        words = str(step.get("command", "")).split()
        if words[1:2] == ["run"] and words[2:3] and words[2] in EMBED_FUNCTIONS:
            out.append(str(step["id"]))
    return out


def set_up_embed(clone: Path, mode: str) -> str:
    config = clone / "config.toml"
    if mode == "modal":
        return "as configured (a step with Modal set sends its work to Modal and spends money)"
    if mode == "local":
        text = config.read_text()
        names = "|".join(MODAL_PARAMS)
        new, n = re.subn(rf"(?m)^[ \t]*(?:{names})[ \t]*=.*\n?", "", text)
        if n:
            config.write_text(new)
        return f"on this machine ({n} `embed_on_modal_…` line(s) removed from the clone's config)"
    steps = embed_steps(config)
    con = connect(clone / "system/supervisor.sqlite")
    stamp = now_utc()
    for step in steps:
        con.execute(
            "INSERT OR REPLACE INTO turned_off (step, turned_off_by, turned_off_at_utc, "
            "tz_offset) VALUES (?, ?, ?, '+00:00')",
            (step, TURNED_OFF_BY, stamp),
        )
    con.commit()
    con.close()
    return f"off ({len(steps)} embed step(s) turned off in the clone)"


@dataclass
class LoopState:
    job_closed: bool
    pass_done: int
    pass_total: int
    open_requests: int
    open_runs: int
    running: list[str]


def loop_state(clone: Path, since: str) -> LoopState | None:
    try:
        sup = connect(clone / "system/supervisor.sqlite", read_only=True)
        runs = connect(clone / "system/runs/runs.sqlite", read_only=True)
        try:
            job = sup.execute(
                "SELECT id, closed_at_utc FROM jobs WHERE kind = 'prepare' "
                "AND opened_at_utc >= ? ORDER BY opened_at_utc LIMIT 1",
                (since,),
            ).fetchone()
            if job is None:
                return None
            counts = sup.execute(
                "SELECT count(*), sum(state IN ('done', 'failed')) FROM job_steps WHERE job_id = ?",
                (job["id"],),
            ).fetchone()
            open_requests = sup.execute(
                "SELECT count(*) FROM requests WHERE closed_at_utc IS NULL"
            ).fetchone()[0]
            running = [
                r[0]
                for r in sup.execute("SELECT step FROM steps WHERE state = 'running'")
            ]
            open_runs = runs.execute(
                "SELECT count(*) FROM runs WHERE finished_at_utc IS NULL AND started_at_utc >= ?",
                (since,),
            ).fetchone()[0]
        finally:
            sup.close()
            runs.close()
    except sqlite3.Error:
        return None
    return LoopState(
        job_closed=job["closed_at_utc"] is not None,
        pass_done=counts[1] or 0,
        pass_total=counts[0] or 0,
        open_requests=open_requests,
        open_runs=open_runs,
        running=running,
    )


def wait_until_idle(
    clone: Path,
    since: str,
    server: subprocess.Popen[bytes],
    timeout_s: float,
    loads: list[float],
) -> tuple[str, bool]:
    """Until the pass has closed and the loop has nothing open or running for
    `QUIET_SECONDS`: the upgrade's request opens as the pass closes, so a
    moment with nothing open in between is not the end."""
    began = time.monotonic()
    quiet_since: float | None = None
    last_said = 0.0
    while True:
        if server.poll() is not None:
            raise SystemExit(
                f"datalib-http exited with {server.returncode}; see http.log"
            )
        loads.append(os.getloadavg()[0])
        state = loop_state(clone, since)
        idle = (
            state is not None
            and state.job_closed
            and state.open_requests == 0
            and state.open_runs == 0
            and not state.running
        )
        if idle:
            quiet_since = quiet_since or time.monotonic()
            if time.monotonic() - quiet_since >= QUIET_SECONDS:
                return now_utc(), True
        else:
            quiet_since = None
        elapsed = time.monotonic() - began
        if elapsed - last_said >= 30:
            last_said = elapsed
            if state is None:
                print(
                    f"{dur(elapsed)}: waiting for the loop to open its prepare pass",
                    flush=True,
                )
            else:
                running = ", ".join(state.running[:4]) + (
                    " ..." if len(state.running) > 4 else ""
                )
                print(
                    f"{dur(elapsed)}: prepare {state.pass_done}/{state.pass_total}"
                    f"{' (closed)' if state.job_closed else ''}, "
                    f"{state.open_requests} request(s) open, running: {running or 'nothing'}; "
                    f"load {loads[-1]:.1f}",
                    flush=True,
                )
        if elapsed > timeout_s:
            print(
                f"gave up after {dur(elapsed)}; the report is of what ran", flush=True
            )
            return now_utc(), False
        time.sleep(POLL_SECONDS)


def stop(server: subprocess.Popen[bytes]) -> None:
    if server.poll() is not None:
        return
    server.send_signal(signal.SIGTERM)
    try:
        server.wait(timeout=120)
    except subprocess.TimeoutExpired:
        server.kill()
        server.wait()


def unoptimized(bin_dir: Path) -> bool:
    return "fastbuild" in str(bin_dir.resolve()) or "-dbg" in str(bin_dir.resolve())


def cmd_run(args: argparse.Namespace) -> None:
    source = Path(args.source).expanduser()
    bin_dir = Path(args.bin).expanduser().resolve()
    out = Path(args.out).expanduser().resolve()
    http = bin_dir / "datalib-http"
    for b in (http, bin_dir / "datalib-pipeline", bin_dir / "datalib-step"):
        if not b.is_file():
            raise SystemExit(
                f"no {b.name} in {bin_dir}; build `bazelisk build -c opt //datalib/backend:bin` "
                f"or pass --bin"
            )
    if unoptimized(bin_dir):
        print(
            f"note: {bin_dir} is an unoptimized build; its times are several times an opt build's"
        )
    if not (source / "config.toml").is_file():
        raise SystemExit(f"{source} has no config.toml; is it a data root?")
    busy = busy_with(source)
    if busy and not args.allow_busy_source:
        raise SystemExit(
            "a Datalib process is running on the source, so a clone could hold half a write:\n  "
            + "\n  ".join(busy)
            + "\nquit the app (or wait until it is idle and pass --allow-busy-source)"
        )
    if out.exists() and any(out.iterdir()):
        raise SystemExit(f"{out} is not empty")
    out.mkdir(parents=True, exist_ok=True)
    clone = out / "root"
    print(f"cloning {source} to {clone}", flush=True)
    subprocess.run(["cp", "-c", "-R", str(source), str(clone)], check=True)

    closed = close_leftovers(clone / "system/supervisor.sqlite")
    embed = set_up_embed(clone, args.embed)
    print("measuring the clone's sizes", flush=True)
    before = tree_sizes(clone)

    env = dict(os.environ)
    env["DATALIB_BIND"] = "127.0.0.1:0"
    # A pipe on stdin that this script never writes: when the script ends,
    # however it ends, the server stops its loop and exits.
    env["DATALIB_PARENT_PIPE"] = "0"
    loads: list[float] = [os.getloadavg()[0]]
    since_dt = datetime.datetime.now(datetime.UTC) - datetime.timedelta(seconds=2)
    since = since_dt.isoformat()
    print(
        f"starting {http} on the clone; its output goes to {out / 'http.log'}",
        flush=True,
    )
    with (out / "http.log").open("wb") as log:
        server = subprocess.Popen(
            [str(http), str(clone), "--no-open", "--url-file", str(out / "url")],
            stdin=subprocess.PIPE,
            stdout=log,
            stderr=subprocess.STDOUT,
            env=env,
        )
        try:
            ended, done = wait_until_idle(
                clone, since, server, args.timeout_min * 60, loads
            )
        except KeyboardInterrupt:
            print("interrupted; stopping the server and reporting what ran", flush=True)
            ended, done = now_utc(), False
        finally:
            stop(server)
    (out / "url").unlink(missing_ok=True)

    print("measuring the clone's sizes again", flush=True)
    after = tree_sizes(clone)
    report = analyze(
        clone / "system/runs/runs.sqlite",
        clone / "system/supervisor.sqlite",
        after=since,
        until=ended,
    )
    report["upgrade"]["complete"] = report["upgrade"]["complete"] and done
    report["run"] = {
        "source": str(source),
        "clone": str(clone),
        "bin": str(bin_dir),
        "embed": embed,
        "closed_before_start": ", ".join(closed),
        "load": {
            "cpus": os.cpu_count(),
            "start": loads[0],
            "mean": sum(loads) / len(loads),
            "max": max(loads),
            "end": os.getloadavg()[0],
        },
        "machine": f"{platform.system()} {platform.machine()}",
    }
    report["sizes"] = {
        "how": "every file's size, walked before and after",
        "before": before,
        "after": after,
    }
    write(report, out)
    print(f"the clone stays at {clone} for a closer look; delete it when done")


# --- report: an upgrade that already happened --------------------------------


def copy_store(src: Path, dest_dir: Path) -> Path:
    """A clone of a store and its journal or WAL, never its shared-memory
    index: whatever reads the copy rebuilds that from the WAL."""
    dest_dir.mkdir(parents=True, exist_ok=True)
    for suffix in ("", "-wal", "-journal"):
        f = src.with_name(src.name + suffix)
        if f.exists():
            subprocess.run(["cp", "-c", str(f), str(dest_dir / f.name)], check=True)
    return dest_dir / src.name


def cmd_report(args: argparse.Namespace) -> None:
    root = Path(args.root).expanduser()
    out = Path(args.out).expanduser().resolve()
    stores = out / "stores"
    if stores.exists():
        shutil.rmtree(stores)
    runs = copy_store(root / "system/runs/runs.sqlite", stores)
    sup = copy_store(root / "system/supervisor.sqlite", stores)
    report = analyze(runs, sup, job_id=args.job)
    report["root"] = str(root)
    disk = root / "system/disk_stats.sqlite"
    if disk.exists():
        sizes = disk_stats_sizes(
            copy_store(disk, stores),
            report["upgrade"]["opened"],
            report["upgrade"]["ended"],
        )
        sizes["how"] = "as the app measured them, in system/disk_stats.sqlite"
        report["sizes"] = sizes
    write(report, out)


def write(report: dict[str, Any], out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    (out / "report.json").write_text(json.dumps(report, indent=1) + "\n")
    text = render_text(report)
    (out / "report.txt").write_text(text)
    print(text)
    print(f"written to {out / 'report.txt'} and {out / 'report.json'}")


# --- compare -----------------------------------------------------------------


def headline(report: dict[str, Any]) -> dict[str, str]:
    idx = report["index_runs"]
    rs = report["renders_span"]
    es = report["embeds_span"]
    prep = report["prepare"]
    rungs_ms = sum(r["ms"] or 0 for s in prep["steps"] for r in s["rungs"])
    peak = max(report["peak_rss_by_step"].values(), default=None)
    load = (report.get("run") or {}).get("load")
    return {
        "build(s)": ", ".join(h[:9] for h in report["builds"]),
        "total": dur(report["total_s"]),
        "upgrade screen up": dur(report["screen_s"]),
        "prepare pass": dur(prep["took_s"]),
        "migration rungs, summed": dur(rungs_ms / 1000),
        "render_markdown runs": str(len(report["renders"])),
        "render_markdown wall time": dur(rs["wall_s"]) if rs else "-",
        "render_markdown summed": dur(rs["sum_s"]) if rs else "-",
        "index runs": str(len(idx)),
        "index runs summed": dur(sum(r["took_s"] for r in idx)),
        "index read+write rows, summed": dur(
            sum(r["phases"]["read_and_write_s"] or 0 for r in idx)
        ),
        "index search indexes, summed": dur(
            sum(r["phases"]["search_indexes_s"] or 0 for r in idx)
        ),
        "index keywords, summed": dur(sum(r["phases"]["keywords_s"] or 0 for r in idx)),
        "embed runs": str(len(report["embeds"])),
        "embed wall time": dur(es["wall_s"]) if es else "-",
        "largest peak RSS": size(peak),
        "load average, mean": f"{load['mean']:.1f}" if load else "-",
    }


def cmd_compare(args: argparse.Namespace) -> None:
    a = json.loads(Path(args.a).read_text())
    b = json.loads(Path(args.b).read_text())
    ha, hb = headline(a), headline(b)
    rows = [["", args.a_label or args.a, args.b_label or args.b]]
    rows += [[k, ha[k], hb[k]] for k in ha]
    print("\n".join(table(rows, indent="")))


def main() -> None:
    p = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = p.add_subparsers(dest="cmd", required=True)

    r = sub.add_parser(
        "run", help="upgrade a clone of a root with a newer build, and time it"
    )
    r.add_argument(
        "source", help="the data root to clone; it is never opened, only cloned"
    )
    r.add_argument(
        "--out", required=True, help="an empty directory for the clone and the report"
    )
    r.add_argument(
        "--bin", default=str(DEFAULT_BIN), help="the newer build's staged binaries"
    )
    r.add_argument(
        "--embed",
        choices=["local", "modal", "off"],
        default="local",
        help="local: embed on this machine (the default); modal: as the config says, "
        "which sends chunks and pictures to Modal and spends money; off: turn every "
        "embed and embed_images step off",
    )
    r.add_argument(
        "--timeout-min", type=float, default=360, help="give up after this long"
    )
    r.add_argument(
        "--allow-busy-source",
        action="store_true",
        help="clone even while a Datalib process runs on the source",
    )
    r.set_defaults(func=cmd_run)

    rep = sub.add_parser(
        "report", help="report on the last upgrade a root went through"
    )
    rep.add_argument("root", help="the data root; only copies of its stores are read")
    rep.add_argument("--out", required=True, help="where the copies and the report go")
    rep.add_argument(
        "--job", help="the prepare pass's job id, when not the newest that ran a step"
    )
    rep.set_defaults(func=cmd_report)

    c = sub.add_parser("compare", help="two reports side by side")
    c.add_argument("a", help="a report.json")
    c.add_argument("b", help="another report.json")
    c.add_argument("--a-label")
    c.add_argument("--b-label")
    c.set_defaults(func=cmd_compare)

    args = p.parse_args()
    args.func(args)


if __name__ == "__main__":
    sys.exit(main())
