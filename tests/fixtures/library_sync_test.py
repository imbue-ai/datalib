"""A made-up library syncs: what `materialize_tng_root.sh` lays down for
`dev_tng` and the Playwright suite, the sample library a release
publishes (`:sample_library`, unpacked as a person unpacks it), and each
library under //examples are each a library a person could press Sync
on.

Each source that reads files reads the library's own copy of them under
`inputs/`; every other source keeps what its raw store holds
(`common.download = false`), byte for byte. A library that ships the
record of the sync its build ran (`library_builder.SYNC_RECORD`) opens
with every step's last run in it, and its first sync redoes nothing; one
that does not runs every step on its first sync. Either way the first
sync leaves the grid with the rows the fixture build gave it, and the
second redoes nothing. The app leaves a published library's config as
written.
"""

from __future__ import annotations

import hashlib
import os
import sqlite3
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

from library_builder import SYNC_RECORD, sync_env

# `materialize_tng_root`, or a library's archive; the shipped binaries;
# the library's own clock (for TNG, tests/fixtures/README.md
# §"Conventions"); and whether it ships the record of a sync.
LIBRARY: Path
BIN_DIR: Path
NOW: str
SHIPS_RECORD: bool

SERVER_DEADLINE_SECS = 60.0


def lay_down(library: Path, into: Path) -> Path:
    """The library at a path under `into`: the archive unpacked, its one
    top folder the root, or the root `materialize_tng_root` lays down.
    An archive a person unzips makes a `<name>.datalib` folder, which
    Finder opens with the app (datalib/tauri/README.md)."""
    if library.name.endswith(".zip"):
        with zipfile.ZipFile(library) as zf:
            zf.extractall(into)
        (top,) = into.iterdir()
        if top.suffix != ".datalib":
            raise AssertionError(
                f"{library.name} unzips to {top.name!r}, not a `.datalib` folder"
            )
        return top
    root = into / "library"
    subprocess.run([str(library), str(root)], check=True, stdout=subprocess.DEVNULL)
    return root


def strings(value: object) -> list[str]:
    """Every string in a config value, at any depth."""
    if isinstance(value, str):
        return [value]
    if isinstance(value, dict):
        return [s for v in value.values() for s in strings(v)]
    if isinstance(value, list):
        return [s for v in value for s in strings(v)]
    return []


def outcomes_of(stdout: str) -> dict[str, str]:
    """`datalib-pipeline sync` prints one `<step> <outcome>` line per step."""
    out = {}
    for line in stdout.splitlines():
        step, sep, outcome = line.partition(" ")
        if sep:
            out[step] = outcome.strip()
    return out


def redone(outcomes: dict[str, str]) -> dict[str, str]:
    """The steps a sync did work for: all but those it found up to date
    and the downloads that found their inputs unchanged."""
    return {
        step: outcome
        for step, outcome in outcomes.items()
        if outcome != "skipped_up_to_date"
        and not (step.endswith("/ingest") and outcome == "succeeded, output unchanged")
    }


def start_once(root: Path, env: dict[str, str], scratch: Path) -> None:
    """Starts `datalib-http` on `root`, waits for its first answer, which
    comes after it has brought the config forward, and stops it."""
    url_file, log = scratch / "server.url", scratch / "server.log"
    with log.open("w") as out:
        server = subprocess.Popen(
            [
                str(BIN_DIR / "datalib-http"),
                str(root),
                "--no-open",
                "--url-file",
                str(url_file),
            ],
            env={**env, "DATALIB_BIND": "127.0.0.1:0"},
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=subprocess.STDOUT,
        )
    try:
        deadline = time.monotonic() + SERVER_DEADLINE_SECS
        while not (url_file.is_file() and url_file.read_text()):
            if server.poll() is not None or time.monotonic() > deadline:
                raise AssertionError(
                    f"datalib-http wrote no URL (exit {server.poll()}):\n"
                    f"{log.read_text()[-4000:]}"
                )
            time.sleep(0.05)
        try:
            with urllib.request.urlopen(
                url_file.read_text().strip(), timeout=SERVER_DEADLINE_SECS
            ):
                pass
        except urllib.error.HTTPError:
            pass  # An answer, whatever it says.
    finally:
        server.terminate()
        server.wait(timeout=SERVER_DEADLINE_SECS)


class LibrarySyncTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        laid = Path(cls.tmp.name) / "laid"
        laid.mkdir()
        cls.root = lay_down(LIBRARY, laid)
        cls.env = sync_env(
            BIN_DIR,
            Path(cls.tmp.name),
            os.environ["INGESTED_TNG_EMBED_MODEL"].split(),
        )
        cls.config = tomllib.loads((cls.root / "config.toml").read_text())
        cls.record_shipped = [rel for rel in SYNC_RECORD if (cls.root / rel).exists()]
        cls.stores_before = cls.raw_stores()
        cls.rows_before = cls.datalib_nodes()
        cls.first = cls.sync()
        cls.stores_after_first = cls.raw_stores()
        cls.rows_after_first = cls.datalib_nodes()
        cls.second = cls.sync()
        cls.stores_after_second = cls.raw_stores()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.tmp.cleanup()

    @classmethod
    def sync(cls) -> dict[str, str]:
        proc = subprocess.run(
            [
                str(BIN_DIR / "datalib-pipeline"),
                "sync",
                str(cls.root),
                "--by",
                "library_sync_test",
                "--now",
                NOW,
            ],
            env=cls.env,
            capture_output=True,
            check=False,
            text=True,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"sync exited {proc.returncode}:\n{proc.stdout}\n{proc.stderr[-4000:]}"
            )
        return outcomes_of(proc.stdout)

    @classmethod
    def raw_stores(cls) -> dict[str, str]:
        """Each source's raw store → the hash of its bytes."""
        return {
            str(f.relative_to(cls.root)): hashlib.sha256(f.read_bytes()).hexdigest()
            for f in sorted(cls.root.glob("*/ingest/entities.doltlite_db"))
        }

    @classmethod
    def datalib_nodes(cls) -> list[tuple[str, int]]:
        """How many nodes each source has. The grid index is plain
        SQLite."""
        db = (
            cls.root
            / "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
        )
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
        try:
            return con.execute(
                "SELECT source_id, count(*) FROM datalib_nodes GROUP BY 1 ORDER BY 1"
            ).fetchall()
        finally:
            con.close()

    def ingest_params(self) -> dict[str, dict]:
        return {
            s["id"].split("/")[0]: s.get("params", {})
            for s in self.config["steps"]
            if s["id"].endswith("/ingest")
        }

    def kept(self) -> list[str]:
        return sorted(
            g
            for g, p in self.ingest_params().items()
            if p.get("common", {}).get("download") is False
        )

    def test_some_sources_sync_and_the_rest_are_kept(self) -> None:
        params = self.ingest_params()
        synced = sorted(set(params) - set(self.kept()))
        self.assertTrue(self.kept(), "no source in the library is kept")
        self.assertTrue(synced, "no source in the library downloads")
        for group in synced:
            paths = [Path(p) for p in strings(params[group]) if "inputs/" in p]
            self.assertTrue(paths, f"{group} reads nothing under inputs/")
            for path in paths:
                # A relative path is the library's own: a step runs with
                # the data root as its working directory.
                where = (self.root / path).resolve()
                self.assertTrue(
                    where.is_relative_to(self.root.resolve() / "inputs"),
                    f"{group} reads {path}, not under the library's inputs/",
                )
        groups = {g["id"] for g in self.config["groups"] if g.get("type") != "diff"}
        groups -= {"unified_grid_and_search_index", "unified_time_series_index"}
        self.assertEqual(sorted(groups), sorted(params), "a source has no download")

    def test_the_library_opens_with_its_record_or_none(self) -> None:
        expected = list(SYNC_RECORD) if SHIPS_RECORD else []
        self.assertEqual(self.record_shipped, expected)

    def test_the_first_sync_runs_every_step_or_none(self) -> None:
        steps = {s["id"] for s in self.config["steps"]}
        self.assertEqual(sorted(steps), sorted(self.first), "a sync left out a step")
        if SHIPS_RECORD:
            self.assertEqual(redone(self.first), {}, "the first sync redid work")
        else:
            failed = {
                s: o for s, o in self.first.items() if not o.startswith("succeeded")
            }
            self.assertEqual(failed, {}, "a step of the first sync did not succeed")

    def test_a_kept_source_keeps_its_store_as_it_was(self) -> None:
        kept = [f"{g}/ingest/entities.doltlite_db" for g in self.kept()]
        for store in kept:
            self.assertIn(store, self.stores_before)
            self.assertEqual(
                self.stores_before[store], self.stores_after_first[store], store
            )
            self.assertEqual(
                self.stores_before[store], self.stores_after_second[store], store
            )

    def test_the_grid_has_the_rows_the_fixture_build_gave_it(self) -> None:
        self.assertTrue(self.rows_before, "the library's grid is empty")
        self.assertEqual(self.rows_before, self.rows_after_first)

    def test_the_second_sync_redoes_nothing(self) -> None:
        self.assertTrue(self.second, "the second sync named no steps")
        self.assertEqual(redone(self.second), {}, "the second sync redid work")

    def test_the_app_leaves_the_config_as_written(self) -> None:
        """One it would rewrite is rewritten at every start of a container
        that serves the library from its image. The root `dev_tng` lays
        down is not published, and the app adds the apps it leaves out."""
        if not SHIPS_RECORD:
            self.skipTest("not a published library")
        config = self.root / "config.toml"
        before = config.read_text()
        start_once(self.root, self.env, Path(self.tmp.name))
        self.assertTrue(
            (self.root / "system/own-steps-held").exists(),
            "the server answered before it had looked at the config",
        )
        self.assertEqual(before, config.read_text())
        self.assertFalse((self.root / "config.toml.bak").exists())


if __name__ == "__main__":
    LIBRARY = Path(sys.argv[1]).resolve()
    BIN_DIR = Path(sys.argv[2]).resolve()
    NOW = sys.argv[3]
    SHIPS_RECORD = {"ships_record": True, "no_record": False}[sys.argv[4]]
    del sys.argv[1:5]
    unittest.main()
