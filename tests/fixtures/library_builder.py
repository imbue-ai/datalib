"""What every made-up library shares on its way from fixture files to a
library a person opens: the config written for its sources, the copies
of the files a source reads under `inputs/`, the playback tapes that
stand in for a service, the curated stores made through the applets'
routes, and the archives a library ships in. The TNG corpus
(`run_sync_pipeline.py`, `curated/make_curated.py`,
`make_sample_library.py`) and the example libraries under `examples/`
build theirs with it; each names its own sources and content.
"""

from __future__ import annotations

import json
import os
import shutil
import sqlite3
import stat
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path

# Source types whose data is also time series
# (`SourceType::renders_time_series` in datalib-step). Each gets a
# `render_time_series` step, and the time-series index reads them all,
# so the library has a Time series card to open.
TIME_SERIES_TYPES = {"garmin", "yolink", "airvisual"}

# The types whose events have occurrences, which a `render_occurrences`
# step lists: `SourceType::renders_occurrences`. The wizard gives every
# such source one (`setOccurrencesStep` in `ui/src/config/sourceSteps.ts`).
OCCURRENCE_TYPES = {"calendar"}

# The DAG config's free-space floor. The default, steps held under 10 GB
# free, guards a person's library; this one is a few MB, and under the
# default a machine with less than 10 GB free could not build it. Below
# this floor the build fails naming it (`sync_drivers.held_for_disk`).
# A library laid down for a person keeps the default.
DISK_FLOOR = """[disk_space]
pause_below_bytes = "200 MB"
resume_at_bytes = "300 MB\""""

# The earliest time a zip entry can record: every entry gets it, so the
# archive is the same bytes for the same stores.
ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)


def toml_value(v: object) -> str:
    """A JSON-shaped value as a single-line TOML value: an inline table
    keeps each step to one `params = …` line. Python ships a TOML reader
    (tomllib) but no writer. JSON is not TOML: keys take `=`, and there is
    no null."""
    if isinstance(v, bool):
        # Before int — bool is a subclass of int.
        return "true" if v else "false"
    if isinstance(v, (int, float)):
        return repr(v)
    if isinstance(v, str):
        return json.dumps(v)  # TOML basic strings escape like JSON's
    if isinstance(v, list):
        return "[" + ", ".join(toml_value(x) for x in v) + "]"
    if isinstance(v, dict):
        return (
            "{"
            + ", ".join(f"{json.dumps(k)} = {toml_value(x)}" for k, x in v.items())
            + "}"
        )
    raise TypeError(f"no TOML spelling for {type(v).__name__}: {v!r}")


def run(function: str, type_str: str = "") -> str:
    """The command of one of Datalib's own steps."""
    return f"datalib-step run {function} {type_str}".rstrip()


def step(
    group: str, function: str, command: str, reads: str | None, lock: str | None
) -> str:
    """A `[[steps]]` header and its keys, as `datalib-step examples`
    writes one: the id, the command, and the `network`, `reads` and
    `locks` the runner does not infer (docs/dev/config_model.md)."""
    # Only a download reaches the network. An `embed` reads the model the
    # runner put in place before it ran (its `--prepare` names it), so it
    # is held too.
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


@dataclass
class Source:
    """One source of a made-up library: its group `id` and `type`, the
    ingest params the build syncs it with, and those the library's own
    config gives it. `params` is None for a source whose raw store the
    build writes itself, which then has no ingest step to run. Without a
    `name` the app shows the id."""

    id: str
    type: str
    params: dict | None
    library_params: dict
    render_params: dict | None = None
    name: str | None = None


@dataclass
class ExtraGroup:
    """A group that renders from a source's raw store, such as a diff
    group: its id, the `<type>` words its commands name, and its block."""

    id: str
    type_arg: str
    block: str


def _ingest_block(head: str, params: dict) -> str:
    return f"""{head}
params = {toml_value(params)}

"""


def _source_blocks(source: Source) -> tuple[str, str]:
    """The source's group and steps in the build's config and in the
    library's. In the library every source has an ingest, if only one that
    keeps what it holds, so each render reads it."""
    name, type_str = source.id, source.type
    shown_as = f"name = {json.dumps(source.name)}\n" if source.name else ""
    group_block = f"""[[groups]]
id = "{name}"
{shown_as}type = "{type_str}"

"""
    ingest_head = step(name, "ingest", run("ingest", type_str), None, None)
    library_inputs_line = f'\ninputs = ["{name}/ingest"]'
    inputs_line = "" if source.params is None else library_inputs_line
    render_params_line = (
        f"\nparams = {toml_value(source.render_params)}" if source.render_params else ""
    )
    render_block = step(
        name,
        "render_markdown",
        run("render_markdown", type_str),
        "files" if type_str == "perseus" else "pinned",
        None,
    )
    series_block = ""
    if type_str in TIME_SERIES_TYPES:
        series_block = "\n\n" + step(
            name,
            "render_time_series",
            run("render_time_series", type_str),
            "pinned",
            None,
        )
    occurrences_block = ""
    if type_str in OCCURRENCE_TYPES:
        occurrences_block = "\n\n" + step(
            name,
            "render_occurrences",
            run("render_occurrences", type_str),
            "pinned",
            None,
        )

    def tail(inputs: str) -> str:
        return (
            render_block
            + inputs
            + render_params_line
            + (series_block + inputs if series_block else "")
            + (occurrences_block + inputs if occurrences_block else "")
        )

    dag = (
        group_block
        + ("" if source.params is None else _ingest_block(ingest_head, source.params))
        + tail(inputs_line)
    )
    library = (
        group_block
        + _ingest_block(ingest_head, source.library_params)
        + tail(library_inputs_line)
    )
    return dag, library


def config_texts(
    preamble: str,
    sources: Sequence[Source],
    extra_groups: Sequence[ExtraGroup] = (),
    image_groups: Sequence[str] = (),
    index_params: dict | None = None,
) -> tuple[str, str]:
    """Two config texts over `sources`: the build's, which syncs them under
    `DISK_FLOOR`, and the library's, which adds an `embed` per group, an
    `embed_images` for each of `image_groups`, and leaves out `data_root`, the applets and where its inputs are, which
    only whoever lays it down knows. Every group renders into the grid and
    search index, and every time-series source into the time-series
    index, by pattern, as the starter config writes them. `index_params` are
    the grid and search index's own."""
    blocks = [preamble, DISK_FLOOR]
    root_blocks = [preamble]
    for source in sources:
        dag, library = _source_blocks(source)
        blocks.append(dag)
        root_blocks.append(library)
    type_args = {s.id: s.type for s in sources}
    for extra in extra_groups:
        type_args[extra.id] = extra.type_arg
        blocks.append(extra.block)
        root_blocks.append(extra.block)
    groups = [s.id for s in sources] + [e.id for e in extra_groups]
    has_series = any(s.type in TIME_SERIES_TYPES for s in sources)
    grid_list = '"*/render_markdown"'
    grid_step = (
        step(
            "unified_grid_and_search_index",
            "unified_grid_and_search_index",
            run("unified_grid_and_search_index"),
            "pinned",
            "index",
        )
        + "\nconfig_entries = true"
        + (f"\nparams = {toml_value(index_params)}" if index_params else "")
    )
    blocks.append(
        f"""[[groups]]
id = "unified_grid_and_search_index"

{grid_step}
inputs = [{grid_list}]"""
    )
    # Declared here, so the app's config upgrade (which adds it to a
    # config without one) leaves this config as written.
    series_index = (
        f"""[[groups]]
id = "unified_time_series_index"
name = "Time Series Index"

{step("unified_time_series_index", "time_series_index", run("time_series_index"), "pinned", "index")}
inputs = ["*/render_time_series"]"""
        if has_series
        else ""
    )
    if series_index:
        blocks.append(series_index)
    root_blocks.append(
        f"""[[groups]]
id = "unified_grid_and_search_index"
name = "Grid and Search Index"

{grid_step}
inputs = [{grid_list}]"""
    )
    if series_index:
        root_blocks.append(series_index)
    for group in groups:
        functions = ["embed", "embed_images"] if group in image_groups else ["embed"]
        for function in functions:
            root_blocks.append(
                step(
                    group,
                    function,
                    run(function, type_args[group]),
                    "files",
                    "embedder",
                )
                + '\ninputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]'
            )
    return "\n\n".join(blocks) + "\n", "\n\n".join(root_blocks) + "\n"


def stage(
    workspace: Path, name: str, fixture: Path, as_name: str | None = None
) -> Path:
    """A copy of `fixture` at `inputs/<name>/`, returned relative to the
    workspace, which a step runs in, so a store that records the path holds
    no folder of the build's own. The copies are real, writable files, as
    a person's are: a sandbox's inputs are read-only links, and some
    readers follow none. A second call finds the copy the first made, as a
    re-sync would."""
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


def synthesize(
    step_bin: Path,
    name: str,
    type_str: str,
    fixture: Path,
    out: Path,
    env: dict[str, str],
    log: Callable[[list[str]], None] = lambda argv: None,
) -> None:
    """`datalib-step synthesize`: the HTTP answers the source's download
    would get, read from its fixture and written as playback tapes under
    `out`. A source with no synthesizer writes nothing."""
    out.mkdir(parents=True, exist_ok=True)
    params_file = out / f"synthesize-{name}.params.json"
    params_file.write_text(json.dumps({"fixture_path": str(fixture)}))
    argv = [
        str(step_bin),
        "synthesize",
        type_str,
        "--name",
        name,
        "--params-file",
        str(params_file),
        "--out",
        str(out),
    ]
    log(argv)
    subprocess.run(argv, check=True, env=env)


def step_bindir(workspace: Path, step_bin: Path) -> Path:
    """A directory holding `datalib-step`, for the runner's
    `--binary-dir`: a step's command names the program by its public name,
    and Bazel names the binary `datalib_step`."""
    bindir = workspace / "bindir"
    bindir.mkdir(exist_ok=True)
    link = bindir / "datalib-step"
    if not link.exists():
        link.symlink_to(step_bin)
    return bindir


# ── Curated stores ──────────────────────────────────────────────────


def config_entries(config_text: str) -> str:
    """`DATALIB_DAG_CONFIG_ENTRIES` for a config: what the runner hands a
    step whose entry says `config_entries = true`, its groups and steps."""
    config = tomllib.loads(config_text)
    groups = [
        {"id": g["id"], "name": g.get("name"), "type": g.get("type")}
        for g in config.get("groups", [])
    ]
    steps = [s["id"] for s in config.get("steps", [])]
    return json.dumps({"groups": groups, "steps": steps})


def curated_applets(applet_bin: str) -> str:
    """The contacts and Annotations apps as config entries: the tree places
    the labels under the Annotations app only when the config runs it."""
    return "".join(
        f'\n[[applets]]\nid = "{app}"\ncommand = "\'{applet_bin}\' {app}"\nnetwork = "none"\n'
        for app in ("datalib_contacts", "datalib_annotations")
    )


def curate(root: Path, state: Path, applet_bin: str, curate_fn: Callable) -> None:
    """Serve the applets that write `datalib_curated/` over `root` and call
    `curate_fn` with a client of their routes, as a person and an agent
    make their stores. On failure the applets' logs are printed."""
    from curated.curated_client import Applets, Served

    served = Served(str(root), str(state), applet_bin)
    try:
        curate_fn(Applets(str(state)))
    except BaseException:
        for name in sorted(os.listdir(state)):
            if name.endswith(".log"):
                print(f"--- {name}\n{(state / name).read_text()[-4000:]}", flush=True)
        raise
    finally:
        served.close()


def pack_curated(curated_dir: str, out_tar: str) -> None:
    """`curated_dir` as `datalib_curated/…`, each entry in name order with
    no owner or time of its own, so the archive says only what the stores
    hold."""

    def plain(info: tarfile.TarInfo) -> tarfile.TarInfo:
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = 0
        info.mode = 0o755 if info.isdir() else 0o644
        return info

    with tarfile.open(out_tar, "w") as tar:
        for dirpath, dirnames, filenames in os.walk(curated_dir):
            dirnames.sort()
            rel = os.path.relpath(dirpath, os.path.dirname(curated_dir))
            tar.add(dirpath, arcname=rel, recursive=False, filter=plain)
            for name in sorted(filenames):
                if name.endswith(".doltlite_db"):
                    tar.add(
                        os.path.join(dirpath, name),
                        arcname=os.path.join(rel, name),
                        filter=plain,
                    )


# ── The record of its first sync ────────────────────────────────────

# What a library keeps under `system/` of the sync it shipped after: each
# step's state and last run, and what each run reported, the items it
# counted among them. Everything else there is a running server's.
SYNC_RECORD = ("system/supervisor.sqlite", "system/runs/runs.sqlite")


def lay_models(given: Sequence[str], models: Path) -> None:
    """Link each pinned model file in `given` (the text model, and the
    image projector for a library that embeds pictures) into `models` at
    the `<repo>/<revision>/<file>` its output path ends with. Every
    `embed` and `embed_images` names its files from `--prepare`, and the
    runner checks they are in place before the step runs, even when there
    is nothing left to embed; with fetching off, these are the copies it
    finds."""
    for path in given:
        _, sep, relative = path.partition("embedding_models/models/")
        if not sep:
            raise SystemExit(f"not a pinned model's output: {path}")
        link = models / relative
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to(Path(path).resolve())


def sync_env(bin_dir: Path, scratch: Path, models: Sequence[str]) -> dict[str, str]:
    """The environment a sync of a laid-down library runs in: the shipped
    binaries first on `PATH`, a fingerprint cache under `scratch` handed
    down to the steps, and the pinned models laid under `scratch` with
    fetching off."""
    lay_models(models, scratch / "models")
    child_env = [os.environ.get("DATALIB_CHILD_ENV"), "DATALIB_CACHE_DIR"]
    return {
        **os.environ,
        "PATH": f"{bin_dir}:{os.environ.get('PATH', '')}",
        "DATALIB_CACHE_DIR": str(scratch / "fingerprint_cache"),
        "DATALIB_CHILD_ENV": ",".join(filter(None, child_env)),
        "DATALIB_MODELS_DIR": str(scratch / "models"),
        "DATALIB_MODELS_NO_FETCH": "1",
    }


def sync_and_keep_record(
    root: Path, bin_dir: Path, models: Sequence[str], now: str
) -> None:
    """Sync the finished library once under its own config, as a person's
    first sync would, and keep only its `SYNC_RECORD` under `system/`: the
    library then opens with every step's last run and the items it
    counted, and a person's first sync redoes nothing. The record's times
    are the build's, and its log names the folder the build synced in."""
    with tempfile.TemporaryDirectory() as tmp:
        argv = [str(bin_dir / "datalib-pipeline"), "sync", str(root)]
        proc = subprocess.run(
            [*argv, "--by", "library_build", "--now", now],
            env=sync_env(bin_dir, Path(tmp), models),
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise SystemExit(
                f"the library's sync exited {proc.returncode}:\n"
                f"{proc.stdout[-4000:]}\n{proc.stderr[-4000:]}"
            )
    # Each file whole, its write-ahead log folded in and its free pages,
    # which still hold what retention deleted, dropped.
    for rel in SYNC_RECORD:
        con = sqlite3.connect(root / rel)
        try:
            con.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            con.execute("VACUUM")
        finally:
            con.close()
    keep = {root / rel for rel in SYNC_RECORD}
    for path in sorted((root / "system").rglob("*"), reverse=True):
        if path in keep or any(k.is_relative_to(path) for k in keep):
            continue
        if path.is_dir() and not path.is_symlink():
            path.rmdir()
        else:
            path.unlink()


# ── The archive a library ships in ──────────────────────────────────


def is_lock(name: str) -> bool:
    """A lock file a store's writer held while the build ran
    (`<store>.lock`, `.<store>-lock`): a process's, not the library's."""
    return name.endswith(".doltlite_db.lock") or (
        name.startswith(".") and name.endswith(".doltlite_db-lock")
    )


def pack_library(root: str, out: str) -> None:
    """`root` as `<its name>.datalib/…`, the folder Finder opens with the
    app (datalib/tauri/README.md), zipped with no time or owner of its own,
    so the archive is the same bytes for the same stores; a zip opens on
    every platform. A symbolic link is not packed as a link, since Windows
    Explorer's unzip makes none: a link to a file is packed as a copy of
    the file, and a link to a folder, which no scan follows, is left out."""

    def entry(arcname: str, mode: int) -> zipfile.ZipInfo:
        info = zipfile.ZipInfo(arcname, date_time=ZIP_EPOCH)
        info.create_system = 3  # Unix, so an unzip there keeps the modes
        info.external_attr = mode << 16
        info.compress_type = zipfile.ZIP_DEFLATED
        return info

    top = os.path.basename(os.path.normpath(root)) + ".datalib"
    if top.endswith(".datalib.datalib"):
        raise SystemExit(f"{root}: pack_library adds `.datalib` itself")
    inside = os.path.realpath(root) + os.sep
    with zipfile.ZipFile(out, "w") as zf:
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames.sort()
            rel = os.path.normpath(os.path.join(top, os.path.relpath(dirpath, root)))
            zf.writestr(entry(rel + "/", stat.S_IFDIR | 0o755), b"")
            for name in sorted(filenames):
                if is_lock(name):
                    continue
                path = os.path.join(dirpath, name)
                if os.path.islink(path) and not os.path.realpath(path).startswith(
                    inside
                ):
                    raise SystemExit(f"a link out of the library: {path}")
                with open(path, "rb") as f:
                    data = f.read()
                zf.writestr(entry(f"{rel}/{name}", stat.S_IFREG | 0o644), data)
