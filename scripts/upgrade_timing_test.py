"""The readings `upgrade_timing.py` builds its report on: which process of a
step was its `--prepare`, which rung a "migrated" line closes, where an index
run's phases begin and end, and a path's size at an instant. A wrong one
puts a prepare's minutes on a re-run, or a phase's time on its neighbour,
and the report still reads plausibly."""

import datetime
import sqlite3
import tempfile
import tomllib
import unittest
from pathlib import Path

from upgrade_timing import (
    LADDER_TARGET,
    MSG_BUILT,
    MSG_INDEXED,
    MSG_KEYWORDS,
    MSG_SWEPT,
    Line,
    Proc,
    disk_stats_sizes,
    dur,
    embed_steps,
    index_phases,
    rungs,
    screen_seconds,
    set_up_embed,
    split_prepares,
)

T0 = datetime.datetime(2369, 4, 15, 9, 0, tzinfo=datetime.UTC)


def at(s: float) -> datetime.datetime:
    return T0 + datetime.timedelta(seconds=s)


def proc(step: str, start: float, end: float) -> Proc:
    return Proc(
        process_id=f"{step}@{start}",
        step=step,
        run_id="r",
        started=at(start),
        finished=at(end),
        exit_code=0,
        signal=None,
        peak_rss=None,
        git_hash=None,
    )


def line(s: float, msg: str, target: str = "", **fields: object) -> Line:
    return Line(at(s), target, msg, dict(fields))


class SplitPrepares(unittest.TestCase):
    def test_a_steps_first_process_is_its_prepare_and_the_rest_are_runs(self):
        procs = [
            proc("enterprise/render_markdown", 0, 1),
            proc("enterprise/ingest", 0, 2),
            proc("enterprise/render_markdown", 5, 50),
            proc("enterprise/render_markdown", 60, 70),
        ]
        prepares, runs = split_prepares(
            procs, ["enterprise/render_markdown", "enterprise/ingest"]
        )
        self.assertEqual(prepares["enterprise/render_markdown"].started, at(0))
        self.assertEqual(prepares["enterprise/ingest"].started, at(0))
        self.assertEqual([p.started for p in runs], [at(5), at(60)])

    def test_a_step_outside_the_pass_has_only_runs(self):
        procs = [proc("defiant/embed", 3, 4)]
        prepares, runs = split_prepares(procs, ["enterprise/ingest"])
        self.assertEqual(prepares, {})
        self.assertEqual(len(runs), 1)


class SetUpEmbed(unittest.TestCase):
    CONFIG = """
[[steps]]
id = "slack/embed"
command = "datalib-step run embed slack"
[steps.params]
embed_on_modal_from_n_chunks = 5000

[[steps]]
id = "slack/embed_images"
command = "datalib-step run embed_images slack"
[steps.params]
embed_on_modal_from_n_pictures = 500

[[steps]]
id = "slack/render_markdown"
command = "datalib-step run render_markdown slack"
"""

    def test_local_leaves_nothing_that_sends_work_to_modal(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "config.toml"
            config.write_text(self.CONFIG)
            set_up_embed(Path(tmp), "local")
            left = tomllib.loads(config.read_text())["steps"]
            self.assertEqual([s.get("params") for s in left], [{}, {}, None])

    def test_off_turns_off_the_steps_that_load_the_model(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "config.toml"
            config.write_text(self.CONFIG)
            self.assertEqual(embed_steps(config), ["slack/embed", "slack/embed_images"])


class Rungs(unittest.TestCase):
    def test_migrated_closes_the_rung_of_its_name(self):
        lines = [
            line(
                0,
                "migrating the store (7 GB) from version 1 to 2",
                LADDER_TARGET,
                name="logs move",
                **{"from": 1},
                version=2,
                store_bytes=7_000_000_000,
            ),
            line(
                1,
                "migrating the store (7 GB) from version 2 to 3",
                LADDER_TARGET,
                name="keys hash",
                **{"from": 2},
                version=3,
                store_bytes=7_000_000_000,
            ),
            line(2, "migrated", LADDER_TARGET, name="logs move", ms=1500, version=2),
            line(3, "migrated", LADDER_TARGET, name="keys hash", ms=20, version=3),
            line(4, "migrated", "some_other::target", name="logs move", ms=99),
        ]
        got = rungs(lines)
        self.assertEqual(
            [(r["from"], r["to"], r["ms"]) for r in got], [(1, 2, 1500), (2, 3, 20)]
        )

    def test_a_rung_that_never_finished_has_no_time(self):
        got = rungs(
            [line(0, "migrating the store", LADDER_TARGET, name="n", version=2)]
        )
        self.assertIsNone(got[0]["ms"])


class IndexPhases(unittest.TestCase):
    def test_each_phase_runs_from_the_line_before_it(self):
        lines = [
            line(100, MSG_BUILT, took_ms=40_000),
            line(101, MSG_INDEXED, rows=900, read=300),
            line(110, MSG_KEYWORDS, put=1, source="a"),
            line(130, MSG_KEYWORDS, put=5, source="b"),
            line(133, MSG_SWEPT, swept=6),
        ]
        ph = index_phases(at(0), at(140), lines)
        self.assertEqual(ph["total_s"], 140)
        self.assertEqual(ph["search_indexes_s"], 40)
        # From the start to "the index is built", less the index building.
        self.assertEqual(ph["read_and_write_s"], 61)
        self.assertEqual(ph["keywords_s"], 29)
        self.assertEqual(ph["sweep_s"], 3)
        self.assertEqual(ph["close_s"], 7)
        self.assertEqual(ph["keyword_documents_put"], 6)
        self.assertEqual(ph["documents_read"], 300)

    def test_a_run_that_never_said_it_was_built_has_no_phases(self):
        ph = index_phases(at(0), at(50), [line(10, MSG_KEYWORDS, put=1)])
        self.assertEqual(ph["total_s"], 50)
        self.assertIsNone(ph["read_and_write_s"])
        self.assertIsNone(ph["keywords_s"])

    def test_with_no_keywords_or_sweep_the_close_runs_from_the_index_built(self):
        ph = index_phases(at(0), at(20), [line(15, MSG_INDEXED, rows=1, read=1)])
        self.assertIsNone(ph["keywords_s"])
        self.assertIsNone(ph["sweep_s"])
        self.assertEqual(ph["close_s"], 5)


class DiskStatsSizes(unittest.TestCase):
    def test_a_paths_size_is_its_newest_row_by_then_though_others_moved_later(self):
        """The app writes only the paths whose size moved. Reading one
        measurement's rows alone left out every path that had not moved
        at that instant."""
        with tempfile.TemporaryDirectory() as d:
            db = Path(d) / "disk_stats.sqlite"
            con = sqlite3.connect(db)
            con.execute(
                "CREATE TABLE disk_usage (path TEXT, measured_at_utc TEXT, tz_offset TEXT, bytes INT)"
            )
            con.executemany(
                "INSERT INTO disk_usage VALUES (?, ?, '+00:00', ?)",
                [
                    (".", "2369-04-15T08:00:00+00:00", 100),
                    ("a/render_markdown", "2369-04-15T08:00:00+00:00", 60),
                    ("b/ingest", "2369-04-15T08:00:00+00:00", 40),
                    (".", "2369-04-15T08:30:00+00:00", 110),
                    ("a/render_markdown", "2369-04-15T08:30:00+00:00", 70),
                    ("a/render_markdown", "2369-04-15T10:00:00+00:00", 90),
                    (".", "2369-04-15T10:00:00+00:00", 130),
                ],
            )
            con.commit()
            con.close()
            got = disk_stats_sizes(
                db, "2369-04-15T09:00:00+00:00", "2369-04-15T11:00:00+00:00"
            )
        self.assertEqual(
            got["before"], {".": 110, "a/render_markdown": 70, "b/ingest": 40}
        )
        self.assertEqual(
            got["after"], {".": 130, "a/render_markdown": 90, "b/ingest": 40}
        )


class ScreenSeconds(unittest.TestCase):
    def test_a_request_still_open_kept_the_screen_up_until_the_end(self):
        """A run stopped mid-upgrade once reported the screen as up only
        for the prepare pass, though the request it opened was still open."""
        stamp = "2369-04-15T09:10:00+00:00"
        self.assertEqual(screen_seconds(stamp, None, True, T0, at(900)), 900)
        self.assertEqual(
            screen_seconds(stamp, "2369-04-15T09:20:00+00:00", True, T0, at(1500)), 1200
        )

    def test_a_job_kept_open_through_its_reruns_ends_the_screen_when_it_closes(self):
        """A build whose upgrade is one job closes the job after its
        request; the screen stands until then."""
        self.assertEqual(
            screen_seconds(
                "2369-04-15T09:25:00+00:00",
                "2369-04-15T09:20:00+00:00",
                True,
                T0,
                at(1800),
            ),
            1500,
        )

    def test_a_pass_that_asked_for_no_rerun_ends_the_screen_when_it_closes(self):
        self.assertEqual(
            screen_seconds("2369-04-15T09:01:00+00:00", None, False, T0, at(900)), 60
        )


class Dur(unittest.TestCase):
    def test_spells_seconds_minutes_and_hours(self):
        self.assertEqual(dur(None), "-")
        self.assertEqual(dur(4.25), "4.2s")
        self.assertEqual(dur(61), "1m 01s")
        self.assertEqual(dur(3725), "1h 02m")


if __name__ == "__main__":
    unittest.main()
