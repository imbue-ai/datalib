#!/usr/bin/env python3
"""Fail when the curl shims Datalib ships bundle a known vulnerability
nobody has accepted.

`MODULE.bazel` pins a release of imbue-ai/latchkey-curl-shims
(`LATCHKEY_CURL_SHIMS_RELEASE`) and the sha256 of each of its tarballs.
This downloads the x86_64-unknown-linux-gnu one, checks it against that
sum, reads from its `SOURCE` file which upstream curl-impersonate commit
it was built from, and runs that repo's own `scripts/check_upstream.py`
(from its main branch, with its `accepted-vulnerabilities.txt`) on that
commit. It also says when a newer shims release exists, without failing
on it. Run by `.github/workflows/curl-shims.yml`; needs the network.

    tools/check_curl_shims.py
"""

from __future__ import annotations

import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

_MODULE = Path(__file__).resolve().parent.parent / "MODULE.bazel"
_REPO = "imbue-ai/latchkey-curl-shims"
_TRIPLE = "x86_64-unknown-linux-gnu"
_TARBALL = "https://github.com/{repo}/releases/download/{release}/latchkey-curl-shims-{triple}.tar.gz"
_RAW = "https://raw.githubusercontent.com/{repo}/main/{path}"
_LATEST = "https://api.github.com/repos/{repo}/releases/latest"


def pinned_release(module: str, triple: str) -> tuple[str, str]:
    """The pinned release and the sha256 MODULE.bazel pins for `triple`."""
    release = re.search(
        r'^LATCHKEY_CURL_SHIMS_RELEASE = "([^"]+)"$', module, re.MULTILINE
    )
    sha = re.search(rf'\("{re.escape(triple)}", "([0-9a-f]{{64}})"\)', module)
    if not release or not sha:
        raise ValueError(
            f"MODULE.bazel names no latchkey-curl-shims release or no sum for {triple}"
        )
    return release[1], sha[1]


def upstream_commit(tarball: bytes, triple: str) -> str:
    """The curl-impersonate commit a shims tarball's SOURCE file names."""
    with tarfile.open(fileobj=io.BytesIO(tarball), mode="r:gz") as tar:
        member = tar.extractfile(f"latchkey-curl-shims-{triple}/SOURCE")
        if member is None:
            raise ValueError("the tarball has no SOURCE file")
        source = member.read().decode()
    m = re.search(r"^lexiforest/curl-impersonate ([0-9a-f]{40})$", source, re.MULTILINE)
    if not m:
        raise ValueError(f"SOURCE names no upstream commit:\n{source}")
    return m[1]


def _get(url: str, token: str | None = None) -> bytes:
    headers = {"User-Agent": "datalib curl-shims check"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=120) as r:
        return r.read()


def main() -> int:
    release, sha = pinned_release(_MODULE.read_text(), _TRIPLE)
    tarball = _get(_TARBALL.format(repo=_REPO, release=release, triple=_TRIPLE))
    got = hashlib.sha256(tarball).hexdigest()  # the sum MODULE.bazel pins
    if got != sha:
        print(f"{release} {_TRIPLE}: sha256 is {got}, MODULE.bazel pins {sha}")
        return 1
    commit = upstream_commit(tarball, _TRIPLE)
    print(
        f"Datalib pins latchkey-curl-shims {release}, built from curl-impersonate {commit}."
    )

    token = os.environ.get("GITHUB_TOKEN")
    latest = json.loads(_get(_LATEST.format(repo=_REPO), token))["tag_name"]
    if latest != release:
        print(
            f"latchkey-curl-shims {latest} is out; docs/dev/curl_impersonate.md says how to bump."
        )

    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        for path in (
            "scripts/check_upstream.py",
            "curl-impersonate/accepted-vulnerabilities.txt",
        ):
            (work / Path(path).name).write_bytes(
                _get(_RAW.format(repo=_REPO, path=path))
            )
        (work / "pin.env").write_text(
            f"UPSTREAM_TAG=shims-{release}\nUPSTREAM_COMMIT={commit}\n"
        )
        result = subprocess.run(
            [
                sys.executable,
                "-I",
                str(work / "check_upstream.py"),
                "--pin",
                str(work / "pin.env"),
                "--accepted",
                str(work / "accepted-vulnerabilities.txt"),
                "--skip-release-check",
            ],
            check=False,
        )
    return result.returncode


if __name__ == "__main__":
    sys.exit(main())
