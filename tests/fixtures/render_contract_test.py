"""The provider contract, checked against every render provider's TNG store.

`docs/dev/data_architecture_parse_and_render.md` §"Incremental equals
cold". The clause worth a machine check is the hard one: *the changed set is
complete* — for any change to the raw store, every document whose output
differs is one the provider's diff scan names. A miss is silent (the run
succeeds, the document is simply old), which is why it gets a test and
not a review checklist.

The check is the property itself, incremental ≡ cold: run the fixture
pipeline once, then for every source and every table of its raw store,
mutate the table in a scratch copy, commit, render the source
*incrementally* (the copy carries the render store and its cursor) and
render it *cold* (a copy with no render store at all), and compare the
two render stores' logical content. Per table: delete every row, and
append a marker to every text column and every top-level string in
every JSON payload — the first is what a source losing an entity looks
like, the second what an edit looks like; then, on one row (the first
by primary key), the same edit, a deletion, and an insertion of a copy
under a fresh key — an edit, a loss and an arrival of one entity, with
the incremental run also checked to have rendered exactly the documents
that declared the row; and for a table that points at blob bytes, two
rows' digests swapped — an attachment whose bytes changed. A failure
names the source, the table and the mutation, which is the fix in one
line.

Runs `datalib-step` the way the runner would, with the params the
generated config gives the step, so the provider code under test is
exactly the shipped code.
"""

from __future__ import annotations

import contextlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tomllib
import unittest
from pathlib import Path
from typing import NamedTuple

_BAZEL_WORKSPACE_DIR = "_main"

# No spawn here should take more than a second or two; one that takes
# this long has hung, and the failure names it. The test has three
# times reached bazel's 900 s ceiling on CI with nothing written, which
# is the one outcome this test must never produce again.
_SPAWN_TIMEOUT_SECS = 120

# A store pool waits for its one connection for `datalib_pin::acquire_timeout`
# — five minutes by default, for cold opens of multi-GB stores. Every store
# here is a fixture, and a wait that outlives the deadline above is killed
# before sqlx can say which store it was waiting on, which is how four CI
# hangs came back with nothing in them. Below the deadline, so the child
# fails by name and we get to read it.
_POOL_ACQUIRE_SECS = 45


# What `datalib-step` writes when its exit stalls after it has printed
# its outcome, above a list of its threads (`exit_watchdog.rs`).
_EXIT_STALLED = "exit stalled after the outcome"


def _descendants(pid: int) -> list[int]:
    """`pid` and every process below it, from /proc; `[pid]` without one."""
    children: dict[int, list[int]] = {}
    for stat in Path("/proc").glob("[0-9]*/stat"):
        try:
            # The command name sits in parentheses and may hold spaces.
            fields = stat.read_text().rsplit(")", 1)[1].split()
        except (OSError, IndexError):
            continue
        children.setdefault(int(fields[1]), []).append(int(stat.parent.name))
    tree, todo = [], [pid]
    while todo:
        p = todo.pop()
        tree.append(p)
        todo += children.get(p, [])
    return tree


def _thread_states(pid: int) -> str:
    """Every thread of `pid`'s process tree: its name, the kernel function
    it sleeps in, the syscall it is inside, and its kernel stack where
    that is readable. Empty where there is no /proc (macOS)."""

    def read(path: Path) -> str:
        try:
            return path.read_text(errors="replace").strip()
        except OSError as e:
            return f"<{e.strerror}>"

    out = []
    for p in _descendants(pid):
        proc = Path(f"/proc/{p}")
        argv0 = read(proc / "cmdline").split("\0", 1)[0]
        out.append(f"  process {p} {Path(argv0).name}\n")
        for task in sorted(proc.glob("task/*")):
            out.append(
                f"    {task.name} {read(task / 'comm')} wchan={read(task / 'wchan')} "
                f"syscall={read(task / 'syscall')}\n"
            )
            stack = read(task / "stack")
            if not stack.startswith("<"):
                out += [f"      {frame}\n" for frame in stack.splitlines()]
    return "".join(out) if Path("/proc").is_dir() else ""


def _quote(column: str) -> str:
    """A column name as a SQL identifier: some sources name one after a
    keyword (Beeper's `mx_reactions."order"`)."""
    return '"' + column.replace('"', '""') + '"'


class _Hung(subprocess.TimeoutExpired):
    def __init__(
        self, cmd: list[str], timeout: float, out: str, err: str, threads: str
    ):
        super().__init__(cmd, timeout, output=out, stderr=err)
        self.threads = threads


def _run(argv: list[str], *, timeout: float, **kwargs) -> subprocess.CompletedProcess:
    """`subprocess.run(capture_output=True, text=True)`, except that a spawn
    that outlives `timeout` has its threads read before it is killed, as
    `_Hung.threads`: once it is gone, nothing else can say what it was
    waiting on. The kill reaches its children too — the runner puts each
    step in a group of its own — which would otherwise hold the pipes
    open."""
    with subprocess.Popen(
        argv,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
        **kwargs,
    ) as proc:
        try:
            out, err = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired as hung:
            threads = _thread_states(proc.pid)
            for pid in _descendants(proc.pid):
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGKILL)
            with contextlib.suppress(ProcessLookupError):
                os.killpg(proc.pid, signal.SIGKILL)
            out, err = proc.communicate()
            raise _Hung(argv, timeout, out, err, threads) from hung
    return subprocess.CompletedProcess(argv, proc.returncode, out, err)


def _threads(hung: subprocess.TimeoutExpired) -> str:
    threads = hung.threads if isinstance(hung, _Hung) else ""
    return f"  threads when it was killed:\n{threads}" if threads else ""


def _tail(output: str | bytes | None, lines: int = 40) -> str:
    """The last of what a spawn managed to say. `TimeoutExpired` carries
    whatever was written before the deadline; a killed child has no other
    record."""
    if not output:
        return ""
    text = output if isinstance(output, str) else output.decode(errors="replace")
    kept = text.splitlines()[-lines:]
    return "".join(f"  | {ln}\n" for ln in kept) if kept else ""


def _last_cause(stderr: str) -> str | None:
    """The innermost `caused by:` a failed step printed, or `None`.

    `datalib-step` prints its error chain through `tracing`, so off a TTY
    each cause arrives as a JSON envelope with the sentence in
    `fields.message`. A line that is not an envelope is kept as it is:
    a panic, or a step that prints its own prose.
    """
    causes = []
    for ln in stderr.splitlines():
        try:
            msg = json.loads(ln)["fields"]["message"]
        except (ValueError, KeyError, TypeError):
            msg = ln
        if isinstance(msg, str) and msg.startswith(("error:", "caused by:")):
            causes.append(msg)
    return causes[-1] if causes else None


# Bookkeeping the ingest side owns and render never reads. Mutating it
# proves nothing, and deleting `sync_runs` would only exercise the
# framework's own skip. `_datalib_meta` is which build wrote the store.
_SKIP_TABLES = (
    "_datalib_meta",
    "sync_runs",
    "sync_scope_state",
    "ingested_files",
)
_SKIP_SUFFIXES = ("_bookkeeping",)

# Mutations under which a provider is known not to keep the contract
# today, each with why. The list is exact: a fixed provider makes its
# entry fail the run until it is removed, so it can only shrink. A new
# entry needs a reason, which is the finding.
KNOWN_GAPS: dict[str, str] = {
    # ── a failed render, on purpose ──
    # The edit points the scan root at a directory that does not exist,
    # so every conversion fails. Cold then has no pages; incremental
    # keeps the last good ones, because a document whose conversion
    # failed is left undeclared rather than swept — a stale page over a
    # missing one, since nothing would bring it back until its inputs
    # move again. Not a gap in what the provider declares.
    "tng_pdfs: tweak pdf_scan_meta": "a failed conversion keeps its last page",
    # ── a re-key the driver cannot see ──
    # A chat's uuid is minted from its jid's string, which the edit
    # changes in place, and the chat also looks up `wa_db_contacts` by
    # that string. The re-keyed chat therefore reads different lookup
    # keys from the old one, so not every row the old render unit was built
    # from is read by a render unit this run built, no row was removed, and
    # the driver keeps the old chat's documents with a `no_document`
    # warning beside the new ones. Upstream never rewrites a jid row's
    # string; it is the chat's identity.
    "whatsapp: tweak jid": "a jid edited in place re-keys its chat, and the old one is kept",
}

# Columns of the render store whose value is a stamp of *when* rather
# than *what*: identical content renders them differently on every run.
_VOLATILE = {
    "render_cursor": ("rendered_at_utc", "tz_offset", "raw_commit"),
}


class RenderContractTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        argv = sys.argv[1:]
        cls.driver_script = argv[0]
        cls.dag_bin = argv[1]
        cls.step_bin = argv[2]
        cls.signal_bin = argv[3]
        cls.whatsapp_bin = argv[4]
        cls.doltlite_bin = argv[5]
        cls.now = argv[6]
        cls.fixture_paths = argv[7:]
        runfiles_root = os.environ.get("TEST_SRCDIR")
        cls.cwd = (
            Path(runfiles_root) / _BAZEL_WORKSPACE_DIR if runfiles_root else Path.cwd()
        )
        # `bazelisk run` (outside the sandbox, for a look at a failing
        # scratch root) has no TEST_TMPDIR; `RENDER_CONTRACT_TMP` stands in.
        cls.tmp = Path(
            os.environ.get("TEST_TMPDIR") or os.environ["RENDER_CONTRACT_TMP"]
        )
        # Inherited by the driver, every step it spawns, and the doltlite
        # shell: see `_POOL_ACQUIRE_SECS`.
        os.environ["DATALIB_POOL_ACQUIRE_SECS"] = str(_POOL_ACQUIRE_SECS)
        os.environ["DATALIB_CHILD_ENV"] = ",".join(
            filter(
                None,
                [os.environ.get("DATALIB_CHILD_ENV"), "DATALIB_POOL_ACQUIRE_SECS"],
            )
        )
        cls.workspace = cls.tmp / "sync_workspace"
        cls.workspace.mkdir(parents=True, exist_ok=True)
        # Bazel fails a sharded test whose runner never touched this.
        if status := os.environ.get("TEST_SHARD_STATUS_FILE"):
            Path(status).touch()
        cls._run_pipeline()
        cls.config = tomllib.loads(
            (cls.workspace / "dag.toml").read_text(encoding="utf-8")
        )

    # ── running things ──────────────────────────────────────────────

    @classmethod
    def _run_pipeline(cls) -> None:
        argv = [
            sys.executable,
            cls.driver_script,
            cls.dag_bin,
            cls.step_bin,
            cls.signal_bin,
            cls.whatsapp_bin,
            cls.now,
            str(cls.workspace),
            *cls.fixture_paths,
        ]
        try:
            result = _run(argv, cwd=str(cls.cwd), timeout=_SPAWN_TIMEOUT_SECS * 5)
        except subprocess.TimeoutExpired as hung:
            # Whatever it managed to say before the deadline is the only
            # evidence there will be: the process is gone, and the driver
            # prints a line per step.
            raise AssertionError(
                f"the baseline pipeline hung for {_SPAWN_TIMEOUT_SECS * 5}s in "
                f"{cls.workspace}\n{_tail(hung.stdout)}{_tail(hung.stderr)}{_threads(hung)}"
            ) from hung
        if result.returncode != 0:
            sys.stdout.write(result.stdout)
            sys.stderr.write(result.stderr)
            result.check_returncode()

    def _doltlite(
        self, db: Path, sql: str, *, must_succeed: bool = True
    ) -> list[str] | None:
        """One statement (or a `;`-joined few) against a store; the rows,
        or `None` when it failed and the caller said that may happen."""
        try:
            result = _run(
                [str(self.cwd / self.doltlite_bin), str(db), sql],
                timeout=_SPAWN_TIMEOUT_SECS,
            )
        except subprocess.TimeoutExpired as hung:
            self.fail(
                f"doltlite hung for {_SPAWN_TIMEOUT_SECS}s on {db}:\n  {sql[:300]}\n"
                f"{_tail(hung.stdout)}{_tail(hung.stderr)}{_threads(hung)}"
            )
        if result.returncode != 0:
            if not must_succeed:
                self.last_refusal = result.stderr.strip().splitlines()[-1:]
                return None
            self.fail(f"doltlite failed on {db.name}:\n  {sql[:300]}\n{result.stderr}")
        return [ln for ln in result.stdout.splitlines() if ln.strip()]

    def _rows(self, db: Path, sql: str) -> list[str]:
        rows = self._doltlite(db, sql)
        assert rows is not None
        return rows

    def _render_step(self, data_root: Path, group: str) -> str | None:
        """One `datalib-step render_markdown` for `group`, as the runner
        would invoke it, in its data root: the group's type and the
        step's params from the generated config, its ingest tree as the
        one input. `None` on success, else the step's error line — a
        provider may refuse a raw state on purpose (an enum value it does
        not know), and the contract then only asks that cold refuse it
        the same way."""
        gtype = next(g["type"] for g in self.config["groups"] if g["id"] == group)
        step = next(
            s for s in self.config["steps"] if s["id"] == f"{group}/render_markdown"
        )
        env = {
            **os.environ,
            "DATALIB_POOL_ACQUIRE_SECS": str(_POOL_ACQUIRE_SECS),
            "DATALIB_DAG_DATA_ROOT": str(data_root),
            "DATALIB_DAG_STEP": f"{group}/render_markdown",
            "DATALIB_DAG_INPUTS": f"{group}/ingest",
            "DATALIB_DAG_NOW": self.now,
        }
        if step.get("params"):
            env["DATALIB_DAG_PARAMS"] = json.dumps(step["params"])
        argv = [str(self.cwd / self.step_bin), "run", "render_markdown", gtype]
        try:
            result = _run(
                argv, cwd=str(data_root), env=env, timeout=_SPAWN_TIMEOUT_SECS
            )
        except subprocess.TimeoutExpired as hung:
            self.fail(
                f"datalib-step render_markdown for {group} hung for "
                f"{_SPAWN_TIMEOUT_SECS}s in {data_root}\n"
                f"{_tail(hung.stdout)}{_tail(hung.stderr)}{_threads(hung)}"
            )
        # The step finished and then could not exit. Its watchdog ended it
        # and listed its threads; that list is the lead, so it fails here
        # rather than passing quietly.
        if (stalled := result.stderr.find(_EXIT_STALLED)) >= 0:
            self.fail(
                f"datalib-step render_markdown for {group} in {data_root}:\n"
                f"{result.stderr[stalled:]}"
            )
        if result.returncode == 0:
            return None
        return _last_cause(result.stderr) or f"exit {result.returncode}"

    # ── the raw store ───────────────────────────────────────────────

    def _entity_tables(self, db: Path) -> list[tuple[str, list[tuple[str, str, bool]]]]:
        """`(table, [(column, declared type, is primary key)…])` for every
        entity table the render side might read, populated ones only."""
        names = self._rows(
            db,
            "SELECT name FROM sqlite_master WHERE type = 'table' "
            "AND name NOT LIKE 'dolt_%' AND name NOT LIKE 'sqlite_%' ORDER BY name;",
        )
        candidates = [
            t for t in names if t not in _SKIP_TABLES and not t.endswith(_SKIP_SUFFIXES)
        ]
        if not candidates:
            return []
        # The count and the columns of every table in one spawn; the
        # first row under each sentinel is the count.
        by_table = self._split_by_sentinel(
            self._rows(
                db,
                " ".join(
                    f"SELECT '#{t}'; SELECT COUNT(*) FROM {t}; "
                    f"SELECT name, type, pk FROM pragma_table_info('{t}');"
                    for t in candidates
                ),
            )
        )
        out = []
        for t in candidates:
            count, *pragma = by_table[t]
            if count == "0":
                continue
            cols = []
            for line in pragma:
                name, typ, pk = line.split("|")
                cols.append((name, typ.upper(), pk != "0"))
            out.append((t, cols))
        return out

    @staticmethod
    def _identity_like(name: str) -> bool:
        """A column or JSON key that names something rather than saying
        something: an id, a reference, a digest, a stamp. Editing one
        makes a raw state ingest could never have produced — a payload
        whose `id` disagrees with its row's — which is not an edit."""
        n = name.lower()
        return (
            n == "id"
            or n.endswith(
                ("_id", "id", "uuid", "_key", "_ref", "_ts", "_at", "_utc", "offset")
            )
            or any(h in n for h in ("blake3", "sha", "hash", "cursor", "token"))
        )

    _JSON_ID_KEY = (
        "key = 'id' OR key LIKE '%id' OR key LIKE '%uuid' OR key LIKE '%_key' "
        "OR key LIKE '%_ref' OR key LIKE '%_ts' OR key LIKE '%_at' OR key LIKE '%time%' "
        "OR key LIKE '%hash%' OR key LIKE '%blake3%' OR key LIKE '%sha%'"
    )

    def _tweak_sql(
        self, table: str, cols: list[tuple[str, str, bool]], *, payload_only: bool
    ) -> str | None:
        """Append a marker to every content text value, and to every
        top-level content string of every JSON payload, leaving keys,
        identity and non-text values alone. By value, not by declared
        type: `payload` is declared TEXT and holds a JSONB blob.
        `payload_only` leaves the plain text columns alone too: always
        for a table that carries a payload, since its other columns are
        promoted copies of payload fields and a column edited on its own
        is a state ingest never writes; and as a fallback for a table
        whose CHECK constraints refuse the general form."""
        payload_only = payload_only or any(name == "payload" for name, _, _ in cols)
        sets = [
            f"{_quote(name)} = {self._tweak_expr(table, name, payload_only=payload_only)}"
            for name, _typ, pk in cols
            if not pk and not self._identity_like(name)
        ]
        if not sets:
            return None
        return f"UPDATE {table} SET {', '.join(sets)};"

    def _tweak_expr(self, table: str, name: str, *, payload_only: bool) -> str:
        """The marked value of column `name`, as an expression."""
        name = _quote(name)

        # A payload is a JSONB blob or JSON text, depending on the
        # provider; rewritten in kind, the marker lands on the
        # top-level content strings and nowhere else.
        def rewrite(agg: str) -> str:
            return (
                f"(SELECT {agg}(key, CASE WHEN type = 'text' THEN "
                f"(CASE WHEN {self._JSON_ID_KEY} THEN value ELSE value || '~' END) "
                f"ELSE json(value) END) FROM json_each({table}.{name}))"
            )

        text_case = (
            "" if payload_only else f"WHEN typeof({name}) = 'text' THEN {name} || '~' "
        )
        return (
            f"CASE "
            f"WHEN typeof({name}) = 'blob' AND json_valid({name}, 8) "
            f"AND json_type({name}) = 'object' THEN {rewrite('jsonb_group_object')} "
            f"WHEN typeof({name}) = 'text' AND json_valid({name}) "
            f"AND json_type({name}) = 'object' THEN {rewrite('json_group_object')} "
            f"{text_case}"
            f"ELSE {name} END"
        )

    def _insert_sql(
        self,
        db: Path,
        table: str,
        cols: list[tuple[str, str, bool]],
        row_id: str,
    ) -> tuple[str, str] | None:
        """Copy row `row_id` under a fresh primary key, content marked
        and its own identity made fresh in kind (see [`_fresh_payload`]),
        so the copy is a new entity in the same place: a message that
        arrived in a thread, a page in a workspace. Returns the SQL and
        the new key."""
        pk_col, pk_type = next((name, typ) for name, typ, pk in cols if pk)
        if "INT" in pk_type:
            new_key = str(
                int(self._rows(db, f"SELECT MAX({pk_col}) FROM {table};")[0]) + 1
            )
            new_literal = new_key
        else:
            new_key = f"{row_id}~new"
            new_literal = f"'{new_key}'"
        payload_only = any(name == "payload" for name, _, _ in cols)
        exprs = []
        for name, _typ, pk in cols:
            if pk:
                exprs.append(new_literal)
            elif name == "payload":
                exprs.append(
                    self._fresh_payload_sql(db, table, pk_col, row_id, new_key)
                )
            elif self._own_time_key(name):
                exprs.append(self._bumped_ts(name))
            elif self._identity_like(name):
                exprs.append(name)
            else:
                exprs.append(self._tweak_expr(table, name, payload_only=payload_only))
        names = ", ".join(name for name, _, _ in cols)
        sql = (
            f"INSERT INTO {table} ({names}) SELECT {', '.join(exprs)} FROM {table} "
            f"WHERE CAST({pk_col} AS TEXT) = '{row_id}';"
        )
        return sql, new_key

    @staticmethod
    def _bumped_ts(value: str) -> str:
        """`value` one second later, in the shape it came: Slack's
        `"1700000000.000100"` text, or a plain number."""
        return (
            f"CASE WHEN typeof({value}) = 'text' AND {value} GLOB '[0-9]*.[0-9]*' "
            f"AND {value} NOT GLOB '*[^0-9.]*' "
            f"THEN printf('%.6f', CAST({value} AS REAL) + 1) "
            f"WHEN typeof({value}) IN ('integer', 'real') THEN {value} + 1 "
            f"ELSE {value} END"
        )

    def _fresh_payload_sql(
        self, db: Path, table: str, pk_col: str, row_id: str, new_key: str
    ) -> str:
        """The copy's payload as a literal, in the store's own encoding."""
        raw = self._rows(
            db,
            f"SELECT typeof(payload) || '|' || json(payload) FROM {table} "
            f"WHERE CAST({pk_col} AS TEXT) = '{row_id}';",
        )[0]
        kind, text = raw.split("|", 1)
        try:
            doc = json.loads(text)
        except ValueError:
            return "payload"
        if not isinstance(doc, dict):
            return "payload"
        fresh = json.dumps(self._fresh_payload(doc, row_id, new_key)).replace("'", "''")
        return f"jsonb('{fresh}')" if kind == "blob" else f"'{fresh}'"

    # A payload key that is the row's own identity rather than a
    # reference to another row's: its `id`, and the send time several
    # providers mint a message's id from (Slack's `ts`, Signal's
    # `date_sent`, an SMS `date`). A reference — `channel_id`,
    # `page_id` — stays, so the copy lands where the original did.
    @staticmethod
    def _own_time_key(key: str) -> bool:
        k = key.lower()
        return k == "ts" or k.endswith(("_ts", "_ms")) or "date" in k or "time" in k

    def _fresh_payload(self, doc: dict, row_id: str, new_key: str) -> object:
        """The copy's payload: content marked as an edit would, and every
        key that is its own identity made fresh — the top-level `id`,
        any value equal to the old key, its send time bumped, and each
        nested `id` / `uuid` (a message inside a conversation) — since a
        row whose payload says another row's id is a state ingest never
        writes, and a uuid minted from it would collide with the
        original's."""

        def fresh_id(v):
            if isinstance(v, bool):
                return v
            if isinstance(v, int):
                return v + 1_000_000
            if isinstance(v, str):
                return f"{v}~new"
            return v

        def bump(v):
            if isinstance(v, bool):
                return v
            if isinstance(v, (int, float)):
                return v + 1
            if isinstance(v, str) and re.fullmatch(r"[0-9]+\.[0-9]+", v):
                return f"{float(v) + 1:.6f}"
            return v

        def walk(node, top: bool):
            if isinstance(node, dict):
                out = {}
                for k, v in node.items():
                    if k in ("id", "uuid"):
                        out[k] = fresh_id(v)
                    elif top and isinstance(v, str) and v == row_id:
                        out[k] = new_key
                    elif top and self._own_time_key(k):
                        out[k] = bump(v)
                    elif isinstance(v, str) and not self._identity_like(k):
                        out[k] = v + "~"
                    else:
                        out[k] = walk(v, False)
                return out
            if isinstance(node, list):
                return [walk(v, False) for v in node]
            return node

        return walk(doc, True)

    def _swap_blobs_sql(
        self, db: Path, table: str, cols: list[tuple[str, str, bool]]
    ) -> str | None:
        """Exchange two rows' `blake3` — the bytes behind two attachments
        swapped, which is the only shape a changed blob can take: bytes
        are content-addressed, so different bytes are a different digest
        on the edge row."""
        if not any(name == "blake3" for name, _, _ in cols):
            return None
        pks = [name for name, _, pk in cols if pk]
        if len(pks) != 1:
            return None
        rows = self._rows(
            db,
            f"SELECT CAST({pks[0]} AS TEXT), blake3 FROM {table} "
            "WHERE blake3 IS NOT NULL GROUP BY blake3 ORDER BY 1 LIMIT 2;",
        )
        if len(rows) < 2:
            return None
        (a, ha), (b, hb) = (r.split("|", 1) for r in rows)
        # Through a placeholder, for a table where the digest is unique.
        hold = "0" * 64
        where = f"WHERE CAST({pks[0]} AS TEXT) ="
        return (
            f"UPDATE {table} SET blake3 = '{hold}' {where} '{a}'; "
            f"UPDATE {table} SET blake3 = '{ha}' {where} '{b}'; "
            f"UPDATE {table} SET blake3 = '{hb}' {where} '{a}';"
        )

    # ── the render store, logically ─────────────────────────────────

    _DUMPED_TABLES = (
        "node_renders",
        "datalib_nodes",
        "edges",
        "problem_nodes",
        "render_cursor",
    )

    def _render_columns(self, db: Path) -> dict[str, list[str]]:
        """The columns of every dumped table. Read once: the render store's
        schema is `datalib_schema`'s, the same in every source's store,
        and this test dumps stores thousands of times."""
        if not hasattr(self, "_render_columns_cache"):
            sql = " ".join(
                f"SELECT '#{t}'; SELECT name FROM pragma_table_info('{t}');"
                for t in self._DUMPED_TABLES
            )
            self._render_columns_cache = {
                t: [line.split("|")[0] for line in rows]
                for t, rows in self._split_by_sentinel(self._rows(db, sql)).items()
            }
        return self._render_columns_cache

    @staticmethod
    def _split_by_sentinel(lines: list[str]) -> dict[str, list[str]]:
        """Rows of several SELECTs run in one invocation, split at the
        `#name` rows a `SELECT '#name';` between them emits. Safe because
        every dumped table leads with a key column, which never starts
        with `#`."""
        out: dict[str, list[str]] = {}
        current: list[str] | None = None
        for line in lines:
            if line.startswith("#"):
                current = out.setdefault(line[1:], [])
            elif current is not None:
                current.append(line)
        return out

    def _logical_dump(self, source_dir: Path) -> dict[str, list[str]]:
        """Every row the provider wrote to the render store, minus the
        volatile stamps — its documents among them, as `sections`,
        `folds` and `node_renders` — the content two renders of one raw
        store must agree on. One doltlite
        invocation for all the tables: spawning the shell is what this
        test's runtime is made of."""
        db = source_dir / "render_markdown" / "indexed_markdown.doltlite_db"
        out: dict[str, list[str]] = {}
        if db.is_file():
            selects = []
            for t, cols in self._render_columns(db).items():
                keep = [c for c in cols if c not in _VOLATILE.get(t, ())]
                if not keep:
                    continue
                selects.append(
                    f"SELECT '#{t}'; SELECT {', '.join(keep)} FROM {t} "
                    f"ORDER BY {', '.join(keep)};"
                )
            out = self._split_by_sentinel(self._rows(db, " ".join(selects)))
        return out

    def _diff(self, want: dict[str, list[str]], got: dict[str, list[str]]) -> str:
        lines = []
        for t in sorted(set(want) | set(got)):
            a, b = set(want.get(t, [])), set(got.get(t, []))
            for row in sorted(a - b)[:5]:
                lines.append(f"  {t}: cold has, incremental lacks: {row[:160]}")
            for row in sorted(b - a)[:5]:
                lines.append(f"  {t}: incremental has, cold lacks: {row[:160]}")
        return "\n".join(lines)

    # ── the sweep ───────────────────────────────────────────────────

    def _sources(self) -> list[str]:
        """Groups with a render step and a doltlite raw store."""
        rendered = {
            s["id"].split("/")[0]
            for s in self.config["steps"]
            if s["id"].split("/", 1)[1:] == ["render_markdown"]
        }
        return sorted(
            g
            for g in rendered
            if (self.workspace / g / "ingest" / "entities.doltlite_db").is_file()
        )

    def _this_shards_sources(self, tables: dict[str, list]) -> list[str]:
        """The sources this bazel shard sweeps. Every shard runs the
        pipeline and lists every source's tables (cheap), then the
        sources are dealt out largest-first to the emptiest shard, so
        the shards finish together; the deal is deterministic, so the
        shards partition the sources."""
        index = int(os.environ.get("TEST_SHARD_INDEX", "0"))
        total = int(os.environ.get("TEST_TOTAL_SHARDS", "1"))
        load = [0] * total
        mine = []
        for source in sorted(tables, key=lambda s: (-len(tables[s]), s)):
            shard = load.index(min(load))
            load[shard] += len(tables[source])
            if shard == index:
                mine.append(source)
        return sorted(mine)

    def _scratch(
        self, tag: str, source: str, ingest_from: Path, *, with_render_store: bool
    ) -> Path:
        """A data root holding one source: its ingest tree copied from
        `ingest_from`, its render store from the pipeline's workspace or
        none at all, and the workspace's `inputs/`, where the config names
        the files a source reads (a PDF's render reads them again)."""
        root = self.tmp / "contract" / tag
        if root.exists():
            shutil.rmtree(root)
        (root / source).mkdir(parents=True)
        (root / "inputs").symlink_to(self.workspace / "inputs")
        shutil.copytree(ingest_from, root / source / "ingest")
        if with_render_store:
            shutil.copytree(
                self.workspace / source / "render_markdown",
                root / source / "render_markdown",
            )
        return root

    class Readers(NamedTuple):
        """What the render store declares about one raw row: the render units
        that read it (`None` when the provider has declared nothing for
        the table — its scan is on its own then), how many documents
        those render units hold, and how many documents the last render
        wrote, off its commit message — the only trace, since an
        unchanged rewrite leaves no diff."""

        render_units: list[str] | None
        documents: int
        rendered: int | None
        at_least: int | None = None

    def _readers_of(self, source_dir: Path, table: str, row_id: str) -> Readers:
        """One spawn for all three: this runs twice per one-row mutation."""
        db = source_dir / "render_markdown" / "indexed_markdown.doltlite_db"
        if self._is_organized(db):
            return self._organized_readers_of(source_dir, table, row_id)
        render_units_sql = (
            "SELECT DISTINCT render_unit_key FROM render_inputs "
            f"WHERE input_table = '{table}' AND input_id IN ('{row_id}', '*')"
        )
        got = self._split_by_sentinel(
            self._rows(
                db,
                f"SELECT '#declared'; SELECT COUNT(*) FROM render_inputs "
                f"WHERE input_table = '{table}'; "
                f"SELECT '#render_units'; {render_units_sql}; "
                f"SELECT '#documents'; SELECT COUNT(*) FROM node_renders r "
                "JOIN datalib_nodes g ON g.uuid = r.uuid AND g.is_document = 1 "
                f"WHERE r.render_unit_key IN ({render_units_sql}); "
                "SELECT '#log'; SELECT message FROM dolt_log() ORDER BY date DESC LIMIT 1;",
            )
        )
        return self.Readers(
            render_units=None if got["declared"][0] == "0" else got["render_units"],
            documents=int(got["documents"][0]),
            rendered=self._documents_written(got["log"]),
        )

    def _is_organized(self, db: Path) -> bool:
        """Whether the source is a list of `organize` functions. Asked once
        a source."""
        source = db.parent.parent.name
        known = self.__dict__.setdefault("_organized", {})
        if source not in known:
            sql = "SELECT 1 FROM sqlite_master WHERE name = 'organize_raw_cursor';"
            known[source] = bool(self._rows(db, sql))
        return known[source]

    @staticmethod
    def _documents_written(log: list[str]) -> int | None:
        m = re.match(r"render \S+: (\d+) document\(s\)", log[0]) if log else None
        return int(m.group(1)) if m else None

    def _organized_readers_of(
        self, source_dir: Path, table: str, row_id: str
    ) -> Readers:
        """The same of a source that is a list of `organize` functions. A
        unit is recorded to have read a row by whichever column it asked
        for it by, and the rows that name the unit, by the column
        `organize_functions` says, are not recorded. So the row is looked up by
        what it says now and by what it said before the mutation. A unit
        may write rows of its own, which others then read the same way."""
        db = source_dir / "render_markdown" / "indexed_markdown.doltlite_db"
        raws = [
            root / "ingest" / "entities.doltlite_db"
            for root in (source_dir, self.workspace / source_dir.name)
        ]
        functions = [
            json.loads(line)
            for line in self._rows(
                db,
                "SELECT json_array(function, writes, "
                "json_group_array(json_array(table_name, column_name))) "
                "FROM organize_functions GROUP BY function, writes ORDER BY position;",
            )
        ]
        pk = self._rows(
            raws[0], f"SELECT name FROM pragma_table_info('{table}') WHERE pk;"
        )[0]
        units: set[str] = set()
        rows = [(table, raws, f"{pk} = '{row_id}'")]
        asked: set[str] = set()
        while rows:
            table, stores, where = rows.pop()
            found, columns = self._units_of_rows(db, functions, table, stores, where)
            asked |= columns
            for name, writes, _ in functions:
                mine = sorted(
                    u.removeprefix(f"{name} ")
                    for u in found - units
                    if u.startswith(f"{name} ")
                )
                if writes and mine:
                    listed = ", ".join(f"'{u}'" for u in mine)
                    rows.append((writes, [db], f"unit IN ({listed})"))
            units |= found
        listed = ", ".join(f"('{u}')" for u in sorted(units)) or "(NULL)"
        units_sql = f"SELECT column1 AS k FROM (VALUES {listed}) WHERE k IS NOT NULL"
        got = self._split_by_sentinel(
            self._rows(
                db,
                f"SELECT '#render_units'; {units_sql}; "
                "SELECT '#documents'; SELECT COUNT(DISTINCT g.document_uuid) "
                "FROM organize_nodes o JOIN datalib_nodes g ON g.uuid = o.uuid "
                f"WHERE o.function || ' ' || o.unit IN ({units_sql}); "
                "SELECT '#log'; SELECT message FROM dolt_log() ORDER BY date DESC LIMIT 1; "
                "SELECT '#runs'; SELECT COUNT(*) FROM dolt_log();",
            )
        )
        # A run that owed nothing commits nothing, and the last commit is
        # then the workspace's.
        before = self._rows(
            self.workspace / source_dir.name / db.relative_to(source_dir),
            "SELECT COUNT(*) FROM dolt_log();",
        )
        return self.Readers(
            render_units=got["render_units"] if asked else None,
            documents=int(got["documents"][0]),
            rendered=0
            if got["runs"] == before
            else self._documents_written(got["log"]),
            # A column no function reads names nobody.
            at_least=0,
        )

    def _units_of_rows(
        self, db: Path, functions: list, table: str, stores: list[Path], where: str
    ) -> tuple[set[str], set[str]]:
        """The units that read the rows of `table` that `where` chooses in
        `stores`, or are named by them, as `function unit`, and the columns
        any unit asks for the table's rows by."""
        named = [
            (name, column)
            for name, _, units in functions
            for of, column in units
            if of == table
        ]
        columns = {column for _, column in named} | set(
            self._rows(
                db,
                "SELECT DISTINCT column_name FROM organize_reads "
                f"WHERE table_name = '{table}';",
            )
        )
        said = {
            (column, value)
            for column in columns - {"*"}
            for store in stores
            for value in self._rows(
                store, f"SELECT {column} FROM {table} WHERE {where};"
            )
            if value
        }
        chosen = [f"(column_name = '{c}' AND value = '{v}')" for c, v in sorted(said)]
        chosen = " OR ".join(["column_name = '*'", *chosen])
        read = self._rows(
            db,
            f"SELECT DISTINCT function || ' ' || unit FROM organize_reads "
            f"WHERE table_name = '{table}' AND ({chosen});",
        )
        found = {
            f"{name} {v}" for name, column in named for c, v in said if c == column
        }
        return found | set(read), columns

    def _check(
        self,
        source: str,
        table: str,
        kind: str,
        sqls: list[str],
        failures: list[str],
        skipped: list[str],
        one_row: str | None = None,
        no_effect: list[str] | None = None,
    ) -> bool:
        """Apply the first of `sqls` the store accepts and that changes a
        row, then compare incremental against cold. `False` when none
        applied — a mutation the store refuses proves nothing. With
        `one_row` (the row's primary key), the mutation touched that row
        alone, and the incremental run must also have rendered exactly
        the documents the store declares as reading it: the contract's
        clause 2 in its narrow form, which a whole-table mutation cannot
        tell from "rendered everything"."""
        # Incremental: the copy carries the render store and its cursor.
        inc = self._scratch(
            f"{source}-{table}-{kind.replace(' ', '-')}-inc",
            source,
            self.workspace / source / "ingest",
            with_render_store=True,
        )
        db = inc / source / "ingest" / "entities.doltlite_db"
        applied = False
        self.last_refusal: list[str] = []
        for sql in sqls:
            # A refused statement fails the whole invocation, so the
            # count only comes back when the mutation went in.
            changed = self._doltlite(
                db, f"{sql} SELECT COUNT(*) FROM dolt_status;", must_succeed=False
            )
            if changed is not None and changed[-1] != "0":
                applied = True
                break
        if not applied:
            why = f" ({self.last_refusal[0][:120]})" if self.last_refusal else ""
            skipped.append(f"{source}: {kind} {table}{why}")
            shutil.rmtree(inc)
            return False
        self._rows(db, f"SELECT dolt_commit('-Am', 'contract: {kind} {table}');")
        # The render units declared for the row and the documents under them
        # before the run; the edit may move a message into another
        # period, and an inserted row has readers only afterwards, so
        # the count after the run — under whichever render units declare the
        # row then — is the other bound.
        readers = before = None
        if one_row is not None:
            declared = self._readers_of(inc / source, table, one_row)
            if declared.render_units is not None:
                readers, before = declared.render_units, declared.documents
        # What the store held before this run, for the insert: a copied
        # row that changes nothing in the output — an attachment edge no
        # payload points at, a reaction with no emoji row — was read by
        # nobody, and nobody has to declare it.
        untouched = (
            self._logical_dump(inc / source) if kind == "insert one row" else None
        )
        inc_err = self._render_step(inc, source)
        # Cold: the same mutated raw store, no render store.
        cold = self._scratch(
            f"{source}-{table}-{kind.replace(' ', '-')}-cold",
            source,
            inc / source / "ingest",
            with_render_store=False,
        )
        cold_err = self._render_step(cold, source)
        if inc_err or cold_err:
            if inc_err != cold_err:
                failures.append(
                    f"{source}: {kind} {table}\n  incremental: {inc_err or 'ok'}\n  cold: {cold_err or 'ok'}"
                )
            else:
                skipped.append(f"{source}: {kind} {table} (both refuse: {inc_err})")
        else:
            cold_dump = self._logical_dump(cold / source)
            d = self._diff(cold_dump, self._logical_dump(inc / source))
            if d:
                failures.append(f"{source}: {kind} {table}\n{d}")
            elif untouched is not None and not self._diff(untouched, cold_dump):
                if no_effect is not None:
                    no_effect.append(f"{source}: {table}")
            elif readers is not None and before is not None and one_row is not None:
                declared = self._readers_of(inc / source, table, one_row)
                readers_after = declared.render_units or []
                after, rendered = declared.documents, declared.rendered
                lo, hi = min(before, after), max(before, after)
                if declared.at_least is not None:
                    lo = declared.at_least
                if rendered is None or not lo <= rendered <= hi:
                    failures.append(
                        f"{source}: {kind} {table}\n  one row changed; the store declared "
                        f"{len(readers)} render unit(s) reading it, holding {before} document(s), "
                        f"before the run and {len(readers_after)} holding {after} after; "
                        f"the run rendered {rendered}"
                    )
        # `RENDER_CONTRACT_KEEP` leaves the scratch roots for inspection.
        if not os.environ.get("RENDER_CONTRACT_KEEP"):
            shutil.rmtree(inc)
            shutil.rmtree(cold)
        return True

    def test_incremental_render_equals_cold_render_under_every_table_mutation(
        self,
    ) -> None:
        failures: list[str] = []
        skipped: list[str] = []
        # Inserted copies that changed no output: a row nothing reads on
        # its own — an attachment edge no payload points at, an account
        # row — proves only that rendering it is harmless. Listed so a
        # provider whose messages land here is visibly unchecked.
        no_effect: list[str] = []
        checked = 0
        # `RENDER_CONTRACT_ONLY=<source>` narrows a debugging run.
        only = os.environ.get("RENDER_CONTRACT_ONLY")
        tables = {
            source: self._entity_tables(
                self.workspace / source / "ingest" / "entities.doltlite_db"
            )
            for source in self._sources()
            if not only or source == only
        }
        sources = self._this_shards_sources(tables)
        for source in sources:
            # Written as it goes, so a shard killed at bazel's ceiling
            # still says how far it got.
            sys.stderr.write(
                f"[render contract] {source}: {len(tables[source])} table(s)\n"
            )
            db = self.workspace / source / "ingest" / "entities.doltlite_db"
            # Every table emptied at once, as a reset does
            # (`doltlite_raw::reset_store`): what takes a source's
            # documents out of the grid.
            everything = self._rows(
                db,
                "SELECT name FROM sqlite_master WHERE type = 'table' "
                "AND name NOT LIKE 'sqlite_%' AND name <> '_datalib_meta';",
            )
            checked += self._check(
                source,
                "every table",
                "reset",
                [" ".join(f'DELETE FROM "{t}";' for t in everything)],
                failures,
                skipped,
            )
            for table, cols in tables[source]:
                checked += self._check(
                    source,
                    table,
                    "delete",
                    [f"DELETE FROM {table};"],
                    failures,
                    skipped,
                )
                tweaks = [
                    t
                    for t in (
                        self._tweak_sql(table, cols, payload_only=False),
                        self._tweak_sql(table, cols, payload_only=True),
                    )
                    if t
                ]
                if tweaks:
                    checked += self._check(
                        source, table, "tweak", tweaks, failures, skipped
                    )
                # One row — the first by primary key — edited, deleted
                # and copied in under a fresh key, for the narrow half
                # of the contract. A composite key cannot be named in
                # one column, so those tables get only the whole-table
                # forms.
                pks = [name for name, _, pk in cols if pk]
                if len(pks) == 1:
                    row_id = self._rows(
                        db, f"SELECT CAST(MIN({pks[0]}) AS TEXT) FROM {table};"
                    )[0]
                    where = f"WHERE CAST({pks[0]} AS TEXT) = '{row_id}';"
                    if tweaks:
                        checked += self._check(
                            source,
                            table,
                            "tweak one row",
                            [f"{t[:-1]} {where}" for t in tweaks],
                            failures,
                            skipped,
                            one_row=row_id,
                        )
                    checked += self._check(
                        source,
                        table,
                        "delete one row",
                        [f"DELETE FROM {table} {where}"],
                        failures,
                        skipped,
                        one_row=row_id,
                    )
                    if inserted := self._insert_sql(db, table, cols, row_id):
                        sql, new_key = inserted
                        checked += self._check(
                            source,
                            table,
                            "insert one row",
                            [sql],
                            failures,
                            skipped,
                            one_row=new_key,
                            no_effect=no_effect,
                        )
                if swap := self._swap_blobs_sql(db, table, cols):
                    checked += self._check(
                        source, table, "swap blobs", [swap], failures, skipped
                    )
        sys.stderr.write(
            f"[render contract] {checked} mutation(s) checked, {len(skipped)} skipped "
            f"over {', '.join(sources)}\n"
        )
        for line in skipped:
            sys.stderr.write(f"[render contract]   skipped {line}\n")
        for line in no_effect:
            sys.stderr.write(
                f"[render contract]   an inserted copy changed no output: {line}\n"
            )
        if sources:
            self.assertGreater(checked, 0, "no source had a table to mutate")

        # A gap under the whole-table edit covers its one-row form: the
        # same rows went unread either way.
        def gap_key(failure: str) -> str:
            return failure.split("\n", 1)[0].replace("tweak one row", "tweak")

        failed = {gap_key(f) for f in failures}
        new = [f for f in failures if gap_key(f) not in KNOWN_GAPS]
        # Only the gaps of this shard's sources can be seen to have closed.
        fixed = sorted(
            k
            for k in KNOWN_GAPS
            if k not in failed and only is None and k.split(":", 1)[0] in sources
        )
        self.assertEqual(
            new,
            [],
            "incremental ≠ cold after a mutation the provider's diff scan must name:\n"
            + "\n".join(new),
        )
        self.assertEqual(
            fixed,
            [],
            "these KNOWN_GAPS entries no longer fail — remove them so the list keeps shrinking",
        )


if __name__ == "__main__":
    # Positional args are the pipeline's, not test names.
    unittest.main(argv=[sys.argv[0]])
