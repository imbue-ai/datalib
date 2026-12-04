"""Hermetic zizmor gate: checks `.github/`'s workflows and actions for
known GitHub Actions security mistakes, offline, under Bazel.

zizmor comes from `@py_pip//zizmor`, the hash-pinned
`//:requirements.txt`. Its wheel, like ruff's, has no console script:
the binary lands in `bin/` beside the `.whl` (see lint_python.py).

The files are named one by one rather than as a directory: in the
runfiles tree each is a symlink, and naming them leaves no doubt about
what was checked. `--offline` because the sandbox has no network; the
audits that need GitHub's API do not run.

`--persona=pedantic --no-config`: every audit runs, and a finding counts
even where zizmor judges the value safe, so a `${{ }}` in a `run:` line
fails whether or not its value can come from outside. Where zizmor is
wrong about one finding, a `# zizmor: ignore[<audit>]` comment on its
line says why.

Args (positional):
    1:  path to the zizmor `.whl` file; `bin/zizmor` beside it is the binary
    2+: the workflow, action and dependabot files to check
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path


def main() -> int:
    if len(sys.argv) < 3:
        sys.stderr.write(f"usage: {sys.argv[0]} ZIZMOR_WHL FILE...\n")
        return 2
    whl = Path(sys.argv[1])
    files = sys.argv[2:]

    zizmor = whl.parent / "bin" / "zizmor"
    if not zizmor.is_file():
        sys.stderr.write(
            f"zizmor binary not found at {zizmor}\n"
            "Expected it beside the wheel, from @py_pip//zizmor:extracted_whl_files.\n"
        )
        return 2

    print(f"[workflows] zizmor ({len(files)} files)", flush=True)
    cmd = [
        str(zizmor),
        "--offline",
        "--no-progress",
        "--persona=pedantic",
        "--no-config",
        *files,
    ]
    if subprocess.run(cmd, check=False).returncode != 0:
        sys.stderr.write(
            "\nFAILED: zizmor found a problem in `.github/`.\n"
            "Fix it, or, where it is wrong, put `# zizmor: ignore[<audit>] <why>`\n"
            "on a line of the finding. Run it outside Bazel with:\n"
            "    uv run zizmor --offline --persona=pedantic --no-config .github/\n"
        )
        return 1

    print("[workflows] zizmor OK", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
