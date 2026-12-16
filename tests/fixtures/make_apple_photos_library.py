#!/usr/bin/env python3
"""Generate a small, Apple-Photos-shaped `Photos.sqlite` fixture.

Run as a Bazel genrule
(`//datalib/backend/etl/providers/apple_photos:tng_library`, which
reaches this file across the package boundary); the output is a **plain
SQLite file** at `<bundle>.photoslibrary/database/Photos.sqlite`, the
one path inside a library the mirror opens.

Python rather than Rust for the reason `make_lightroom_catalog.py`
gives: every Rust binary in this tree links doltlite as its `sqlite3`,
and generating the input with stdlib `sqlite3` keeps the engine under
test out of the fixture.

The shapes are Core Data's, trimmed from a real library
(`LibrarySchemaVersion` 5001) to what the tests exercise:

  * `Z_PK INTEGER PRIMARY KEY` on every entity table — a rowid Photos
    renumbers on a library repair — beside `ZUUID`, which is indexed
    (`Z_Asset_byUuidIndex`) but **never declared UNIQUE**,
  * `Z_OPT`, Core Data's optimistic-locking counter, on every row,
  * a many-to-many join table (`Z_33ASSETS`) keyed on a pair of rowids,
  * Core Data's persistent history (`ACHANGE`, `ATRANSACTION`,
    `ATRANSACTIONSTRING`) and per-entity counters (`Z_PRIMARYKEY`),
    which change on every save,
  * an R-tree virtual table (`Z_RT_Asset_boundedByRect`) with its three
    shadow tables,
  * a table whose `ZUUID` is NULL in one row (`ZDETECTEDFACE`), so the
    stable-key check has something to refuse,
  * Core Data timestamps: seconds since 2001-01-01 as REAL,
  * what a photo's render reads (`apple_photos_render`): a caption, the
    camera, keywords through `Z_1KEYWORDS` (whose digits, like
    `Z_33ASSETS`'s, are Core Data's entity numbers), people through
    their faces, albums in a folder, a video and a photo in the trash,
  * the JPEGs Photos draws of a photo under `resources/derivatives/`
    (`datalib_apple_photos_derivatives`), which the photos applet and
    `embed_images` read: Library of Congress photographs (`loc_photos/`),
    each photo as Photos shows it and the small picture of its original,
    one photo with only the small one, and the video and the trashed
    photo with none.

Content is TNG-themed, per this repo's fixture convention.
"""

import os
import shutil
import sqlite3
import sys
from dataclasses import dataclass, field

# Trimmed from a real library's `sqlite_master`. Column order and the
# odd spellings (`Z_33ASSETS`, `Z_FOK_3ASSETS`) are Core Data's.
SCHEMA = [
    """
    CREATE TABLE ZASSET (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZFAVORITE INTEGER,
        ZHIDDEN INTEGER,
        ZKIND INTEGER,
        ZTRASHEDSTATE INTEGER,
        ZWIDTH INTEGER,
        ZHEIGHT INTEGER,
        ZADDITIONALATTRIBUTES INTEGER,
        ZDATECREATED TIMESTAMP,
        ZMODIFICATIONDATE TIMESTAMP,
        ZDURATION FLOAT,
        ZLATITUDE FLOAT,
        ZLONGITUDE FLOAT,
        ZDIRECTORY VARCHAR,
        ZFILENAME VARCHAR,
        ZUNIFORMTYPEIDENTIFIER VARCHAR,
        ZUUID VARCHAR
    )
    """,
    "CREATE INDEX Z_Asset_byUuidIndex ON ZASSET (ZUUID COLLATE BINARY ASC)",
    "CREATE INDEX ZASSET_ZADDITIONALATTRIBUTES_INDEX ON ZASSET (ZADDITIONALATTRIBUTES)",
    """
    CREATE TABLE ZADDITIONALASSETATTRIBUTES (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZASSET INTEGER,
        ZASSETDESCRIPTION INTEGER,
        ZORIGINALWIDTH INTEGER,
        ZORIGINALHEIGHT INTEGER,
        ZORIGINALFILENAME VARCHAR,
        ZTITLE VARCHAR,
        ZTIMEZONENAME VARCHAR,
        ZTIMEZONEOFFSET INTEGER
    )
    """,
    """
    CREATE TABLE ZASSETDESCRIPTION (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZASSETATTRIBUTES INTEGER,
        ZLONGDESCRIPTION VARCHAR
    )
    """,
    """
    CREATE TABLE ZEXTENDEDATTRIBUTES (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZISO INTEGER,
        ZASSET INTEGER,
        ZAPERTURE FLOAT,
        ZFOCALLENGTH FLOAT,
        ZSHUTTERSPEED FLOAT,
        ZCAMERAMAKE VARCHAR,
        ZCAMERAMODEL VARCHAR,
        ZLENSMODEL VARCHAR
    )
    """,
    """
    CREATE TABLE ZKEYWORD (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZTITLE VARCHAR,
        ZUUID VARCHAR
    )
    """,
    """
    CREATE TABLE Z_1KEYWORDS (
        Z_1ASSETATTRIBUTES INTEGER,
        Z_52KEYWORDS INTEGER,
        PRIMARY KEY (Z_1ASSETATTRIBUTES, Z_52KEYWORDS)
    )
    """,
    """
    CREATE TABLE ZPERSON (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZDISPLAYNAME VARCHAR,
        ZFULLNAME VARCHAR,
        ZPERSONUUID VARCHAR
    )
    """,
    """
    CREATE TABLE ZGENERICALBUM (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZKIND INTEGER,
        ZTRASHEDSTATE INTEGER,
        ZPARENTFOLDER INTEGER,
        ZCREATIONDATE TIMESTAMP,
        ZTITLE VARCHAR,
        ZUUID VARCHAR
    )
    """,
    "CREATE INDEX Z_GenericAlbum_byUuidIndex ON ZGENERICALBUM (ZUUID COLLATE BINARY ASC)",
    """
    CREATE TABLE Z_33ASSETS (
        Z_33ALBUMS INTEGER,
        Z_3ASSETS INTEGER,
        Z_FOK_3ASSETS INTEGER,
        PRIMARY KEY (Z_33ALBUMS, Z_3ASSETS)
    )
    """,
    # `ZUUID` here is nullable in practice: a face Photos has detected
    # but not yet assigned gets one later.
    """
    CREATE TABLE ZDETECTEDFACE (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZASSETFORFACE INTEGER,
        ZPERSONFORFACE INTEGER,
        ZCENTERX FLOAT,
        ZCENTERY FLOAT,
        ZSIZE FLOAT,
        ZUUID VARCHAR
    )
    """,
    # Core Data's persistent history and per-entity bookkeeping.
    """
    CREATE TABLE ACHANGE (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZCHANGETYPE INTEGER,
        ZENTITY INTEGER,
        ZENTITYPK INTEGER,
        ZTRANSACTIONID INTEGER,
        ZCOLUMNS BLOB
    )
    """,
    """
    CREATE TABLE ATRANSACTION (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZAUTHORTS INTEGER,
        ZTIMESTAMP FLOAT,
        ZAUTHOR VARCHAR,
        ZQUERYGEN BLOB
    )
    """,
    """
    CREATE TABLE ATRANSACTIONSTRING (
        Z_PK INTEGER PRIMARY KEY,
        Z_ENT INTEGER,
        Z_OPT INTEGER,
        ZNAME VARCHAR
    )
    """,
    "CREATE UNIQUE INDEX Z_TRANSACTIONSTRING_UNIQUE_NAME ON ATRANSACTIONSTRING (ZNAME)",
    "CREATE TABLE Z_PRIMARYKEY (Z_ENT INTEGER PRIMARY KEY, Z_NAME VARCHAR, Z_SUPER INTEGER, Z_MAX INTEGER)",
    "CREATE TABLE Z_METADATA (Z_VERSION INTEGER PRIMARY KEY, Z_UUID VARCHAR(255), Z_PLIST BLOB)",
    "CREATE TABLE Z_MODELCACHE (Z_CONTENT BLOB)",
    # The geo index over ZASSET's lat/lon: an R-tree, whose rows live in
    # three shadow tables the mirror must not copy.
    """
    CREATE VIRTUAL TABLE Z_RT_Asset_boundedByRect USING RTREE (
        Z_PK INTEGER PRIMARY KEY,
        ZLATITUDE_MIN FLOAT, ZLATITUDE_MAX FLOAT,
        ZLONGITUDE_MIN FLOAT, ZLONGITUDE_MAX FLOAT
    )
    """,
    # A counter-maintaining trigger of the kind Photos keeps, which the
    # mirror must skip rather than replay.
    """
    CREATE TRIGGER ZT_ZASSET_TOUCH AFTER UPDATE OF ZFAVORITE ON ZASSET
    BEGIN
        UPDATE ZASSET SET Z_OPT = Z_OPT + 1 WHERE Z_PK = OLD.Z_PK;
    END
    """,
]

# 2364-03-09T00:55:00Z as seconds since the Core Data epoch, 2001-01-01.
CORE_DATA_EPOCH = 978307200
T0 = 12_439_270_500 - CORE_DATA_EPOCH

# Two photos older than standard time, scanned from prints whose EXIF has
# a date and no offset. Photos then takes the zone from the GPS position
# and that zone's offset on that date from the tz database (#2346):
# San Francisco in August 1893 was on -08:00, not today's summer -07:00;
# Paris, and so La Barre, kept its mean solar time, +00:09:21, until 1911.
# Each was taken at noon on its own clock.
TIMES_ARROW = -3_388_536_000  # 1893-08-15T20:00:00Z
CHATEAU_PICARD = -3_489_739_761  # 1890-06-01T11:50:39Z

# Asset Z_PK → (ZTIMEZONENAME, ZTIMEZONEOFFSET); every other asset was
# taken on the clock in America/Los_Angeles, in summer.
ZONES = {
    7: ("America/Los_Angeles", -28_800),
    8: ("Europe/Paris", 561),
}

# (Z_PK, ZUUID, ZFAVORITE, w, h, created, lat, lon, filename, title), each
# photo's size the shape of its picture in PICTURES below;
# then the video and the trashed photo, in VIDEOS and TRASHED.
ASSETS = [
    (
        1,
        "1A2B3C4D-0001-4000-8000-000000000001",
        1,
        6000,
        4000,
        T0,
        37.8,
        -122.4,
        "IMG_0011.jpeg",
        "Picard, ready room",
    ),
    (
        2,
        "1A2B3C4D-0002-4000-8000-000000000002",
        0,
        4000,
        6000,
        T0 + 1590,
        37.8,
        -122.4,
        "IMG_0012.jpeg",
        "Data at ops",
    ),
    (
        3,
        "1A2B3C4D-0003-4000-8000-000000000003",
        0,
        4032,
        3024,
        T0 + 125_231,
        -180.0,
        -180.0,
        "IMG_0013.heic",
        "Troi, Ten Forward",
    ),
    (
        4,
        "1A2B3C4D-0004-4000-8000-000000000004",
        1,
        4000,
        5000,
        T0 + 161_100,
        -180.0,
        -180.0,
        "IMG_0014.jpeg",
        "Worf, tactical",
    ),
    (
        5,
        "1A2B3C4D-0005-4000-8000-000000000005",
        0,
        1920,
        1080,
        T0 + 200_000,
        -180.0,
        -180.0,
        "MOV_0015.mov",
        "Holodeck, Dixon Hill",
    ),
    (
        7,
        "1A2B3C4D-0007-4000-8000-000000000007",
        0,
        2000,
        3000,
        TIMES_ARROW,
        37.8,
        -122.4,
        "IMG_0017.jpeg",
        "Data, San Francisco, 1893",
    ),
    (
        8,
        "1A2B3C4D-0008-4000-8000-000000000008",
        0,
        3000,
        2000,
        CHATEAU_PICARD,
        47.18,
        5.53,
        "IMG_0018.jpeg",
        "Château Picard, La Barre, 1890",
    ),
    (
        6,
        "1A2B3C4D-0006-4000-8000-000000000006",
        0,
        6000,
        4000,
        T0 + 210_000,
        -180.0,
        -180.0,
        "IMG_0016.jpeg",
        "Out of focus",
    ),
]

# Asset Z_PK → its length in seconds; ZKIND 1 is a video.
VIDEOS = {5: 42.5}
# Assets in Recently Deleted (ZTRASHEDSTATE 1).
TRASHED = {6}

# (description Z_PK, asset Z_PK, caption)
CAPTIONS = [
    (201, 1, "The captain's ready room, before the briefing."),
    (202, 4, "Tactical, during the red alert."),
]

# (Z_PK, asset Z_PK, iso, aperture, focal length, shutter seconds, make, model, lens)
EXIF = [
    (301, 1, 400, 2.8, 35.0, 0.008, "Starfleet", "Tricorder Mk VII", "35mm f/1.4"),
]

# (Z_PK, ZTITLE, ZUUID)
KEYWORDS = [
    (401, "Bridge", "B1C2D3E4-0401-4000-8000-000000000401"),
    (402, "Red alert", "B1C2D3E4-0402-4000-8000-000000000402"),
]
# (asset Z_PK, keyword Z_PK); the join is on the asset's attributes row.
ASSET_KEYWORDS = [(1, 401), (2, 401), (4, 401), (4, 402)]

# (Z_PK, ZDISPLAYNAME, ZFULLNAME, ZPERSONUUID); the last one Photos has
# grouped faces into but nobody has named.
PEOPLE = [
    (81, "Jean-Luc", "Jean-Luc Picard", "C1D2E3F4-0081-4000-8000-000000000081"),
    (82, "Data", "Data", "C1D2E3F4-0082-4000-8000-000000000082"),
    (83, "", "", "C1D2E3F4-0083-4000-8000-000000000083"),
]

# (Z_PK, ZUUID, ZKIND, ZPARENTFOLDER, ZTITLE); kind 2 is a user album,
# 4000 a folder, 3999 the untitled folder at the top of the album list and
# 1506 an import, which Photos does not list among the albums.
ALBUMS = [
    (50, "A1B2C3D4-0050-4000-8000-000000000050", 3999, None, None),
    (51, "A1B2C3D4-0051-4000-8000-000000000051", 2, 50, "Bridge crew"),
    (52, "A1B2C3D4-0052-4000-8000-000000000052", 2, 53, "Ten Forward"),
    (53, "A1B2C3D4-0053-4000-8000-000000000053", 4000, 50, "Off duty"),
    (54, "A1B2C3D4-0054-4000-8000-000000000054", 4000, 50, "Away missions"),
    (55, "A1B2C3D4-0055-4000-8000-000000000055", 1506, None, None),
]

# (album Z_PK, asset Z_PK, sort key)
ALBUM_ASSETS = [
    (51, 1, 1024),
    (51, 2, 2048),
    (51, 4, 3072),
    (52, 3, 1024),
    (52, 5, 2048),
    (55, 1, 1024),
]

# (Z_PK, asset Z_PK, person Z_PK, cx, cy, size, ZUUID) — the last one
# Photos has not yet given a uuid, and its person has no name.
FACES = [
    (71, 1, 81, 0.41, 0.33, 0.12, "F1E2D3C4-0071-4000-8000-000000000071"),
    (72, 2, 82, 0.52, 0.30, 0.10, "F1E2D3C4-0072-4000-8000-000000000072"),
    (73, 3, 83, 0.48, 0.29, 0.08, None),
]

# The pictures Photos drew, which are photographs from the Library of
# Congress beside this file (loc_photos/README.md credits each), keyed by
# asset Z_PK. Each is drawn as the photo Photos shows and as the small
# picture of its original, but Data's at ops only as the small one, and
# the trashed photo and the video not at all.
LOC_PHOTOS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "loc_photos")
PICTURES = {
    1: "2017657484.jpg",
    2: "2018645157.jpg",
    3: "2002735757.jpg",
    4: "2015650821.jpg",
    7: "2015651520.jpg",
    8: "2017659780.jpg",
}
ONLY_SMALL = {2}


@dataclass
class Library:
    """What a Photos library holds, in the shapes the tables above take:
    `ASSETS`, `CAPTIONS` and the rest. `pictures` maps an asset's Z_PK to
    the JPEG Photos drew of it; `zones` an asset's to its clock, and every
    other asset is on `default_zone`. `primary_keys` is Core Data's
    `Z_PRIMARYKEY`: (entity, name, the highest Z_PK given)."""

    t0: float
    assets: list
    pictures: dict
    default_zone: tuple = ("America/Los_Angeles", -25_200)
    zones: dict = field(default_factory=dict)
    videos: dict = field(default_factory=dict)
    trashed: set = field(default_factory=set)
    only_small: set = field(default_factory=set)
    captions: list = field(default_factory=list)
    exif: list = field(default_factory=list)
    keywords: list = field(default_factory=list)
    asset_keywords: list = field(default_factory=list)
    people: list = field(default_factory=list)
    albums: list = field(default_factory=list)
    album_assets: list = field(default_factory=list)
    faces: list = field(default_factory=list)
    primary_keys: list = field(default_factory=list)


TNG = Library(
    t0=T0,
    assets=ASSETS,
    pictures={pk: os.path.join(LOC_PHOTOS, name) for pk, name in PICTURES.items()},
    zones=ZONES,
    videos=VIDEOS,
    trashed=TRASHED,
    only_small=ONLY_SMALL,
    captions=CAPTIONS,
    exif=EXIF,
    keywords=KEYWORDS,
    asset_keywords=ASSET_KEYWORDS,
    people=PEOPLE,
    albums=ALBUMS,
    album_assets=ALBUM_ASSETS,
    faces=FACES,
    primary_keys=[
        (1, "AdditionalAssetAttributes", 104),
        (3, "Asset", 6),
        (23, "DetectedFace", 73),
        (32, "GenericAlbum", 55),
    ],
)


def derivatives(lib: Library = TNG) -> list[tuple[str, str]]:
    """Each picture's path under `resources/derivatives/` and the file it
    copies: `<dir>/<uuid>_1_105_c.jpeg` as Photos shows the photo, and
    `masters/<dir>/<uuid>_4_5005_c.jpeg`, the small one of its original."""
    uuids = {pk: uuid for pk, uuid, *_ in lib.assets}
    out = []
    for pk, picture in sorted(lib.pictures.items()):
        uuid = uuids[pk]
        if pk not in lib.only_small:
            out.append((f"{uuid[0]}/{uuid}_1_105_c.jpeg", picture))
        out.append((f"masters/{uuid[0]}/{uuid}_4_5005_c.jpeg", picture))
    return out


def write_derivatives(bundle: str, lib: Library) -> None:
    for path, picture in derivatives(lib):
        out = os.path.join(bundle, "resources", "derivatives", path)
        os.makedirs(os.path.dirname(out), exist_ok=True)
        shutil.copyfile(picture, out)


def main(out_path: str, lib: Library = TNG) -> None:
    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    write_derivatives(os.path.dirname(os.path.dirname(out_path)), lib)
    con = sqlite3.connect(out_path)
    try:
        for stmt in SCHEMA:
            con.execute(stmt)

        for pk, uuid, fav, w, h, created, lat, lon, filename, title in lib.assets:
            ext = filename.rsplit(".", 1)[1]
            con.execute(
                "INSERT INTO ZASSET (Z_PK, Z_ENT, Z_OPT, ZFAVORITE, ZHIDDEN, ZKIND, "
                " ZTRASHEDSTATE, ZWIDTH, ZHEIGHT, ZADDITIONALATTRIBUTES, ZDATECREATED, "
                " ZMODIFICATIONDATE, ZDURATION, ZLATITUDE, ZLONGITUDE, ZDIRECTORY, "
                " ZFILENAME, ZUNIFORMTYPEIDENTIFIER, ZUUID) "
                "VALUES (?,3,1,?,0,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (
                    pk,
                    fav,
                    1 if pk in lib.videos else 0,
                    1 if pk in lib.trashed else 0,
                    w,
                    h,
                    pk + 100,
                    float(created),
                    # Last changed when it was made, or, for a print
                    # scanned long after, when it came into the library.
                    float(max(created, lib.t0)),
                    lib.videos.get(pk, 0.0),
                    lat,
                    lon,
                    uuid[0],
                    f"{uuid}.{ext}",
                    {"heic": "public.heic", "mov": "com.apple.quicktime-movie"}.get(
                        ext, "public.jpeg"
                    ),
                    uuid,
                ),
            )
            description = next((d for d, a, _ in lib.captions if a == pk), None)
            con.execute(
                "INSERT INTO ZADDITIONALASSETATTRIBUTES (Z_PK, Z_ENT, Z_OPT, ZASSET, "
                " ZASSETDESCRIPTION, ZORIGINALWIDTH, ZORIGINALHEIGHT, ZORIGINALFILENAME, "
                " ZTITLE, ZTIMEZONENAME, ZTIMEZONEOFFSET) "
                "VALUES (?,1,1,?,?,?,?,?,?,?,?)",
                (
                    pk + 100,
                    pk,
                    description,
                    w,
                    h,
                    filename,
                    title,
                    *lib.zones.get(pk, lib.default_zone),
                ),
            )
            if lat > -180.0:
                con.execute(
                    "INSERT INTO Z_RT_Asset_boundedByRect VALUES (?,?,?,?,?)",
                    (pk, lat, lat, lon, lon),
                )
        con.executemany(
            "INSERT INTO ZASSETDESCRIPTION (Z_PK, Z_ENT, Z_OPT, ZASSETATTRIBUTES, "
            " ZLONGDESCRIPTION) VALUES (?,2,1,?,?)",
            [(pk, asset + 100, text) for pk, asset, text in lib.captions],
        )
        con.executemany(
            "INSERT INTO ZEXTENDEDATTRIBUTES (Z_PK, Z_ENT, Z_OPT, ZASSET, ZISO, ZAPERTURE, "
            " ZFOCALLENGTH, ZSHUTTERSPEED, ZCAMERAMAKE, ZCAMERAMODEL, ZLENSMODEL) "
            "VALUES (?,30,1,?,?,?,?,?,?,?,?)",
            lib.exif,
        )
        con.executemany(
            "INSERT INTO ZKEYWORD (Z_PK, Z_ENT, Z_OPT, ZTITLE, ZUUID) VALUES (?,52,1,?,?)",
            lib.keywords,
        )
        con.executemany(
            "INSERT INTO Z_1KEYWORDS (Z_1ASSETATTRIBUTES, Z_52KEYWORDS) VALUES (?,?)",
            [(asset + 100, keyword) for asset, keyword in lib.asset_keywords],
        )
        con.executemany(
            "INSERT INTO ZPERSON (Z_PK, Z_ENT, Z_OPT, ZDISPLAYNAME, ZFULLNAME, ZPERSONUUID) "
            "VALUES (?,59,1,?,?,?)",
            lib.people,
        )
        con.executemany(
            "INSERT INTO ZGENERICALBUM (Z_PK, Z_ENT, Z_OPT, ZKIND, ZTRASHEDSTATE, "
            " ZPARENTFOLDER, ZCREATIONDATE, ZTITLE, ZUUID) VALUES (?,32,1,?,0,?,?,?,?)",
            [
                (pk, kind, parent, float(lib.t0), title, uuid)
                for pk, uuid, kind, parent, title in lib.albums
            ],
        )
        con.executemany(
            "INSERT INTO Z_33ASSETS (Z_33ALBUMS, Z_3ASSETS, Z_FOK_3ASSETS) VALUES (?,?,?)",
            lib.album_assets,
        )
        con.executemany(
            "INSERT INTO ZDETECTEDFACE (Z_PK, Z_ENT, Z_OPT, ZASSETFORFACE, "
            " ZPERSONFORFACE, ZCENTERX, ZCENTERY, ZSIZE, ZUUID) VALUES (?,23,1,?,?,?,?,?,?)",
            lib.faces,
        )

        # The bookkeeping a real library never stops writing.
        con.executemany(
            "INSERT INTO Z_PRIMARYKEY (Z_ENT, Z_NAME, Z_SUPER, Z_MAX) VALUES (?,?,0,?)",
            lib.primary_keys,
        )
        con.execute(
            "INSERT INTO Z_METADATA (Z_VERSION, Z_UUID, Z_PLIST) VALUES (1, ?, ?)",
            ("9E8D7C6B-5A49-4000-8000-00000000BEEF", b"bplist00"),
        )
        con.execute("INSERT INTO Z_MODELCACHE (Z_CONTENT) VALUES (?)", (b"\x00model",))
        con.executemany(
            "INSERT INTO ATRANSACTIONSTRING (Z_PK, Z_ENT, Z_OPT, ZNAME) VALUES (?,1,1,?)",
            [(1, "com.apple.Photos"), (2, "com.apple.photoanalysisd")],
        )
        con.executemany(
            "INSERT INTO ATRANSACTION (Z_PK, Z_ENT, Z_OPT, ZAUTHORTS, ZTIMESTAMP, ZAUTHOR, "
            " ZQUERYGEN) VALUES (?,2,1,?,?,?,NULL)",
            [(i, 1 + i % 2, float(lib.t0 + i), "import") for i in range(1, 6)],
        )
        con.executemany(
            "INSERT INTO ACHANGE (Z_PK, Z_ENT, Z_OPT, ZCHANGETYPE, ZENTITY, ZENTITYPK, "
            " ZTRANSACTIONID, ZCOLUMNS) VALUES (?,3,1,0,3,?,?,NULL)",
            [(i, (i % 4) + 1, (i % 5) + 1) for i in range(1, 21)],
        )
        con.commit()
    finally:
        con.close()


if __name__ == "__main__":
    main(sys.argv[1])
