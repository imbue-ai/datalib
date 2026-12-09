#!/usr/bin/env python3
"""Driver for the `:ingested_tng` genrule.

Generates the DAG config `datalib-pipeline` needs, runs the synth phase
(per-source `datalib-step synthesize`) and then the pipeline
(download → render → index) hermetically against playback fixtures,
and leaves the staged outputs where `tar_rendered.py` can pick them up.
Each file-reading source reads a copy of its files under the data root's
`inputs/`, and every path the config names is relative to the data root,
so no store records the folder the build ran in. Beside the outputs it
writes the TNG library's config, `config_body.toml`: the same sources,
synced again from those copies or kept as their raw stores hold them,
for `materialize_tng_root.sh` to lay down from the tars.

Splitting the genrule into a python driver keeps the Bazel `cmd =` block
readable and concentrates the file-layout logic in one place — the
fixture trees live under different parent directories so a single
`--synth-input-root` flag wouldn't have worked.

Args (positional):
    1:  path to `datalib-pipeline` binary (the DAG runner)
    2:  path to `datalib-step` binary (the step-type host)
    3:  path to `signal-make-fixture` binary (used to expand the signal
        TNG JSON spec into an encrypted snapshot dir on the fly)
    4:  path to `whatsapp-make-fixture` binary (same idea for the
        WhatsApp TNG spec — produces a `WhatsApp/` backup dir with
        `Databases/msgstore.db.crypt15` + `Media/`)
    5:  --now stamp (ISO-8601)
    6:  data_root for the pipeline (render_markdown/, ingest/, system/ land
        directly underneath; the DAG config + playback also stashed here)
    7:  claude_export fixture dir (input)
    8:  chatgpt_api   fixture dir
    9:  slack_api     fixture dir
    10: github_api    fixture dir
    11: gitlab_api    fixture dir
    12: notion_web    fixture dir
    13: beeper_tng    fixture dir (SQL files + media; we materialize a
                                   BeeperTexts-shaped dir from it)
    14: carddav_tng   fixture dir (vCard files; file mode — extract
                                   walks `.vcf` files straight from
                                   `vcf.path`). Its copy is named
                                   `carddav_work`, and its sibling
                                   `carddav_tng_v2/` is laid over that
                                   copy for the second ingest — see
                                   `_run_pipeline_twice_and_diff`.
    15: signal_tng    JSON spec for the TNG signal backup; the path is
                      to the .json file itself. We run
                      `signal-make-fixture` against it to materialize
                      an encrypted snapshot dir for extract to walk.
                      AEP is the public 64-zero fixture passphrase
                      (`SIGNAL_BACKUP_PASSPHRASE` env var set below).
    16: whatsapp_tng  JSON spec for the TNG WhatsApp backup. Same
                      idea: we expand to a `WhatsApp/` backup dir
                      under the workspace, with root key = 64 zeros
                      (`WHATSAPP_BACKUP_DECRYPTION_KEY` env var
                      set below).
    17: email_mbox    Path to a Google-Takeout-shaped `.mbox` file
                      (e.g. `star_trek.mbox`). The email extractor
                      walks it directly — no synth phase. Account
                      metadata (display name, address, is_personal)
                      is supplied via the source's `mbox:` block.
    18: gtk_fx        Google Takeout root dir.
    19: linkedin_fx   LinkedIn data-export dir (CSVs + Articles HTML).
                      File-backed; extract walks its `path` directly.
    20: sms_fx        "SMS Backup & Restore" export dir (sms-*.xml /
                      calls-*.xml with inline base64 attachments).
                      File-backed; extract walks its `path` directly.
    21: yolink-make-fixture binary
    22: yolink_tng    JSON spec for the TNG YoLink sensor history. We
                      run `yolink-make-fixture` on it to seed the raw
                      doltlite store, so the generated config has no
                      download step for it (see the seeding block in
                      main(), and PRESEEDED_RAW).

    23: pdf_tng       TNG-themed PDF corpus (Captain's logs, a warp-core
                      manual, a scanned blueprint). File-backed; the
                      scanner walks its `path` directly. Unlike
                      file_inventory this source RENDERS, so its markdown
                      reaches the index step and the search like any
                      chat source — which is the whole point of
                      including it here.
    24: garmin_tng    JSON spec for the TNG Garmin account (the path is
                      to the .json file itself). `datalib-step
                      synthesize garmin` expands it into playback
                      fixtures like the HTTP providers' trees; the
                      spec's `since`/`today` match the `api.since`
                      written below and the pipeline's `--now`.
    25: airvisual_tng  Two AirVisual Pros' data folders (the share's
                      own layout). File-backed; the ingest step walks
                      each folder directly.
    26: facebook_tng  Facebook "Download your information" export dir
                      (the JSON flavour). File-backed; the ingest step
                      walks its `path` directly.
    27: claude_code_tng  A `~/.claude/projects` tree: two sessions and a
                      subagent transcript. File-backed; the ingest
                      step walks it directly.
    28: codex_tng     A `~/.codex` home: two threads and a sub-agent
                      thread. File-backed; the ingest step walks its
                      `sessions/` and `archived_sessions/` directly.
    29: calendar_tng  Two calendars as `.ics` files. File-backed; the
                      `ics` method reads them, and renders a document
                      per event, per recurring series and per changed
                      occurrence. Its sibling `google_calendar_tng/`
                      is a Google Calendar account's answers, which
                      `datalib-step synthesize calendar` turns into
                      playback for a second calendar source.
    30: google_drive_tng  JSON spec for the TNG account's Docs (the
                      path is to the .json file itself; the images it
                      names sit beside it). `datalib-step synthesize
                      google_drive` expands it into playback fixtures.
    31: discord_tng   What a Discord account can be answered
                      (`world.json`) and its messages' files.
                      `datalib-step synthesize discord` expands it into
                      playback fixtures.
    32: granola_tng   What Granola's MCP server answers the account: its
                      meetings and transcript pages.
                      `datalib-step synthesize granola`
                      expands it into playback fixtures.
    33: markdown_tng  A notes folder in an Obsidian vault's shape, with
                      pictures the notes show. Its symbolic links are
                      listed in `markdown_tng_links.json` beside it, since
                      Bazel hands over every file as a link and follows a
                      link to a folder: the vault is copied under
                      `inputs/` and the links made there (`_lay_vault`).
    34: apple_photos_tng  A Photos library's `database/Photos.sqlite`, the
                      bundle being the folder two above it, with the
                      JPEGs Photos draws (`make_apple_photos_library.py`).
                      File-backed: the bundle is copied under `inputs/`,
                      where the ingest reads it and the photos applet
                      reads its pictures.
    35: google_chat_tng  What a Google Chat account can be answered
                      (`world.json`) and its messages' file.
                      `datalib-step synthesize google_chat` expands it
                      into playback fixtures.
    36: datalib-http binary, optional. Given, every sync goes through a
                      server on the root, driven over its API the way
                      the web client drives it (`sync_drivers.py`);
                      absent, through `datalib-pipeline`.

Args 21+ are appended rather than grouped with the other binaries
(1-4) and fixture paths (7-20) deliberately: every index here is
duplicated across two `tests/fixtures/BUILD.bazel` call sites (the
`:ingested_tng` genrule and the `:ingested_tng_test` py_test), and a
renumbering that lands in only one of them misaligns every argument
after it. Appending can't disturb what already works. See the FIXME on
the py_test's arg list.

Environment:
    INGESTED_TNG_EMBED_MODEL  the embedding model's GGUF, a Bazel input
                      (`//third-party/embedding_models:embeddinggemma`),
                      for a run whose syncs embed. Optional: the
                      fixture's own sync runs no `embed`, which is the
                      one step that reads the model. When given, it is
                      linked into a models folder beside the root, which
                      `DATALIB_MODELS_DIR` names. Fetching is turned off
                      either way, so no step reaches HuggingFace.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

# A py_test's interpreter runs with safe-path on, which leaves this
# script's own directory off `sys.path`.
sys.path.insert(0, str(Path(__file__).parent))
import make_beeper_texts
from sync_drivers import PROGRAM_AND_LOCKS, CliDriver, HttpDriver, point_playback

# Public fixture AEP — the signal-tng fixture is generated and
# decrypted with this passphrase. Documented in the signal-backup
# crate. NOT a secret; the whole point of having a fixed AEP is so
# the crypto path runs unchanged against synthetic data.
FIXTURE_SIGNAL_AEP = "0" * 64

# Public fixture root key for WhatsApp — 64 zeros, same idea as
# `FIXTURE_SIGNAL_AEP`. The whatsapp-make-fixture binary defaults
# to this; we set the env var here so the extract path doesn't
# need any special wiring.
FIXTURE_WHATSAPP_KEY = "0" * 64

# Sources whose raw store this harness seeds directly, so the generated
# config emits no download step for them.
#
# This is a property of the FIXTURE, not of the source. YoLink has a
# perfectly real doltlite downloader; what it does not have is a
# hermetic one — it fetches signed-URL CSVs by shelling out to `curl`,
# which is not routed through the HTTP transport that `datalib-step
# synthesize` records playback tapes for. So `yolink-make-fixture`
# writes the store and the pipeline skips straight to render.
#
# The render step declares no `inputs` either: the store it reads has no
# producer step in this config, so there is no step id to name. That
# makes it a fringe step the runner always runs, and the per-document
# fingerprints keep the re-runs cheap. The library's config gives YoLink
# a kept download instead (`_kept_yolink`), so there its render reads it.
PRESEEDED_RAW = {"yolink"}

# The sources the TNG library syncs: each reads files where they lie, so
# the library carries a copy of them under `inputs/<source>/` and a sync
# reads that again. Every other source's fixture stands in for a service
# or is built from a spec, which nothing outside this build can replay,
# so the library keeps what its raw store holds (`common.download =
# false`, docs/dev/config_model.md §"A source that no longer downloads").
READ_WHERE_THEY_LIE = {
    "tng_contacts",
    "tng_email",
    "google-takeout",
    "linkedin",
    "sms-backup-restore",
    "tng_pdfs",
    "tng_notes",
    "ship-air",
    "facebook",
    "claude-code",
    "codex",
    "tng_calendar",
    "tng_photos",
}

# The recorded Google Calendar account, beside the `.ics` calendars.
GOOGLE_CALENDAR_FIXTURE = "google_calendar_tng"

# The pages the Notion source mirrors, with everything under them: the
# handbook at the top of the workspace, and a briefing filed in a page
# the source does not mirror, so the tree holds a page it does not mirror
# above one it does, as a source that mirrors part of a workspace does.
NOTION_ROOTS = (
    "b1d6e000-1701-4d00-8000-000000000001",
    "b1d6e000-1701-4d00-8000-000000000006",
)

# Where the library's config says its inputs are, until whoever lays the
# library down writes the real place (`materialize_tng_root.sh`).
INPUTS = "@INPUTS@"

# Source types whose data is also time series
# (`SourceType::renders_time_series` in datalib-step). Each gets a
# `render_time_series` step, and the time-series index reads them all,
# so the materialized root has a Time series card to open.
TIME_SERIES_TYPES = {"garmin", "yolink", "airvisual"}
# The types whose events have occurrences, which a `render_occurrences`
# step lists: `SourceType::renders_occurrences`. The wizard gives every
# such source one (`setOccurrencesStep` in `ui/src/config/sourceSteps.ts`).
OCCURRENCE_TYPES = {"calendar"}
# The TNG calendars' events are dated 2026, while the pipeline's clock is
# 2369 and the window is counted from it, so with the default window they
# list nothing (and the rule follower stops at 2200 besides,
# `calendar-common/src/recur.rs`). Reaching back 126,000 days, to 2024,
# lists them.
OCCURRENCE_PARAMS = {"days_back": 126_000}

# The DAG config's free-space floor. The default, steps held under 10 GB
# free, guards a person's library; this one is a few MB, and under the
# default a machine with less than 10 GB free could not build it. Below
# this floor the build fails naming it (`sync_drivers.held_for_disk`).
# The materialized root keeps the default, as any root a person makes does.
DISK_FLOOR = """[disk_space]
pause_below_bytes = "200 MB"
resume_at_bytes = "300 MB\""""


@dataclass
class Prepared:
    """A workspace ready to sync, and what a driver needs to sync it."""

    workspace: Path
    dag_bin: Path
    http_bin: Path | None
    bindir: Path
    now: str
    env: dict[str, str]
    sources: list[str]
    ingest_ids: list[str]
    # `(diffs, count)` → the DAG's config text and a materialized root's.
    config_texts: Callable[..., tuple[str, str]]
    reset: bool
    carddav_work: Path
    carddav_v2: Path
    playback_live: Path
    playback_v2: Path


def _stage_embed_model(models: Path) -> None:
    """Link the given model into `models`, at the `<repo>/<revision>/<file>`
    its Bazel output path ends with, as the binaries look for it."""
    given = os.environ.get("INGESTED_TNG_EMBED_MODEL")
    if not given:
        return
    _, sep, relative = given.partition("embedding_models/models/")
    if not sep:
        raise SystemExit(
            f"INGESTED_TNG_EMBED_MODEL is not a pinned model's output: {given}"
        )
    model = Path(given).resolve()
    if not model.is_file():
        raise SystemExit(f"INGESTED_TNG_EMBED_MODEL is not a file: {model}")
    link = models / relative
    link.parent.mkdir(parents=True, exist_ok=True)
    link.unlink(missing_ok=True)
    link.symlink_to(model)


def prepare(argv: list[str]) -> Prepared:
    """Everything a person has before they open the app: the export
    trees, the playback tapes that stand in for the services, the step
    binary, and the config texts they would build in the wizard."""
    dag_bin = Path(argv[1]).resolve()
    step_bin = Path(argv[2]).resolve()
    signal_make_fixture_bin = Path(argv[3]).resolve()
    whatsapp_make_fixture_bin = Path(argv[4]).resolve()
    now = argv[5]
    data_root = Path(argv[6]).resolve()
    (
        anth_fx,
        cgpt_fx,
        slack_fx,
        gh_fx,
        gl_fx,
        notion_fx,
        beeper_fx,
        carddav_fx,
        signal_spec,
        whatsapp_spec,
        email_mbox,
        gtk_fx,
        linkedin_fx,
        sms_fx,
    ) = (Path(p).resolve() for p in argv[7:21])
    yolink_make_fixture_bin = Path(argv[21]).resolve()
    yolink_spec = Path(argv[22]).resolve()
    pdf_fx = Path(argv[23]).resolve()
    garmin_spec = Path(argv[24]).resolve()
    airvisual_fx = Path(argv[25]).resolve()
    facebook_fx = Path(argv[26]).resolve()
    claude_code_fx = Path(argv[27]).resolve()
    codex_fx = Path(argv[28]).resolve()
    calendar_fx = Path(argv[29]).resolve()
    google_calendar_fx = calendar_fx.parent / GOOGLE_CALENDAR_FIXTURE
    google_drive_spec = Path(argv[30]).resolve()
    discord_fx = Path(argv[31]).resolve()
    granola_fx = Path(argv[32]).resolve()
    markdown_fx = Path(argv[33]).resolve()
    photos_library = Path(argv[34]).resolve().parent.parent
    google_chat_fx = Path(argv[35]).resolve()
    http_bin = Path(argv[36]).resolve() if len(argv) > 36 else None

    data_root.mkdir(parents=True, exist_ok=True)
    # The DAG config + playback fixtures + per-source input dirs all
    # stashed under the data_root. The pipeline lays out its own
    # `<name>/ingest`, `<name>/render_markdown`, and `system/` directly
    # under data_root. The enclosing genrule is sandboxed (no `no-sandbox`
    # tag; see scripts/lint_repo.py), so this dir is fresh per
    # action — no need to clean it ourselves.
    workspace = data_root
    raw_root = data_root / "raw"
    raw_root.mkdir(exist_ok=True)
    playback = workspace / "playback"
    # The host's fingerprint cache is keyed by absolute path, and every
    # path here is a sandbox that is gone by the next run: in the real
    # cache each would stay as a dead row. The root holds its own.
    # Every statement every process of the sync runs, for sql_scans.py to
    # read its plan and the allowlist check.
    census = workspace / "sql_census"
    shutil.rmtree(census, ignore_errors=True)
    own_cache_env = {
        **os.environ,
        "DATALIB_CACHE_DIR": str(workspace / "fingerprint_cache"),
        "DATALIB_MODELS_DIR": str(workspace / "models"),
        "DATALIB_MODELS_NO_FETCH": "1",
        "DATALIB_SQL_CENSUS": str(census),
        # The runner and the server hand a step only the variables they
        # list, and they list a test's own switches only when this names
        # them. Added to what the test was given, which under
        # `tools/run_coverage.sh` names `LLVM_PROFILE_FILE`.
        "DATALIB_CHILD_ENV": ",".join(
            filter(
                None,
                [
                    os.environ.get("DATALIB_CHILD_ENV"),
                    "DATALIB_CACHE_DIR,DATALIB_EMBED_THREADS,DATALIB_SQL_CENSUS,DATALIB_HTTP_PLAYBACK",
                ],
            )
        ),
    }
    _stage_embed_model(workspace / "models")

    # A source that reads files reads a copy of them at
    # `inputs/<source>/` (READ_WHERE_THEY_LIE), and the config names it
    # relative to the data root, which a step runs in. A store that
    # records the path then holds no folder of the build's own. The copies
    # are real files and writable, as a person's are: a sandbox's inputs
    # are read-only links, and some readers follow none. A second run over
    # this workspace finds them as the first left them, as a re-sync would.
    def staged(name: str, fixture: Path, as_name: str | None = None) -> Path:
        rel = Path("inputs") / name / (as_name or fixture.name)
        dest = workspace / rel
        if not dest.exists():
            dest.parent.mkdir(parents=True, exist_ok=True)
            if fixture.is_dir():
                shutil.copytree(fixture, dest)
            else:
                shutil.copyfile(fixture, dest)
            for p in [dest, *dest.rglob("*")]:
                p.chmod(p.stat().st_mode | 0o200)
        return rel

    # Contacts are ingested twice: once from the checked-in address
    # books, once after `carddav_tng_v2/` is copied over them, so the
    # raw store has two commits for the diff group to compare. The path
    # in the config stays the same across both, which is what keeps the
    # second run an ordinary re-sync rather than a config change.
    carddav_v2 = carddav_fx.parent / "carddav_tng_v2"
    reset = os.environ.get("INGESTED_TNG_RESET") == "1"
    if reset:
        # The raw stores are about to be thrown away, and the commits the
        # diff groups named with them: start both stories over from the
        # first address books and the first Slack capture.
        shutil.rmtree(workspace / "inputs" / "tng_contacts", ignore_errors=True)
        for group in DIFF_GROUPS.values():
            shutil.rmtree(workspace / group, ignore_errors=True)
        _diff_pairs_file(workspace).unlink(missing_ok=True)
    carddav_work = staged("tng_contacts", carddav_fx, "carddav_work")

    # Materialize a BeeperTexts-shaped directory from the SQL +
    # media fixtures. Beeper doesn't go through the synth/playback
    # flow — its extractor reads on-disk SQLite directly — so we
    # build the dbs here once and point `beeper_data_dir` at them.
    beeper_data_dir = workspace / "beeper_data"
    make_beeper_texts.lay_out(beeper_fx, beeper_data_dir)

    # Signal: expand the JSON spec into an encrypted snapshot dir. The
    # extractor will scan this dir for `signal-backup-*` subdirs and
    # pick the newest one — same code path as a real user's
    # `~/backups/SignalBackups`.
    #
    # Skip regen if a snapshot already exists. The signal resume cursor
    # is `(mtime_ns, byte_size)`-keyed (see
    # `providers/signal/src/extract/schema_raw.rs::INGESTED_BACKUPS_DDL`),
    # so re-running `signal_make_fixture_bin` would touch the files
    # and defeat the cursor across pipeline runs sharing the same
    # workspace.
    signal_snapshot_root = workspace / "signal_snapshots"
    signal_snapshot_root.mkdir(exist_ok=True)
    existing_signal_snaps = [
        p for p in signal_snapshot_root.iterdir() if p.name.startswith("signal-backup-")
    ]
    if not existing_signal_snaps:
        _run(
            [str(signal_make_fixture_bin), str(signal_spec), str(signal_snapshot_root)]
        )

    # WhatsApp: same idea — expand the spec into a `WhatsApp/` backup
    # dir under the workspace. The extractor's `WhatsAppSync.backup_dir`
    # points here directly (no scan-for-newest as with Signal — there's
    # only the single dir).
    whatsapp_root = workspace / "whatsapp_backup"
    whatsapp_root.mkdir(exist_ok=True)
    _run([str(whatsapp_make_fixture_bin), str(whatsapp_spec), str(whatsapp_root)])
    whatsapp_dir = whatsapp_root / "WhatsApp"

    # YoLink: seed the raw doltlite store directly, so the generated
    # config can skip straight to render. Its downloader fetches
    # signed-URL CSVs by shelling out to `curl` — neither hermetic nor
    # routed through the HTTP transport that `datalib-step synthesize`
    # records playback tapes for, so there is nothing to replay. The
    # config below also carries no `sync:`, which yolink requires, so
    # `plan_ingest` would contribute zero processors anyway.
    #
    # Skipped when the store already exists. The maker is a pure function
    # of the spec, so regenerating would be harmless content-wise, but it
    # would land a fresh `dolt_commit` and move HEAD — and yolink's render
    # cursor IS the store's HEAD, so a workspace shared across pipeline
    # runs (ingested_tng_test runs three) would re-render every time
    # instead of exercising the skip.
    yolink_raw = data_root / "yolink" / "ingest"
    if not (yolink_raw / "entities.doltlite_db").exists():
        # `--now` is the same stamp the pipeline pins below, so the
        # fixture's bookkeeping columns and its `dolt_commit` date read
        # in fixture time rather than in build time.
        _run(
            [
                str(yolink_make_fixture_bin),
                str(yolink_spec),
                str(yolink_raw),
                "--now",
                now,
            ]
        )

    # Every source: name → (source type, synth input fixture dir, the
    # file-backed method's `path`). The synth input is the checked-in
    # fixture tree the synthesizer reads; the path is what a file-backed
    # provider walks at pipeline time, its copy under `inputs/` (unused
    # by the HTTP providers, whose method is `api`). Raw doltlite stores
    # always land at the ingest step's tree, `<data_root>/<name>/ingest`.
    sources: dict[str, tuple[str, Path, Path]] = {
        "claude-api": ("claude", anth_fx, raw_root / "claude-api"),
        "chatgpt-api": ("chatgpt", cgpt_fx, raw_root / "chatgpt-api"),
        "slack": ("slack", slack_fx, raw_root / "slack"),
        "github": ("github", gh_fx, raw_root / "github"),
        "gitlab": ("gitlab", gl_fx, raw_root / "gitlab"),
        "notion": ("notion", notion_fx, raw_root / "notion"),
        "beeper": ("beeper", beeper_data_dir, raw_root / "beeper"),
        "tng_contacts": ("contacts", carddav_fx, carddav_work),
        "signal": ("signal", signal_snapshot_root, raw_root / "signal"),
        "whatsapp": ("whatsapp", whatsapp_dir, raw_root / "whatsapp"),
        "tng_email": ("email", email_mbox, staged("tng_email", email_mbox)),
        "google-takeout": (
            "google_takeout",
            gtk_fx,
            staged("google-takeout", gtk_fx),
        ),
        "linkedin": ("linkedin", linkedin_fx, staged("linkedin", linkedin_fx)),
        "sms-backup-restore": (
            "sms_backup_restore",
            sms_fx,
            staged("sms-backup-restore", sms_fx),
        ),
        # Render-only; its raw store was seeded above. The path is
        # unused by yolink, but every entry in this table declares one,
        # so point it at the spec.
        "yolink": ("yolink", yolink_spec, yolink_spec),
        # File-backed and rendering: PDFs under this tree become
        # markdown + datalib_nodes, so the fan-in steps index them.
        "tng_pdfs": ("pdf", pdf_fx, staged("tng_pdfs", pdf_fx)),
        # The synth input is the spec file; the ingest walk replays the
        # fixtures it wrote. The path is unused (the method is `api`).
        "garmin": ("garmin", garmin_spec, garmin_spec),
        # Two AirVisual Pros' data folders under this tree, one
        # `export.devices` entry each; renders one page of plots.
        "ship-air": ("airvisual", airvisual_fx, staged("ship-air", airvisual_fx)),
        # File-backed and rendering: the export's posts, album, comments,
        # reactions and friends become markdown + datalib_nodes.
        "facebook": ("facebook", facebook_fx, staged("facebook", facebook_fx)),
        # The transcripts root, as Claude Code lays it out.
        "claude-code": (
            "claude_code",
            claude_code_fx,
            staged("claude-code", claude_code_fx),
        ),
        # The Codex home, as Codex lays it out.
        "codex": ("codex", codex_fx, staged("codex", codex_fx)),
        # Two calendars as `.ics` exports: a series with a moved and a
        # cancelled occurrence, all-day and floating events.
        "tng_calendar": ("calendar", calendar_fx, staged("tng_calendar", calendar_fx)),
        # The synth input is the spec file; the ingest replays the tapes
        # it wrote. The path is unused (the method is `api`).
        "google-drive": ("google_drive", google_drive_spec, google_drive_spec),
        # The same: replayed, its path unused.
        "discord": ("discord", discord_fx, discord_fx),
        # The same: replayed, its path unused.
        "google-chat": ("google_chat", google_chat_fx, google_chat_fx),
        # The same: replayed, its path unused.
        "granola": ("granola", granola_fx, granola_fx),
        # A notes folder, copied with its symbolic links made.
        "tng_notes": ("markdown", markdown_fx, _lay_vault(workspace, markdown_fx)),
        # Picard's Google Calendar, replayed: unlike an `.ics` folder,
        # the account names its owner, whose card the source keeps.
        "google-calendar": ("calendar", google_calendar_fx, google_calendar_fx),
        # A Photos library, its pictures the Library of Congress's.
        "tng_photos": (
            "apple_photos",
            photos_library,
            staged("tng_photos", photos_library),
        ),
    }

    # ── Synth: build HTTP playback fixtures per source. ─────────────
    # `datalib-step synthesize` reads each source's fixture tree
    # (`fixture_path`) and writes replay tapes into `playback/`.
    # Sources without an HTTP synthesizer (beeper, signal, …) log a
    # skip and write nothing — invoked anyway for symmetry, exactly
    # like the old whole-config synth pass.
    print(f"[run_sync_pipeline] synth → {playback}", flush=True)
    step_env = {**own_cache_env, "DATALIB_DAG_DATA_ROOT": str(workspace)}
    for name, (type_str, synth_input, _extract_input) in sources.items():
        source: dict = {"fixture_path": str(synth_input)}
        playback.mkdir(exist_ok=True)
        params_file = playback / f"synthesize-{name}.params.json"
        params_file.write_text(json.dumps(source))
        _run(
            [
                str(step_bin),
                "synthesize",
                type_str,
                "--name",
                name,
                "--params-file",
                str(params_file),
                "--out",
                str(playback),
            ],
            env=step_env,
        )

    # Slack's second sync replays a second capture — the workspace one
    # sync later, with one channel changed — from a playback tree of its
    # own, because a tape is keyed by its request and the incremental
    # request the resume scan makes can have only one answer per tree.
    playback_v2 = workspace / "playback_v2"
    playback_v2.mkdir(exist_ok=True)
    slack_v2 = slack_fx.parent / "slack_api_v2"
    params_file = playback_v2 / "synthesize-slack.params.json"
    params_file.write_text(json.dumps({"fixture_path": str(slack_v2)}))
    _run(
        [
            str(step_bin),
            "synthesize",
            "slack",
            "--name",
            "slack",
            "--params-file",
            str(params_file),
            "--out",
            str(playback_v2),
        ],
        env=step_env,
    )

    # ── DAG config: a download+render pair per source, plus the index
    # fan-in. The `embed` steps are left out here:
    # `:ingested_tng_search_index` builds the search index separately.
    notion_roots = _notion_roots(notion_fx)

    def step(
        group: str, function: str, command: str, reads: str | None, lock: str | None
    ) -> str:
        """A `[[steps]]` header and its keys, as `datalib-step examples`
        writes one: the id, the command, and the `network`, `reads` and
        `locks` the runner does not infer (docs/dev/config_model.md)."""
        # Only a download reaches the network. An `embed` reads the model
        # the runner put in place before it ran (its `--prepare` names it),
        # so it is held too.
        network = "any" if function == "ingest" else "none"
        text = (
            f'[[steps]]\nid = "{group}/{function}"\ncommand = "{command}"'
            f'\nnetwork = "{network}"'
        )
        if reads:
            text += f'\nreads = "{reads}"'
        if lock:
            text += f'\nlocks = ["{lock}"]'
        return text

    def run(function: str, type_str: str = "") -> str:
        return f"datalib-step run {function} {type_str}".rstrip()

    preamble = PROGRAM_AND_LOCKS
    steps: list[str] = []
    root_entries: list[str] = []
    ingest_ids: list[str] = []
    time_series_groups: set[str] = set()
    for name, (type_str, _synth_input, extract_input) in sources.items():
        # Per-phase params, as a TOML inline table. The source name
        # isn't in either — each step takes it from its group. Ingest gets
        # the provider config subtree; render gets only the render-side
        # knobs (most sources: none).
        params = _toml_value(
            _source_config(
                type_str,
                extract_input,
                notion_roots=notion_roots,
                beeper_data_dir=beeper_data_dir.relative_to(workspace),
                signal_snapshot_root=signal_snapshot_root.relative_to(workspace),
                whatsapp_dir=whatsapp_dir.relative_to(workspace),
            )
        )
        render_params = _render_config(type_str, extract_input)
        render_params_line = (
            f"\nparams = {_toml_value(render_params)}" if render_params else ""
        )
        # One group per source; each step's id is `<group>/<function>`,
        # the tree it writes, and its command names the function and the
        # group's type to `datalib-step`.
        group_block = f"""[[groups]]
id = "{name}"
type = "{type_str}"

"""
        ingest_head = step(name, "ingest", run("ingest", type_str), None, None)

        # The library's own ingest: a source that reads files where they
        # lie reads its copy under the library's inputs; any other is
        # kept, publishing what its raw store holds.
        reads_files = name in READ_WHERE_THEY_LIE
        # A kept source's path names its folder under the inputs too, where
        # nothing is: as a person's does once the export is gone.
        inputs_dir = Path(INPUTS) / name
        library_source = _source_config(
            type_str,
            inputs_dir / extract_input.name,
            notion_roots=notion_roots,
            beeper_data_dir=inputs_dir / beeper_data_dir.name,
            signal_snapshot_root=inputs_dir / signal_snapshot_root.name,
            whatsapp_dir=inputs_dir / whatsapp_dir.name,
        )
        if name in PRESEEDED_RAW:
            library_source = _kept_yolink(yolink_spec)
        if not reads_files:
            library_source.setdefault("common", {})["download"] = False
        # In the library every source has a download, if only a kept one,
        # so each render reads it.
        library_inputs_line = f'\ninputs = ["{name}/ingest"]'
        # A source whose store this harness pre-seeded has no ingest
        # step to name, so its render declares no inputs — which also
        # makes it a fringe step the runner always runs.
        inputs_line = "" if name in PRESEEDED_RAW else f'\ninputs = ["{name}/ingest"]'
        if name not in PRESEEDED_RAW:
            ingest_ids.append(f"{name}/ingest")
        render_block = step(
            name,
            "render_markdown",
            run("render_markdown", type_str),
            "files" if type_str == "perseus" else "pinned",
            None,
        )
        series_block = ""
        if type_str in TIME_SERIES_TYPES:
            time_series_groups.add(name)
            series_block = "\n\n" + step(
                name,
                "render_time_series",
                run("render_time_series", type_str),
                "pinned",
                None,
            )
        occurrences_block = ""
        if type_str in OCCURRENCE_TYPES:
            occurrences_block = (
                "\n\n"
                + step(
                    name,
                    "render_occurrences",
                    run("render_occurrences", type_str),
                    "pinned",
                    None,
                )
                + f"\nparams = {_toml_value(OCCURRENCE_PARAMS)}"
            )
        steps.append(
            group_block
            + ("" if name in PRESEEDED_RAW else _ingest_block(ingest_head, params))
            + render_block
            + inputs_line
            + render_params_line
            + (series_block + inputs_line if series_block else "")
            + (occurrences_block + inputs_line if occurrences_block else "")
        )
        root_entries.append(
            group_block
            + _ingest_block(ingest_head, _toml_value(library_source))
            + render_block
            + library_inputs_line
            + render_params_line
            + (series_block + library_inputs_line if series_block else "")
            + (occurrences_block + library_inputs_line if occurrences_block else "")
        )

    def config_texts(
        diffs: dict[str, tuple[str, str]], count: int | None = None
    ) -> tuple[str, str]:
        """The config with the first `count` sources (all by default),
        and a diff group per source whose two commits are known. A diff
        group is `type = "diff"`; its one step is `render_markdown`
        reading the source's ingest tree, its command naming the source's
        type, and the fan-in names it like any render step. Two texts: the DAG's own,
        and the TNG library's, which `main` writes as `config_body.toml`:
        there every source's ingest reads the library's copy of its files
        or keeps what it has."""
        names = list(sources)[:count]
        blocks = [preamble, DISK_FLOOR] + steps[: len(names)]
        root_blocks = [preamble] + root_entries[: len(names)]
        # How `datalib-step` is told each group's type: a diff group's
        # steps also name the type of the source they compare.
        type_args = {n: sources[n][0] for n in names}
        rendered = [f'"{n}/render_markdown"' for n in names]
        for source_id, (from_commit, to_commit) in diffs.items():
            group = DIFF_GROUPS[source_id]
            type_args[group] = f"diff --source-type {sources[source_id][0]}"
            group_block = f'[[groups]]\nid = "{group}"\ntype = "diff"\n\n' + step(
                group,
                "render_markdown",
                run("render_markdown", type_args[group]),
                "pinned",
                None,
            )
            params_line = (
                f'params.diff = {{ from = "{from_commit}", to = "{to_commit}" }}'
            )
            diff_block = (
                f'{group_block}\ninputs = ["{source_id}/ingest"]\n{params_line}'
            )
            blocks.append(diff_block)
            root_blocks.append(diff_block)
            rendered.append(f'"{group}/render_markdown"')
        # The fan-ins read every source by pattern, as the starter config
        # and the app's config upgrade write them.
        groups = [r.strip('"').split("/")[0] for r in rendered]
        series = [g for g in groups if g in time_series_groups]
        grid_list = '"*/render_markdown"'
        blocks.append(
            f"""[[groups]]
id = "unified_grid_and_search_index"

{step("unified_grid_and_search_index", "unified_grid_and_search_index", run("unified_grid_and_search_index"), "pinned", "index")}
inputs = [{grid_list}]"""
        )
        # The time-series index reads every source's `render_time_series`.
        # Declared here, so the app's config upgrade (which adds it to a
        # config without one) leaves this config as written.
        series_index = (
            f"""[[groups]]
id = "unified_time_series_index"
name = "Time Series Index"

{step("unified_time_series_index", "time_series_index", run("time_series_index"), "pinned", "index")}
inputs = ["*/render_time_series"]"""
            if series
            else ""
        )
        if series_index:
            blocks.append(series_index)
        dag_text = "\n\n".join(blocks) + "\n"
        # Everything the library's config needs but `data_root`, the
        # applets and where its inputs are, which only the one laying it
        # down knows.
        root_blocks.append(
            f"""[[groups]]
id = "unified_grid_and_search_index"
name = "Grid and Search Index"

{step("unified_grid_and_search_index", "unified_grid_and_search_index", run("unified_grid_and_search_index"), "pinned", "index")}
inputs = [{grid_list}]"""
        )
        # Each source cuts its documents into chunks and embeds them.
        # The index arrives pre-built here too.
        if series_index:
            root_blocks.append(series_index)
        for group in groups:
            root_blocks.append(
                step(
                    group, "embed", run("embed", type_args[group]), "files", "embedder"
                )
                + '\ninputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]'
            )
        root_text = "\n\n".join(root_blocks) + "\n"
        return dag_text, root_text

    # Step commands resolve `datalib-step` via PATH; bazel names the
    # binary `datalib_step`, so stage a dash-named symlink dir and hand
    # it to the runner as --binary-dir.
    #
    # `//datalib/backend:bin` stages exactly this layout, and everywhere
    # else that needed a bindir now depends on it instead of hand-rolling
    # one. NOT here, deliberately: `bazelisk coverage` instruments
    # datalib_dag / datalib_step through `ingested_tng_test`'s *direct*
    # `data` deps on those two targets — see docs/dev/coverage.md, "Three
    # things had to be true" #1, which names the
    # `bazel-bin/datalib/backend/{dag/datalib_pipeline_bin,datalib_step/
    # datalib_step}` paths specifically. Routing through a
    # copy_to_directory would run copies at a different path, and if the
    # coverage transition failed to survive the copy the failure is
    # silent: coverage for the two most important binaries in the tree
    # just reads zero, with nothing failing. Worth ~6 lines only if
    # someone verifies a before/after `tools/run_coverage.sh` run.
    bindir = workspace / "bindir"
    bindir.mkdir(exist_ok=True)
    step_link = bindir / "datalib-step"
    if not step_link.exists():
        step_link.symlink_to(step_bin)

    # Anthropic extract reads users.json from `export_dir` (== input_path
    # in our wiring) — that file is a bulk-export artifact, not an HTTP
    # response, so seed it from the checked-in fixture tree.
    anth_raw = raw_root / "claude-api"
    anth_raw.mkdir(parents=True, exist_ok=True)
    users_src = anth_fx / "users.json"
    if users_src.exists():
        shutil.copy(users_src, anth_raw / "users.json")

    print(f"[run_sync_pipeline] pipeline → {data_root}", flush=True)
    # `DATALIB_HTTP_PLAYBACK` redirects every provider transport to
    # the playback tree (the runner hands it on, as `DATALIB_CHILD_ENV`
    # names it); the fixture
    # AEP/root key let the signal/whatsapp extractors decrypt the
    # snapshots generated above. The playback path is a link, so the
    # second capture can replace the first under a running server.
    playback_live = workspace / "playback_live"
    point_playback(playback_live, playback)
    pipeline_env = {
        **own_cache_env,
        "DATALIB_HTTP_PLAYBACK": str(playback_live),
        "SIGNAL_BACKUP_PASSPHRASE": FIXTURE_SIGNAL_AEP,
        "WHATSAPP_BACKUP_DECRYPTION_KEY": FIXTURE_WHATSAPP_KEY,
    }
    return Prepared(
        workspace=workspace,
        dag_bin=dag_bin,
        http_bin=http_bin,
        bindir=bindir,
        now=now,
        env=pipeline_env,
        sources=list(sources),
        ingest_ids=ingest_ids,
        config_texts=config_texts,
        reset=reset,
        carddav_work=workspace / carddav_work,
        carddav_v2=carddav_v2,
        playback_live=playback_live,
        playback_v2=playback_v2,
    )


def main() -> int:
    fx = prepare(sys.argv)
    workspace = fx.workspace
    config_texts = fx.config_texts

    def write_config(diffs: dict[str, tuple[str, str]]) -> None:
        dag_text, root_text = config_texts(diffs)
        driver.build_config([dag_text])
        (workspace / "config_body.toml").write_text(root_text)

    driver = (
        HttpDriver(fx.http_bin, fx.dag_bin, workspace, fx.bindir, fx.now, fx.env)
        if fx.http_bin
        else CliDriver(fx.dag_bin, workspace, fx.bindir, fx.now, fx.env)
    )
    try:
        # One save per source added, as the app's wizard does it; the last
        # names every source. A workspace shared across pipeline runs
        # already has its diff groups, and the config has to keep naming
        # them, or the index drops their rows.
        diffs = _load_diff_pairs(workspace)
        driver.build_config(
            [config_texts({}, k)[0] for k in range(1, len(fx.sources))]
            + [config_texts(diffs)[0]]
        )
        (workspace / "config_body.toml").write_text(config_texts(diffs)[1])

        # `INGESTED_TNG_RESET=1` is the env-var pass-through used by
        # ingested_tng_test's multi-run case: empty every raw store, then
        # run the pipeline as usual.
        if fx.reset:
            driver.reset(fx.ingest_ids)
            snapshot = os.environ.get("INGESTED_TNG_AFTER_RESET")
            if snapshot:
                Path(snapshot).write_text(
                    json.dumps(_latest_problem_counts(workspace, fx.ingest_ids))
                )
        driver.sync()

        _run_pipeline_twice_and_diff(
            workspace,
            fx.carddav_work,
            fx.carddav_v2,
            fx.playback_live,
            fx.playback_v2,
            driver,
            write_config,
        )
    finally:
        driver.close()
    return 0


# Every file of the notes folder is last modified at 1980-01-01T00:00:00
# UTC, the time `make_sample_library.py` gives every entry of the sample
# library's zip (`ZIP_EPOCH`): a note's date is its file's, and a library
# unpacked from the zip with its files' times kept then holds the dates
# the bake stored. A checkout's own file times would differ every bake.
VAULT_MTIME = 315532800


def _lay_vault(workspace: Path, fixture: Path) -> Path:
    """The notes fixture at `inputs/tng_notes/`, as a person's folder:
    real files, writable and last modified at `VAULT_MTIME`, and then the
    symbolic links its `markdown_tng_links.json` lists, each made as
    `ln -s` would. The path relative to the data root, as `staged` gives."""
    rel = Path("inputs") / "tng_notes" / fixture.name
    dest = workspace / rel
    if not dest.exists():
        shutil.copytree(fixture, dest)
        for p in [dest, *dest.rglob("*")]:
            p.chmod(p.stat().st_mode | 0o200)
            if p.is_file():
                os.utime(p, (VAULT_MTIME, VAULT_MTIME))
        links = json.loads((fixture.parent / "markdown_tng_links.json").read_text())
        for link, target in links.items():
            (dest / link).parent.mkdir(parents=True, exist_ok=True)
            (dest / link).symlink_to(target)
    return rel


# The diff group each source gets, by the source's id — the delta
# between its first ingest and its second (`docs/dev/config_model.md`).
DIFF_GROUPS = {"tng_contacts": "tng_contacts-diff", "slack": "slack-diff"}


def _run_pipeline_twice_and_diff(
    workspace: Path,
    carddav_work: Path,
    carddav_v2: Path,
    playback_live: Path,
    playback_v2: Path,
    driver,
    write_config,
) -> None:
    """Give two raw stores a second commit, then a diff group for each.

    The first pipeline run has ingested `carddav_tng` and replayed
    `slack_api`. Make the contacts working copy `carddav_tng_v2`, point
    playback at the tree synthesized from `slack_api_v2`, and sync both
    chains again: the contacts ingest re-reads the changed file (one card
    added, one removed, one edited) and drops the deleted `Maquis.vcf`'s
    two, and the Slack ingest replays the
    second capture (a message added, one edited with a reaction, a thread
    grown by a reply). Then write a diff group per source with its two
    commits and sync the chains once more, so the render trees are there
    for the index and the goldens. Every run is a sync of named chains
    — what "Compare…" on a source does — so nothing else in the workspace
    re-runs, and a test reading one full run's events sees exactly one.

    Skipped when the pairs are already recorded — the workspace is shared
    across `ingested_tng_test`'s runs, and the diff groups were then in
    the config from the start.
    """
    if _load_diff_pairs(workspace):
        print("[run_sync_pipeline] diff groups already rendered", flush=True)
        return
    before = {s: _ingest_commit(workspace, s) for s in DIFF_GROUPS}
    # The second address books are the whole folder: a book v2 does not
    # have (`Maquis.vcf`) is deleted, and its contacts must leave the
    # store (#898).
    for f in carddav_work.glob("*.vcf"):
        if not (carddav_v2 / f.name).exists():
            f.unlink()
    for f in carddav_v2.glob("*.vcf"):
        shutil.copy(f, carddav_work / f.name)
    chains = [f"{s}/ingest" for s in DIFF_GROUPS]
    point_playback(playback_live, playback_v2)
    print("[run_sync_pipeline] second ingest → v2", flush=True)
    driver.sync(chains)
    after = {s: _ingest_commit(workspace, s) for s in DIFF_GROUPS}
    for s in DIFF_GROUPS:
        if before[s] == after[s]:
            raise SystemExit(
                f"the second {s} ingest left the raw store at {after[s]}: its v2 fixture "
                "changed nothing, so there is no delta to diff"
            )
    pairs = {s: (before[s], after[s]) for s in DIFF_GROUPS}
    write_config(pairs)
    _diff_pairs_file(workspace).write_text(
        json.dumps({s: {"from": a, "to": b} for s, (a, b) in pairs.items()})
    )
    for s, (a, b) in pairs.items():
        print(f"[run_sync_pipeline] {s} diff {a[:12]}..{b[:12]}", flush=True)
    # A sync names source steps; each diff step is downstream of its
    # source's ingest and runs as part of that chain. The Slack ingest's
    # incremental requests now ask past everything v2 holds, and v2
    # answers each with an empty page, so the store does not move.
    driver.sync(chains)


def _latest_problem_counts(
    workspace: Path, steps: list[str]
) -> dict[str, dict[str, int]]:
    """`step -> {labels: value}`: each step's newest `problems` sample,
    picked the way `datalib_runs::latest_metric` picks what the Manage
    screen's Problems cell shows."""
    store = workspace / "system" / "runs" / "runs.sqlite"
    con = sqlite3.connect(f"file:{store}?mode=ro", uri=True)
    try:
        rows = con.execute(
            "SELECT m.step, m.labels, m.value FROM invocation_metrics m "
            "LEFT JOIN invocations i USING (invocation_id) WHERE m.name = 'problems' "
            "ORDER BY m.step, m.labels, "
            "COALESCE(i.started_at_utc, m.updated_at_utc) DESC, m.invocation_id DESC"
        ).fetchall()
    finally:
        con.close()
    out: dict[str, dict[str, int]] = {}
    for step, labels, value in rows:
        if step in steps:
            out.setdefault(step, {}).setdefault(labels, value)
    return out


def _diff_pairs_file(workspace: Path) -> Path:
    return workspace / "diff_pairs.json"


def _load_diff_pairs(workspace: Path) -> dict[str, tuple[str, str]]:
    f = _diff_pairs_file(workspace)
    if not f.exists():
        return {}
    pairs = json.loads(f.read_text())
    return {s: (p["from"], p["to"]) for s, p in pairs.items()}


def _ingest_commit(workspace: Path, source_id: str) -> str:
    """A source's raw store's HEAD, as the loop recorded it after the
    ingest step: the step reports its entities store's head, and the loop
    records it as `<fingerprint>:<head>` in `system/supervisor.sqlite`.
    The supervisor store is plain SQLite, so the stdlib opens it."""
    step = f"{source_id}/ingest"
    db = sqlite3.connect(workspace / "system" / "supervisor.sqlite")
    try:
        row = db.execute("SELECT version FROM sinks WHERE path = ?", (step,)).fetchone()
    finally:
        db.close()
    if row is None:
        raise SystemExit(f"no sink version recorded for {step}")
    version = row[0]
    m = re.fullmatch(r"[0-9a-f]+:([0-9a-f]+)", version)
    if m is None:
        raise SystemExit(f"no entities commit in {version!r} for {step}")
    return m.group(1)


def _toml_value(v: object) -> str:
    """Serialize a JSON-shaped value as a single-line TOML value.

    The params blobs here are plain dict/list/str/bool/int/float trees
    (they came from JSON), so an inline table is enough and keeps each
    step to one `params = …` line. Python ships a TOML *reader*
    (tomllib) but no writer, and this is not worth a third-party dep.
    Note JSON is not TOML: object keys need bare/quoted-key syntax and
    `=` rather than `:`, and there is no null.
    """
    if isinstance(v, bool):
        # Before int — bool is a subclass of int.
        return "true" if v else "false"
    if isinstance(v, (int, float)):
        return repr(v)
    if isinstance(v, str):
        return json.dumps(v)  # TOML basic strings escape like JSON's
    if isinstance(v, list):
        return "[" + ", ".join(_toml_value(x) for x in v) + "]"
    if isinstance(v, dict):
        return (
            "{"
            + ", ".join(f"{json.dumps(k)} = {_toml_value(x)}" for k, x in v.items())
            + "}"
        )
    raise TypeError(f"no TOML spelling for {type(v).__name__}: {v!r}")


def _source_config(
    type_str: str,
    input_path: Path,
    notion_roots: list[str] | None = None,
    beeper_data_dir: Path | None = None,
    signal_snapshot_root: Path | None = None,
    whatsapp_dir: Path | None = None,
) -> dict:
    """The provider config subtree (step `params:`) for one fixture source.

    One table per ingest method, named for the method; a file-backed
    method carries its own `path`. Mirrors the knobs the old sync YAML
    carried, minus the `type:` tag (the group's `type` names the
    provider now).
    """
    source: dict = {}
    if type_str == "notion":
        # `roots` narrows the mirror; an empty api block would mirror
        # the whole workspace, which in playback is the fixture tree.
        source["api"] = {"roots": notion_roots} if notion_roots else {}
    elif type_str == "slack":
        # Media is on, as it is for a person: the synthesizer serves
        # each `media/<file id>/` file at the URL its message names.
        #
        # `dms` is ON here even though it is off by default, because
        # this is the pipeline that exercises the real download step
        # against playback: `conversations.list` is keyed on its
        # `types` param, so only a dms-enabled run reaches the fixture's
        # `im` / `mpim` envelope at all. Leaving it off would mean the
        # DM surfaces are in the fixture but never mirrored, rendered,
        # indexed, or asserted on.
        #
        # No refresh pass: its window is measured from the wall clock,
        # so its request would differ by the day and miss the tape.
        source["api"] = {"media": True, "dms": True, "refresh_window_days": 0}
    elif type_str == "beeper":
        # `path` points at the materialized BeeperTexts fixture.
        beeper_texts: dict[str, object] = {}
        if beeper_data_dir is not None:
            beeper_texts["path"] = str(beeper_data_dir)
        source["texts"] = beeper_texts
    elif type_str == "contacts":
        # File mode: `vcf` walks the directory for `.vcf` files;
        # translate reads the raw doltlite store.
        source["vcf"] = {"path": str(input_path)}
    elif type_str == "signal":
        # The signal extractor needs the directory where the
        # `signal-backup-*` subdirs live. AEP comes from the
        # SIGNAL_BACKUP_PASSPHRASE env var, which the runner hands the
        # step because its params name it.
        source["backup"] = {
            "path": str(
                signal_snapshot_root if signal_snapshot_root is not None else input_path
            ),
            "aep_env_var": "SIGNAL_BACKUP_PASSPHRASE",
        }
    elif type_str == "email":
        # Mbox mode. Account metadata is supplied beside the path so the
        # synthesized `accounts` row carries display name + canonical
        # address — same shape JMAP would produce. (The Gmail outlink
        # format is a render knob — see _render_config.)
        source["mbox"] = {
            "path": str(input_path),
            "account_id": "picard@enterprise.starfleet",
            "display_name": "Jean-Luc Picard",
            "email_address": "picard@enterprise.starfleet",
            "is_personal": True,
        }
    elif type_str == "whatsapp":
        # WhatsApp extractor needs the dir containing
        # `Databases/msgstore.db.crypt15` + `Media/`. Root key comes
        # from the WHATSAPP_BACKUP_DECRYPTION_KEY env var, which the
        # runner hands the step because its params name it.
        source["backup"] = {
            "path": str(whatsapp_dir if whatsapp_dir is not None else input_path),
            "key_env_var": "WHATSAPP_BACKUP_DECRYPTION_KEY",
        }
    elif type_str == "linkedin":
        # File-backed CSV walk.
        source["export"] = {"path": str(input_path)}
    elif type_str == "google_takeout":
        # Every feed renders, so every feed is on, Google Voice's Spam
        # folder included to exercise that path.
        source["export"] = {
            "path": str(input_path),
            "google_chat": True,
            "google_voice": True,
            "google_voice_include_spam": True,
            "youtube_watch_history": True,
            "youtube_subscriptions": True,
            "maps_reviews": True,
            "maps_saved_places": True,
            "maps_photos": True,
            "gemini_apps": True,
            "maps_saved_lists": True,
            "my_maps": True,
            "play_books": True,
        }
    elif type_str == "sms_backup_restore":
        source["backup"] = {"path": str(input_path)}
    elif type_str == "facebook":
        source["export"] = {"path": str(input_path)}
    elif type_str == "yolink":
        # No method at all: the fixture seeds this store itself, so the
        # ingest step is never run. `api = {}` would fail validation
        # outright anyway (yolink requires at least one `api.devices`).
        pass
    elif type_str in ("claude_code", "codex"):
        source["sessions"] = {"path": str(input_path)}
    elif type_str == "calendar" and input_path.name == GOOGLE_CALENDAR_FIXTURE:
        # A recorded Google account, replayed: the method reads no path.
        source["google"] = {}
    elif type_str == "calendar":
        source["ics"] = {"path": str(input_path)}
    elif type_str == "airvisual":
        # One device per folder; serial and name come from each folder's
        # latest_config_measurements.json.
        source["export"] = {
            "devices": [
                {"path": str(input_path / "ten-forward")},
                {"path": str(input_path / "sickbay")},
            ]
        }
    elif type_str == "markdown":
        source["fswalk"] = {"path": str(input_path)}
    elif type_str == "pdf":
        # The scanner walks `fswalk.path`; the render step reads the
        # root back from `pdf_scan_meta`, so it needs no params of its
        # own.
        source["fswalk"] = {"path": str(input_path)}
    elif type_str == "garmin":
        # `since` is the spec's; the walk's `today` is the pipeline's
        # `--now`, which the spec matches too.
        source["api"] = {"since": "2369-04-01"}
    elif type_str == "google_drive":
        # The spec holds the native JSON and nothing converted, so no
        # export is asked for.
        source["api"] = {"exports": []}
    elif type_str == "discord":
        # Two of the account's three servers. The limit is under the size
        # of one file, which is left out and said to be.
        source["api"] = {"servers": ["USS Enterprise", "Starfleet Academy"]}
        source["common"] = {"blob_size_limit_bytes": 1_000_000}
    elif type_str == "granola":
        # Every meeting: the fixture's tapes answer the listing from the
        # start of time.
        source["mcp"] = {}
    elif type_str == "apple_photos":
        source["library"] = {"path": str(input_path)}
    else:
        source["api"] = {}
    return source


def _ingest_block(head: str, params: str) -> str:
    return f"""{head}
params = {params}

"""


def _kept_yolink(spec: Path) -> dict:
    """YoLink's method for the library, where its download is kept: the
    spec's devices, each under ids that say they are fake. The method
    has to be named for the step to plan, though nothing fetches."""
    world = json.loads(spec.read_text())
    start = time.strftime("%Y-%m-%d", time.gmtime(world["start_ms"] // 1000))
    devices = [
        {
            "name": d["name"],
            "kind": d["kind"],
            "start": start,
            "family_device_id": f"{i:08x}17014d008000{0:012x}",
            "device_udid": f"{i:08x}17014d008000{1:012x}",
        }
        for i, d in enumerate(world["devices"], start=1)
    ]
    return {"api": {"devices": devices}}


def _render_config(type_str: str, input_path: Path) -> dict | None:
    """The render step's params for one fixture source — only the
    render-side knobs (per-phase params split). Most sources need
    none; email carries the webmail outlink format for its
    Google-Takeout-shaped `.mbox`, and a Photos library its path, which
    the photos applet and `embed_images` find its pictures by."""
    if type_str == "email":
        return {"outlink_format": "gmail"}
    if type_str == "apple_photos":
        return {"library_path": str(input_path)}
    return None


def _notion_roots(notion_fx: Path) -> list[str]:
    """`NOTION_ROOTS`, each checked to be a page the fixture records:
    the walk down from a root the tapes do not answer for finds nothing,
    and the sync would pass with the source's pages missing."""
    events = notion_fx / "notion_official_page" / "created" / "events.jsonl"
    recorded = {
        json.loads(line)["id"] for line in events.read_text().splitlines() if line
    }
    missing = [r for r in NOTION_ROOTS if r not in recorded]
    if missing:
        raise SystemExit(f"{events} records no page {missing}")
    return list(NOTION_ROOTS)


def _run(argv: list[str], env: dict[str, str] | None = None) -> None:
    print("[run_sync_pipeline] $", " ".join(argv), flush=True)
    subprocess.run(argv, check=True, env=env)


if __name__ == "__main__":
    sys.exit(main())
