#!/usr/bin/env -S uv run python
"""Repo-hygiene lints that cannot run as Bazel tests.

These checks need to look at the repo as a whole — every tracked file,
or git's own view of it — which is exactly what a Bazel sandbox exists
to prevent, so none of them can be a `bazel test` target. They run
instead from `bazel run //:precommit` and as a plain step in
`.github/workflows/test.yml`.

  1. `no-sandbox` tags in BUILD.bazel files must be allowlisted.
  2. Every first-party Python file must be reachable by the Bazel lint
     targets, so a new script can't silently escape ruff and pyright.
  3. MODULE.bazel.lock must match the commit, because bazel repairs it
     silently and CI aborts on it.
  7. Every target tagged `manual` must be named by a `build_test` in the
     same package, because `bazel test //...` never builds a `manual`
     target and one can stop compiling in silence.
  8. A provider that keeps a sync cursor must record the config the
     cursor was taken under, or widening that config is a silent no-op.
  9. The README's source grid and docs/user/getting_your_data.md name
     every source type, link to each other, and stay alphabetical (the
     grid within each tier's table).
 10. No workflow step initializes an empty bash array: expanding one
     is "unbound variable" on the macOS runners' bash 3.2.
 11. No doc, config or script tells anyone to run latchkey through a
     package runner (`npx`, `npm exec`, `pnpm dlx`, `yarn dlx`, `bunx`)
     without an exact version: a runner resolves anything else at run
     time, and latchkey is what a person pastes a live session cookie
     into.
 12. Every sqlx SQLite pool turns off `idle_timeout` and `max_lifetime`,
     and none is built by a shortcut that takes sqlx's defaults: either
     setting gives the pool a maintenance task, and sqlx 0.9's can spin
     forever and hang the process at exit.
 13. Every source icon is one file in datalib/ui/src/assets/ that both
     catalogs name alike, that shows on the light and the dark theme,
     and that the README's source grid uses rather than a copy; and
     both catalogs call each source by the same name.
 14. No first-party Rust outside a test renames a temp file into place
     by hand: `datalib_runtime::atomic` is the one write-then-rename.
 15. Every crate datalib/backend/Cargo.toml lists is named by some
     BUILD.bazel, so the list cannot keep a crate nothing links.

 21. A build cannot reach a write token or the signing key: every
     `actions/checkout` says what it does with the token, each write
     grant in release.yml sits on the one job allowed it, none of which
     runs a build, and what a build made reaches those jobs only outside
     the checkout, unpacked by the script that checks it.
 23. The runner's code outside its tests never names `datalib-step`:
     it gives datalib's own step program nothing another program could
     not ask for with the same config keys.
 24. The server's code outside its tests names `datalib-step` only in
     the files `_SERVER_STEP_PROGRAM_FILES` lists, each for one of the
     four things AGENTS.md §"Three programs, one repo" lets it know; a
     listed file that no longer names it must leave the list.
 25. Every SQL statement's name (`sql!`, `sql_id!`) is written in one
     place.
 26. `Kind::interned` is called only in a file named `kinds.rs`.
 27. No first-party Rust declares a SQLite C function or copies a
     SQLite constant's number: both come from `libsqlite3-sys`, whose
     bindings `//third-party/doltlite:bindings_match_header` compiles
     against doltlite's header. Nor does any name a constant that test
     skips as wrong for doltlite (`BINDINGS_WRONG_FOR_DOLTLITE`).
 28. The Cargo.toml of each crate a step outside the repo takes from
     git (`datalib_step_protocol`, `datalib_parent_watch`) says what its
     BUILD.bazel says: the same name and edition, the same third-party
     crates at the versions datalib/backend/Cargo.toml asks for, and no
     first-party crate.

Checks 4, 5 and 6 — a render read must be pinned, a reader must not
open writably, a download takes its store rather than opening one —
were regexes standing in for types. The types exist now: a writer's
handle holds the file's lock for its life, so a second open is refused
rather than colliding later; `open_reader` opens one commit, detached
and read-only, and hands back a `Reader`. See
datalib/backend/etl/README.md, "Connection pools".

Check 1: why it exists
----------------------
`no-sandbox` opts a Bazel action out of the sandbox, so it runs
directly in `bazel-out/`. The action's working directory persists
across runs, which means stale state can leak between invocations —
the bug that bit us when doltlite's `backend_index.doltlite_db-wal` from a prior
genrule run got replayed on top of a fresh-looking `backend_index.doltlite_db`,
breaking the very first INSERT of the next run with
`UNIQUE constraint failed`.

The fix in each case is to either (a) sandbox the action, or
(b) explicitly wipe the working dir at the start of every run.
`no-sandbox` is the right tag in some legitimate cases (shelling out
to host tools that need the user's keychain / browser cache /
npm registry / etc.), but every use is a hand-wave we should be
intentional about.

How the allowlist works
-----------------------
The script asks git for every `BUILD.bazel` in the repo (tracked, plus
untracked-but-not-ignored so a staged new file still gets linted),
greps each for `"no-sandbox"`, counts the targets by package, and
compares against
`ALLOWED_NO_SANDBOX` below. A new `no-sandbox` outside the allowlist
fails the lint. A removal of an existing allowed entry also fails
(forcing the allowlist to be updated when usage genuinely changes).

When adding a new entry, document WHY in the dict value — that note
gets surfaced in the failure message if the entry is ever removed.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

# Mapping of `<package>:<target-name>` → one-line rationale.
#
# Every entry here is a Bazel rule that legitimately needs to run
# unsandboxed. New additions require updating this dict AND landing
# the BUILD change in the same commit.
ALLOWED_NO_SANDBOX: dict[str, str] = {
    # Live API tests under `datalib/backend/etl/providers/*` —
    # tagged `manual`, never auto-run via `bazel test //...`. They
    # shell out to `latchkey`, which reads tokens from the host's
    # keychain / Secret Service — fundamentally non-hermetic.
    # Runs docs/user/docker.md against a published image: it needs the
    # host's docker daemon and a registry pull, and is `manual`.
    "datalib/docker:doc_test": "manual doc test, needs the host docker daemon",
    "datalib/backend/dag:manual_e2e_live_sync_golden": (
        "manual live golden, latchkey needs host keychain"
    ),
    # Wrappers that intentionally run against the source tree, not the
    # sandbox, so they can reuse .venv / node_modules / target / the
    # ms-playwright browser cache.
    "datalib/ui:e2e_chromium_test": (
        "shells out to host pnpm + reuses ~/Library/Caches/ms-playwright"
    ),
    "datalib/ui:e2e_sandboxes_test": (
        "shells out to host pnpm + reuses ~/Library/Caches/ms-playwright"
    ),
    "datalib/ui:e2e_webkit_test": (
        "shells out to host pnpm + reuses ~/Library/Caches/ms-playwright"
    ),
    "datalib/ui:e2e_auth_test": (
        "manual; reuses ~/Library/Caches/ms-playwright and the host's browser, "
        "which latchkey's own ensure-browser finds"
    ),
    # Applet coverage starts real applet processes and proxies to them
    # over loopback. The store semantics they sit on top of are unit
    # tested hermetically in datalib/backend/http/src/frontend.rs.
    "datalib/backend/step_sandbox:step_sandbox_unittests": (
        "macOS cannot start sandbox-exec inside darwin-sandbox; the test "
        "checks the runner's own hold on a step"
    ),
    "datalib/backend/http:applet_tests": (
        "starts applet subprocesses and binds loopback ports"
    ),
}

# Regex matching tag-list entries that include `no-sandbox`. The tag
# may sit anywhere inside a `tags = [...]` list (any indentation,
# any neighbors). We match on a quoted string for robustness.
_NO_SANDBOX = re.compile(r'"no-sandbox"')

# Heuristic regex to pull the rule's `name = "..."` out of the
# containing rule block. We walk backward from each `no-sandbox` hit
# until we find a `name = "..."` line at lower indentation than the
# tag — that's the enclosing rule.
_RULE_NAME = re.compile(r'^\s*name\s*=\s*"([^"]+)"')


def _find_enclosing_rule_name(lines: list[str], tag_lineno: int) -> str | None:
    """Walk backwards from `tag_lineno` to find the rule's name."""
    for i in range(tag_lineno - 1, -1, -1):
        m = _RULE_NAME.match(lines[i])
        if m:
            return m.group(1)
    return None


# The trailing `#[cfg(test)] mod tests` block, cut off. Only a module at
# column 0 counts: an inline `#[cfg(test)]` on one helper method would
# otherwise hide everything after it from the check.
_TEST_MODULE = re.compile(r"^#\[cfg\(test\)\]\s*\n\s*mod\b", re.MULTILINE)


def _without_test_module(text: str) -> str:
    m = _TEST_MODULE.search(text)
    return text if m is None else text[: m.start()]


def _git_ls_files(root: Path, pattern: str) -> list[str]:
    """`git ls-files` for `pattern`, repo-relative, or die with the reason.

    Tracked plus untracked-but-not-ignored, so a staged new file is
    linted before it is committed.

    Asking git rather than walking the filesystem is what keeps
    gitignored trees out of the results. In particular `.claude/` holds
    one full checkout per agent worktree, each with its own copy of every
    BUILD file in the repo — walking picked those up and reported ~8
    phantom labels per stale worktree, none of which can ever match the
    repo-relative allowlist keys.

    Surfacing git's stderr matters more than it looks. This used to
    `check=True` with the output captured and discarded, so when git
    refused to read the repo at all the caller saw a bare
    `CalledProcessError ... exit status 128` and nothing else — which is
    exactly how it failed in CI, where the job runs in a container as
    root against a checkout owned by the runner's uid and git reports
    "detected dubious ownership".
    """
    proc = subprocess.run(
        [
            "git",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            pattern,
        ],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise SystemExit(
            f"ERROR: `git ls-files {pattern}` failed in {root} "
            f"(exit {proc.returncode}):\n{proc.stderr.strip()}"
        )
    return [p for p in proc.stdout.split("\0") if p]


def _build_files(root: Path) -> list[Path]:
    """Every `BUILD.bazel` git knows about, as absolute paths."""
    return [root / p for p in _git_ls_files(root, "*BUILD.bazel")]


def _scan(root: Path) -> set[str]:
    """Return the set of `<package>:<name>` tagged `no-sandbox`."""
    found: set[str] = set()
    for build_file in _build_files(root):
        text = build_file.read_text()
        if "no-sandbox" not in text:
            continue
        lines = text.splitlines()
        package = build_file.parent.relative_to(root).as_posix()
        if package == ".":
            package = ""
        for i, line in enumerate(lines):
            if not _NO_SANDBOX.search(line):
                continue
            name = _find_enclosing_rule_name(lines, i)
            if name is None:
                print(
                    f"WARNING: {build_file}:{i + 1} has no-sandbox but no "
                    "enclosing rule name found; allowlist by hand.",
                    file=sys.stderr,
                )
                continue
            label = f"{package}:{name}" if package else f"//:{name}"
            found.add(label)
    return found


# --- Check 2: Python lint coverage -----------------------------------
#
# `//:python_sources` is the filegroup `//tools:ruff_test` and
# `//tools/lint:pyright_test` lint. Bazel's `glob` cannot cross a package
# boundary, so that filegroup is assembled by hand from these roots — and
# a `.py` added anywhere else would simply go unlinted, with both tests
# still green. That is the same "gate that cannot fail" shape that let
# pyright sit on a non-existent `schemas/` directory for months.
#
# Keep in sync with `//:python_sources` in BUILD.bazel and with
# `[tool.pyright] include` in pyproject.toml. Adding a root means editing
# all three; this check is what makes forgetting one an error.
PYTHON_LINT_ROOTS: tuple[str, ...] = (
    "datalib/backend/doltlite_facts",
    "datalib/backend/etl/providers/lightroom/tests/capture_time",
    "datalib/backend/lightroom_retime/tests",
    "datalib/reader",
    "examples",
    "scripts",
    "tests/fixtures",
    "tools",
)

# Vendored subtrees are upstream-owned — excluded from ruff via
# `[tool.ruff] extend-exclude` and from pyright via `[tool.pyright]
# exclude`, so they must be excluded here too or this check would demand
# coverage the lint config deliberately declines to provide.
VENDORED_PREFIXES: tuple[str, ...] = ("third-party/",)


def _tracked_python_files(root: Path) -> list[str]:
    """Every git-tracked `*.py`, repo-relative, vendored trees removed."""
    return [
        p for p in _git_ls_files(root, "*.py") if not p.startswith(VENDORED_PREFIXES)
    ]


def _check_python_coverage(root: Path) -> int:
    """Fail if any first-party `.py` sits outside PYTHON_LINT_ROOTS."""
    stray = [
        p
        for p in _tracked_python_files(root)
        if not p.startswith(tuple(f"{r}/" for r in PYTHON_LINT_ROOTS))
    ]
    if stray:
        print("ERROR: Python file(s) outside the Bazel lint roots:", file=sys.stderr)
        for path in sorted(stray):
            print(f"  - {path}", file=sys.stderr)
        print(
            "\nThese are linted by neither //tools:ruff_test nor "
            "//tools/lint:pyright_test.\nEither move them under one of "
            f"{list(PYTHON_LINT_ROOTS)}, or add the new root in all three "
            "places:\n"
            "  - PYTHON_LINT_ROOTS in scripts/lint_repo.py\n"
            "  - the `python_sources` filegroup in BUILD.bazel (plus a\n"
            "    per-package filegroup if the new root is its own package)\n"
            "  - `[tool.pyright] include` in pyproject.toml",
            file=sys.stderr,
        )
        return 1

    pyright_include = _pyright_include(root)
    if pyright_include != list(PYTHON_LINT_ROOTS):
        print(
            "ERROR: `[tool.pyright] include` in pyproject.toml is "
            f"{pyright_include}, but PYTHON_LINT_ROOTS is "
            f"{list(PYTHON_LINT_ROOTS)}.\nThey must match, or `bazel test` "
            "and `uv run pyright` check different files.",
            file=sys.stderr,
        )
        return 1

    print(f"OK: Python lint roots {list(PYTHON_LINT_ROOTS)} cover every tracked *.py.")
    return 0


def _pyright_include(root: Path) -> list[str]:
    with (root / "pyproject.toml").open("rb") as fh:
        return tomllib.load(fh).get("tool", {}).get("pyright", {}).get("include", [])


def _repo_root() -> Path:
    """The source tree to lint.

    Under `bazel run` this script executes out of a runfiles tree, so
    `__file__` points at a symlink farm rather than the checkout and
    `git ls-files` would find nothing. Bazel sets
    `BUILD_WORKSPACE_DIRECTORY` to the real workspace for exactly this
    case; prefer it, and fall back to the `__file__` walk so a direct
    `uv run python scripts/lint_repo.py` still works.
    """
    if ws := os.environ.get("BUILD_WORKSPACE_DIRECTORY"):
        return Path(ws)
    return Path(__file__).resolve().parent.parent


def main() -> int:
    root = _repo_root()
    rc = _check_no_sandbox(root)
    rc |= _check_python_coverage(root)
    rc |= _check_module_lock_committed(root)
    rc |= _check_manual_targets_still_build(root)
    rc |= _check_source_grid(root)
    rc |= _check_workflows_no_empty_arrays(root)
    rc |= _check_workflow_tokens(root)
    rc |= _check_no_floating_npx(root)
    rc |= _check_pools_never_recycle(root)
    rc |= _check_icons(root)
    rc |= _check_no_hand_rolled_atomic_write(root)
    rc |= _check_cargo_manifest_crates_used(root)
    rc |= _check_bound_lists_are_chunked(root)
    rc |= _check_try_get_keeps_its_error(root)
    rc |= _check_no_playback_set_var(root)
    rc |= _check_no_ui_code_sinks(root)
    rc |= _check_card_children_carry_styles(root)
    rc |= _check_stores_open_by_literal_path(root)
    rc |= _check_runner_names_no_step_program(root)
    rc |= _check_sql_names_are_unique(root)
    rc |= _check_server_names_step_program_where_listed(root)
    rc |= _check_kinds_are_composed_in_kinds_rs(root)
    rc |= _check_sqlite_comes_from_the_bindings(root)
    rc |= _check_cargo_crates(root)
    return rc


# --- Check 10: no empty bash arrays in workflow steps -------------------
#
# A `run:` step is bash with `set -e` on every runner, and the macOS
# runners' bash is 3.2, where `"${arr[@]}"` on an empty array is an
# "unbound variable" under `set -u` (4.4 fixed it). The idiom that
# trips it is always the same three lines — `arr=()`, a conditional
# append, the expansion — and the first of them is the one a regex can
# see. v0.35.0's `runtime` job failed its mac leg on exactly this, on
# its first run. Two branches, or a scalar, say the same thing.
_EMPTY_ARRAY = re.compile(r"^\s*[A-Za-z_][A-Za-z0-9_]*=\(\s*\)\s*(#.*)?$")


def _check_workflows_no_empty_arrays(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, ".github/workflows/*.yml"):
        for lineno, line in enumerate((root / rel).read_text().splitlines(), 1):
            if _EMPTY_ARRAY.match(line):
                hits.append(f"  {rel}:{lineno}: {line.strip()}")
    if not hits:
        print("OK: no workflow step initializes an empty bash array.")
        return 0
    print(
        "ERROR: a workflow step initializes an empty bash array:\n\n"
        + "\n".join(hits)
        + "\n\n  Expanding it (\"${arr[@]}\") is 'unbound variable' under `set -u`\n"
        "  on the macOS runners' bash 3.2. Write two branches, or a scalar.",
        file=sys.stderr,
    )
    return 1


# --- Check 21: a build cannot reach a write token or the signing key ----
#
# GitHub grants a token's permissions per job, never per step, and a hosted
# runner's passwordless sudo lets a job's processes read the runner's
# memory, so the only boundary is the job. docs/dev/release_steps.md
# §"Who holds what" has the table this holds the workflow to. A release
# also reads no cache anything on `main` can write: bazel verifies no entry,
# so a cache would decide what ships (docs/dev/security_posture.md).
_CHECKOUTS_THAT_PUSH = {".github/workflows/cargo-update.yml"}
_RELEASE_WRITE_GRANTS = {
    "publish-release": {"contents"},
    "macos-app-sign": {"id-token"},
    "docker-image": {"packages"},
    "docker-image-cuda": {"packages"},
    "docker-publish": {"packages"},
    "docker-publish-cuda": {"packages"},
    "attest": {"id-token", "attestations", "packages"},
}
# Publishes on a tag, so what holds for a release holds for it.
_READER_WORKFLOW = ".github/workflows/reader-wheels.yml"
_READER_WRITE_GRANTS = {"publish": {"id-token"}}
_CHECKOUT = re.compile(r"^(\s*)- uses: actions/checkout@")
_PERSIST = re.compile(r"^\s*persist-credentials:\s*(true|false)\b")
_JOB = re.compile(r"^  ([A-Za-z0-9_-]+):\s*(#.*)?$")
_PERMISSIONS = re.compile(r"^(\s*)permissions:\s*([^\s#]*)")
_WRITE_GRANT = re.compile(r"^\s*([a-z-]+):\s*write\b")
_BUILD_COMMAND = re.compile(
    r"\bbazel\b|setup-bazel|cargo build|tauri build|build-signed-app\.sh compile"
)
_CACHE_USE = re.compile(
    r"build.?buddy|bazelrc\.user|remote_cache|remote_header|actions/cache"
    r"|--cache-from|--cache-to|type=gha",
    re.IGNORECASE,
)
_DOWNLOAD_ARTIFACT = re.compile(r"^(\s*)- uses: actions/download-artifact@")
_DOWNLOAD_PATH = re.compile(r"^\s*path:\s*\$\{\{\s*runner\.temp\s*\}\}/")
_UNPACKS_WITH_TAR = re.compile(r"\btar\b.*(\s-?[a-zA-Z]*x[a-zA-Z]*\b|--extract)")
_CHECKED_UNPACK = "scripts/release/unpack_compiled_app.py"
_MIRRORED_IMAGE = re.compile(r"\bimage[:=]\s*[\"']?(mirror\.gcr\.io/[^\s\"']+)")
_ACTION_CACHE_INPUTS = {
    "setup-bazel": [
        "bazelisk-cache",
        "disk-cache",
        "repository-cache",
        "external-cache",
    ],
    "setup-qemu-action": ["cache-image"],
    "setup-buildx-action": ["cache-binary"],
    "setup-uv": ["enable-cache"],
}


def checkout_token_settings(text: str) -> list[tuple[int, str | None]]:
    """Each checkout's line number and its `persist-credentials`, if it has one."""
    lines = text.splitlines()
    found: list[tuple[int, str | None]] = []
    for index, line in enumerate(lines):
        checkout = _CHECKOUT.match(line)
        if not checkout:
            continue
        setting = None
        for following in lines[index + 1 :]:
            indent = len(following) - len(following.lstrip())
            if following.strip() and indent <= len(checkout.group(1)):
                break
            persist = _PERSIST.match(following)
            if persist:
                setting = persist.group(1)
        found.append((index + 1, setting))
    return found


def workflow_write_grants(
    text: str,
) -> tuple[dict[str | None, set[str]], dict[str, list[str]]]:
    """What each job is granted (None: the workflow's default), and each job's lines."""
    grants: dict[str | None, set[str]] = {}
    bodies: dict[str, list[str]] = {}
    job: str | None = None
    in_jobs = False
    permissions_indent: int | None = None
    for line in text.splitlines():
        if line.startswith("jobs:"):
            in_jobs = True
            continue
        job_header = _JOB.match(line) if in_jobs else None
        if job_header:
            name: str = job_header.group(1)
            job = name
            bodies[name] = []
            permissions_indent = None
            continue
        if job is not None and not line.lstrip().startswith("#"):
            bodies[job].append(line)
        indent = len(line) - len(line.lstrip())
        if permissions_indent is not None:
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            if indent <= permissions_indent:
                permissions_indent = None
            else:
                write = _WRITE_GRANT.match(line)
                if write:
                    grants.setdefault(job, set()).add(write.group(1))
                continue
        permissions = _PERMISSIONS.match(line)
        if permissions:
            if permissions.group(2) == "write-all":
                grants.setdefault(job, set()).add("write-all")
            permissions_indent = len(permissions.group(1))
    return grants, bodies


def artifact_download_problems(text: str) -> list[str]:
    """An artifact lands on top of the checkout unless it is sent somewhere else.

    A download replaces whatever is at the same path, and a build's scripts can
    reach the token that uploads artifacts, so one could replace the script a
    later step runs.
    """
    lines = text.splitlines()
    problems: list[str] = []
    for index, line in enumerate(lines):
        download = _DOWNLOAD_ARTIFACT.match(line)
        if not download:
            continue
        step: list[str] = []
        for following in lines[index + 1 :]:
            indent = len(following) - len(following.lstrip())
            if following.strip() and indent <= len(download.group(1)):
                break
            step.append(following)
        if not any(_DOWNLOAD_PATH.match(entry) for entry in step):
            problems.append(
                f"line {index + 1}: a download-artifact whose `path:` is not under runner.temp"
            )
    return problems


def signing_unpack_problems(text: str) -> list[str]:
    """The signing job runs scripts from its checkout, so tar never unpacks a build's archive there."""
    _, bodies = workflow_write_grants(text)
    body = bodies.get("macos-app-sign", [])
    problems = [
        f"job macos-app-sign unpacks with tar: {line.strip()}"
        for line in body
        if _UNPACKS_WITH_TAR.search(line)
    ]
    if not any(_CHECKED_UNPACK in line for line in body):
        problems.append(f"job macos-app-sign must unpack through {_CHECKED_UNPACK}")
    return problems


def release_grant_problems(text: str) -> list[str]:
    return signing_unpack_problems(text) + publishing_problems(
        text, _RELEASE_WRITE_GRANTS
    )


def reader_grant_problems(text: str) -> list[str]:
    return publishing_problems(text, _READER_WRITE_GRANTS)


def publishing_problems(text: str, write_grants: dict[str, set[str]]) -> list[str]:
    """A workflow that publishes: each write grant on the job meant to hold it, no
    build in such a job, and no cache anywhere."""
    grants, bodies = workflow_write_grants(text)
    problems: list[str] = artifact_download_problems(text)
    for job, granted in grants.items():
        allowed = write_grants.get(job, set()) if job else set()
        for permission in sorted(granted - allowed):
            where = f"job {job}" if job else "the workflow's default"
            problems.append(f"{where} grants {permission}: write")
    for job, allowed in write_grants.items():
        for permission in sorted(allowed - grants.get(job, set())):
            problems.append(f"job {job} needs {permission}: write to do its work")
        for line in bodies.get(job, []):
            if _BUILD_COMMAND.search(line):
                problems.append(
                    f"job {job} holds a write grant and runs a build: {line.strip()}"
                )
    code = [line for line in text.splitlines() if not line.lstrip().startswith("#")]
    for line in code:
        if _CACHE_USE.search(line):
            problems.append(f"a release reads no cache, but: {line.strip()}")
    for action, inputs in _ACTION_CACHE_INPUTS.items():
        uses = sum(f"/{action}@" in line for line in code)
        for name in inputs:
            turned_off = sum(line.strip() == f"{name}: false" for line in code)
            if turned_off < uses:
                problems.append(
                    f"a release reads no cache: {action} needs {name}: false"
                )
    return problems


_RELEASE_KEY_ENVIRONMENT = (
    "environment: ${{ github.event_name == 'push' && 'main-ci' || '' }}"
)


def release_key_problems(text: str) -> list[str]:
    """Jobs naming the release org's key outside the environment only `main` may use."""
    _, bodies = workflow_write_grants(text)
    return [
        f"job {job} names BUILD_BUDDY_RELEASE_API_KEY outside the main-ci environment"
        for job, lines in bodies.items()
        if any("BUILD_BUDDY_RELEASE_API_KEY" in line for line in lines)
        and not any(line.strip() == _RELEASE_KEY_ENVIRONMENT for line in lines)
    ]


def floating_images(text: str) -> list[str]:
    """Third-party images a workflow names by a tag someone else can move."""
    return [
        image.group(1)
        for line in text.splitlines()
        if not line.lstrip().startswith("#")
        and (image := _MIRRORED_IMAGE.search(line))
        and "@sha256:" not in image.group(1)
    ]


def _check_workflow_tokens(root: Path) -> int:
    problems: list[str] = []
    for rel in _git_ls_files(root, ".github/workflows/*.yml"):
        problems += [
            f"{rel}: {image} is not pinned by digest"
            for image in floating_images((root / rel).read_text())
        ]
        for lineno, setting in checkout_token_settings((root / rel).read_text()):
            if setting is None:
                problems.append(
                    f"{rel}:{lineno}: a checkout without `persist-credentials: false`"
                )
            elif setting == "true" and rel not in _CHECKOUTS_THAT_PUSH:
                problems.append(
                    f"{rel}:{lineno}: `persist-credentials: true` in a workflow that does not push"
                )
        problems += [
            f"{rel}: {p}" for p in release_key_problems((root / rel).read_text())
        ]
    release = ".github/workflows/release.yml"
    problems += [
        f"{release}: {p}" for p in release_grant_problems((root / release).read_text())
    ]
    problems += [
        f"{_READER_WORKFLOW}: {p}"
        for p in reader_grant_problems((root / _READER_WORKFLOW).read_text())
    ]
    if not problems:
        print(
            "OK: no build can reach a write token or the signing key, and a release reads no cache."
        )
        return 0
    print(
        "ERROR: a workflow leaves a token or a grant where a build can reach it:\n\n"
        + "\n".join(f"  {p}" for p in problems)
        + '\n\n  See docs/dev/release_steps.md, "Who holds what".',
        file=sys.stderr,
    )
    return 1


# --- Check 9: the README's source grid matches the docs ---------------
#
# The README shows one cell per source, in one table per support tier,
# each cell linking to its section of docs/user/getting_your_data.md;
# that doc has one `## ` section per source, opening with its
# `type = "…"`. Both are hand-kept, and the markdown table the grid
# replaced had quietly dropped three sources.
# So: every type all_sources.toml or the wizard's catalog knows has a
# section, every section has a cell, every cell's anchor and image
# resolve, and each table and the doc are alphabetical.
_GRID_CELL = re.compile(
    r'<a href="docs/user/getting_your_data\.md#([^"]+)">(.*?)<br><b>(.*?)</b></a>',
    re.DOTALL,
)
_GRID_IMAGE = re.compile(r'(?:src|srcset)="([^"]+)"')
_DOC_TYPE_LINE = re.compile(r'^`type = "([a-z_]+)"`', re.MULTILINE)
_CATALOG_TYPE = re.compile(r'\btype: "([a-z_]+)"')


def _github_slug(heading: str) -> str:
    """GitHub's anchor for a heading: lowercase, punctuation dropped,
    spaces to hyphens. Backticks count as punctuation."""
    text = heading.strip().lower()
    text = re.sub(r"[^\w\s-]", "", text)
    return re.sub(r"\s", "-", text)


def _readme_grid(root: Path) -> str:
    text = (root / "README.md").read_text(encoding="utf-8")
    start = text.index("## Supported data sources")
    end = text.index("\n## ", start + 1)
    return text[start:end]


def _doc_sections(root: Path) -> list[tuple[str, str, list[str]]]:
    """(heading, slug, types declared in that section), in file order."""
    text = (root / "docs/user/getting_your_data.md").read_text(encoding="utf-8")
    sections: list[tuple[str, str, list[str]]] = []
    for chunk in re.split(r"^## ", text, flags=re.MULTILINE)[1:]:
        heading, _, body = chunk.partition("\n")
        sections.append((heading, _github_slug(heading), _DOC_TYPE_LINE.findall(body)))
    return sections


def _known_source_types(root: Path) -> set[str]:
    with open(root / "docs/user/config_examples/all_sources.toml", "rb") as fh:
        groups = tomllib.load(fh).get("groups", [])
    types = {g["type"] for g in groups if "type" in g}
    catalog = (root / "datalib/ui/src/config/catalog.ts").read_text(encoding="utf-8")
    types.update(_CATALOG_TYPE.findall(catalog))
    return types


def _check_source_grid(root: Path) -> int:
    bad: list[str] = []
    grid = _readme_grid(root)
    cells = _GRID_CELL.findall(grid)
    sections = _doc_sections(root)
    slugs = {slug for _, slug, _ in sections}

    for anchor, _, label in cells:
        if anchor not in slugs:
            bad.append(
                f'README cell "{label}" links to #{anchor}, which is not a heading'
            )
    for path in _GRID_IMAGE.findall(grid):
        if not (root / path).is_file():
            bad.append(f"README grid image {path} does not exist")

    linked = {anchor for anchor, _, _ in cells}
    declared: dict[str, str] = {}
    for heading, slug, types in sections:
        if not types:
            bad.append(
                f'getting_your_data.md "## {heading}" opens with no `type = "…"` line'
            )
        for t in types:
            declared[t] = slug
        if types and slug not in linked:
            bad.append(
                f'getting_your_data.md "## {heading}" has no cell in the README grid'
            )
    for t in sorted(_known_source_types(root) - set(declared)):
        bad.append(f"source type `{t}` has no section in getting_your_data.md")

    for n, table in enumerate(re.findall(r"<table>.*?</table>", grid, re.DOTALL), 1):
        labels = [
            re.sub(r"&amp;", "&", label) for _, _, label in _GRID_CELL.findall(table)
        ]
        if labels != sorted(labels, key=str.casefold):
            bad.append(f"README grid table {n}'s cells are not in alphabetical order")
    headings = [h for h, _, _ in sections]
    if headings != sorted(headings, key=str.casefold):
        bad.append("getting_your_data.md sections are not in alphabetical order")

    if not bad:
        print(
            f"OK: README grid has {len(cells)} sources, each with a section in "
            "getting_your_data.md, and every known type is among them."
        )
        return 0
    print(
        "ERROR: the README's source grid and getting_your_data.md disagree:",
        file=sys.stderr,
    )
    for b in bad:
        print(f"  - {b}", file=sys.stderr)
    print(
        "\nA source is a cell in README.md § Supported data sources, linking to\n"
        "`docs/user/getting_your_data.md#<slug>`, and a `## <Name>` section there\n"
        'opening with a `type = "<type>"` line. Add both, in alphabetical order.',
        file=sys.stderr,
    )
    return 1


# --- Check 3: MODULE.bazel.lock is committed -------------------------
#
# `.bazelrc` explains why local bazel runs `--lockfile_mode=update`
# (CI-only `error` would fail a dev's build before they could
# regenerate). The cost of that choice is that bazel repairs the lock
# *silently*: a green local `bazelisk test //...` proves nothing about
# whether the file on disk is the file in the commit.
#
# That gap has a specific bite. Resolving a merge that touches both
# `Cargo.lock` and `MODULE.bazel.lock` — take one side for the generated
# file, commit, run the gate — leaves bazel's repair as an uncommitted
# change *after* the merge commit, where nothing looks at it. CI then
# aborts during module resolution and never runs a test, so the failure
# arrives as "no test targets were found" rather than anything about
# lockfiles.
#
# This closes it from the other end. `bazel run //:lint_repo` is itself
# a bazel invocation, so module resolution has already rewritten the
# lock by the time this function runs — meaning a dirty file here means
# "bazel just repaired it, commit the result".
#
# No-op in CI: the job runs this against a fresh checkout (and with
# `--config=ci`, which aborts earlier anyway), so the file cannot be
# dirty there. This is purely a local guard.
LOCK = "MODULE.bazel.lock"


def _check_module_lock_committed(root: Path) -> int:
    proc = subprocess.run(
        ["git", "status", "--porcelain", "--", LOCK],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        # Don't turn a git problem into a lint failure — `_git_ls_files`
        # already fails loudly if git cannot read the repo at all.
        print(
            f"WARNING: could not check {LOCK} (git exit "
            f"{proc.returncode}): {proc.stderr.strip()}",
            file=sys.stderr,
        )
        return 0

    if not proc.stdout.strip():
        print(f"OK: {LOCK} matches the commit.")
        return 0

    print(
        f"ERROR: {LOCK} has uncommitted changes.\n\n"
        "  Bazel re-resolved the module graph and rewrote it (the local\n"
        "  `--lockfile_mode=update` default). CI runs `--lockfile_mode=error`\n"
        "  and will abort during module resolution -- before any test -- if\n"
        "  this file does not match its inputs.\n\n"
        "  Commit it:\n\n"
        f"      git add {LOCK} && git commit -m 'regenerate {LOCK}'\n\n"
        "  Expected after any dependency change, and after any merge that\n"
        "  touches both this file and datalib/backend/Cargo.lock. If a\n"
        "  version bump was involved, re-run the gate once more: the\n"
        "  crate_universe extension also rewrites Cargo.lock on the first\n"
        "  pass, which invalidates the hash it just recorded (see .bazelrc).",
        file=sys.stderr,
    )
    return 1


def _check_no_sandbox(root: Path) -> int:
    actual = _scan(root)
    allowed = set(ALLOWED_NO_SANDBOX)

    unexpected = actual - allowed
    missing = allowed - actual

    if not unexpected and not missing:
        print(f"OK: {len(actual)} `no-sandbox` rule(s), all allowlisted.")
        return 0

    if unexpected:
        print("ERROR: unexpected `no-sandbox` tag in:", file=sys.stderr)
        for label in sorted(unexpected):
            print(f"  - {label}", file=sys.stderr)
        print(
            "\nIf this rule genuinely needs to run unsandboxed, add it to "
            "ALLOWED_NO_SANDBOX in scripts/lint_repo.py with a one-"
            "line rationale. If it doesn't, drop the `no-sandbox` tag.",
            file=sys.stderr,
        )

    if missing:
        print(
            "\nERROR: allowlisted `no-sandbox` rule no longer present:", file=sys.stderr
        )
        for label in sorted(missing):
            rationale = ALLOWED_NO_SANDBOX.get(label, "<no rationale>")
            print(f"  - {label}  ({rationale})", file=sys.stderr)
        print(
            "\nIf the rule was renamed or removed intentionally, update "
            "ALLOWED_NO_SANDBOX in scripts/lint_repo.py to match.",
            file=sys.stderr,
        )

    return 1


# --- Check 7: `manual` targets must still be built somewhere ---------
#
# `manual` keeps a target out of `//...` expansion. That is what the live
# tests want -- they talk to third-party services with the host's
# credentials, and CI must never run them. But it also means CI never
# *builds* them, so one can stop compiling and nothing says so.
#
# `gmail_live` did exactly that: it broke when `FetchOptions` gained its
# non-defaultable `db` field and stayed broken until someone tried to run
# it, at which point the Gmail bug it should have been guarding had
# already shipped.
#
# `build_test` (bazel_skylib) builds a target and runs nothing, and a
# `manual` dependency is still built when something depends on it --
# the tag only affects target-pattern expansion. So each package with a
# `manual` target carries a `build_test` naming it, and this check is
# what keeps that pairing from drifting.
_MANUAL_TAG = re.compile(r'^\s*"manual"\s*,?\s*$|tags\s*=\s*\[[^\]]*"manual"')
_BUILD_TEST_LOCAL_TARGET = re.compile(r'"(:[A-Za-z0-9_.+-]+)"')


def _build_test_targets(text: str) -> set[str]:
    """Same-package labels named by any `build_test(...)` in `text`."""
    out: set[str] = set()
    for m in re.finditer(r"\bbuild_test\s*\(", text):
        depth, i = 0, m.end() - 1
        while i < len(text):
            if text[i] == "(":
                depth += 1
            elif text[i] == ")":
                depth -= 1
                if depth == 0:
                    break
            i += 1
        block = text[m.end() : i]
        out.update(t[1:] for t in _BUILD_TEST_LOCAL_TARGET.findall(block))
    return out


def _manual_targets(root: Path) -> tuple[set[str], set[str]]:
    """`(covered, uncovered)` sets of `//<package>:<name>` tagged `manual`."""
    covered: set[str] = set()
    uncovered: set[str] = set()
    for build_file in _build_files(root):
        text = build_file.read_text()
        if '"manual"' not in text:
            continue
        lines = text.splitlines()
        package = build_file.parent.relative_to(root).as_posix()
        built = _build_test_targets(text)
        for i, line in enumerate(lines):
            if not _MANUAL_TAG.search(line):
                continue
            name = _find_enclosing_rule_name(lines, i)
            if name is None:
                print(
                    f"WARNING: {build_file}:{i + 1} is tagged manual but no "
                    "enclosing rule name was found; check it by hand.",
                    file=sys.stderr,
                )
                continue
            label = f"//{package}:{name}"
            (covered if name in built else uncovered).add(label)
    return covered, uncovered


def _check_manual_targets_still_build(root: Path) -> int:
    covered, uncovered = _manual_targets(root)
    if not uncovered:
        print(f"OK: {len(covered)} `manual` target(s), all covered by a build_test.")
        return 0

    print(
        "ERROR: `manual` target with nothing to build it, so it can rot unnoticed:",
        file=sys.stderr,
    )
    for label in sorted(uncovered):
        print(f"  - {label}", file=sys.stderr)
    print(
        "\nAdd it to the `build_test` in its own BUILD.bazel (creating one "
        "if the package has none):\n\n"
        '    load("@bazel_skylib//rules:build_test.bzl", "build_test")\n\n'
        "    build_test(\n"
        '        name = "manual_targets_build",\n'
        '        targets = [":<the target>"],\n'
        "    )\n",
        file=sys.stderr,
    )
    return 1


# --- Check 11: no floating `npx -y latchkey` --------------------------
#
# The code pins it (`LATCHKEY_VERSION` in
# datalib/backend/runtime/src/node_runtime.rs), the installer puts a `latchkey` launcher on
# the PATH, and the app renders the pinned form in every hint it shows.
# The docs were the one place the version floated (#140): `npx -y
# latchkey auth set … $(pbpaste)` hands a session cookie to whatever npm
# served as `latest` that minute. So the only spellings allowed are the
# bare launcher (`latchkey …`), or a runner given the package at an exact
# version: `npx -y latchkey@3.21.0`, or the pin as a placeholder
# (`@<LATCHKEY_VERSION>`, `@{LATCHKEY_VERSION}`, `@${LATCHKEY_VERSION}`).
# `@latest`, `@3` and no version at all are refused.
#
# Every package a runner is handed counts, `-p`/`--package` included;
# after one of those, the next word is the command, not a package. A
# package named last in a backtick span (`npx -y latchkey` in a sentence
# about the rule) is prose about the command, not the command.
_PACKAGE_RUNNER = re.compile(
    r"(?<![\w-])(?:npx|bunx|bun\s+x|npm\s+exec|npm\s+x|pnpm\s+dlx|yarn\s+dlx)\b"
)
_PINNED_PACKAGES = ("latchkey",)
_EXACT_VERSION = re.compile(
    r"\d+\.\d+\.\d+|<[A-Za-z_]+>|\{[A-Za-z_]+\}|\$\{?[A-Za-z_]+\}?"
)
_COMMAND_ENDS = re.compile(r"[;|&)`]")


def _runner_packages(command: str) -> list[str]:
    """The packages a runner invocation names, from the words after it."""
    words = command.split()
    packages: list[str] = []
    named_by_flag = False
    i = 0
    while i < len(words):
        word = words[i]
        if word in ("-p", "--package"):
            packages.append(words[i + 1] if i + 1 < len(words) else "")
            named_by_flag = True
            i += 2
        elif word.startswith("--package="):
            packages.append(word.split("=", 1)[1])
            named_by_flag = True
            i += 1
        elif word.startswith("-"):
            i += 1
        else:
            if not named_by_flag:
                packages.append(word)
            break
    return [p.strip("\"'") for p in packages]


def _unpinned(package: str) -> bool:
    for name in _PINNED_PACKAGES:
        if package == name:
            return True
        if package.startswith(name + "@"):
            return _EXACT_VERSION.fullmatch(package[len(name) + 1 :]) is None
    return False


def floating_npx(line: str) -> bool:
    """Whether `line` runs latchkey through a runner at no exact version."""
    for runner in _PACKAGE_RUNNER.finditer(line):
        rest = line[runner.end() :]
        end = _COMMAND_ENDS.search(rest)
        command = rest[: end.start()] if end else rest
        packages = _runner_packages(command)
        last_word_is_a_package = command.split()[-1:] == packages[-1:]
        prose = end is not None and end.group() == "`" and last_word_is_a_package
        if any(_unpinned(p) for p in packages) and not prose:
            return True
    return False


_NPX_LINT_SUFFIXES = (
    ".md",
    ".toml",
    ".yaml",
    ".yml",
    ".sh",
    ".py",
    ".vue",
    ".ts",
    "Dockerfile",
)


def _check_no_floating_npx(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, "."):
        if rel.startswith("third-party/") or not rel.endswith(_NPX_LINT_SUFFIXES):
            continue
        if rel == "scripts/lint_repo_test.py":  # the refused spellings, as fixtures
            continue
        try:
            text = (root / rel).read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        for lineno, line in enumerate(text.splitlines(), 1):
            if floating_npx(line):
                hits.append(f"  {rel}:{lineno}: {line.strip()}")
    if not hits:
        print("OK: no floating `npx -y latchkey`.")
        return 0
    print(
        "ERROR: a command that resolves `latest` from npm at run time:\n\n"
        + "\n".join(hits)
        + "\n\n  Write `latchkey …` (the launcher the installer puts on the PATH)\n"
        "  or pin it exactly: `npx -y latchkey@<LATCHKEY_VERSION>`. The pin lives in\n"
        "  datalib/backend/runtime/src/node_runtime.rs.",
        file=sys.stderr,
    )
    return 1


# --- Check 12: every sqlx pool is built with recycling off ---------------
#
# A pool with `idle_timeout` or `max_lifetime` set — sqlx's defaults —
# spawns a maintenance task that loops `for _ in 0..pool.num_idle()`.
# In sqlx 0.9.0 that counter is an unsigned atomic that `release`
# increments only after it has handed the permit back, so a concurrent
# `acquire` can decrement it first and wrap it to `usize::MAX`. A
# maintenance task that reads it then never leaves its poll, and the
# runtime's drop waits on that worker forever: the `render_contract_test`
# exit stall (Sep 2026, datalib/backend/etl/README.md "Connection
# pools"). With both settings off, and no `min_connections`, sqlx spawns
# no task at all. A doltlite pool needs them off for its own reason too.
#
# The builder is read from `SqlitePoolOptions::new()` to the statement's
# `;`, which covers the one-chain form and the `let mut options = …;`
# form alike.
_POOL_BUILDER = re.compile(r"\b\w*PoolOptions(?:::<[^>]*>)?::new\(\)")
_POOL_SHORTCUT = re.compile(
    r"\b\w*Pool(?:::<[^>]*>)?::connect(?:_with|_lazy|_lazy_with)?\("
)
_RECYCLING_OFF = ("idle_timeout(None)", "max_lifetime(None)")


def _check_pools_never_recycle(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, "datalib/*.rs"):
        text = (root / rel).read_text(encoding="utf-8")
        for m in _POOL_BUILDER.finditer(text):
            end = text.find(";", m.end())
            builder = text[m.start() : end if end != -1 else len(text)]
            if not all(s in builder for s in _RECYCLING_OFF):
                lineno = text.count("\n", 0, m.start()) + 1
                hits.append(
                    f"  {rel}:{lineno}: a pool without idle_timeout(None) and max_lifetime(None)"
                )
        for m in _POOL_SHORTCUT.finditer(text):
            lineno = text.count("\n", 0, m.start()) + 1
            hits.append(
                f"  {rel}:{lineno}: {m.group(0)} builds a pool with sqlx's defaults"
            )
    if not hits:
        print("OK: every sqlx pool is built with recycling off.")
        return 0
    print(
        "ERROR: a sqlx pool with a maintenance task:\n\n"
        + "\n".join(hits)
        + "\n\n  Build it with `SqlitePoolOptions::new()` and chain\n"
        "  `.idle_timeout(None).max_lifetime(None)`. See lint_repo.py check 12.",
        file=sys.stderr,
    )
    return 1


# --- Check 13: one icon file per mark, for both themes and both places --
#
# An icon is a file in datalib/ui/src/assets/, named by its stem. Four
# things used to drift from it by hand: the Rust catalog the rows are
# built from and the browser's catalog the wizard reads (each names
# icons for the same types), the README's source grid, and the dark-theme
# copies the grid kept for solid-black marks. The copies are gone, and a
# mark may not flip its own fill under `prefers-color-scheme` either: the
# desktop app's WKWebView draws an `<img>` SVG with its light rule when
# the window opens dark. So: every icon a catalog names is a file; the
# two catalogs agree type for type; every SVG shows on each background it
# is drawn on, in the one set of colours it has; the grid uses the app's
# files, and docs/assets/ never holds a copy of one. The two catalogs also name each source, and those
# names are held to agree the same way.
_ICON_DIR = "datalib/ui/src/assets"
_RUST_CATALOG = "datalib/backend/columns/src/source_catalog.rs"
_RUST_ENTRY = re.compile(
    r'\be\(\s*"([a-z_]+)",\s*(?:None|Some\("([a-z_]+)"\)),\s*"([^"]*)",'
    r'\s*(?:None|Some\("([a-z_]+)"\)),?\s*\)'
)
_TS_FIELD = re.compile(r'^    (type|variantKey|icon|label): "([^"]+)",$')
_HEX = r"#[0-9A-Fa-f]{6}\b|#[0-9A-Fa-f]{3}\b"
_SVG_FILL = re.compile(r'\b(?:fill|stroke)="(' + _HEX + r')"')
_SVG_THEMED = re.compile(r"prefers-color-scheme")
_APP_BG = re.compile(r"--datalib-bg:\s*(#[0-9A-Fa-f]{6});")
# GitHub's own dark background; its light one is the app's white.
_GITHUB_DARK_BG = "#0d1117"
# A filled brand mark in its own colour clears this easily (WhatsApp's
# green on white is 2.0); black on the dark theme is 1.0.
_MIN_CONTRAST = 1.5


def _luminance(hex_colour: str) -> float:
    h = hex_colour.lstrip("#")
    if len(h) == 3:
        h = "".join(c * 2 for c in h)

    def channel(c: str) -> float:
        v = int(c, 16) / 255
        return v / 12.92 if v <= 0.03928 else ((v + 0.055) / 1.055) ** 2.4

    r, g, b = (channel(h[i : i + 2]) for i in (0, 2, 4))
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def _contrast(a: str, b: str) -> float:
    la, lb = sorted((_luminance(a), _luminance(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


_CatalogKey = tuple[str, str | None]


def _rust_catalog(root: Path) -> dict[_CatalogKey, tuple[str, str | None]]:
    """(type, variant) → (label, icon)."""
    text = (root / _RUST_CATALOG).read_text(encoding="utf-8")
    return {
        (t, v or None): (label, icon or None)
        for t, v, label, icon in _RUST_ENTRY.findall(text)
    }


def _ts_catalog(root: Path) -> dict[_CatalogKey, tuple[str, str | None]]:
    """(type, variantKey) → (label, icon)."""
    text = (root / "datalib/ui/src/config/catalog.ts").read_text(encoding="utf-8")
    body = text[text.index("export const CATALOG") :]
    body = body[: body.index("\n];")]
    out: dict[_CatalogKey, tuple[str, str | None]] = {}
    for entry in re.split(r"^  \{$", body, flags=re.MULTILINE)[1:]:
        fields: dict[str, str] = {}
        for line in entry.splitlines():
            if m := _TS_FIELD.match(line):
                fields[m.group(1)] = m.group(2)
        out[(fields["type"], fields.get("variantKey"))] = (
            fields["label"],
            fields.get("icon"),
        )
    return out


def _check_icons(root: Path) -> int:
    bad: list[str] = []
    icon_dir = root / _ICON_DIR
    files = {p.stem: p for p in icon_dir.iterdir() if p.suffix in (".svg", ".png")}

    rust_entries = _rust_catalog(root)
    ts_entries = _ts_catalog(root)
    rust = {key: icon for key, (_, icon) in rust_entries.items()}
    ts = {key: icon for key, (_, icon) in ts_entries.items()}
    if not rust or not ts:
        bad.append(f"read no entries from {_RUST_CATALOG} or catalog.ts")
    for where, catalog in ((_RUST_CATALOG, rust), ("catalog.ts", ts)):
        for (t, v), icon in sorted(catalog.items(), key=str):
            if icon and icon not in files:
                bad.append(
                    f"{where}: {t}/{v} names icon `{icon}`, not a file in {_ICON_DIR}/"
                )
    for key in sorted(ts, key=str):
        if key not in rust:
            bad.append(f"catalog.ts has {key[0]}/{key[1]}, which {_RUST_CATALOG} lacks")
            continue
        if ts[key] != rust[key]:
            bad.append(
                f"{key[0]}/{key[1]}: catalog.ts says `{ts[key]}`, "
                f"{_RUST_CATALOG} says `{rust[key]}`"
            )
        ts_label, rust_label = ts_entries[key][0], rust_entries[key][0]
        if ts_label != rust_label:
            bad.append(
                f'{key[0]}/{key[1]}: catalog.ts calls it "{ts_label}", '
                f'{_RUST_CATALOG} "{rust_label}"'
            )

    app_bgs = _APP_BG.findall(
        (root / "datalib/ui/src/theme.css").read_text(encoding="utf-8")
    )
    if len(app_bgs) < 2:
        bad.append("theme.css no longer sets --datalib-bg for a light and a dark theme")
    else:
        backgrounds = [
            ("the light theme", app_bgs[0]),
            ("the app's dark theme", app_bgs[1]),
            ("GitHub's dark theme", _GITHUB_DARK_BG),
        ]
        for stem, path in sorted(files.items()):
            if path.suffix != ".svg":
                continue
            svg = path.read_text(encoding="utf-8")
            if _SVG_THEMED.search(svg):
                bad.append(
                    f"{path.name} changes colour under prefers-color-scheme, which "
                    "the desktop app's WKWebView ignores when it opens dark; draw "
                    "it in colours that read on both themes"
                )
            palette = set(_SVG_FILL.findall(svg))
            if not palette:
                bad.append(
                    f"{path.name} draws with no #hex fill this check can measure"
                )
                continue
            for name, bg in backgrounds:
                best = max(_contrast(c, bg) for c in palette)
                if best < _MIN_CONTRAST:
                    bad.append(
                        f"{path.name} all but vanishes on {name} ({bg}): "
                        f"best contrast {best:.2f}, under {_MIN_CONTRAST}"
                    )

    grid = _readme_grid(root)
    if "<picture" in grid or "srcset" in grid:
        bad.append(
            "the README grid picks an image per theme; the icon should do that itself"
        )
    for rel in _GRID_IMAGE.findall(grid):
        if not rel.startswith((f"{_ICON_DIR}/", "docs/assets/")):
            bad.append(
                f"README grid image {rel} is in neither {_ICON_DIR}/ nor docs/assets/"
            )
    for path in (root / "docs/assets").iterdir():
        if (stem := path.stem.removesuffix("_dark")) in files:
            bad.append(
                f"docs/assets/{path.name} copies {files[stem].relative_to(root)}"
            )

    if not bad:
        print(
            f"OK: {len(files)} icons, each named alike by both catalogs, "
            "which call every source by one name, "
            "visible on both themes, and used by the README as they are."
        )
        return 0
    print("ERROR: the source icons have drifted:", file=sys.stderr)
    for b in bad:
        print(f"  - {b}", file=sys.stderr)
    print(
        f"\nAn icon is one file in {_ICON_DIR}/, named by its stem, drawn for both\n"
        "themes; see the README.md beside it.",
        file=sys.stderr,
    )
    return 1


# --- Check 14: one write-then-rename -----------------------------------
#
# Writing to a temp file and renaming it over the real one was hand-rolled
# nine times (#995). Five used a fixed temp name, so two writers on one
# path shared a temp file: one rename found it gone, and a reader could
# see one writer's bytes cut into the other's. Only two fsynced.
# `datalib_runtime::atomic` takes a fresh temp name per write and fsyncs
# before the rename. The signal is the rename itself, of a variable named
# for a temp file. Tests may still stage a file by hand.
_HAND_ROLLED_SWAP = re.compile(r"\bfs::rename\(\s*&?\w*(?:tmp|temp)\w*", re.IGNORECASE)

# Renames of a temp that is not a file of bytes, with the reason.
_SWAP_ALLOWED: dict[str, str] = {
    "datalib/backend/etl/src/blob_cas.rs": (
        "the temp is a SQLite database another connection fills through "
        "ATTACH; there are no bytes to hand to atomic::write"
    ),
}


def _check_no_hand_rolled_atomic_write(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, "datalib/*.rs"):
        if "/tests/" in rel or rel in _SWAP_ALLOWED:
            continue
        text = _without_test_module((root / rel).read_text(encoding="utf-8"))
        for m in _HAND_ROLLED_SWAP.finditer(text):
            lineno = text.count("\n", 0, m.start()) + 1
            hits.append(f"  {rel}:{lineno}: {m.group(0)}")
    if not hits:
        print("OK: every write-then-rename goes through datalib_runtime::atomic.")
        return 0
    print(
        "ERROR: a temp file renamed into place by hand:\n\n"
        + "\n".join(hits)
        + "\n\n  Use `datalib_runtime::atomic::write` (or `write_with` to stream,\n"
        "  `write_owner_only` for credentials). See lint_repo.py check 14.",
        file=sys.stderr,
    )
    return 1


# --- Check 15: every crate the Cargo manifest lists is used -------------
#
# The first-party crates have no Cargo.toml of their own for Bazel (check 28
# has the two cargo-only ones); datalib/backend/Cargo.toml is
# one list of the third-party crates, which crate_universe turns into
# `@datalib_crates//:<name>`. Bazel already fails on a target that names a
# crate the list lacks. This is the other direction: a crate nothing names
# any more still costs a resolve, a lockfile entry and a license review.
_CARGO_MANIFEST = "datalib/backend/Cargo.toml"
# `<crate>__<binary>` is the label crate_universe gives a crate's binary.
_CRATE_LABEL = re.compile(
    r"@datalib_crates//:([A-Za-z0-9_.-]+?)(?:__[A-Za-z0-9_.-]+)?\""
)


def _check_cargo_manifest_crates_used(root: Path) -> int:
    manifest = tomllib.loads((root / _CARGO_MANIFEST).read_text(encoding="utf-8"))
    listed = set(manifest.get("dependencies", {})) | set(
        manifest.get("dev-dependencies", {})
    )
    named: set[str] = set()
    for rel in _git_ls_files(root, "*BUILD.bazel") + _git_ls_files(root, "*.bzl"):
        named.update(_CRATE_LABEL.findall((root / rel).read_text(encoding="utf-8")))
    unused = sorted(listed - named)
    if not unused:
        print(f"OK: every crate {_CARGO_MANIFEST} lists is named by a BUILD.bazel.")
        return 0
    print(
        f"ERROR: {_CARGO_MANIFEST} lists crates no BUILD.bazel names:\n\n"
        + "\n".join(f"  {name}" for name in unused)
        + "\n\n  Delete them from the manifest and run tools/repin_cargo.sh.\n"
        "  See lint_repo.py check 15.",
        file=sys.stderr,
    )
    return 1


# --- Check 16: a `?` run is sized by a chunk, never by a whole set ------
#
# SQLite refuses a statement that binds more than 32,766 values. A `?,?,…`
# list sized from a load set passes every test, whose sets are small, and
# fails on the person with the big mailbox: email render's
# `thread_id IN (…)` did, on a full render of a JMAP account (#1156). So a
# list of values to match is bound as one JSON array,
# `IN (SELECT value FROM json_each(?))`, which has no limit; and a `?` run
# is sized from `chunk.len()` of a `.chunks(N)` loop, which is what a
# multi-row `VALUES` needs. `datalib/backend/etl/README.md` §"Binding a set
# of values" has the rule.
# Where a `?` run is built; the size expression follows.
_PLACEHOLDER_RUN = re.compile(
    r"""repeat_n\(\s*"\?"\s*,|vec!\[\s*"\?"\s*;|"\?,?\s*"\.repeat\("""
    r"""|push_placeholders\(\s*&mut\s+\w+\s*,"""
    r"""|(?<!fn )\bplaceholders\("""
)

# `?` runs sized by something that is not data, with the reason.
_RUN_ALLOWED: dict[tuple[str, str], str] = {
    (
        "datalib/backend/applets/src/unified_grid_and_search_index/problems.rs",
        "columns.len()",
    ): ("one row's VALUES, one `?` per column of a table the code declares"),
    ("datalib/backend/etl/render/src/search_terms.rs", "per_row"): (
        "the helper's own `(?, ?)` tuple; its callers are checked"
    ),
    ("datalib/backend/sql/src/values.rs", "columns"): (
        "one row's tuple, a `?` per column the caller writes; the rows are chunked"
    ),
}


def _size_expression(text: str, at: int) -> str:
    """The argument starting at `at`, up to its `,`, `)` or `]` at depth 0."""
    depth = 0
    for i in range(at, len(text)):
        c = text[i]
        if c in "([{":
            depth += 1
        elif c in ")]}":
            if depth == 0:
                return text[at:i].strip()
            depth -= 1
        elif c in ",;" and depth == 0:
            return text[at:i].strip()
    return text[at:].strip()


def _check_bound_lists_are_chunked(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, "datalib/*.rs"):
        if "/tests/" in rel:
            continue
        text = _without_test_module((root / rel).read_text(encoding="utf-8"))
        for m in _PLACEHOLDER_RUN.finditer(text):
            size = " ".join(_size_expression(text, m.end()).split())
            if size == "chunk.len()" or (rel, size) in _RUN_ALLOWED:
                continue
            lineno = text.count("\n", 0, m.start()) + 1
            hits.append(f"  {rel}:{lineno}: a `?` run sized by `{size}`")
    if not hits:
        print("OK: every `?` run is sized by a chunk.")
        return 0
    print(
        "ERROR: a `?` run sized by something other than a chunk:\n\n"
        + "\n".join(hits)
        + "\n\n  Bind the set as one JSON array, `IN (SELECT value FROM json_each(?))`,\n"
        "  or size the run from `chunk.len()` in a `.chunks(N)` loop. See\n"
        "  lint_repo.py check 16.",
        file=sys.stderr,
    )
    return 1


# --- Check 17: a `try_get(...)` keeps its error -------------------------
#
# `try_get` fails when the statement has no such column or the value is
# not the type asked for, and `.ok()`, `.ok().flatten()` and
# `.unwrap_or(..)` turn that failure into an empty value, and
# `let Ok(..) = ..try_get(..) else` into a row skipped: a column a
# query lost reads as nothing, and nobody hears of it. sqlx skips its
# type check for a NULL, and its SQLite decoders read a NULL as `""` or
# `0` (doltlite_facts' `a_null_read_as_a_bare_type_is_its_default_not_an_error`),
# so a column that may be NULL is read as `Option<T>`, with `?` like
# every other.
_TRY_GET_OK = re.compile(
    r"\btry_get(?:::<(?:[^<>]|<[^<>]*>)*>)?\((?:[^()]|\([^()]*\))*\)\s*\.(?:ok\(\)|unwrap_or)"
    r"|\blet\s+Ok\([^)]*\)\s*=\s*[\w.]*\btry_get\b"
)

# Files that spell the trap on purpose, with the reason.
_TRY_GET_OK_ALLOWED: dict[str, str] = {
    "datalib/backend/doltlite_facts/doltlite_facts.rs": (
        "the test that shows a NULL read as a bare type is its default"
    ),
}


def _check_try_get_keeps_its_error(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, "datalib/*.rs"):
        if rel in _TRY_GET_OK_ALLOWED:
            continue
        text = (root / rel).read_text(encoding="utf-8")
        for m in _TRY_GET_OK.finditer(text):
            line_start = text.rfind("\n", 0, m.start()) + 1
            if text[line_start : m.start()].lstrip().startswith("//"):
                continue
            lineno = text.count("\n", 0, m.start()) + 1
            hits.append(f"  {rel}:{lineno}: {' '.join(m.group(0).split())}")
    if not hits:
        print("OK: every `try_get(...)` keeps its error.")
        return 0
    print(
        "ERROR: a `try_get(...)` whose error becomes an empty value:\n\n"
        + "\n".join(hits)
        + "\n\n  Read the column with `?` (or `.context(..)?`), as `Option<T>` if it\n"
        "  can be NULL: a missing column or a value of another type is a bug to\n"
        "  hear about, not nothing. See lint_repo.py check 17.",
        file=sys.stderr,
    )
    return 1


# --- Check 18: playback is scoped, not set in the environment -----------
#
# `DATALIB_HTTP_PLAYBACK` and its siblings select the tape for a whole
# process: a step launched by a test, the fixture pipeline, an e2e
# backend. Set in a test with `set_var`, it is every test's in that
# binary, and they run in parallel. A test scopes its future to its tape
# instead (`datalib_etl_web::playback::scope`). The step's own
# `--playback-root` is the one in-process setter.
_PLAYBACK_SET_VAR = re.compile(
    r"\bset_var\(\s*(?:[\w:]*PLAYBACK\w*_ENV\b|\"DATALIB_HTTP_PLAYBACK)"
)
_PLAYBACK_SET_VAR_ALLOWED = {"datalib/backend/datalib_step/src/main.rs"}


def _check_no_playback_set_var(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, "datalib/*.rs"):
        if rel in _PLAYBACK_SET_VAR_ALLOWED:
            continue
        text = (root / rel).read_text(encoding="utf-8")
        for m in _PLAYBACK_SET_VAR.finditer(text):
            lineno = text.count("\n", 0, m.start()) + 1
            hits.append(f"  {rel}:{lineno}: {m.group(0)}")
    if not hits:
        print("OK: no test sets the playback environment variables.")
        return 0
    print(
        "ERROR: playback pointed at a tape through the environment:\n\n"
        + "\n".join(hits)
        + "\n\n  Run the future under `datalib_etl_web::playback::scope(<tape>, …)`;\n"
        "  `Playback::delay`, `hold` and `hold_sealed` set the rest.\n"
        "  See lint_repo.py check 18.",
        file=sys.stderr,
    )
    return 1


# --- Check 19: nothing in the UI turns a string into code or markup -----
#
# Card source is parsed as a call and never evaluated, and the app
# page's CSP has no 'unsafe-eval' (docs/dev/cards.md § "Card source").
# An evaluator anywhere in datalib/ui/src would need the CSP widened
# again and would undo that, so none is allowed: `Function`, with or
# without `new`, reached through the global object or not, `eval`, and a
# timer handed a string. A string drawn as HTML — set as markup however
# the property is named, inserted by the editing commands, parsed into a
# document or a fragment, or made a frame's document — or a module
# imported from a computed URL, is allowed only on a line the entry below
# names, with why the string is not data someone else wrote. And every
# SlickGrid spreads `TEXT_ONLY_GRID` (datalib/ui/src/grid/textOnly.ts),
# or a cell's formatter output is drawn as HTML; nothing else turns HTML
# rendering on or swaps the grid's sanitizer.
_UI_EVAL = re.compile(
    r"(?<![\w$.])Function\s*\(|\bnew\s+Function\b|\beval\s*\("
    r"|\b(?:globalThis|window|self|top|parent|frames)\s*"
    r"(?:\.\s*Function\b|\[\s*[\"'`]Function[\"'`]\s*\])"
    r"|\bset(?:Timeout|Interval)\s*\(\s*[\"'`]"
)
_UI_HTML_OR_IMPORT = re.compile(
    r"\.(?:inner|outer)HTML\s*\+?=(?!=)|\bv-html\b|\binsertAdjacentHTML\b"
    r"|[\"'`](?:inner|outer)HTML[\"'`]|[\"'`]insertHTML[\"'`]"
    r"|\bdocument\.write(?:ln)?\s*\(|\bimport\s*\(\s*(?![\"'])"
    r"|\bsetHTMLUnsafe\b|\bcreateContextualFragment\b|\bparseFromString\b"
    r"|\b(?:inner|outer)HTML\s*:|:(?:inner|outer)-?html\s*=|v-bind:(?:inner|outer)-?html\b"
    r"|\.srcdoc\s*=(?!=)|\bsrcdoc\s*:|:srcdoc\s*=|v-bind:srcdoc\b"
    r"|setAttribute(?:NS)?\s*\([^)]*[\"'`]srcdoc[\"'`]",
    re.IGNORECASE,
)
_UI_SLICKGRID = re.compile(r"\bnew\s+SlickVanillaGridBundle\b")
_UI_SLICKGRID_TEXT_ONLY = re.compile(r"\.\.\.TEXT_ONLY_GRID\b")
_UI_SLICKGRID_TEXT_ONLY_HOME = "datalib/ui/src/grid/textOnly.ts"
_UI_SLICKGRID_HTML_OPTION = re.compile(r"\benableHtmlRendering\s*:|\bsanitizer\s*:")
_UI_DOCUMENT_BODY = (
    "a document body, through the sanitizer, into the document frame, "
    "whose CSP has script-src 'none'"
)
# (file, the line as written, stripped) -> why it is not someone else's data.
_UI_SINK_ALLOWED = {
    (
        "datalib/ui/src/cards/ChatBody.ce.vue",
        "el.innerHTML = s.html;",
    ): _UI_DOCUMENT_BODY,
    (
        "datalib/ui/src/cards/ChatBody.ce.vue",
        'el.insertAdjacentHTML("beforeend", below.html);',
    ): _UI_DOCUMENT_BODY,
    (
        "datalib/ui/src/cards/ChatBody.ce.vue",
        'el.insertAdjacentHTML("afterbegin", above.html);',
    ): _UI_DOCUMENT_BODY,
    (
        "datalib/ui/src/cards/ChatBody.ce.vue",
        ':srcdoc="DOC_FRAME_SRCDOC"',
    ): "the frame's own fixed document (cards/docFrame.ts)",
    (
        "datalib/ui/src/cards/sanitize.ts",
        "t.innerHTML = clean;",
    ): "DOMPurify's own output, parsed again in an inert template to draw "
    "the file keys that are not held",
    (
        "datalib/ui/src/components/CardControls.vue",
        '<div class="card-help-body" v-html="help" />',
    ): "a card's help, which only the card's own code sets (cards/help.ts)",
    (
        "datalib/ui/src/cards/frontendRegistry.ts",
        "const mod = await import(/* @vite-ignore */ `/modules/${meta.component_hash}`);",
    ): "a component from /modules/<hash>, which only the token holder or a "
    "configured applet writes",
}


def ui_code_sinks(rel: str, text: str) -> tuple[list[str], set[tuple[str, str]]]:
    hits: list[str] = []
    allowed_seen: set[tuple[str, str]] = set()
    for lineno, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if stripped.startswith(("//", "*", "/*")):
            continue
        html = _UI_HTML_OR_IMPORT.search(line)
        if html and (rel, stripped) in _UI_SINK_ALLOWED:
            allowed_seen.add((rel, stripped))
            html = None
        sink = (
            _UI_EVAL.search(line)
            or html
            or (
                rel != _UI_SLICKGRID_TEXT_ONLY_HOME
                and _UI_SLICKGRID_HTML_OPTION.search(line)
            )
        )
        if sink:
            hits.append(f"  {rel}:{lineno}: {stripped}")
    grids = len(_UI_SLICKGRID.findall(text))
    if grids > len(_UI_SLICKGRID_TEXT_ONLY.findall(text)):
        hits.append(
            f"  {rel}: {grids} SlickGrid(s), not each spreading `TEXT_ONLY_GRID`"
        )
    return hits, allowed_seen


def _check_no_ui_code_sinks(root: Path) -> int:
    hits: list[str] = []
    seen: set[tuple[str, str]] = set()
    for rel in _git_ls_files(root, "datalib/ui/src"):
        if not rel.endswith((".ts", ".js", ".mjs", ".vue")) or ".test." in rel:
            continue
        try:
            text = (root / rel).read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        found, allowed = ui_code_sinks(rel, text)
        hits += found
        seen |= allowed
    for rel, line in sorted(_UI_SINK_ALLOWED.keys() - seen):
        hits.append(f"  _UI_SINK_ALLOWED names a line {rel} no longer has: {line}")
    if not hits:
        print(
            "OK: no evaluator in datalib/ui/src, and HTML from strings only where allowed."
        )
        return 0
    print(
        "ERROR: a string turned into code or markup in the UI:\n\n"
        + "\n".join(hits)
        + "\n\n  `new Function` and `eval` are never allowed: the page's CSP has no\n"
        "  'unsafe-eval', and neither are `Function(...)` or a timer given a string.\n"
        "  For HTML, set `textContent` instead; if the string\n"
        "  really is the app's own markup, add the line to _UI_SINK_ALLOWED in\n"
        "  scripts/lint_repo.py with the reason it is not someone else's data.",
        file=sys.stderr,
    )
    return 1


# --- Check 20: a store opens by its literal path ------------------------
#
# sqlx's `SqliteConnectOptions::from_str` reads a URL: it percent-decodes
# the path and cuts it at the first `?`. A data root under `x%41y` wrote
# its stores under a sibling `xAy` if there was one, and one holding a `?`
# could not open anything. `datalib_sqlite_open` is the one way to name a
# file, and `plain_sqlite::uri` the one URI, for the one thing that needs
# it: a new plain SQLite file. Tests may spell an open by hand.
_SQLITE_URL = re.compile(r'"sqlite:(?!:memory:")')
_FILENAME_NOT_URI = re.compile(r"\.filename\((?!\s*(?:\w+::)*plain_sqlite::uri\()")
_SQLITE_OPEN_HOME = "datalib/backend/sqlite_open/src/lib.rs"
_RUST_TEST_FILE = re.compile(r"(?:^|/)tests/|_tests?\.rs$|/doltlite_facts/")


def unliteral_opens(text: str) -> list[int]:
    """The 1-based lines of `text` that open a store by anything but its path."""
    hits = [*_SQLITE_URL.finditer(text), *_FILENAME_NOT_URI.finditer(text)]
    return sorted(text.count("\n", 0, m.start()) + 1 for m in hits)


def _check_stores_open_by_literal_path(root: Path) -> int:
    hits: list[str] = []
    for rel in _git_ls_files(root, "datalib/*.rs"):
        if _RUST_TEST_FILE.search(rel) or rel == _SQLITE_OPEN_HOME:
            continue
        text = _without_test_module((root / rel).read_text(encoding="utf-8"))
        lines = text.splitlines()
        for lineno in unliteral_opens(text):
            hits.append(f"  {rel}:{lineno}: {lines[lineno - 1].strip()}")
    if not hits:
        print("OK: every store opens by its literal path.")
        return 0
    print(
        "ERROR: a store opened by something other than its path:\n\n"
        + "\n".join(hits)
        + "\n\n  Use `datalib_sqlite_open::file(path)`, or `::revision(path, rev)`.\n"
        "  A `sqlite://` URL is percent-decoded and cut at the first `?`.\n"
        "  See lint_repo.py check 20.",
        file=sys.stderr,
    )
    return 1


# --- Check 22: a card's child component brings its styles into the card --
#
# A card is drawn in its own shadow root, which document-head styles do
# not reach. A plain `.vue` file's `<style>` block goes to the document
# head, so under `cards/` it styles nothing: the time-window box shipped
# as a bare list that way. A child with styles is `.ce.vue` and listed
# in its card's `styleSources`, or keeps them in a `.css` file the card
# includes (docs/dev/cards.md § "CardRender: the rendering contract").
def _check_card_children_carry_styles(root: Path) -> int:
    hits = [
        f"  {rel}"
        for rel in _git_ls_files(root, "datalib/ui/src/cards")
        if rel.endswith(".vue")
        and not rel.endswith(".ce.vue")
        and (root / rel).is_file()
        and re.search(
            r"^<style\b", (root / rel).read_text(encoding="utf-8"), re.MULTILINE
        )
    ]
    if not hits:
        print("OK: no plain .vue file under datalib/ui/src/cards has a <style> block.")
        return 0
    print(
        "ERROR: a plain .vue file under datalib/ui/src/cards has a <style> block:\n\n"
        + "\n".join(hits)
        + "\n\n  A card is drawn in a shadow root, and a plain .vue file's styles go to\n"
        "  the document head, which does not reach it. Rename the file to .ce.vue\n"
        "  and add it to its card's `styleSources`, or move the styles to a .css\n"
        "  file the card includes (docs/dev/cards.md)."
    )
    return 1


# --- Check 23: the runner never names datalib's own step program ---------
#
# `datalib-pipeline` is a general supervisor: everything it does with a step
# comes from the step's config entry, never from which program the step
# runs (datalib/backend/dag/README.md). A `datalib-step` in its
# code, or in the step graph's it runs, is how a special case for one
# program starts. Its tests may name it; a `#[cfg(test)] mod` block is
# cut out, its lines kept as blank so a hit's line number is the file's.
_RUNNER_SRCS = ("datalib/backend/dag/src/", "datalib/backend/step_graph/src/")
_STEP_PROGRAM = "datalib-step"
_TEST_MODULE_START = re.compile(r"^#\[cfg\(test\)\]\s*\nmod\s+\w+\s*\{", re.MULTILINE)


def outside_test_modules(text: str) -> str:
    """`text` with every top-level `#[cfg(test)] mod … { … }` blanked."""
    out = text
    for m in reversed(list(_TEST_MODULE_START.finditer(text))):
        end = text.find("\n}", m.end())
        end = len(text) if end == -1 else end + 2
        out = out[: m.start()] + re.sub(r"[^\n]", "", text[m.start() : end]) + out[end:]
    return out


def step_program_mentions(text: str) -> list[int]:
    """The 1-based lines outside test modules that name `datalib-step`."""
    return [
        i
        for i, line in enumerate(outside_test_modules(text).splitlines(), 1)
        if _STEP_PROGRAM in line
    ]


def _check_runner_names_no_step_program(root: Path) -> int:
    hits: list[str] = []
    rels = [rel for src in _RUNNER_SRCS for rel in _git_ls_files(root, f"{src}*.rs")]
    for rel in rels:
        path = root / rel
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        lines = text.splitlines()
        for lineno in step_program_mentions(text):
            hits.append(f"  {rel}:{lineno}: {lines[lineno - 1].strip()}")
    if not hits:
        print(
            f"OK: {', '.join(_RUNNER_SRCS)} name {_STEP_PROGRAM} only in their tests."
        )
        return 0
    print(
        f"ERROR: the runner's code names {_STEP_PROGRAM} outside its tests:\n\n"
        + "\n".join(hits)
        + "\n\n  The runner treats every step program alike. Give the behaviour a\n"
        "  config key, a verb, an event or an environment variable any program\n"
        "  may use, and leave the program's name out. See lint_repo.py check 23.",
        file=sys.stderr,
    )
    return 1


# --- Check 24: the server names datalib's own step program where listed --
#
# `datalib-http` gives `datalib-step` nothing a package's program could
# not get the same way, but for what AGENTS.md §"Three programs, one
# repo" allows: knowing the sources it offers and how to write and probe
# them, finding it by name, and the starter config. This lists the files
# where the server does that. A file not on it may not name the program,
# and a listed file that no longer does has to leave the list.
_SERVER_SRC = "datalib/backend/http/src/"
_SERVER_STEP_PROGRAM_FILES = {
    # Finding `datalib-step` by name, to run `datalib-step probe <type>`
    # for "Check connection".
    "datalib/backend/http/src/binaries.rs": "finding it by name",
    "datalib/backend/http/src/probe.rs": "probing its sources",
    # The starter config names it in its `[[programs]]` entry and steps.
    "datalib/backend/http/src/starter.rs": "the starter config",
    # How a command that runs it is recognized, and the group types and
    # ids its configs give meaning to.
    "datalib/backend/http/src/step_program.rs": "writing its steps",
}


def server_step_program_problems(mentions: dict[str, list[int]]) -> list[str]:
    """What check 24 refuses, given the lines each server file names
    `datalib-step` on: a file off the list that names it, and a listed
    file that no longer does."""
    problems = [
        f"  {rel}:{line}: names {_STEP_PROGRAM}, and is not in _SERVER_STEP_PROGRAM_FILES"
        for rel, lines in sorted(mentions.items())
        if rel not in _SERVER_STEP_PROGRAM_FILES
        for line in lines
    ]
    problems += [
        f"  {rel}: no longer names {_STEP_PROGRAM} (listed for {why}); take it off "
        "_SERVER_STEP_PROGRAM_FILES"
        for rel, why in sorted(_SERVER_STEP_PROGRAM_FILES.items())
        if not mentions.get(rel)
    ]
    return problems


def _check_server_names_step_program_where_listed(root: Path) -> int:
    mentions: dict[str, list[int]] = {}
    for rel in _git_ls_files(root, f"{_SERVER_SRC}*.rs"):
        path = root / rel
        if path.is_file():
            mentions[rel] = step_program_mentions(path.read_text(encoding="utf-8"))
    problems = server_step_program_problems(mentions)
    if not problems:
        print(f"OK: {_SERVER_SRC} names {_STEP_PROGRAM} only where check 24 lists.")
        return 0
    print(
        f"ERROR: the server's code names {_STEP_PROGRAM} where check 24 does not list:\n\n"
        + "\n".join(problems)
        + "\n\n  The server should give datalib-step nothing a package's program could\n"
        "  not get the same way. See lint_repo.py check 24.",
        file=sys.stderr,
    )
    return 1


# --- Check 25: every statement's name is written once -------------------
#
# A statement is named where it is written, `sql!("runs.count_tables",
# "…")` or `Sql::dynamic(sql_id!("…"), …)` (datalib/backend/sql), and its
# work is counted under that name. Clippy refuses a statement without one;
# this refuses two places that share one, which would add two statements'
# work together under a name that is true of neither. A test's statements
# are named for their place (`test_sql!`) and need no check.
_SQL_NAME = re.compile(r'(?<![\w:])(?:sql|sql_id)!\(\s*"([^"]*)"')


def sql_names(text: str) -> list[tuple[int, str]]:
    """Each statement name `text` writes, with its 1-based line. A line
    comment's examples are not names."""
    kept = "\n".join(
        "" if line.lstrip().startswith("//") else line for line in text.splitlines()
    )
    return [
        (kept.count("\n", 0, m.start(1)) + 1, m.group(1))
        for m in _SQL_NAME.finditer(kept)
    ]


def duplicate_sql_names(files: dict[str, str]) -> dict[str, list[str]]:
    """Every name written in more than one place, with each place."""
    places: dict[str, list[str]] = {}
    for rel, text in files.items():
        for line, name in sql_names(text):
            places.setdefault(name, []).append(f"{rel}:{line}")
    return {n: p for n, p in sorted(places.items()) if len(p) > 1}


def _check_sql_names_are_unique(root: Path) -> int:
    files = {}
    for rel in _git_ls_files(root, "datalib/*.rs"):
        path = root / rel
        if path.is_file():
            files[rel] = path.read_text(encoding="utf-8")
    dups = duplicate_sql_names(files)
    if not dups:
        print("OK: every SQL statement's name is written once.")
        return 0
    lines = [f"  {name}: {', '.join(places)}" for name, places in dups.items()]
    print(
        "ERROR: two statements share a name:\n\n"
        + "\n".join(lines)
        + "\n\n  A statement's name says what that one statement does, and its work\n"
        "  is counted under it. Give each its own. See lint_repo.py check 25.",
        file=sys.stderr,
    )
    return 1


# --- Check 26: a kind is composed only in a crate's `kinds.rs` -----------
#
# A row's or a data node's kind is a `datalib_schema::kinds::Kind`,
# defined once by the crate that knows it (AGENTS.md §"Name a closed set
# of strings"). `Kind::new` takes a `&'static str`, so a constant is the
# easy way; `Kind::interned` takes a `String`, for a kind composed from
# what upstream names (Beeper's network and event type). Called anywhere
# else, it would let a label be spelled again away from its crate's list,
# which is what the type is there to stop. So it is called only in a
# file named `kinds.rs`.
_INTERNED = re.compile(r"\bKind::interned\s*\(")


def interned_outside_kinds_rs(files: dict[str, str]) -> list[str]:
    """Each `Kind::interned(` call outside a `kinds.rs`, as `path:line`.
    A comment's mention is not a call."""
    hits = []
    for rel, text in sorted(files.items()):
        if Path(rel).name == "kinds.rs":
            continue
        for lineno, line in enumerate(text.splitlines(), 1):
            if line.lstrip().startswith("//"):
                continue
            if _INTERNED.search(line):
                hits.append(f"{rel}:{lineno}")
    return hits


def _check_kinds_are_composed_in_kinds_rs(root: Path) -> int:
    files = {}
    for rel in _git_ls_files(root, "datalib/*.rs"):
        path = root / rel
        if path.is_file():
            files[rel] = path.read_text(encoding="utf-8")
    hits = interned_outside_kinds_rs(files)
    if not hits:
        print("OK: every composed kind is composed in a kinds.rs.")
        return 0
    print(
        "ERROR: Kind::interned called outside a kinds.rs:\n\n"
        + "\n".join(f"  {h}" for h in hits)
        + "\n\n  A kind is defined by the crate that knows it, in its kinds.rs:\n"
        "  a `pub const` for a fixed label, or a function there that composes\n"
        "  one. Call that instead. See lint_repo.py check 26.",
        file=sys.stderr,
    )
    return 1


# --- Check 27: SQLite's C API comes from the bindings ------------------
#
# A hand-written `extern "C"` declaration is taken on trust by rustc: a
# wrong argument type or a copied number that drifted builds fine and is
# undefined behaviour or a wrong answer at run time. `libsqlite3-sys`'s
# bindings are compiled against doltlite's own header by
# //third-party/doltlite:bindings_match_header, so they are the one
# source. The header check's own tests spell declarations as data.
_SQLITE_DECL = re.compile(
    r"\b(?:fn|static(?:\s+mut)?)\s+(sqlite3\w*)\s*[(:][^{;]*;", re.DOTALL
)
_SQLITE_NUMBER = re.compile(
    r"\bconst\s+(SQLITE_\w+)\s*:\s*[\w:]+\s*=\s*-?\s*(?:0x)?[0-9][0-9a-fA-F_]*\s*;"
)
_WRONG_FOR_DOLTLITE = re.compile(
    r"BINDINGS_WRONG_FOR_DOLTLITE\s*=\s*\{(.*?)\n\}", re.DOTALL
)
_SQLITE_CHECK_EXEMPT = ("datalib/backend/header_check/",)


def wrong_for_doltlite(build_text: str) -> list[str]:
    """The names `BINDINGS_WRONG_FOR_DOLTLITE` lists in doltlite's BUILD."""
    found = _WRONG_FOR_DOLTLITE.search(build_text)
    if not found:
        return []
    return re.findall(r'^\s*"(\w+)"\s*:', found.group(1), re.MULTILINE)


def sqlite_bypasses(files: dict[str, str], wrong: list[str]) -> list[str]:
    """Each hand-written SQLite declaration or number, and each use of a
    name in `wrong`, as `path:line: what`. Comments are not code."""
    uses = [re.compile(rf"\b{re.escape(name)}\b") for name in wrong]
    hits = []
    for rel, text in sorted(files.items()):
        if rel.startswith(_SQLITE_CHECK_EXEMPT):
            continue
        code = "\n".join(
            "" if line.lstrip().startswith("//") else line for line in text.splitlines()
        )
        for match in _SQLITE_DECL.finditer(code):
            line = code.count("\n", 0, match.start()) + 1
            hits.append(f"{rel}:{line}: declares {match.group(1)}")
        for match in _SQLITE_NUMBER.finditer(code):
            line = code.count("\n", 0, match.start()) + 1
            hits.append(f"{rel}:{line}: copies the number of {match.group(1)}")
        for name, use in zip(wrong, uses):
            for match in use.finditer(code):
                line = code.count("\n", 0, match.start()) + 1
                hits.append(
                    f"{rel}:{line}: names {name}, which the bindings have wrong"
                )
    return hits


def _check_sqlite_comes_from_the_bindings(root: Path) -> int:
    files = {}
    for rel in _git_ls_files(root, "datalib/*.rs"):
        path = root / rel
        if path.is_file():
            files[rel] = path.read_text(encoding="utf-8")
    build = (root / "third-party/doltlite/BUILD.bazel").read_text(encoding="utf-8")
    wrong = wrong_for_doltlite(build)
    if not wrong:
        print(
            "ERROR: found no BINDINGS_WRONG_FOR_DOLTLITE in third-party/doltlite/BUILD.bazel;\n"
            "  check 27 reads the names it must refuse from there.",
            file=sys.stderr,
        )
        return 1
    hits = sqlite_bypasses(files, wrong)
    if not hits:
        print("OK: SQLite's C API is reached only through the checked bindings.")
        return 0
    print(
        "ERROR: SQLite's C API reached around the checked bindings:\n\n"
        + "\n".join(f"  {h}" for h in hits)
        + "\n\n  Use `libsqlite3_sys::<name>` (or rusqlite), whose declarations\n"
        "  //third-party/doltlite:bindings_match_header compiles against\n"
        "  doltlite's header. A constant the bindings have wrong is asked of\n"
        "  the library instead. See lint_repo.py check 27.",
        file=sys.stderr,
    )
    return 1


# --- Check 28: a git-dependency crate's Cargo.toml says what Bazel builds -
#
# A step written in Rust outside the repo takes these crates from git, and
# cargo builds each from its Cargo.toml; Bazel builds it here from its
# BUILD.bazel. Nothing in the Bazel build reads the Cargo.toml, so a crate
# added to the BUILD deps, or a version bumped in the backend's manifest,
# would leave it building for us and failing for them.
_CARGO_CRATES = ("datalib/backend/step_protocol", "datalib/backend/parent_watch")
_RUST_LIBRARY = re.compile(r"^rust_library\((.*?)^\)", re.DOTALL | re.MULTILINE)
_LABEL = re.compile(r'"([^"]+)"')


def _attr(block: str, name: str) -> str | None:
    m = re.search(rf"^\s*{name}\s*=\s*\"([^\"]*)\"", block, re.MULTILINE)
    return m.group(1) if m else None


def _version_req(entry: object) -> str | None:
    if isinstance(entry, str):
        return entry
    if isinstance(entry, dict):
        version = entry.get("version")
        return version if isinstance(version, str) else None
    return None


def cargo_crate_problems(
    manifest_text: str, build_text: str, backend_manifest_text: str
) -> list[str]:
    libraries = _RUST_LIBRARY.findall(build_text)
    if len(libraries) != 1:
        return [f"BUILD.bazel has {len(libraries)} rust_library rules, not one"]
    library = libraries[0]
    deps = re.search(r"^\s*deps\s*=\s*\[(.*?)\]", library, re.DOTALL | re.MULTILINE)
    labels = _LABEL.findall(deps.group(1)) if deps else []
    manifest = tomllib.loads(manifest_text)
    backend = tomllib.loads(backend_manifest_text)
    package = manifest.get("package", {})
    problems = []
    if package.get("name") != _attr(library, "crate_name"):
        problems.append(
            f"[package].name is {package.get('name')!r}; BUILD.bazel's crate_name is "
            f"{_attr(library, 'crate_name')!r}"
        )
    if package.get("edition") != _attr(library, "edition"):
        problems.append(
            f"[package].edition is {package.get('edition')!r}; BUILD.bazel's is "
            f"{_attr(library, 'edition')!r}"
        )
    if "workspace" not in manifest:
        problems.append(
            "it has no [workspace] table, so cargo takes it for a member of "
            "datalib/backend/Cargo.toml's workspace"
        )
    for label in labels:
        if not label.startswith("@datalib_crates//:"):
            problems.append(
                f"BUILD.bazel's deps name {label}, which cargo cannot fetch: "
                "the crate takes no first-party dependency"
            )
    built = {
        label.split(":", 1)[1]
        for label in labels
        if label.startswith("@datalib_crates//:")
    }
    listed = manifest.get("dependencies", {})
    for name in sorted(built - set(listed)):
        problems.append(f"BUILD.bazel's deps name {name}; [dependencies] does not")
    for name in sorted(set(listed) - built):
        problems.append(f"[dependencies] names {name}; BUILD.bazel's deps do not")
    wanted = backend.get("dependencies", {})
    for name in sorted(built & set(listed)):
        have, want = _version_req(listed[name]), _version_req(wanted.get(name))
        if have != want:
            problems.append(
                f"[dependencies] asks for {name} {have!r}; "
                f"datalib/backend/Cargo.toml asks for {want!r}"
            )
    if package.get("rust-version") != backend.get("package", {}).get("rust-version"):
        problems.append(
            f"[package].rust-version is {package.get('rust-version')!r}; "
            "datalib/backend/Cargo.toml's is "
            f"{backend.get('package', {}).get('rust-version')!r}"
        )
    return problems


def _check_cargo_crates(root: Path) -> int:
    backend = (root / _CARGO_MANIFEST).read_text(encoding="utf-8")
    hits = []
    for crate in _CARGO_CRATES:
        hits += [
            f"{crate}/Cargo.toml: {p}"
            for p in cargo_crate_problems(
                (root / crate / "Cargo.toml").read_text(encoding="utf-8"),
                (root / crate / "BUILD.bazel").read_text(encoding="utf-8"),
                backend,
            )
        ]
    if not hits:
        print(
            "OK: each crate a step takes from git has a Cargo.toml that says what its BUILD.bazel builds."
        )
        return 0
    print(
        "ERROR: a Cargo.toml no longer says what its BUILD.bazel builds:\n\n"
        + "\n".join(f"  {h}" for h in hits)
        + "\n\n  A step outside the repo builds the crate with cargo from that\n"
        "  manifest. Make the two agree. See lint_repo.py check 28.",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
