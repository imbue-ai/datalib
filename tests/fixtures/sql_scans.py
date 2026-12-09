"""Every statement the fixture sync ran, one per line, and whether its plan
walks a whole table or index, from what `datalib_sql_work` recorded under
`DATALIB_SQL_CENSUS`. `sql_scans_test.py` checks them against
`sql_scans_allowed.toml`.

Each statement is judged by its plan, read from the store it ran on once the
sync is done: a full scan is a `Next` or `Prev` SQLite marks as one (its
`p5`), the same mark its run-time count of full-scan steps goes by. The plan
does not change with what the tables held, where the count does: a scan of
an empty table walks nothing. A statement whose plan cannot be read
afterwards (a temporary table, a store opened in memory, a table since
dropped) is judged by whether it scanned as it ran, and says so.

The plan also gives the indexes a statement searches by and the tables it
writes, and the second output lists every index each store the sync opened
declares, and whether any statement read it.

Usage: sql_scans.py <doltlite shell> <census dir> <data root> <out> <indexes out>
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path


def normalized(statement: str) -> str:
    """One spelling per statement: runs of `?` and of `(?, ?)` tuples, whose
    length follows the batch, come to one."""
    s = " ".join(statement.split())
    s = re.sub(r"\?(\s*,\s*\?)+", "?…", s)
    s = re.sub(r"\((\?…|\?)\)(\s*,\s*\((\?…|\?)\))+", "(?…)…", s)
    return s


def role(file: str, root: Path) -> str:
    """Where a store sits, without its group: `*/render_markdown/…`."""
    if not file:
        return "(memory)"
    path = Path(file)
    for base in (root, root.resolve()):
        try:
            parts = path.relative_to(base).parts
        except ValueError:
            continue
        if len(parts) > 1:
            return "/".join(["*", *parts[1:]])
        return parts[0] if parts else path.name
    return path.name


@dataclass
class Plan:
    """What a statement's plan does on one store: whether it walks a whole
    table or index, the indexes it reads and how (`search` or `scan`), and
    the tables it writes."""

    scans: bool = False
    indexes: dict[str, str] = field(default_factory=dict)
    writes: set[str] = field(default_factory=set)


INDEX = re.compile(r"\b(SEARCH|SCAN) \S+ USING (?:COVERING )?INDEX (\S+)")


def plan_script(i: int, statement: str) -> str:
    """Shell lines that print `P|i|n` (full-scan steps in the bytecode),
    `U|i|table|wr` per table it opens, then `E|i` and the query plan."""
    quoted = statement.replace("'", "''")
    script = (
        f"SELECT 'P|{i}|' || count(*) FROM bytecode('{quoted}') "
        "WHERE opcode IN ('Next', 'Prev') AND p5 = 1;\n"
        f"SELECT 'U|{i}|' || name || '|' || wr FROM tables_used('{quoted}') "
        "WHERE type = 'table';\n"
    )
    one = " ".join(statement.split()).rstrip(";")
    if ";" in one:
        return script
    return script + f".print E|{i}\nEXPLAIN QUERY PLAN {one};\n"


# A unique index is a constraint every write checks, so it is not listed.
INVENTORY = (
    ".print E|-\n"
    "SELECT 'I|' || name FROM sqlite_master WHERE type = 'index' "
    "AND sql IS NOT NULL AND sql NOT LIKE 'CREATE UNIQUE %';\n"
)


def read_plans(output: str) -> tuple[dict[int, Plan], list[str]]:
    """The plan of each statement the shell could prepare, and the indexes
    the store declares. A statement it could not prepare printed an error
    instead, and is absent."""
    plans: dict[int, Plan] = {}
    declared: list[str] = []
    current: Plan | None = None
    for line in output.splitlines():
        tag, _, rest = line.partition("|")
        parts = rest.split("|")
        if tag == "P" and len(parts) == 2 and parts[0].isdigit() and parts[1].isdigit():
            plans[int(parts[0])] = Plan(scans=int(parts[1]) > 0)
        elif tag == "U" and len(parts) == 3 and int(parts[0]) in plans:
            if parts[2] == "1":
                plans[int(parts[0])].writes.add(parts[1])
        elif tag == "E":
            current = plans.get(int(rest)) if rest.isdigit() else None
        elif tag == "I" and rest:
            declared.append(rest)
        elif current is not None:
            for how, index in INDEX.findall(line):
                if current.indexes.get(index) != "search":
                    current.indexes[index] = how.lower()
    return plans, declared


def store_path(file: str) -> Path | None:
    """The file a connection named, without a doltlite `@<revision>`."""
    if not file or file == ":memory:":
        return None
    path = Path(re.sub(r"@[^/]*$", "", file))
    return path if path.is_file() else None


def plans_in(
    doltlite: Path, store: Path, statements: list[str]
) -> tuple[dict[int, Plan], list[str]]:
    script = "".join(plan_script(i, s) for i, s in enumerate(statements)) + INVENTORY
    done = subprocess.run(
        [str(doltlite), "-readonly", "-list", "-separator", "|", str(store)],
        input=script,
        capture_output=True,
        text=True,
        check=False,
    )
    return read_plans(done.stdout)


def judge(
    ran: dict[tuple[str, str], bool], plans: dict[tuple[str, str], Plan]
) -> dict[tuple[str, str], tuple[bool, str]]:
    """Whether each (statement, file) scans, and how that was decided."""
    return {
        key: (plans[key].scans, "plan") if key in plans else (scanned, "ran")
        for key, scanned in ran.items()
    }


def rows(
    judged: dict[tuple[str, str], tuple[bool, str]],
    plans: dict[tuple[str, str], Plan],
    root: Path,
) -> list[dict[str, object]]:
    """One row per statement as `normalized` spells it: whether it scans
    on any file, and the files and judgements behind that answer (where it
    scans, or where it ran when it scans nowhere); the indexes its plan
    searches by on any file, other than a table's own key; and the tables
    it writes."""
    by_statement: dict[str, list[tuple[str, bool, str, Plan | None]]] = {}
    for (statement, file), (scans, how) in judged.items():
        by_statement.setdefault(normalized(statement), []).append(
            (file, scans, how, plans.get((statement, file)))
        )
    out = []
    for statement, runs in sorted(by_statement.items()):
        scans = any(s for _, s, _, _ in runs)
        behind = [(f, h) for f, s, h, _ in runs if s == scans]
        planned = [p for _, _, _, p in runs if p is not None]
        out.append(
            {
                "statement": statement,
                "scans": scans,
                "files": sorted({role(f, root) for f, _ in behind}),
                "judged_by": sorted({h for _, h in behind}),
                "searches": sorted(
                    {
                        i
                        for p in planned
                        for i, how in p.indexes.items()
                        if how == "search" and not i.startswith("sqlite_autoindex_")
                    }
                ),
                "writes": sorted({t for p in planned for t in p.writes}),
            }
        )
    return out


NAMED_INDEX = re.compile(r"\bINDEXED\s+BY\s+[\"`\[]?(\w+)", re.IGNORECASE)


def index_rows(
    declared: dict[str, list[str]],
    plans: dict[tuple[str, str], Plan],
    ran: dict[tuple[str, str], bool],
    root: Path,
) -> list[dict[str, object]]:
    """Each index a store the sync opened declares, by where the store sits,
    and whether any statement on a store there read it: its plan searched
    or walked the index, or the statement named it."""
    read: dict[str, set[str]] = {}
    for statement, file in ran:
        got = read.setdefault(role(file, root), set())
        got.update(NAMED_INDEX.findall(statement))
        plan = plans.get((statement, file))
        if plan is not None:
            got.update(plan.indexes)
    by_role: dict[tuple[str, str], bool] = {}
    for file, indexes in declared.items():
        where = role(file, root)
        for index in indexes:
            key = (where, index)
            by_role[key] = by_role.get(key, False) or index in read.get(where, set())
    return [
        {"store": where, "index": index, "read": was_read}
        for (where, index), was_read in sorted(by_role.items())
    ]


def main(doltlite: Path, census: Path, root: Path, out: Path, indexes_out: Path) -> int:
    ran: dict[tuple[str, str], bool] = {}
    for f in sorted(census.glob("*.jsonl")):
        for line in f.read_text().splitlines():
            if line.strip():
                row = json.loads(line)
                key = (row["statement"], row["file"])
                ran[key] = ran.get(key, False) or bool(row.get("scanned"))
    plans: dict[tuple[str, str], Plan] = {}
    declared: dict[str, list[str]] = {}
    by_file: dict[str, list[str]] = {}
    for statement, file in ran:
        by_file.setdefault(file, []).append(statement)
    for file, statements in sorted(by_file.items()):
        store = store_path(file)
        if store is None:
            continue
        got, declared[file] = plans_in(doltlite, store, statements)
        for i, plan in got.items():
            plans[(statements[i], file)] = plan
    table = rows(judge(ran, plans), plans, root)
    out.write_text("".join(json.dumps(row) + "\n" for row in table))
    inventory = index_rows(declared, plans, ran, root)
    indexes_out.write_text("".join(json.dumps(row) + "\n" for row in inventory))
    print(
        f"{len(ran)} statements recorded, {len(plans)} judged by their plan, "
        f"{sum(1 for row in table if row['scans'])} scan; "
        f"{len(inventory)} indexes, {sum(1 for r in inventory if not r['read'])} unread",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    a = sys.argv
    sys.exit(main(Path(a[1]), Path(a[2]), Path(a[3]), Path(a[4]), Path(a[5])))
