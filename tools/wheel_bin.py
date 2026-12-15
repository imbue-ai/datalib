"""Finds a tool's executable among a wheel's extracted files.

ruff's and zizmor's wheels declare no console script, so nothing in
`@py_pip` names the binary; rules_python extracts it to `bin/<name>` in
the wheel's repository, and `:extracted_whl_files` lists it with the
rest. A test passes that list, then `--`, then its own arguments.
"""

from __future__ import annotations

from pathlib import Path


def split_wheel_bin(argv: list[str], name: str) -> tuple[Path, list[str]]:
    if "--" not in argv:
        raise SystemExit(
            f"expected the wheel's files, then `--`, then arguments; got {argv}"
        )
    split = argv.index("--")
    found = [Path(p) for p in argv[:split] if Path(p).parts[-2:] == ("bin", name)]
    if len(found) != 1 or not found[0].is_file():
        raise SystemExit(
            f"expected one bin/{name} among the wheel's files, found {found}"
        )
    return found[0], argv[split + 1 :]
