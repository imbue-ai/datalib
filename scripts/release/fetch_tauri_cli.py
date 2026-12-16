"""Put the Tauri CLI that datalib/tauri/pnpm-lock.yaml pins into one
directory, for `build-signed-app.sh sign`, without a package manager.

Downloads the two tarballs the CLI is made of from the npm registry: the
JavaScript wrapper (`@tauri-apps/cli`) and its macOS arm64 binary
(`@tauri-apps/cli-darwin-arm64`). Each is refused unless its sha512 is
the `integrity` the lockfile records. The directory then holds the
wrapper's files and `cli.darwin-arm64.node` beside them, where the
wrapper looks first, and `node <dir>/tauri.js` runs the CLI.

The sign job runs this before the signing certificates reach it, so
neither pnpm nor an action that installs pnpm runs in that job
(docs/dev/release_steps.md).

    python3 -I scripts/release/fetch_tauri_cli.py <pnpm-lock.yaml> <new dir>
"""

from __future__ import annotations

import base64
import hashlib
import io
import re
import subprocess
import sys
import tarfile
from collections.abc import Callable
from pathlib import Path

CLI = "@tauri-apps/cli"
BINARY = "@tauri-apps/cli-darwin-arm64"
BINARY_FILE = "cli.darwin-arm64.node"
MAX_BYTES = 64 * 1024 * 1024

Fetch = Callable[[str], bytes]


class Refused(Exception):
    pass


def pinned_version(lock: str) -> str:
    m = re.search(
        r"^      '@tauri-apps/cli':\n        specifier: \S+\n        version: (\S+)$",
        lock,
        re.MULTILINE,
    )
    if not m:
        raise Refused(f"no `{CLI}` importer entry in the lockfile")
    return m.group(1)


def integrity(lock: str, name: str, version: str) -> bytes:
    key = re.escape(f"'{name}@{version}':")
    m = re.search(
        rf"^  {key}\n    resolution: {{integrity: sha512-([A-Za-z0-9+/=]+)}}$",
        lock,
        re.MULTILINE,
    )
    if not m:
        raise Refused(f"no sha512 integrity for {name}@{version} in the lockfile")
    return base64.b64decode(m.group(1))


def tarball_url(name: str, version: str) -> str:
    return f"https://registry.npmjs.org/{name}/-/{name.split('/')[1]}-{version}.tgz"


def checked(data: bytes, name: str, version: str, want: bytes) -> bytes:
    got = hashlib.sha512(data).digest()
    if got != want:
        raise Refused(
            f"{name}@{version}: sha512 {base64.b64encode(got).decode()} is not "
            f"the lockfile's {base64.b64encode(want).decode()}"
        )
    return data


def package_files(tgz: bytes, wanted: Callable[[str], bool]) -> dict[str, bytes]:
    out: dict[str, bytes] = {}
    with tarfile.open(fileobj=io.BytesIO(tgz), mode="r:gz") as tar:
        for member in tar.getmembers():
            if member.isdir():
                continue
            if not member.isfile():
                raise Refused(f"{member.name}: not a plain file")
            path = member.name
            if not path.startswith("package/"):
                raise Refused(f"{path}: outside package/")
            name = path.removeprefix("package/")
            if not wanted(name):
                continue
            if "/" in name or name in ("", ".", ".."):
                raise Refused(f"{path}: not a file directly under package/")
            extracted = tar.extractfile(member)
            assert extracted is not None
            out[name] = extracted.read()
    return out


def lay_out(lock: str, dest: Path, fetch: Fetch) -> None:
    version = pinned_version(lock)
    fetched = {
        name: checked(
            fetch(tarball_url(name, version)),
            name,
            version,
            integrity(lock, name, version),
        )
        for name in (CLI, BINARY)
    }
    placed = package_files(fetched[CLI], lambda name: True)
    binary = package_files(fetched[BINARY], lambda name: name == BINARY_FILE)
    if BINARY_FILE not in binary:
        raise Refused(f"{BINARY}@{version} holds no {BINARY_FILE}")
    if "tauri.js" not in placed:
        raise Refused(f"{CLI}@{version} holds no tauri.js")
    placed[BINARY_FILE] = binary[BINARY_FILE]

    dest.mkdir()
    for name, data in placed.items():
        (dest / name).write_bytes(data)


def curl(url: str) -> bytes:
    return subprocess.run(
        [
            "curl",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--retry",
            "3",
            "--max-filesize",
            str(MAX_BYTES),
            "--url",
            url,
        ],
        check=True,
        stdout=subprocess.PIPE,
    ).stdout


def main() -> int:
    if len(sys.argv) != 3:
        sys.stderr.write(f"usage: {sys.argv[0]} <pnpm-lock.yaml> <new dir>\n")
        return 2
    lock = Path(sys.argv[1]).read_text()
    dest = Path(sys.argv[2])
    try:
        lay_out(lock, dest, curl)
    except Refused as e:
        sys.stderr.write(f"ERROR: {e}\n")
        return 1
    print(f"Tauri CLI {pinned_version(lock)} in {dest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
