"""Checks on every statement the TNG fixture sync runs, against
`sql_scans_allowed.toml`, where each exception has a reason and every entry
is still needed:

1. A statement that walks a whole table or index is allowed there.
2. A statement carries its name (`datalib/backend/sql`), but the few SQLite
   and doltlite run on their own, which the file lists by shape.
3. A statement names each index its plan searches by (`INDEXED BY`), other
   than a table's own key.
4. Every index a store the sync opens declares is read by some statement,
   or the file says what reads it.
5. Only the packages the file names write a store's `problems` table.
6. A set of values to match is one bound JSON array, never an `IN` list of
   `?`s; this one has no exceptions.

A fixture's tables are a few rows each, so a scan costs nothing here: this
checks the plan, which a real library pays for.

Usage: sql_scans_test.py <ingested/sql_scans.jsonl> <ingested/store_indexes.jsonl>
       <sql_scans_allowed.toml>
"""

import json
import re
import sys
import tomllib
from pathlib import Path

# The catalog and SQLite's table functions over it hold a few rows per table
# in any store, so a statement that reads nothing else is allowed by rule.
CATALOG = re.compile(
    r"^(sqlite_master|sqlite_schema|sqlite_temp_master|pragma_\w+)$", re.IGNORECASE
)
TABLE = re.compile(
    r"""\b(?:FROM|JOIN)\s+((?:["']?\w+["']?\.)?["']?[A-Za-z_]\w*["']?)""", re.IGNORECASE
)


def reads_only_the_catalog(statement: str) -> bool:
    tables = [re.sub(r"[\"']", "", t) for t in TABLE.findall(statement)]
    return bool(tables) and all(CATALOG.match(t.split(".")[-1]) for t in tables)


def stanza(statement: str, files: list[str]) -> str:
    quoted = json.dumps(statement, ensure_ascii=False)
    return f'[[scan]]\nstatement = {quoted}\nfiles = {json.dumps(files)}\nwhy = ""\n'


# How a statement Datalib wrote opens (`datalib_sql::tag`).
NAMED = re.compile(r"^/\* sql:\S+ \*/ ")
NAMED_INDEX = re.compile(r"\bINDEXED\s+BY\s+[\"`\[]?(\w+)", re.IGNORECASE)


def unnamed_problems(
    recorded: list[dict[str, object]], allowed: dict[str, object]
) -> list[str]:
    """A statement that ran with no name, unless the allowlist says SQLite
    or doltlite runs it on its own; and an entry nothing matches any more."""
    entries = allowed.get("unnamed", [])
    assert isinstance(entries, list)
    used = [False] * len(entries)
    errors = []
    for e in entries:
        assert isinstance(e, dict)
        if not str(e.get("why", "")).strip():
            errors.append(f"an unnamed entry gives no reason: {e['like']}")
    for row in recorded:
        statement = str(row["statement"])
        if NAMED.match(statement):
            continue
        hits = [
            i for i, e in enumerate(entries) if re.fullmatch(str(e["like"]), statement)
        ]
        for i in hits:
            used[i] = True
        if not hits:
            errors.append(
                "a statement ran without a name. Name it where it is written, "
                '`sql!("<package>.<what_it_does>", …)` (datalib/backend/sql); if SQLite '
                "or doltlite runs it on its own, add its shape to "
                "tests/fixtures/sql_scans_allowed.toml as an [[unnamed]] entry with a "
                f"reason:\n{statement}"
            )
    for e, u in zip(entries, used, strict=True):
        if not u:
            errors.append(
                "an [[unnamed]] entry matches nothing the sync runs any more. Take it "
                f"out of tests/fixtures/sql_scans_allowed.toml:\n{e['like']}"
            )
    return errors


def reasons(allowed: dict[str, object], section: str) -> list[dict[str, object]]:
    entries = allowed.get(section, [])
    assert isinstance(entries, list)
    return [e for e in entries if isinstance(e, dict)]


def no_reason(entries: list[dict[str, object]], section: str) -> list[str]:
    return [
        f"a [[{section}]] entry gives no reason: {e}"
        for e in entries
        if not str(e.get("why", "")).strip()
    ]


def name_of(statement: str) -> str:
    m = NAMED.match(statement)
    return m.group(0)[len("/* sql:") : -len(" */ ")] if m else ""


def unnamed_index_problems(
    recorded: list[dict[str, object]], allowed: dict[str, object]
) -> list[str]:
    """A statement whose plan searches by an index it does not name; and an
    exemption nothing matches any more."""
    entries = reasons(allowed, "index_unnamed")
    errors = no_reason(entries, "index_unnamed")
    used = [False] * len(entries)
    for row in recorded:
        statement = str(row["statement"])
        searches = row.get("searches", [])
        assert isinstance(searches, list)
        named = {n.lower() for n in NAMED_INDEX.findall(statement)}
        missing = [i for i in searches if str(i).lower() not in named]
        if not missing:
            continue
        hits = [
            i
            for i, e in enumerate(entries)
            if re.fullmatch(str(e["name"]), name_of(statement))
        ]
        for i in hits:
            used[i] = True
        if not hits:
            errors.append(
                f"a statement searches by {', '.join(map(str, missing))} without naming "
                "it. Add `INDEXED BY <index>` after the table, so it fails loudly if "
                'the index goes (datalib/backend/etl/README.md §"Indexes: the planner has no statistics, so test the plan"):\n'
                f"{statement}"
            )
    for e, u in zip(entries, used, strict=True):
        if not u:
            errors.append(
                "an [[index_unnamed]] entry matches nothing that searches by an unnamed "
                f"index any more. Take it out of tests/fixtures/sql_scans_allowed.toml:\n"
                f"{e['name']}"
            )
    return errors


def unread_index_problems(
    indexes: list[dict[str, object]], allowed: dict[str, object]
) -> list[str]:
    """An index nothing in the sync reads and the file does not explain; and
    an entry that matches no unread index any more. An entry's `store` and
    `index` are regular expressions the whole name matches."""
    entries = reasons(allowed, "index_unread")
    errors = no_reason(entries, "index_unread")
    used = [False] * len(entries)
    for row in indexes:
        if row["read"]:
            continue
        store, index = str(row["store"]), str(row["index"])
        hits = [
            i
            for i, e in enumerate(entries)
            if re.fullmatch(str(e["store"]), store)
            and re.fullmatch(str(e["index"]), index)
        ]
        for i in hits:
            used[i] = True
        if not hits:
            errors.append(
                f"no statement the sync runs reads the index {index} in {store}. Drop "
                "it with a rung on its store's ladder, or add it to "
                "tests/fixtures/sql_scans_allowed.toml as an [[index_unread]] entry "
                "saying what reads it."
            )
    for e, u in zip(entries, used, strict=True):
        if not u:
            errors.append(
                "an [[index_unread]] entry matches no index the sync leaves unread any "
                f"more. Take it out of tests/fixtures/sql_scans_allowed.toml: {e['index']} "
                f"in {e['store']}"
            )
    return errors


def problems_writer_problems(
    recorded: list[dict[str, object]], allowed: dict[str, object]
) -> list[str]:
    """A statement that writes a `problems` table from a package the file
    does not list; and a listed package that writes none any more."""
    entries = reasons(allowed, "problems_writer")
    errors = no_reason(entries, "problems_writer")
    packages = {str(e["package"]) for e in entries}
    writing = set()
    for row in recorded:
        writes = row.get("writes", [])
        assert isinstance(writes, list)
        if "problems" not in writes:
            continue
        statement = str(row["statement"])
        package = name_of(statement).split(".")[0]
        writing.add(package)
        if package not in packages:
            errors.append(
                f"the package `{package}` writes a `problems` table itself. A problem "
                "goes in through `datalib_problems` (datalib/backend/etl/README.md "
                f'§"Problems stay in the step that found them"):\n{statement}'
            )
    for package in sorted(packages - writing):
        errors.append(
            f"a [[problems_writer]] entry names `{package}`, which writes no `problems` "
            "table any more. Take it out of tests/fixtures/sql_scans_allowed.toml."
        )
    return errors


# `normalized` in sql_scans.py writes a run of `?` as `?…` and a run of
# `(?, ?)` tuples as `(?…)…`.
PLACEHOLDER_LIST = re.compile(r"\bIN \(\(?\?…")


def placeholder_list_problems(recorded: list[dict[str, object]]) -> list[str]:
    """A statement that matches an `IN` list of more than one `?`."""
    return [
        "a statement matches a list of `?`s. Bind the set as one JSON array, "
        "`IN (SELECT value FROM json_each(?))` (datalib/backend/etl/README.md "
        f'§"Binding a set of values"):\n{row["statement"]}'
        for row in recorded
        if PLACEHOLDER_LIST.search(str(row["statement"]))
    ]


def check(recorded: list[dict[str, object]], allowed: dict[str, object]) -> list[str]:
    entries = allowed.get("scan", [])
    assert isinstance(entries, list)
    why_of: dict[str, str] = {}
    not_every_sync: set[str] = set()
    by_name = reasons(allowed, "scan_named")
    errors = no_reason(by_name, "scan_named")
    named_used = [False] * len(by_name)
    for entry in entries:
        assert isinstance(entry, dict)
        statement, why = str(entry["statement"]), str(entry.get("why", "")).strip()
        if not why:
            errors.append(f"an entry gives no reason: {statement}")
        if statement in why_of:
            errors.append(f"two entries name one statement: {statement}")
        why_of[statement] = why
        if entry.get("not_every_sync") is True:
            not_every_sync.add(statement)
    ran: dict[str, dict[str, object]] = {}
    for row in recorded:
        statement = str(row["statement"])
        files = row["files"]
        assert isinstance(files, list)
        ran[statement] = row
        if not row["scans"] or statement in why_of or reads_only_the_catalog(statement):
            continue
        hits = [
            i
            for i, e in enumerate(by_name)
            if re.fullmatch(str(e["name"]), name_of(statement))
        ]
        for i in hits:
            named_used[i] = True
        if hits:
            continue
        errors.append(
            "a statement walks a whole table or index and the allowlist does not name it.\n"
            "Give it an index, or add this to tests/fixtures/sql_scans_allowed.toml "
            "with a reason:\n\n" + stanza(statement, [str(f) for f in files])
        )
    for e, u in zip(by_name, named_used, strict=True):
        if not u:
            errors.append(
                "a [[scan_named]] entry matches no statement that scans any more. Take "
                f"it out of tests/fixtures/sql_scans_allowed.toml:\n{e['name']}"
            )
    # An entry nothing needs any more goes, or it waves through the scan
    # its statement might grow back. The one exception is a statement judged
    # by the rows it walked (its plan could not be read afterwards), which
    # walks none when its table was empty.
    for statement in sorted(why_of):
        row = ran.get(statement)
        if row is None:
            if statement in not_every_sync:
                print(f"note: this allowed statement did not run:\n{statement}\n")
                continue
            errors.append(
                "the allowlist names a statement the sync no longer runs. "
                f"Take its entry out of tests/fixtures/sql_scans_allowed.toml:\n{statement}"
            )
            continue
        judged_by = row["judged_by"]
        assert isinstance(judged_by, list)
        if row["scans"]:
            continue
        if "ran" in judged_by:
            print(
                f"note: this allowed statement walked no rows this run:\n{statement}\n"
            )
        else:
            errors.append(
                "the allowlist names a statement whose plan no longer walks a whole "
                "table or index. Take its entry out of "
                f"tests/fixtures/sql_scans_allowed.toml:\n{statement}"
            )
    return errors


def lines(path: Path) -> list[dict[str, object]]:
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def main(recorded_path: Path, indexes_path: Path, allowed_path: Path) -> int:
    recorded = lines(recorded_path)
    indexes = lines(indexes_path)
    if not recorded:
        print("the census recorded nothing: is DATALIB_SQL_CENSUS reaching the sync?")
        return 1
    allowed = tomllib.loads(allowed_path.read_text())
    errors = (
        check(recorded, allowed)
        + unnamed_problems(recorded, allowed)
        + unnamed_index_problems(recorded, allowed)
        + unread_index_problems(indexes, allowed)
        + problems_writer_problems(recorded, allowed)
        + placeholder_list_problems(recorded)
    )
    for error in errors:
        print(error, end="\n\n")
    scanning = sum(1 for row in recorded if row["scans"])
    print(f"{len(recorded)} statements, {scanning} scanning, {len(errors)} problems")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3])))
