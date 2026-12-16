"""What reaches the signing job as the Tauri CLI: only the two tarballs the
lockfile pins, and only their plain files."""

from __future__ import annotations

import base64
import hashlib
import io
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

from fetch_tauri_cli import (
    BINARY,
    BINARY_FILE,
    CLI,
    Refused,
    integrity,
    lay_out,
    pinned_version,
    tarball_url,
)

VERSION = "9.8.7"


def tgz(members: dict[str, bytes], add_extra=lambda tar: None) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
        add_extra(tar)
    return buf.getvalue()


def sri(data: bytes) -> str:
    return base64.b64encode(hashlib.sha512(data).digest()).decode()


def lockfile(cli: bytes, binary: bytes) -> str:
    return f"""lockfileVersion: '9.0'

importers:

  .:
    devDependencies:
      '@tauri-apps/cli':
        specifier: {VERSION}
        version: {VERSION}

packages:

  '@tauri-apps/cli-darwin-arm64@{VERSION}':
    resolution: {{integrity: sha512-{sri(binary)}}}
    engines: {{node: '>= 10'}}

  '@tauri-apps/cli@{VERSION}':
    resolution: {{integrity: sha512-{sri(cli)}}}
    engines: {{node: '>= 10'}}
    hasBin: true
"""


CLI_TGZ = tgz({"package/tauri.js": b"js", "package/main.js": b"main"})
BINARY_TGZ = tgz({"package/package.json": b"{}", f"package/{BINARY_FILE}": b"bin"})


class LayOutTest(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.dest = Path(temp.name) / "tauri-cli"

    def lay_out_with(self, cli: bytes, binary: bytes, lock: str | None = None) -> None:
        served = {
            tarball_url(CLI, VERSION): cli,
            tarball_url(BINARY, VERSION): binary,
        }
        lay_out(lock or lockfile(cli, binary), self.dest, served.__getitem__)

    def test_places_the_wrapper_and_the_binary_side_by_side(self) -> None:
        self.lay_out_with(CLI_TGZ, BINARY_TGZ)
        self.assertEqual(
            sorted(p.name for p in self.dest.iterdir()),
            [BINARY_FILE, "main.js", "tauri.js"],
        )
        self.assertEqual((self.dest / BINARY_FILE).read_bytes(), b"bin")

    def test_refuses_a_tarball_whose_hash_is_not_the_lockfiles(self) -> None:
        swapped = tgz({"package/tauri.js": b"other"})
        with self.assertRaisesRegex(Refused, "sha512"):
            self.lay_out_with(swapped, BINARY_TGZ, lockfile(CLI_TGZ, BINARY_TGZ))
        self.assertFalse(self.dest.exists())

    def test_refuses_a_link(self) -> None:
        def link(tar: tarfile.TarFile) -> None:
            info = tarfile.TarInfo("package/evil.js")
            info.type = tarfile.SYMTYPE
            info.linkname = "/etc/passwd"
            tar.addfile(info)

        with self.assertRaisesRegex(Refused, "not a plain file"):
            self.lay_out_with(tgz({"package/tauri.js": b"js"}, link), BINARY_TGZ)
        self.assertFalse(self.dest.exists())

    def test_refuses_a_path_out_of_package(self) -> None:
        escaping = tgz({"package/tauri.js": b"js", "package/../../x.js": b"x"})
        with self.assertRaisesRegex(Refused, "directly under package/"):
            self.lay_out_with(escaping, BINARY_TGZ)
        self.assertFalse(self.dest.exists())

    def test_refuses_a_binary_package_without_the_binary(self) -> None:
        empty = tgz({"package/package.json": b"{}"})
        with self.assertRaisesRegex(Refused, f"holds no {BINARY_FILE}"):
            self.lay_out_with(CLI_TGZ, empty)

    def test_refuses_to_reuse_a_directory(self) -> None:
        self.dest.mkdir()
        with self.assertRaises(FileExistsError):
            self.lay_out_with(CLI_TGZ, BINARY_TGZ)


class RealLockfileTest(unittest.TestCase):
    """A Dependabot bump that changes the lockfile's layout fails here,
    not in the next release's sign job."""

    def test_the_pinned_cli_and_binary_are_found(self) -> None:
        lock = Path(sys.argv[1]).read_text()
        version = pinned_version(lock)
        for name in (CLI, BINARY):
            self.assertEqual(len(integrity(lock, name, version)), 64)


if __name__ == "__main__":
    unittest.main(argv=sys.argv[:1])
