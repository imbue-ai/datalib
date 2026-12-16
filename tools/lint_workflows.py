"""Hermetic zizmor gate: checks `.github/`'s workflows and actions for
known GitHub Actions security mistakes, offline, under Bazel.

zizmor comes from `@py_pip//zizmor`, the hash-pinned
`//:requirements.txt`. Its wheel, like ruff's, has no console script,
so the test runs the `bin/zizmor` among the wheel's files (wheel_bin.py).

The files are named one by one rather than as a directory: in the
runfiles tree each is a symlink, and naming them leaves no doubt about
what was checked. `--offline` because the sandbox has no network; the
audits that need GitHub's API do not run.

`--persona=auditor --no-config`: every audit runs, and every finding
counts, at any confidence, so a `${{ }}` in a `run:` line fails whether
or not its value can come from outside. Where a finding is a choice made
on purpose, a `# zizmor: ignore[<audit>]` comment on its line says why.

Args (positional):
    the files of `@py_pip//zizmor:extracted_whl_files`, then `--`, then
    the workflow, action and dependabot files to check
"""

from __future__ import annotations

import subprocess
import sys

from wheel_bin import split_wheel_bin


def main() -> int:
    zizmor, files = split_wheel_bin(sys.argv[1:], "zizmor")
    if not files:
        sys.stderr.write(f"usage: {sys.argv[0]} WHEEL_FILES... -- FILE...\n")
        return 2

    print(f"[workflows] zizmor ({len(files)} files)", flush=True)
    cmd = [
        str(zizmor),
        "--offline",
        "--no-progress",
        "--persona=auditor",
        "--no-config",
        *files,
    ]
    if subprocess.run(cmd, check=False).returncode != 0:
        sys.stderr.write(
            "\nFAILED: zizmor found a problem in `.github/`.\n"
            "Fix it, or, where it is wrong, put `# zizmor: ignore[<audit>] <why>`\n"
            "on a line of the finding. Run it outside Bazel with:\n"
            "    uv run zizmor --offline --persona=auditor --no-config .github/\n"
        )
        return 1

    print("[workflows] zizmor OK", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
