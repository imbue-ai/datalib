#!/usr/bin/env -S uv run python
"""Checks that a library's incremental renders and index equal full ones, by
replaying every raw commit it holds.

A bug in the incremental path shows as a stale document, and the next full
render puts it right, so a library whose renderers change often hides it.
This runs the shipped `datalib-step` over a clone of a real library: each
raw commit migrated to this build's shape, rendered from the last one's
cursor, and rendered from nothing; then the same for the index.
How to run it and read the report: docs/dev/delta_replay.md.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import random
import shlex
import shutil
import sqlite3
import subprocess
import sys
import threading
import time
import tomllib
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass
from functools import partial
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parent.parent
OPT_BIN = REPO / "bazel-out/darwin_arm64-opt/bin"
RAW_DB = "ingest/entities.doltlite_db"
RENDER_DB = "render_markdown/indexed_markdown.doltlite_db"
INDEX_STEP = "unified_grid_and_search_index/unified_grid_and_search_index"
INDEX_DB = f"{INDEX_STEP}/db.sqlite"
WRITER, MAIN, CONTENT = "datalib_writer", "main", "datalib_content"
FROM_DELTA, FROM_FULL = "computed_from_delta", "computed_from_full"

# Raw tables no render reads: `doltlite_raw::moves_version`, the other way up.
RAW_BOOKKEEPING = {
    "_datalib_meta",
    "sync_runs",
    "sync_scope_state",
    "coverage",
    "coverage_checked",
}

# What two right renders of one commit may differ in: when each ran, which
# commit a run that found nothing new left the cursor at, and the build.
# An organized source moves its cursor only when a change could matter to it.
RENDER_IGNORED_TABLES = {"_datalib_meta", "organize_raw_cursor"}
RENDER_IGNORED_COLUMNS = {
    "render_cursor": {"rendered_at_utc", "tz_offset", "raw_commit"},
}

# A problem's node is stamped when it was first found, which an incremental
# store remembers and a new one cannot.
PROBLEM_STAMPS = {
    "created_at",
    "created_at_utc",
    "modified_at",
    "modified_at_utc",
    "touched_at",
    "touched_at_utc",
    "sort_key",
}


# An incremental store keeps a document whose build failed, or that no longer
# renders though its rows are still there, and says so on it; a new store has
# none to keep. Which rows of each table are such a document's, given the
# store at the delta commit `{a}`.
KEPT = "(SELECT document_uuid FROM dolt_at_kept_documents('{a}'))"
KEPT_ROWS = {
    "kept_documents": "1",
    # A problem of a kept document is filed under it, and elsewhere without it.
    "node_renders": f"from_uuid IN {KEPT} OR to_uuid IN (SELECT uuid FROM "
    f"dolt_at_datalib_nodes('{{a}}') WHERE kind = 'Problem' AND parent_uuid IN {KEPT})",
    "datalib_nodes": f"from_uuid IN {KEPT} OR from_document_uuid IN {KEPT} "
    f"OR from_parent_uuid IN {KEPT}",
    "problem_nodes": f"from_scope_key IN {KEPT}",
    "render_inputs": "from_render_unit_key IN (SELECT render_unit_key FROM "
    f"dolt_at_node_renders('{{a}}') WHERE uuid IN {KEPT})",
}
KEPT_ROW_OF_A_DOCUMENT = f"from_document_uuid IN {KEPT}"


# --- pure parts -------------------------------------------------------------


def pick(n: int, moved: Sequence[bool], checkpoints: int) -> list[int]:
    """Which of `n` commits to render in full: those where content moved,
    thinned to about `checkpoints` evenly spaced ones (0 for all). The last
    of them always stays."""
    at = [i for i in range(n) if moved[i]]
    if not checkpoints or len(at) <= checkpoints:
        return at
    if checkpoints == 1:
        return at[-1:]
    step = (len(at) - 1) / (checkpoints - 1)
    return sorted({at[round(k * step)] for k in range(checkpoints)})


ORDERS = ("forward", "strides", "backward", "shuffled", "found", "mutated")


def visit(at: Sequence[int], order: str) -> list[int]:
    """The commits in the order an incremental run is taken through them.
    In strides, a run covers up to five of them, as after a render that was
    off for a while. Backward, whatever the source gained is taken away;
    shuffled, each step is a large mixed change; both start from the last
    commit, so a deletion comes first. `found` is the last commit alone.
    What is random is the same every time."""
    if order == "forward":
        return list(at)
    if order == "found":
        return list(at)[-1:]
    if order == "strides":
        rng, out = random.Random(len(at)), []
        n = 0
        while n < len(at) - 1:
            out.append(at[n])
            n += rng.randint(1, 5)
        return out + list(at)[-1:]
    back = list(at)[::-1]
    if order == "shuffled":
        rest = back[1:]
        random.Random(len(at)).shuffle(rest)
        back = back[:1] + rest + back[:1]
    return back


def moves_content(table: str) -> bool:
    return table not in RAW_BOOKKEEPING and not table.endswith("_bookkeeping")


def unequal_sql(table: str, column: str) -> str:
    """Whether a modified row's two values of `column` differ and should not."""
    unequal = f'"from_{column}" IS NOT "to_{column}"'
    if table == "datalib_nodes" and column in PROBLEM_STAMPS:
        return f"({unequal} AND to_kind <> 'Problem')"
    return unequal


def differs_sql(
    table: str, columns: Sequence[str], ignored: Iterable[str], kept: bool = False
) -> str:
    """The rows of `dolt_diff_<table>` that differ in a column that counts,
    without those of a `kept` document."""
    counted = [c for c in columns if c not in set(ignored)]
    unequal = " OR ".join(unequal_sql(table, c) for c in counted) or "0"
    excused = "0"
    if kept and (table in KEPT_ROWS or "document_uuid" in columns):
        excused = KEPT_ROWS.get(table, KEPT_ROW_OF_A_DOCUMENT)
    return (
        f"\"dolt_diff_{table}\"('{{a}}', '{{b}}') "
        f"WHERE (diff_type <> 'modified' OR {unequal}) AND NOT coalesce({excused}, 0)"
    )


def last_cause(stderr: str) -> str | None:
    """The innermost cause a failed step printed. Each line is a JSON
    envelope, or prose from something that logs none, such as a panic."""
    said = []
    for line in stderr.splitlines():
        try:
            event = json.loads(line)
            said.append((event["level"] == "ERROR", event["fields"]["message"]))
        except (ValueError, KeyError, TypeError):
            said.append((True, line))
    causes = [str(m) for bad, m in said if bad and str(m).strip()]
    return causes[-1][:500] if causes else None


@dataclass
class Episode:
    """One row that differed, from the first comparison it did to the last; `healed` when a later comparison found it equal again."""

    table: str
    key: str
    first: int
    last: int
    healed: bool


def episodes(compared: list[tuple[int, dict[str, set[str]]]]) -> list[Episode]:
    """Runs of consecutive comparisons in which one row differed."""
    open_: dict[tuple[str, str], Episode] = {}
    out: list[Episode] = []
    for commit, differing in compared:
        now = {(t, k) for t, keys in differing.items() for k in keys}
        for at in [a for a in open_ if a not in now]:
            ended = open_.pop(at)
            ended.healed = True
            out.append(ended)
        for at in now:
            if at in open_:
                open_[at].last = commit
            else:
                open_[at] = Episode(at[0], at[1], commit, commit, False)
    return sorted(out + list(open_.values()), key=lambda e: (e.first, e.table, e.key))


@dataclass
class Mutation:
    """Edits to one raw table, as SQL. A render reads a changed row through
    what it declared, so whichever field a document shows of a row it did not
    declare is found by changing that field."""

    label: str
    sql: list[str]


def literal(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def mutations(
    table: str,
    pk: str,
    ids: Sequence[str],
    columns: Sequence[str],
    fields: Mapping[str, Sequence[str]],
    seed: int,
    each: int = 3,
) -> list[Mutation]:
    """Rows deleted, then rows given another row's value: whole columns, and
    single top-level fields of the JSON ones. Each field changes different
    rows where there are enough, so one render shows them all at once."""
    rng = random.Random(f"{seed}{table}")
    deck: list[str] = []

    def draw() -> str:
        if not deck:
            deck.extend(rng.sample(list(ids), len(ids)))
        return deck.pop()

    gone = ", ".join(literal(draw()) for _ in range(min(each * 3, len(ids))))
    out = [
        Mutation(
            f"{table}: rows deleted",
            [f'DELETE FROM "{table}" WHERE "{pk}" IN ({gone});'],
        )
    ]
    swaps = []
    for column, field in [(c, None) for c in columns if c not in fields] + [
        (c, f) for c, names in fields.items() for f in names
    ]:
        for _ in range(each):
            to, of = literal(draw()), literal(rng.choice(list(ids)))
            other = f'(SELECT o."{column}" FROM "{table}" o WHERE o."{pk}" = {of})'
            if field is None:
                value = other
            else:
                path = literal(f'$."{field}"')
                value = f'jsonb_set("{column}", {path}, jsonb_extract({other}, {path}))'
            swaps.append(
                f'UPDATE OR IGNORE "{table}" SET "{column}" = {value} WHERE "{pk}" = {to}'
                f"{'' if field is None else f' AND {other} IS NOT NULL'};"
            )
    if swaps:
        out.append(Mutation(f"{table}: values swapped", swaps))
    return out


# --- running things ---------------------------------------------------------


class Failed(Exception):
    pass


@dataclass
class Tools:
    step: Path
    doltlite: Path

    def sql(self, db: Path, text: str, *, readonly: bool = True) -> list[list[str]]:
        """Rows as text. Columns are split at U+001F, which no key holds."""
        argv = [str(self.doltlite), *(["-readonly"] if readonly else [])]
        argv += ["-bail", "-noheader", "-list", "-separator", "\x1f", str(db)]
        done = subprocess.run(
            argv, check=False, input=text, capture_output=True, text=True
        )
        if done.returncode or done.stderr.strip():
            raise Failed(f"{db}: {text[:300]}\n{done.stderr.strip()[:2000]}")
        return [line.split("\x1f") for line in done.stdout.splitlines()]

    def point(self, db: Path, commit: str) -> None:
        """Every branch a step reads or writes, at `commit`."""
        self.sql(
            db,
            f"SELECT dolt_connect_branch('{WRITER}');\n"
            f"SELECT dolt_reset('--hard', '{commit}');\n"
            f"SELECT dolt_branch('-f', '{MAIN}', '{commit}');\n"
            f"SELECT dolt_branch('-f', '{CONTENT}', '{commit}');",
            readonly=False,
        )

    def head(self, db: Path) -> str:
        return self.sql(db, f"SELECT dolt_hashof('{MAIN}');")[0][0]

    def run_step(
        self,
        root: Path,
        step: dict[str, Any],
        now: str,
        log: Path,
        *verb: str,
        entries: str | None = None,
    ) -> str | None:
        """The step as the runner starts it. `None`, or why it failed."""
        env = {k: v for k, v in os.environ.items() if not k.startswith("DATALIB_")}
        env |= {
            "DATALIB_DAG_DATA_ROOT": str(root),
            "DATALIB_DAG_STEP": step["id"],
            "DATALIB_DAG_INPUTS": "\n".join(step.get("inputs", [])),
            "DATALIB_DAG_NOW": now,
            "RUST_LOG": "info",
        }
        if step.get("params"):
            env["DATALIB_DAG_PARAMS"] = json.dumps(step["params"], default=str)
        if entries:
            env["DATALIB_DAG_CONFIG_ENTRIES"] = entries
        args = shlex.split(step["command"])[1:]
        done = subprocess.run(
            [str(self.step), *args, *verb],
            check=False,
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
        )
        if done.returncode == 0:
            return None
        with log.open("a", encoding="utf-8") as f:
            f.write(f"=== {step['id']} {' '.join(verb)} at {now}\n{done.stderr}\n")
        return last_cause(done.stderr) or f"exit {done.returncode}"


def clone(src: Path, dst: Path) -> None:
    """An APFS clone where the filesystem has them, a copy elsewhere."""
    if dst.exists():
        shutil.rmtree(dst)
    dst.parent.mkdir(parents=True, exist_ok=True)
    flag = "-cR" if sys.platform == "darwin" else "-R"
    subprocess.run(["cp", flag, str(src), str(dst)], check=True)


_SAY = threading.Lock()


def say(text: str) -> None:
    with _SAY:
        print(f"{time.strftime('%H:%M:%S')} {text}", flush=True)


def utc(date: str) -> str:
    """A `dolt_log` date, which is UTC and does not say so."""
    return date.strip().replace(" ", "T") + "+00:00"


def save(path: Path, value: Any) -> None:
    part = path.with_suffix(".part")
    part.write_text(json.dumps(value, indent=1), encoding="utf-8")
    part.replace(path)


def load(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


# --- one source -------------------------------------------------------------


@dataclass
class Source:
    name: str
    ingest: dict[str, Any]
    render: dict[str, Any]


def sources_of(config: dict[str, Any], root: Path) -> list[Source]:
    """The groups that render from a raw store, by id."""
    steps = {s["id"]: s for s in config["steps"]}
    out = []
    for name in sorted(g["id"] for g in config["groups"]):
        ingest = steps.get(f"{name}/ingest")
        render = steps.get(f"{name}/render_markdown")
        if ingest and render and (root / name / RAW_DB).is_file():
            out.append(Source(name, ingest, render))
    return out


@dataclass
class Replay:
    tools: Tools
    library: Path
    work: Path

    def dir(self, name: str) -> Path:
        d = self.work / name
        d.mkdir(parents=True, exist_ok=True)
        return d

    # 1. the raw history, every commit in this build's shape

    def timeline(self, source: Source) -> list[dict[str, Any]]:
        """Each raw commit brought up the ladder on its own (`--prepare`),
        then written as one line of commits on the branch `migrated`."""
        d = self.dir(source.name)
        done = d / "timeline.json"
        if done.is_file():
            return load(done)
        root = d / "timeline"
        clone(self.library / source.name / "ingest", root / source.name / "ingest")
        db = root / source.name / RAW_DB
        log = self.tools.sql(
            db,
            "SELECT commit_hash, date, replace(replace(message, char(10), ' '), "
            "char(13), ' ') FROM dolt_log();",
        )[::-1]
        out: list[dict[str, Any]] = []
        last: str | None = None
        for n, (commit, date, message) in enumerate(log):
            entry: dict[str, Any] = {
                "original": commit,
                "date": utc(date),
                "message": message,
            }
            if not self._holds_tables(db, commit):
                continue
            self.tools.point(db, commit)
            why = self.tools.run_step(
                root, source.ingest, entry["date"], d / "steps.log", "--prepare"
            )
            if why:
                out.append(entry | {"failed": why})
                continue
            migrated = self.tools.head(db)
            linear = self._append(db, migrated, last, f"{n}: {message}")
            if linear == last:
                continue
            moved = last is None or self._content_moved(db, last, linear)
            out.append(entry | {"migrated": migrated, "commit": linear, "moved": moved})
            last = linear
        if last:
            self.tools.sql(
                db, f"SELECT dolt_branch('-f', 'migrated', '{last}');", readonly=False
            )
        save(done, out)
        say(
            f"{source.name}: {len(log)} raw commits, {sum('commit' in e for e in out)} "
            f"distinct once migrated, {sum(e.get('moved', False) for e in out)} with "
            f"new content, {sum('failed' in e for e in out)} would not migrate"
        )
        return out

    def _holds_tables(self, db: Path, commit: str) -> bool:
        at = Path(f"{db}/{commit}")
        return self.tools.sql(at, "SELECT count(*) FROM sqlite_master;")[0][0] != "0"

    def _append(self, db: Path, tree: str, onto: str | None, message: str) -> str:
        """`tree`'s content as one commit on top of `onto`; `onto` itself
        when it already holds it."""
        if onto is None:
            return tree
        same = f"SELECT dolt_hashof_db('{tree}') = dolt_hashof_db('{onto}');"
        if self.tools.sql(db, same)[0][0] == "1":
            return onto
        text = message.replace("'", "''")
        self.tools.sql(
            db,
            f"SELECT dolt_connect_branch('{WRITER}');\n"
            f"SELECT dolt_reset('--hard', '{tree}');\n"
            f"SELECT dolt_reset('--soft', '{onto}');\n"
            f"SELECT dolt_commit('-Am', '{text}');",
            readonly=False,
        )
        return self.tools.sql(db, f"SELECT dolt_hashof('{WRITER}');")[0][0]

    def _content_moved(self, db: Path, a: str, b: str) -> bool:
        rows = self.tools.sql(
            db,
            "SELECT coalesce(nullif(to_table_name, ''), from_table_name) "
            f"FROM dolt_diff_summary WHERE from_ref = '{a}' AND to_ref = '{b}';",
        )
        return any(moves_content(t) for (t,) in rows)

    # 2. the two renders of it

    def render(self, source: Source, how: str, at: Sequence[int]) -> dict[str, Any]:
        """The render store after each commit in `at`, in that order: `full`
        empties the store before each run, anything else runs the step from
        the cursor its last run left. Either way the store is one file with
        a commit per run. `found` starts from the library's own render store,
        over the library's own raw history, which is the one its cursor
        names a commit of."""
        d = self.dir(source.name)
        done = d / f"{how}.json"
        if done.is_file() and load(done)["at"] == list(at):
            return load(done)
        line = [e for e in self.timeline(source) if "commit" in e]
        root = d / how
        shutil.rmtree(root, ignore_errors=True)
        ingest = f"{source.name}/ingest"
        found = how == "found"
        if found:
            clone(self.library / source.name, root / source.name)
        else:
            clone(d / "timeline" / ingest, root / ingest)
        raw, store = root / source.name / RAW_DB, root / source.name / RENDER_DB
        started = time.monotonic()
        out: dict[str, Any] = {"at": list(at), "commits": [], "failed": {}}
        for i in at:
            now = line[i]["date"]
            why = None
            if found:
                why = self.tools.run_step(
                    root, source.ingest, now, d / "steps.log", "--prepare"
                )
            else:
                self.tools.point(raw, line[i]["commit"])
            if how == "full" and store.is_file():
                why = self.tools.run_step(
                    root, source.render, now, d / "steps.log", "--reset"
                )
            why = why or self.tools.run_step(root, source.render, now, d / "steps.log")
            if why:
                out["failed"][str(i)] = why
            elif store.is_file():
                out["commits"].append([i, self.tools.head(store)])
        out["seconds"] = round(time.monotonic() - started, 1)
        save(done, out)
        say(
            f"{source.name}: {len(at)} {how} renders in {out['seconds']}s, "
            f"{len(out['failed'])} failed"
        )
        return out

    # 3. their difference

    def compare(self, source: Source, how: str) -> dict[str, Any]:
        d = self.dir(source.name)
        delta, full = load(d / f"{how}.json"), load(d / "full.json")
        store = d / f"compare-{how}.doltlite_db"
        for old in d.glob(f"*compare-{how}.doltlite_db*"):
            old.unlink()
        out: dict[str, Any] = {"rows": {}, "episodes": [], "compared": 0}
        if delta["commits"] and full["commits"]:
            clone(d / how / source.name / RENDER_DB, store)
            other = d / "full" / source.name / RENDER_DB
            self.tools.sql(
                store,
                f"SELECT dolt_remote('add', 'full', 'file://{other}');\n"
                "SELECT dolt_fetch('full');\n"
                f"SELECT dolt_branch('-f', '{FROM_DELTA}', '{delta['commits'][-1][1]}');\n"
                f"SELECT dolt_branch('-f', '{FROM_FULL}', '{full['commits'][-1][1]}');",
                readonly=False,
            )
            right = dict(full["commits"])
            pairs = [(i, a, right[i]) for i, a in delta["commits"] if i in right]
            out = compare_renders(self.tools, store, pairs)
        out["labels"] = [f"commit {i}" for i, *_ in out.get("pairs", [])]
        save(d / f"compare-{how}.json", out)
        say(f"{source.name}, {how}: {describe(out)}")
        return out

    # 4. changes the source never made

    def mutate(self, source: Source, seed: int) -> dict[str, Any]:
        """For each raw table, a commit on top of the last that deletes or
        alters some of its rows. The store is taken from the last commit to
        that one and back, and each compared with a render from nothing."""
        d = self.dir(source.name)
        how = f"mutate{seed}"
        line = [e for e in self.timeline(source) if "commit" in e]
        base, now = line[-1]["commit"], line[-1]["date"]
        root = d / how
        shutil.rmtree(root, ignore_errors=True)
        ingest = f"{source.name}/ingest"
        clone(d / "timeline" / ingest, root / ingest)
        raw, store = root / source.name / RAW_DB, root / source.name / RENDER_DB
        log = d / "steps.log"

        def run(*verb: str) -> None:
            if why := self.tools.run_step(root, source.render, now, log, *verb):
                raise Failed(why)

        self.tools.point(raw, base)
        run()
        rendered = self.tools.head(store)
        pairs: list[tuple[int, str, str]] = []
        labels: list[str] = []
        failed: dict[str, str] = {}
        for m in self._mutations_of(raw, seed):
            self.tools.sql(
                raw,
                f"SELECT dolt_connect_branch('{WRITER}');\n"
                f"SELECT dolt_reset('--hard', '{base}');\nBEGIN;\n"
                + "\n".join(m.sql)
                + f"\nCOMMIT;\nSELECT dolt_commit('-A', '--allow-empty', '-m', {literal(m.label)});",
                readonly=False,
            )
            changed = self.tools.sql(raw, f"SELECT dolt_hashof('{WRITER}');")[0][0]
            try:
                self.tools.point(raw, changed)
                self.tools.point(store, rendered)
                run()
                there = self.tools.head(store)
                run("--reset")
                run()
                full = self.tools.head(store)
                self.tools.point(raw, base)
                run()
                back = self.tools.head(store)
            except Failed as e:
                failed[m.label] = str(e)
                continue
            for label, a, b in (
                (m.label, there, full),
                (f"{m.label}, then undone", back, rendered),
            ):
                pairs.append((len(labels), a, b))
                labels.append(label)
        out = compare_renders(self.tools, store, pairs)
        out |= {"labels": labels, "failed": failed}
        save(d / f"compare-{how}.json", out)
        say(f"{source.name}, {how}: {describe(out)}, {len(failed)} failed")
        return out

    def _mutations_of(self, raw: Path, seed: int) -> list[Mutation]:
        out: list[Mutation] = []
        tables = self.tools.sql(
            raw, "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name;"
        )
        for (table,) in tables:
            if not moves_content(table) or table.startswith(("sqlite_", "dolt_")):
                continue
            info = self.tools.sql(
                raw, f"SELECT name, pk FROM pragma_table_info('{table}');"
            )
            keys = [c for c, k in info if k != "0"]
            if len(keys) != 1:
                continue
            ids = self.tools.sql(
                raw,
                f'SELECT "{keys[0]}" FROM "{table}" WHERE instr("{keys[0]}", char(10)) = 0 '
                f'ORDER BY "{keys[0]}";',
            )
            if not ids:
                continue
            columns = [c for c, k in info if k == "0"]
            fields = {}
            for c in columns:
                names = self.tools.sql(
                    raw,
                    f'SELECT DISTINCT j.key FROM (SELECT "{c}" AS v FROM "{table}" '
                    f'WHERE typeof("{c}") = \'blob\' AND json_valid("{c}", 8) '
                    f"AND json_type(\"{c}\") = 'object' LIMIT 5000) t, json_each(t.v) j "
                    "WHERE instr(j.key, '\"') = 0 ORDER BY 1 LIMIT 200;",
                )
                if names:
                    fields[c] = [n for (n,) in names]
            out += mutations(table, keys[0], [i for (i,) in ids], columns, fields, seed)
        return out

    # 5. the index over the incremental render stores

    def index(
        self,
        name: str,
        sources: Sequence[Source],
        step: dict[str, Any],
        entries: str,
        checkpoints: int,
        order: str,
        seed: int,
    ) -> dict[str, Any]:
        """One index fed the render commits of each of `sources` in turn,
        in `order` (`mutated` takes those `mutate` made), and, at `checkpoints` commits of each, an index made from nothing.
        Both are copied to one doltlite store to be compared."""
        d = self.dir(f"index-{name}")
        done = d / f"compare-{order}.json"
        if done.is_file():
            return load(done)
        # Named for the order, so two orders can run at once.
        root, fresh = d / f"root-{order}", d / f"fresh-{order}"
        for old in (root, fresh):
            shutil.rmtree(old, ignore_errors=True)
        history = History(self.tools, d / f"index_history-{order}.doltlite_db")
        root.mkdir()
        pairs: list[tuple[int, str, str]] = []
        labels: list[str] = []
        failed: dict[str, str] = {}
        ran = 0
        for source in sources:
            sd = self.dir(source.name)
            line = [e for e in self.timeline(source) if "commit" in e]
            mutated = order == "mutated"
            renders = f"mutate{seed}" if mutated else "forward"
            if mutated:
                made = load(sd / f"compare-{renders}.json")
                rendered = {i: a for i, a, _ in made["pairs"]}
                whens = made["labels"]
            else:
                rendered = dict(load(sd / "forward.json")["commits"])
                whens = [f"commit {i}" for i in range(len(line))]
            moved: list[int] = []
            for i in sorted(rendered):
                if not moved or rendered[i] != rendered[moved[-1]]:
                    moved.append(i)
            if not moved:
                continue
            at = moved if mutated else visit(moved, order)
            compare_at = set(pick(len(at), [True] * len(at), checkpoints))
            clone(sd / renders / source.name, root / source.name)
            raw = root / source.name / RAW_DB
            store = root / source.name / RENDER_DB
            for n, i in enumerate(at):
                then = line[-1 if mutated else i]
                now = then["date"]
                self.tools.point(raw, then["commit"])
                self.tools.point(store, rendered[i])
                label = f"{source.name} {whens[i]}"
                why = self.tools.run_step(
                    root, step, now, d / "steps.log", entries=entries
                )
                ran += 1
                if why:
                    failed[label] = why
                    continue
                if n not in compare_at:
                    continue
                a = history.add(root / INDEX_DB, FROM_DELTA, label)
                clone(root, fresh)
                shutil.rmtree(fresh / INDEX_STEP.split("/")[0])
                why = self.tools.run_step(
                    fresh, step, now, d / "steps.log", entries=entries
                )
                if why:
                    failed[f"{label}, from nothing"] = why
                    continue
                b = history.add(fresh / INDEX_DB, FROM_FULL, label)
                pairs.append((len(labels), a, b))
                labels.append(label)
                shutil.rmtree(fresh)
            say(f"index {name}: replayed {source.name}, {len(at)} render commits")
        out = compare_commits(self.tools, history.db, pairs, set(), {})
        out |= {"labels": labels, "failed": failed, "runs": ran}
        save(done, out)
        say(f"index {name}: {describe(out)}, {len(failed)} runs failed")
        return out


def compare_commits(
    tools: Tools,
    db: Path,
    pairs: Sequence[tuple[int, str, str]],
    ignored_tables: set[str],
    ignored_columns: dict[str, set[str]],
    kept: bool = False,
) -> dict[str, Any]:
    """What differs between each pair of commits, as counts per table and
    column, and the rows by key. A table's hash is its content, so only a
    table whose hashes differ is diffed."""
    rows: dict[str, dict[str, Any]] = {}
    seen: list[tuple[int, dict[str, set[str]]]] = []
    for n, (_, a, b) in enumerate(pairs):
        names = [
            t
            for (t,) in tools.sql(
                db,
                "SELECT coalesce(nullif(to_table_name, ''), from_table_name) "
                f"FROM dolt_diff_summary WHERE from_ref = '{a}' AND to_ref = '{b}';",
            )
            if t not in ignored_tables
        ]
        at: dict[str, Any] = {}
        keys: dict[str, set[str]] = {}
        for table in names:
            info = tools.sql(db, f"SELECT name, pk FROM pragma_table_info('{table}');")
            columns = [c for c, _ in info]
            pk = [c for c, k in sorted(info, key=lambda r: int(r[1])) if k != "0"]
            ignored = ignored_columns.get(table, set())
            source = differs_sql(table, columns, ignored, kept).format(a=a, b=b)
            counted = [c for c in columns if c not in ignored and c not in pk]
            changed = ", ".join(
                f"sum(diff_type = 'modified' AND {unequal_sql(table, c)})"
                for c in counted
            )
            got = tools.sql(
                db,
                "SELECT count(*), sum(diff_type = 'removed'), sum(diff_type = 'added')"
                f"{', ' + changed if changed else ''} FROM {source};",
            )[0]
            if got[0] == "0":
                continue
            at[table] = {
                "rows": int(got[0]),
                "only_from_delta": int(got[1]),
                "only_from_full": int(got[2]),
                "columns": {c: int(n) for c, n in zip(counted, got[3:]) if int(n)},
            }
            key = " || '|' || ".join(f'coalesce("to_{c}", "from_{c}")' for c in pk)
            quoted = f"replace(replace({key}, char(10), ' '), char(13), ' ')"
            keys[table] = {
                r[0] for r in tools.sql(db, f"SELECT {quoted} FROM {source};") if r
            }
        if at:
            rows[str(n)] = at
        seen.append((n, keys))
    return {
        "compared": len(pairs),
        "pairs": [list(p) for p in pairs],
        "rows": rows,
        "episodes": [vars(e) for e in episodes(seen)],
    }


def compare_renders(
    tools: Tools, db: Path, pairs: Sequence[tuple[int, str, str]]
) -> dict[str, Any]:
    return compare_commits(
        tools, db, pairs, RENDER_IGNORED_TABLES, RENDER_IGNORED_COLUMNS, kept=True
    )


def describe(out: dict[str, Any]) -> str:
    if not out["rows"]:
        return f"equal at all {out['compared']} commits compared"
    tables = sorted({t for at in out["rows"].values() for t in at})
    return (
        f"DIFFERS at {len(out['rows'])} of {out['compared']} commits compared, "
        f"in {', '.join(tables)}"
    )


# --- the index, as rows two builds of it agree on ---------------------------

# The index numbers its rows in the order it met them, so each table is read
# by what those numbers stand for. Left out: generations, stamps, cursors'
# commits, and the planner's statistics.
_ROW = "JOIN i.rows r ON r.row_id = t.row_id"
_DOC = "JOIN i.search_documents d ON d.doc_id = n.doc_id"
INDEX_VIEWS: dict[str, tuple[str, str]] = {
    "datalib_nodes": ("uuid", "SELECT * FROM i.datalib_nodes"),
    "edges": (
        "edge_uuid",
        (
            "SELECT e.edge_uuid, src_document_uuid, src_anchor_uuid, dst_document_uuid, "
            "dst_anchor_uuid, label, k.name AS kind FROM i.edges e "
            "LEFT JOIN i.edge_kinds k ON k.kind = e.kind"
        ),
    ),
    "node_filings": (
        "document_uuid, node_uuid, under_uuid",
        "SELECT * FROM i.node_filings",
    ),
    "source_photos": ("document_uuid, photo_uuid", "SELECT * FROM i.source_photos"),
    "row_images": ("document_uuid, row_uuid, blake3", "SELECT * FROM i.row_images"),
    "problem_nodes": ("uuid", "SELECT * FROM i.problem_nodes"),
    "problems_filed_here": ("uuid", "SELECT * FROM i.problems_filed_here"),
    "names": ("handle, name", "SELECT * FROM i.names"),
    "account_handles": ("handle, source_id", "SELECT * FROM i.account_handles"),
    "node_descendants": (
        "ancestor_uuid, node_uuid",
        "SELECT * FROM i.node_descendants",
    ),
    "node_counts": ("node_uuid", "SELECT * FROM i.node_counts"),
    "source_cursors": (
        "source_id",
        "SELECT source_id, store_tree FROM i.source_cursors",
    ),
    "step_problems": (
        "problem_uuid",
        (
            "SELECT problem_uuid, group_id, step_id, kept_in, source_id, severity, "
            "reason, scope_kind, scope_key, item_uuid, field, path, rule, sample "
            "FROM i.step_problems"
        ),
    ),
    "rows": (
        "uuid",
        (
            "SELECT t.uuid, t.is_document, p.uuid AS document_uuid FROM i.rows t "
            "LEFT JOIN i.rows p ON p.row_id = t.doc_row_id"
        ),
    ),
    "terms": (
        "uuid, kind, value",
        (
            "SELECT r.uuid, k.name AS kind, v.value FROM i.terms t "
            f"{_ROW} JOIN i.term_kinds k ON k.kind = t.kind "
            "JOIN i.vals v ON v.val_id = t.val_id"
        ),
    ),
    "vals": ("value", "SELECT value FROM i.vals"),
    "row_people": (
        "uuid, role, handle, name",
        (
            "SELECT r.uuid, t.role, coalesce(t.handle, '') AS handle, "
            "coalesce(t.name, '') AS name, count(*) AS n FROM i.row_people t "
            f"{_ROW} GROUP BY 1, 2, 3, 4"
        ),
    ),
    "row_sources": (
        "uuid",
        f"SELECT r.uuid, t.source_id FROM i.row_sources t {_ROW}",
    ),
    "contact_records": (
        "document_uuid",
        (
            "SELECT document_uuid, source_id, contact_key, name, contact_json "
            "FROM i.contact_records"
        ),
    ),
    "contact_record_handles": (
        "document_uuid, handle",
        (
            "SELECT c.document_uuid, h.handle FROM i.contact_record_handles h "
            "JOIN i.contact_records c USING (record_id)"
        ),
    ),
    "contact_record_numbers": (
        "document_uuid, digits",
        (
            "SELECT c.document_uuid, h.digits FROM i.contact_record_numbers h "
            "JOIN i.contact_records c USING (record_id)"
        ),
    ),
    "search_documents": (
        "document_uuid",
        (
            "SELECT document_uuid, source_id, text_hash_blake3, text_version, "
            "conversation FROM i.search_documents"
        ),
    ),
    "search_nodes": (
        "document_uuid, uuid",
        f"SELECT d.document_uuid, n.uuid, n.hash FROM i.search_nodes n {_DOC}",
    ),
    "search_sections": (
        "document_uuid, node_uuid, part",
        (
            "SELECT d.document_uuid, n.uuid AS node_uuid, s.part, s.uuid "
            f"FROM i.search_sections s JOIN i.search_nodes n USING (node_id) {_DOC}"
        ),
    ),
    "search_sources": (
        "source_id",
        "SELECT source_id, read_tree, text_version FROM i.search_sources",
    ),
}

# Rows that name a number the table it points into does not hold. The views
# above join them away, so they are counted.
ORPHANS: dict[str, str] = {
    "terms without a row": "SELECT count(*) FROM i.terms WHERE row_id NOT IN "
    "(SELECT row_id FROM i.rows)",
    "terms without a value": "SELECT count(*) FROM i.terms WHERE val_id NOT IN "
    "(SELECT val_id FROM i.vals)",
    "people without a row": "SELECT count(*) FROM i.row_people WHERE row_id NOT IN "
    "(SELECT row_id FROM i.rows)",
    "search nodes without a document": "SELECT count(*) FROM i.search_nodes "
    "WHERE doc_id NOT IN (SELECT doc_id FROM i.search_documents)",
    "search sections without a node": "SELECT count(*) FROM i.search_sections "
    "WHERE node_id NOT IN (SELECT node_id FROM i.search_nodes)",
    "nodes under no node": "SELECT count(*) FROM i.datalib_nodes WHERE parent_uuid "
    "IS NOT NULL AND parent_uuid NOT IN (SELECT uuid FROM i.datalib_nodes)",
    "nodes of no document": "SELECT count(*) FROM i.datalib_nodes WHERE document_uuid "
    "IS NOT NULL AND document_uuid NOT IN "
    "(SELECT uuid FROM i.datalib_nodes WHERE is_document)",
    "nodes in a loop, or under one": "WITH RECURSIVE up(uuid) AS (SELECT uuid FROM "
    "i.datalib_nodes n WHERE parent_uuid IS NULL OR NOT EXISTS (SELECT 1 FROM "
    "i.datalib_nodes p WHERE p.uuid = n.parent_uuid) UNION SELECT n.uuid FROM up JOIN "
    "i.datalib_nodes n ON n.parent_uuid = up.uuid) SELECT "
    "(SELECT count(*) FROM i.datalib_nodes) - (SELECT count(*) FROM up)",
    "filings of no node": "SELECT count(*) FROM i.node_filings WHERE node_uuid NOT IN "
    "(SELECT uuid FROM i.datalib_nodes) OR under_uuid NOT IN "
    "(SELECT uuid FROM i.datalib_nodes)",
    "edges from no document": "SELECT count(*) FROM i.edges WHERE src_document_uuid "
    "NOT IN (SELECT uuid FROM i.datalib_nodes)",
    "searched documents that are no node": "SELECT count(*) FROM i.search_documents "
    "WHERE document_uuid NOT IN (SELECT uuid FROM i.datalib_nodes)",
    "contact handles without a record": "SELECT count(*) FROM "
    "i.contact_record_handles WHERE record_id NOT IN "
    "(SELECT record_id FROM i.contact_records)",
}

# Each full-text index, and what the row a number stands for is called.
FULL_TEXT: dict[str, str] = {
    "vals_fts": "SELECT val_id, value FROM i.vals",
    "vals_tri": "SELECT val_id, value FROM i.vals",
    "search_fts": "SELECT s.section_id, d.document_uuid || '|' || n.uuid || '|' || "
    "s.part FROM i.search_sections s JOIN i.search_nodes n USING (node_id) "
    f"{_DOC}",
}


def index_as_rows(index: Path, out: Path) -> None:
    """The index as plain tables keyed by uuids and values, in a SQLite file.
    A full-text index becomes one row per thing it holds: a hash of every
    word it has for it, with where each sits."""
    con = sqlite3.connect(f"file:{out}", uri=True)
    con.execute("ATTACH ? AS i", (f"file:{index}?mode=ro",))
    for table, (_, select) in INDEX_VIEWS.items():
        con.execute(f"CREATE TABLE {table} AS {select}")
    con.execute("CREATE TABLE orphans (what TEXT, n INTEGER)")
    for what, count in ORPHANS.items():
        con.execute(f"INSERT INTO orphans VALUES (?, ({count}))", (what,))
    con.execute("CREATE TABLE full_text (fts TEXT, thing TEXT, words INT, hash TEXT)")
    for fts, naming in FULL_TEXT.items():
        words: dict[int, int] = {}
        hashes: dict[int, int] = {}
        con.execute(f"CREATE VIRTUAL TABLE temp.v USING fts5vocab(i, {fts}, instance)")
        last, term_hash = None, 0
        for term, doc, col, offset in con.execute(
            "SELECT term, doc, col, offset FROM temp.v"
        ):
            if term != last:
                digest = hashlib.blake2b(term.encode(), digest_size=8).digest()
                last, term_hash = term, int.from_bytes(digest)
            words[doc] = words.get(doc, 0) + 1
            # A sum, so the order words are read in does not matter.
            hashes[doc] = hashes.get(doc, 0) + hash((term_hash, col == "body", offset))
        con.execute("DROP TABLE temp.v")
        names = dict(con.execute(naming))
        con.executemany(
            "INSERT INTO full_text VALUES (?, ?, ?, ?)",
            (
                (
                    fts,
                    names.get(doc, f"no such row: {doc}"),
                    n,
                    f"{hashes[doc] % 2**64:016x}",
                )
                for doc, n in words.items()
            ),
        )
    con.commit()
    con.close()


class History:
    """A doltlite store with a branch per way the index was computed and a
    commit per copy of it."""

    KEYS = {t: k for t, (k, _) in INDEX_VIEWS.items()} | {
        "orphans": "what",
        "full_text": "fts, thing",
    }

    def __init__(self, tools: Tools, db: Path):
        self.tools, self.db = tools, db
        for old in db.parent.glob(f"*{db.name}*"):
            old.unlink()
        self.made = False

    def add(self, index: Path, branch: str, label: str) -> str:
        snap = self.db.with_suffix(".snapshot")
        snap.unlink(missing_ok=True)
        index_as_rows(index, snap)
        text = [f"ATTACH 'file:{snap}?doltlite_engine=sqlite' AS s;"]
        if not self.made:
            self.tools.sql(
                self.db,
                "\n".join(
                    [*text, *self._ddl(snap), "SELECT dolt_commit('-Am', 'tables');"]
                )
                + "".join(
                    f"\nSELECT dolt_branch('{b}');" for b in (FROM_DELTA, FROM_FULL)
                ),
                readonly=False,
            )
            self.made = True
        text = [f"SELECT dolt_connect_branch('{branch}');", *text, "BEGIN;"]
        for table, key in self.KEYS.items():
            text += [
                f"DELETE FROM main.{table};",
                f"INSERT INTO main.{table} SELECT * FROM s.{table} ORDER BY {key};",
            ]
        text += [
            "COMMIT;",
            f"SELECT dolt_commit('-A', '--allow-empty', '-m', '{label}');",
        ]
        self.tools.sql(self.db, "\n".join(text), readonly=False)
        snap.unlink()
        return self.tools.sql(self.db, f"SELECT dolt_hashof('{branch}');")[0][0]

    def _ddl(self, snap: Path) -> list[str]:
        con = sqlite3.connect(snap)
        out = []
        for table, key in self.KEYS.items():
            columns = ", ".join(
                f'"{r[1]}" {r[2]}' for r in con.execute(f"PRAGMA table_info({table})")
            )
            out.append(f"CREATE TABLE main.{table} ({columns}, PRIMARY KEY ({key}));")
        con.close()
        return out


# --- the report -------------------------------------------------------------


def report(work: Path) -> str:
    lines = ["# Incremental against full", ""]
    for path in sorted(work.glob("*/compare-*.json")):
        out = load(path)
        order = path.stem.removeprefix("compare-")
        lines += [f"## {path.parent.name}, {order}", "", describe(out), ""]
        for how in (order, "full"):
            if (run := path.with_name(f"{how}.json")).is_file():
                for i, why in load(run)["failed"].items():
                    lines.append(
                        f"- the {how} render of commit {i} failed: {why[:200]}"
                    )
        for label, why in out.get("failed", {}).items():
            lines.append(f"- the index run at {label} failed: {why[:200]}")
        for n, tables in out["rows"].items():
            lines.append(f"- {out['labels'][int(n)]}")
            for table, at in tables.items():
                columns = ", ".join(f"{c} {k}" for c, k in at["columns"].items())
                lines.append(
                    f"  - {table}: {at['rows']} rows ({at['only_from_delta']} only from "
                    f"delta, {at['only_from_full']} only from full"
                    f"{'; ' + columns if columns else ''})"
                )
        lines.append("")
    return "\n".join(lines)


# --- the command ------------------------------------------------------------


def entries_of(config: dict[str, Any]) -> str:
    groups = [
        {"id": g["id"], "name": g.get("name"), "type": g.get("type")}
        for g in config["groups"]
    ]
    return json.dumps({"groups": groups, "steps": [s["id"] for s in config["steps"]]})


def main() -> None:
    p = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    p.add_argument("command", choices=["render", "mutate", "index", "report"])
    p.add_argument("library", type=Path, help="a COPY of a data root; only read")
    p.add_argument("--work", type=Path, required=True, help="where everything goes")
    p.add_argument("--only", nargs="*", help="these sources; default every one")
    p.add_argument(
        "--checkpoints",
        type=int,
        default=0,
        help="compare at this many commits of each source, evenly spaced; "
        "0 for every one that brought new content",
    )
    p.add_argument(
        "--order",
        choices=ORDERS,
        default="forward",
        help="how the incremental runs visit the commits; `found` (render only) "
        "brings the library's own render store up to date, `mutated` (index "
        "only) reads the stores `mutate` made",
    )
    p.add_argument(
        "--together",
        action="store_true",
        help="index: one index fed each source in turn, by id, in place of one each",
    )
    p.add_argument("--seed", type=int, default=1, help="mutate: which rows are picked")
    p.add_argument("--jobs", type=int, default=4, help="sources at once")
    p.add_argument(
        "--step",
        type=Path,
        default=OPT_BIN / "datalib/backend/datalib_step/datalib_step",
    )
    p.add_argument(
        "--doltlite", type=Path, default=OPT_BIN / "third-party/doltlite/doltlite"
    )
    args = p.parse_args()
    work = args.work.resolve()
    if (args.command, args.order) in (("index", "found"), ("render", "mutated")):
        p.error(f"{args.command} has no order {args.order}")
    if args.command == "report":
        print(report(work))
        return
    library = args.library.resolve()
    config = tomllib.loads((library / "config.toml").read_text(encoding="utf-8"))
    replay = Replay(Tools(args.step.resolve(), args.doltlite.resolve()), library, work)
    sources = sources_of(config, library)
    if args.only is not None:
        if unknown := set(args.only) - {s.name for s in sources}:
            p.error(f"no such source: {', '.join(sorted(unknown))}")
        sources = [s for s in sources if s.name in args.only]

    def render(source: Source) -> None:
        line = [e for e in replay.timeline(source) if "commit" in e]
        at = pick(len(line), [e["moved"] for e in line], args.checkpoints)
        every = range(len(line)) if args.order == "forward" else visit(at, args.order)
        replay.render(source, args.order, every)
        replay.render(source, "full", at)
        replay.compare(source, args.order)

    step = next((s for s in config["steps"] if s["id"] == INDEX_STEP), None)
    if args.command == "index" and step is None:
        p.error("this library's config has no index step")
    if step:
        step["inputs"] = [s.render["id"] for s in sources]

    def index(name: str, these: Sequence[Source]) -> None:
        assert step is not None
        mine = step | {"inputs": [s.render["id"] for s in these]}
        replay.index(
            name,
            these,
            mine,
            entries_of(config),
            args.checkpoints,
            args.order,
            args.seed,
        )

    jobs: dict[str, Callable[[], Any]]
    if args.command == "render":
        jobs = {s.name: partial(render, s) for s in sources}
    elif args.command == "mutate":
        jobs = {s.name: partial(replay.mutate, s, args.seed) for s in sources}
    elif args.together:
        jobs = {"together": partial(index, "together", sources)}
    else:
        jobs = {s.name: partial(index, s.name, [s]) for s in sources}
    failed = 0
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        running = {pool.submit(job): name for name, job in jobs.items()}
        for done in concurrent.futures.as_completed(running):
            if e := done.exception():
                failed += 1
                say(f"{running[done]}: stopped: {type(e).__name__}: {e}")
    print(report(work))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
