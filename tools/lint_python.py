#!/usr/bin/env -S uv run python
"""Hermetic ruff gate: `ruff check` + `ruff format --check` under Bazel.

Replaces the `uv run ruff ...` half of `scripts/run_checks.sh`. The
difference that matters is where ruff comes from: `uv run` resolves it
from PyPI into the host `.venv` at test time, while here it is
`@py_pip//ruff`, ingested from the hash-pinned `//:requirements.txt` by
`pip.parse` in MODULE.bazel. No network, no host `$HOME`, no `.venv` —
so the test runs in the sandbox and is remote-cacheable like any other.

Both ruff invocations always run, even if the first fails, so a single
test run reports every problem rather than making you fix lint errors
one round-trip at a time.

Locating the ruff executable is fiddlier than it should be. ruff's wheel
declares NO console-script entry point (`entry_points = {}` in the
generated whl BUILD), so `py_console_script_binary` can't wrap it, and
`python -m ruff` doesn't work either: `ruff._find_ruff` searches
`<pkg parent>/bin`, but rules_python extracts the package to
`<repo>/site-packages/ruff` while the executable lands at `<repo>/bin`,
one level higher than any of its five candidate paths. So the test is
handed every file of `@py_pip//ruff:extracted_whl_files` and runs the one
that is `bin/ruff` (wheel_bin.py).

Args (positional):
    the files of `@py_pip//ruff:extracted_whl_files`, then `--`, then
    1:  path to pyproject.toml, which carries `[tool.ruff]`
    2+: the Python files to check

All paths arrive as `$(rootpath ...)` expansions, i.e. relative to the
runfiles root, which is also this process's cwd.
"""

from __future__ import annotations

import subprocess
import sys

from wheel_bin import split_wheel_bin

# `--no-cache`: ruff would otherwise want to write `.ruff_cache/`. The
# sandbox makes that either a wasted write or an outright failure, and
# Bazel's own action cache already covers the "don't redo this" job.
_INVOCATIONS: list[tuple[str, list[str]]] = [
    ("ruff check", ["check", "--no-cache"]),
    ("ruff format --check", ["format", "--check", "--no-cache"]),
]


def main() -> int:
    ruff, rest = split_wheel_bin(sys.argv[1:], "ruff")
    if len(rest) < 2:
        sys.stderr.write(f"usage: {sys.argv[0]} WHEEL_FILES... -- PYPROJECT FILE...\n")
        return 2
    pyproject, files = rest[0], rest[1:]

    failed: list[str] = []
    for label, args in _INVOCATIONS:
        print(f"[python] {label} ({len(files)} files)", flush=True)
        cmd = [str(ruff), *args, "--config", pyproject, *files]
        if subprocess.run(cmd, check=False).returncode != 0:
            failed.append(label)

    if failed:
        sys.stderr.write(
            "\nFAILED: " + ", ".join(failed) + "\n"
            "Fix in place with:\n"
            "    uv run ruff check --fix .\n"
            "    uv run ruff format .\n"
        )
        return 1

    print("[python] ruff OK", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
