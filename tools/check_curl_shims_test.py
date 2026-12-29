"""check_curl_shims.py's reading of MODULE.bazel and a tarball's SOURCE, without the network."""

from __future__ import annotations

import io
import tarfile
import unittest
from pathlib import Path

from check_curl_shims import pinned_release, source_file

_TRIPLE = "x86_64-unknown-linux-gnu"


def tarball_with(source: str | None) -> bytes:
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as tar:
        if source is not None:
            data = source.encode()
            info = tarfile.TarInfo(f"latchkey-curl-shims-{_TRIPLE}/SOURCE")
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return out.getvalue()


class CurlShimsTest(unittest.TestCase):
    def test_the_real_module_bazel_names_a_release_and_a_sum(self) -> None:
        module = (Path(__file__).resolve().parent.parent / "MODULE.bazel").read_text()
        release, sha = pinned_release(module, _TRIPLE)
        self.assertRegex(release, r"^v\d+\.\d+\.\d+$")
        self.assertRegex(sha, r"^[0-9a-f]{64}$")

    def test_a_module_without_the_pin_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            pinned_release('LATCHKEY_CURL_SHIMS_RELEASE = "v0.2.1"\n', _TRIPLE)

    def test_source_is_read_whole(self) -> None:
        """Its `backported to curl:` lines are how the check knows which fixes the release has."""
        source = (
            "imbue-ai/latchkey-curl-shims 80a4bcf4fe5d021f7419ab7827f2bc82cfa2bf97 (v0.2.1)\n"
            "lexiforest/curl-impersonate 107d67f9f7a518334b1b11e4810637e70b2671a7\n"
            "backported to curl: CVE-2026-111481\n"
            "built by https://github.com/imbue-ai/latchkey-curl-shims/actions/runs/1\n"
        )
        self.assertEqual(source_file(tarball_with(source), _TRIPLE), source)

    def test_a_tarball_without_source_is_refused(self) -> None:
        with self.assertRaises(KeyError):
            source_file(tarball_with(None), _TRIPLE)


if __name__ == "__main__":
    unittest.main()
