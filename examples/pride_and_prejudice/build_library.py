"""Build the Pride and Prejudice library: Elizabeth Bennet's sources,
written from the story (`make_inputs.py`), synced by the real runner and
step program, curated through the contacts and Annotations apps' routes
(`curate.py`), and left as a folder a person opens with the app, or a zip
of it. The steps it shares with the TNG corpus are
`tests/fixtures/library_builder.py`'s.

    build_library.py <out_dir> <datalib-pipeline> <datalib-step>
        <whatsapp-make-fixture> <datalib-applet>

`<out_dir>` must not exist. The library holds no record of the sync: the
first sync in the app runs every step. Its search by meaning holds no
vectors yet; `pack_library.py` files them, embedded by their own Bazel
action, before it zips the library.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).absolute().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[1] / "tests" / "fixtures"))
import curate
import make_inputs
from library_builder import (
    Source,
    config_texts,
    curated_applets,
    stage,
    step_bindir,
    synthesize,
)
from library_builder import curate as serve_and_curate
from picture_vectors import IMAGE_GROUPS
from pictures import read_drawn
from story import SOURCE_OF_KIND, load
from sync_drivers import PROGRAM_AND_LOCKS, CliDriver

# The fixture key `whatsapp-make-fixture` encrypts with: 64 zeros, a
# public constant, as the TNG corpus's.
WHATSAPP_KEY = "0" * 64

# What the app calls each source, by its id.
NAMES = {
    "letters": "Letters",
    "texts": "Texts",
    "whatsapp": "WhatsApp",
    "photos": "Photos",
    "calendar": "Calendar",
    "address_book": "Address Book",
    "novel": "The Novel",
    "making_of": "How It Was Made",
    "places": "Google Maps",
    "walks": "Walks",
    "tracks": "GPS Tracks",
    "drive": "Google Drive",
}

HEADER = """\
# Pride and Prejudice, as Elizabeth Bennet's library: her letters, texts,
# photographs, walks, GPS tracks, calendar, address book and places on
# Google Maps, 1811-1813. Made up from Jane Austen's novel by examples/pride_and_prejudice/ in the Datalib
# repository. Open this folder with the app. No `data_root`: it is this
# file's folder. The sources that read files read their copies under
# inputs/; WhatsApp and the walks keep what their raw stores hold
# (`common.download = false`), since what they download from is a
# recording only the build can replay.

"""

APPLETS = """
[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
network = "any"

[[applets]]
group = "unified_time_series_index"
id = "unified_time_series_index"
command = "datalib-applet unified_time_series_index"
network = "none"

[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_contacts"
command = "datalib-applet datalib_contacts"
network = "none"

[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_annotations"
command = "datalib-applet datalib_annotations"
network = "none"

[[applets]]
id = "photos"
command = "datalib-applet photos"
network = "none"
"""

# Search finds someone a record names by handle alone under the name of the
# contact they are linked to. No source here names anyone so today.
INDEX_PARAMS = {"resolve_names": "contact_or_source"}

# What the build leaves under the root that a library has no use for.
BUILD_ONLY = (
    "bindir",
    "dag.toml",
    "fingerprint_cache",
    "playback",
    "sql_census",
    "system",
    "datalib_curated/.applet-state",
)


def sources(
    story, paths: dict[str, Path], walks_since: str, workspace: Path
) -> list[Source]:
    me = story.people[story.me]
    letters = stage(workspace, "letters", paths["letters"])
    address_book = stage(workspace, "address_book", paths["address_book"])
    calendar = stage(workspace, "calendar", paths["calendar"].parent)
    texts = stage(workspace, "texts", paths["texts"].parent)
    photos = stage(workspace, "photos", paths["photos"])
    whatsapp = Path("inputs") / "whatsapp" / "WhatsApp"
    novel = stage(workspace, "novel", paths["novel"])
    making_of = stage(workspace, "making_of", paths["pictures"])
    places = stage(workspace, "places", paths["places"])
    tracks = stage(workspace, "tracks", paths["tracks"])
    # A note is modified when its file is. The note on the pictures last
    # changed when the last of them was drawn, which its copy's file would
    # otherwise put at this build. The novel's volumes are dated by the
    # `published:` in their properties. The zip gives every file ZIP_EPOCH
    # in the unzipping machine's zone, and a sync that finds a note's
    # bytes unchanged keeps the date it stored.
    pictures_drawn = max(read_drawn().values(), default=None)
    if pictures_drawn:
        at = pictures_drawn.timestamp()
        for note in (workspace / making_of).rglob("*.md"):
            os.utime(note, (at, at))
    kept = {"common": {"download": False}}

    def same(params: dict) -> tuple[dict, dict]:
        return params, params

    out = []
    for sid, type_str, (params, library), render in [
        (
            "letters",
            "email",
            same(
                {
                    "mbox": {
                        "path": str(letters),
                        "account_id": me.first_email,
                        "display_name": me.name,
                        "email_address": me.first_email,
                        "is_personal": True,
                    }
                }
            ),
            None,
        ),
        (
            "texts",
            "apple_messages",
            same({"messages": {"path": str(texts / "chat.db")}}),
            None,
        ),
        (
            "whatsapp",
            "whatsapp",
            (
                {
                    "backup": {
                        "path": str(whatsapp),
                        "key_env_var": "WHATSAPP_BACKUP_DECRYPTION_KEY",
                    }
                },
                {
                    "backup": {
                        "path": str(whatsapp),
                        "key_env_var": "WHATSAPP_BACKUP_DECRYPTION_KEY",
                    },
                    **kept,
                },
            ),
            None,
        ),
        (
            "photos",
            "apple_photos",
            same({"library": {"path": str(photos)}}),
            {"library_path": str(photos)},
        ),
        ("calendar", "calendar", same({"ics": {"path": str(calendar)}}), None),
        ("address_book", "contacts", same({"vcf": {"path": str(address_book)}}), None),
        ("novel", "markdown", same({"fswalk": {"path": str(novel)}}), None),
        ("making_of", "markdown", same({"fswalk": {"path": str(making_of)}}), None),
        (
            "places",
            "google_takeout",
            same(
                {
                    "export": {
                        "path": str(places),
                        "maps_reviews": True,
                        "maps_saved_places": True,
                        "maps_saved_lists": True,
                    }
                }
            ),
            None,
        ),
        (
            "walks",
            "garmin",
            (
                {"api": {"since": walks_since}},
                {"api": {"since": walks_since}, **kept},
            ),
            None,
        ),
        ("tracks", "gpx", same({"fswalk": {"path": str(tracks)}}), None),
        (
            "drive",
            "google_drive",
            ({"api": {}}, {"api": {}, **kept}),
            None,
        ),
    ]:
        out.append(Source(sid, type_str, params, library, render, NAMES[sid]))
    return out


def lay_whatsapp(maker: Path, spec: Path, pictures: Path, workspace: Path) -> None:
    """The family's backup under `inputs/whatsapp/`, encrypted by the same
    tool as the TNG corpus's, with each picture in place of the filler the
    tool writes."""
    out = workspace / "inputs" / "whatsapp"
    out.mkdir(parents=True, exist_ok=True)
    subprocess.run([str(maker), str(spec), str(out)], check=True)
    for rel, picture in json.loads(pictures.read_text()).items():
        shutil.copyfile(picture, out / "WhatsApp" / "Media" / rel)


def main(
    out_dir: str,
    dag_bin: str,
    step_bin: str,
    whatsapp_maker: str,
    applet_bin: str,
) -> int:
    # Absolute, since steps run in the library's folder and a Bazel
    # action names its tools relative to the execroot.
    dag_bin, step_bin, whatsapp_maker, applet_bin = (
        os.path.abspath(p) for p in (dag_bin, step_bin, whatsapp_maker, applet_bin)
    )
    story = load()
    workspace = Path(out_dir).absolute()
    if workspace.exists():
        raise SystemExit(f"{workspace} is already there")
    workspace.mkdir(parents=True)
    now = story.now.isoformat()
    work = Path(tempfile.mkdtemp(prefix="pride_and_prejudice."))
    try:
        paths = make_inputs.write_all(story, work / "written")
        walks_since = json.loads(paths["walks"].read_text())["since"]
        lay_whatsapp(
            Path(whatsapp_maker),
            paths["whatsapp"],
            work / "written" / "whatsapp_pictures.json",
            workspace,
        )
        built = sources(story, paths, walks_since, workspace)
        missing = {sid for sid, _ in SOURCE_OF_KIND.values()} - {b.id for b in built}
        if missing:
            raise SystemExit(
                f"no source is {', '.join(sorted(missing))}, which story.SOURCE_OF_KIND names"
            )
        env = {
            **os.environ,
            "DATALIB_CACHE_DIR": str(workspace / "fingerprint_cache"),
            "DATALIB_MODELS_NO_FETCH": "1",
            "DATALIB_HTTP_PLAYBACK": str(workspace / "playback"),
            "WHATSAPP_BACKUP_DECRYPTION_KEY": WHATSAPP_KEY,
            "DATALIB_CHILD_ENV": ",".join(
                filter(
                    None,
                    [
                        os.environ.get("DATALIB_CHILD_ENV"),
                        "DATALIB_CACHE_DIR,DATALIB_HTTP_PLAYBACK",
                    ],
                )
            ),
        }
        for sid, type_str in (("walks", "garmin"), ("drive", "google_drive")):
            synthesize(
                Path(step_bin),
                sid,
                type_str,
                paths[sid],
                workspace / "playback",
                {**env, "DATALIB_DAG_DATA_ROOT": str(workspace)},
            )
        dag_text, _ = config_texts(PROGRAM_AND_LOCKS, built, (), IMAGE_GROUPS)
        by_contact_text, library_text = config_texts(
            PROGRAM_AND_LOCKS, built, (), IMAGE_GROUPS, INDEX_PARAMS
        )
        driver = CliDriver(
            Path(dag_bin), workspace, step_bindir(workspace, Path(step_bin)), now, env
        )
        driver.build_config([dag_text])
        driver.sync()

        # The curated stores, made through the applets' routes over the
        # library as it will be opened.
        (workspace / "config.toml").write_text(
            f"data_root = {json.dumps(str(workspace))}\n\n"
            + library_text
            + f'\n[[applets]]\ngroup = "unified_grid_and_search_index"\nid = "unified_grid_and_search_index"\ncommand = "\'{applet_bin}\' unified_grid_and_search_index"\nnetwork = "any"\n'
            + curated_applets(applet_bin)
        )
        serve_and_curate(
            workspace, work / "applets", applet_bin, lambda a: curate.curate(a, story)
        )
        # The index again, now that there are contacts to name people by.
        driver.build_config([by_contact_text])
        driver.sync()

        for rel in BUILD_ONLY:
            path = workspace / rel
            if path.is_dir():
                shutil.rmtree(path)
            elif path.exists():
                path.unlink()
        (workspace / "config.toml").write_text(HEADER + library_text + APPLETS)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(workspace)
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
