"""A test reaches loopback and nothing else (`.bazelrc`'s
`--sandbox_default_allow_network=false`). Fails where the sandbox in use
does not block the network, so a green suite says its tests ran offline."""

import socket
import sys
import unittest

# Cloudflare's public resolver: an address that answers from anywhere
# with a network, so a connection that fails was refused by the sandbox.
OUTSIDE = ("1.1.1.1", 443)


class NetworkBlocked(unittest.TestCase):
    def test_outside_address_is_refused(self):
        try:
            socket.create_connection(OUTSIDE, timeout=5).close()
        except OSError:
            return
        self.fail(
            f"connected to {OUTSIDE[0]}:{OUTSIDE[1]} from a test. This "
            "sandbox lets tests reach the network: on Linux bazel fell "
            "back from `linux-sandbox` to `processwrapper-sandbox`, which "
            "cannot block it (docs/dev/testing.md §\"Tests run with no "
            "network\")."
        )

    def test_loopback_still_works(self):
        with socket.create_server(("127.0.0.1", 0)) as server:
            port = server.getsockname()[1]
            with socket.create_connection(("127.0.0.1", port), timeout=5):
                conn, _ = server.accept()
                conn.close()


if __name__ == "__main__":
    sys.exit(unittest.main())
