#!/usr/bin/env python3
"""Refuse an `:ingested_tng` whose stores break a rule every store keeps.

Each rule is about the bytes at rest: what a column is declared as, what
its values are, and what its name says it holds. A rule here holds in
every store the TNG library has, so a source that breaks it fails the
fixture by name instead of adding one more spelling of a thing.

A source that mirrors a SQLite file (`etl/sqlite_mirror/`) keeps each
upstream table as upstream declared it; only the tables Datalib adds to
its store are held to these rules.

Args (positional):
    1: the doltlite shell (stock sqlite3 cannot open a doltlite store)
    2: the synced data root
    3: its `config_body.toml`, which says each source's type
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tomllib
import uuid
from dataclasses import dataclass
from pathlib import Path

DECLARED_TYPES = {"TEXT", "INTEGER", "REAL", "BLOB"}

# The source types whose stores hold upstream's own tables, as upstream
# declared them.
MIRROR_TYPES = {"apple_messages", "apple_photos", "beeper", "lightroom", "whatsapp"}

# The tables Datalib adds to a mirror's store, beside every store's own
# (`problems`, `_datalib_meta`, the sync tables and the sidecars).
MIRRORS_OWN_TABLES = {
    "beeper_media_files",
    "lightroom_snapshots",
    "wa_db_contacts",
    "wa_media_files",
}
EVERY_STORES_TABLES = {"_datalib_meta", "problems", "sync_runs", "sync_scope_state"}

# Columns named as upstream names them, each a stamp in upstream's own
# spelling: Slack's `thread_ts` is a message's `ts`, which Slack uses as
# its id.
UPSTREAM_NAMES = {("messages", "thread_ts"), ("involving", "thread_ts")}

# Columns named `*_uuid` that hold something else, each with why. Empty,
# and it should stay that way: a column that holds another kind of key
# is named for that.
NOT_UUIDS: set[tuple[str, str]] = set()

# A byte count is `<what>_bytes`, or `size_bytes` when it is the size of
# the record itself. These are the names a byte count used to go by.
SIZE_NAMES = re.compile(r"^(size|byte_len|byte_size|.*_byte_size|total_byte_size)$")

# Byte counts still named otherwise, each with why. `datalib_nodes.byte_size`
# is also the grid's column id, which saved sorts and layouts name
# (`byte_size:desc`), so renaming it needs an alias for those first.
# `remote_media.byte_size` is what the server's retired proxy fetched:
# nothing writes it, and a later release deletes it.
OLD_SIZE_NAMES = {("datalib_nodes", "byte_size"), ("remote_media", "byte_size")}


@dataclass(frozen=True)
class Column:
    table: str
    name: str
    declared: str


def query(doltlite: Path, store: Path, sql: str) -> list[dict]:
    out = subprocess.run(
        [str(doltlite), "-readonly", "-json", str(store), sql],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    return json.loads(out) if out else []


def stores(root: Path) -> list[Path]:
    """Every store Datalib wrote under `root`; not the inputs it read."""
    return sorted(
        p
        for p in root.rglob("*")
        if p.is_file()
        and p.suffix in {".doltlite_db", ".sqlite"}
        and "inputs" not in p.relative_to(root).parts
    )


def is_raw(store: Path) -> bool:
    return store.name == "entities.doltlite_db" and store.parent.name == "ingest"


def columns(doltlite: Path, store: Path) -> list[Column]:
    """Every column of the tables Datalib declares: not SQLite's own, and not
    a virtual table's (FTS5's) or the shadow tables it makes for itself."""
    virtual = [
        r["name"]
        for r in query(
            doltlite,
            store,
            "SELECT name FROM sqlite_master WHERE type = 'table' "
            "AND sql LIKE 'CREATE VIRTUAL TABLE%'",
        )
    ]
    return [
        Column(r["t"], r["c"], r["ty"])
        for r in query(
            doltlite,
            store,
            "SELECT m.name AS t, p.name AS c, p.type AS ty FROM sqlite_master m, "
            "pragma_table_xinfo(m.name) p WHERE m.type = 'table' "
            "AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY 1, p.cid",
        )
        if not any(r["t"] == v or r["t"].startswith(f"{v}_") for v in virtual)
    ]


def other_types(cols: list[Column]) -> list[str]:
    return [
        f"{c.table}.{c.name} is declared {c.declared or '(no type)'}"
        for c in cols
        if c.declared not in DECLARED_TYPES
    ]


def misnamed(cols: list[Column]) -> list[str]:
    out = []
    for c in cols:
        if SIZE_NAMES.match(c.name) and (c.table, c.name) not in OLD_SIZE_NAMES:
            out.append(f"{c.table}.{c.name} is a byte count named other than *_bytes")
        if c.name.endswith("_ts") and (c.table, c.name) not in UPSTREAM_NAMES:
            out.append(f"{c.table}.{c.name} names no unit or clock (*_ts)")
        if re.search(r"_(ms|s)$", c.name) and c.declared != "INTEGER":
            out.append(
                f"{c.table}.{c.name} counts time units and is declared {c.declared}"
            )
    return out


def listings_of_another_shape(
    doltlite: Path, store: Path, cols: list[Column]
) -> list[str]:
    """A kept listing is `listed_<things>`, made by `listing_ddl!`: `id`
    (its key), then `version`. A listing read whole is `<things>_listings`,
    keyed by `id` alone. No other table is named for a listing."""
    out = []
    for table in sorted(
        {c.table for c in cols}
        - {c.table for c in cols if c.table.endswith("_bookkeeping")}
    ):
        key = [
            r["name"]
            for r in query(
                doltlite,
                store,
                f"SELECT name FROM pragma_table_info('{table}') WHERE pk > 0 ORDER BY pk",
            )
        ]
        first = [(c.name, c.declared) for c in cols if c.table == table][:2]
        if table.startswith("listed_"):
            if key != ["id"] or first != [("id", "TEXT"), ("version", "TEXT")]:
                out.append(
                    f"{table} is a kept listing whose first columns are {first}, keyed {key}, not id and version"
                )
        elif table.endswith("_listings"):
            if key != ["id"]:
                out.append(f"{table} is a listing read whole keyed {key}, not by id")
        elif "listing" in table or "listed" in table:
            out.append(
                f"{table} is named for a listing, and is neither listed_<things> nor <things>_listings"
            )
    return out


def payloads_not_jsonb(doltlite: Path, store: Path, cols: list[Column]) -> list[str]:
    out = []
    for c in cols:
        if c.name not in {"payload", "volatile_payload"}:
            continue
        for r in query(
            doltlite,
            store,
            f'SELECT typeof("{c.name}") AS ty, COUNT(*) AS n FROM "{c.table}" '
            f'WHERE "{c.name}" IS NOT NULL AND typeof("{c.name}") != \'blob\' GROUP BY 1',
        ):
            out.append(
                f"{c.table}.{c.name} holds {r['n']} {r['ty']} value(s), not JSONB"
            )
        if c.declared != "BLOB":
            out.append(f"{c.table}.{c.name} holds JSONB and is declared {c.declared}")
    return out


def not_uuids(doltlite: Path, store: Path, cols: list[Column]) -> list[str]:
    out = []
    for c in cols:
        if not c.name.endswith("_uuid") or (c.table, c.name) in NOT_UUIDS:
            continue
        bad = []
        for r in query(
            doltlite,
            store,
            f'SELECT DISTINCT "{c.name}" AS v FROM "{c.table}" WHERE "{c.name}" IS NOT NULL',
        ):
            try:
                uuid.UUID(str(r["v"]))
            except ValueError:
                bad.append(str(r["v"]))
        if bad:
            out.append(
                f"{c.table}.{c.name} holds {len(bad)} value(s) that are not uuids, as {bad[0]!r}"
            )
    return out


def records_without_a_sidecar(
    doltlite: Path, store: Path, cols: list[Column]
) -> list[str]:
    """A record's sidecar row is written with its first fetch attempt, and a
    listing's with its first read. A `<source>_remote_media` row is the one
    exception: a reference nobody let load is listed and never fetched
    (`datalib_etl_web::remote_media`)."""
    tables = {c.table for c in cols}
    out = []
    for sidecar in sorted(t for t in tables if t.endswith("_bookkeeping")):
        table = sidecar.removesuffix("_bookkeeping")
        if table.endswith("_remote_media"):
            continue
        if table not in tables:
            out.append(
                f"{sidecar} is the sidecar of {table}, which the store has no table of"
            )
            continue
        key = [
            r["name"]
            for r in query(
                doltlite,
                store,
                f"SELECT name FROM pragma_table_info('{table}') WHERE pk > 0 ORDER BY pk",
            )
        ]
        if len(key) != 1:
            out.append(f"{sidecar}: {table} is keyed by {key}, not by one id")
            continue
        [r] = query(
            doltlite,
            store,
            f'SELECT (SELECT COUNT(*) FROM "{table}" t WHERE NOT EXISTS '
            f'(SELECT 1 FROM "{sidecar}" b WHERE b.id = t."{key[0]}")) AS bare, '
            f'(SELECT COUNT(*) FROM "{table}") AS n',
        )
        if r["bare"]:
            out.append(
                f"{table}: {r['bare']} of {r['n']} records have no row in {sidecar}"
            )
    return out


def read_marks_both_or_neither(
    doltlite: Path, store: Path, cols: list[Column]
) -> list[str]:
    if not any(c.table == "read_marks" for c in cols):
        return []
    [r] = query(
        doltlite,
        store,
        "SELECT COUNT(*) AS n FROM read_marks WHERE (read_through IS NULL) = (read IS NULL)",
    )
    return (
        [f"read_marks: {r['n']} rows say both or neither of read_through and read"]
        if r["n"]
        else []
    )


def source_types(config_body: str) -> dict[str, str]:
    groups = tomllib.loads(config_body).get("groups", [])
    return {g["id"]: g["type"] for g in groups if "type" in g}


def datalibs_own(cols: list[Column]) -> list[Column]:
    """The columns of the tables Datalib made in a mirror's store."""
    return [
        c
        for c in cols
        if c.table in EVERY_STORES_TABLES | MIRRORS_OWN_TABLES
        or c.table.endswith("_bookkeeping")
    ]


def check(doltlite: Path, root: Path, types: dict[str, str]) -> list[str]:
    wrong = []
    for store in stores(root):
        cols = columns(doltlite, store)
        source = store.relative_to(root).parts[0]
        if types.get(source) in MIRROR_TYPES:
            cols = datalibs_own(cols)
        found = other_types(cols) + misnamed(cols) + not_uuids(doltlite, store, cols)
        if is_raw(store):
            found += listings_of_another_shape(doltlite, store, cols)
            found += payloads_not_jsonb(doltlite, store, cols)
            found += records_without_a_sidecar(doltlite, store, cols)
            found += read_marks_both_or_neither(doltlite, store, cols)
        wrong += [f"{store.relative_to(root)}: {w}" for w in found]
    return wrong


def main(argv: list[str]) -> int:
    doltlite, root, config_body = Path(argv[1]), Path(argv[2]), Path(argv[3])
    wrong = check(doltlite, root, source_types(config_body.read_text()))
    if wrong:
        print("The synced stores break a rule every store keeps:", file=sys.stderr)
        for w in wrong:
            print(f"  {w}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
