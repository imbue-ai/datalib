"""Serves the applets that write `datalib_curated/` on a data root, as the
gateway would but without `datalib-http` and its sync loop (`Served`), and
calls them as the app's buttons and an agent call them (`Applets`): the
contacts app's and the Annotations app's routes, and the index's mute and
Library tree. `make_curated.py`, `serve_applets.sh` and the curation scripts
beside this file and in the live bake's data repo use it.

    python3 curated_client.py serve <data_root> <state_dir> <datalib-applet>

serves until interrupted."""

import http.client
import json
import os
import secrets
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.parse
import zlib

# The applets that write `datalib_curated/`: the contacts app, the
# Annotations app, and the grid and search index, which writes the mutes
# and Home and answers the searches and the tree a curation reads.
WRITERS = ("datalib_contacts", "datalib_annotations", "unified_grid_and_search_index")

# How long an applet may take to say it is ready.
STARTUP_SECONDS = 120


class Served:
    """The `WRITERS`, each serving `root` on a unix socket whose path is in
    `<state_dir>/socket.<id>`; the secret they take is in
    `<state_dir>/applet-secret`. They run in UTC, so a store's stamps say
    nothing of where it was curated. The sockets are in a directory of
    their own under `/tmp`, since a socket's path is limited to about 100
    bytes.

    Each starts once the one before has said it is ready, which it does after
    opening its store: the Annotations app's first open copies the contacts
    store's labels as that store stands, so the contacts store is there
    first, as in a library that had the contacts app before."""

    def __init__(self, root, state_dir, applet_bin):
        os.makedirs(state_dir, exist_ok=True)
        secret_file = os.path.join(state_dir, "applet-secret")
        with open(secret_file, "w") as f:
            f.write(secrets.token_hex(24))
        os.chmod(secret_file, 0o600)
        self.procs = []
        self.sockets = tempfile.mkdtemp(prefix="datalib-", dir="/tmp")
        for app in WRITERS:
            env = dict(
                os.environ,
                TZ="UTC",
                DATALIB_DAG_DATA_ROOT=root,
                DATALIB_APPLET_ID=app,
                DATALIB_APPLET_BASE=f"/applet/{app}/",
                DATALIB_APPLET_SECRET_FILE=secret_file,
                DATALIB_DAG_PARAMS="{}",
            )
            path = os.path.join(self.sockets, app)
            with open(os.path.join(state_dir, f"socket.{app}"), "w") as f:
                f.write(path)
            out_file = os.path.join(state_dir, f"applet.{app}.out")
            log_file = os.path.join(state_dir, f"applet.{app}.log")
            with open(out_file, "w") as out, open(log_file, "w") as err:
                proc = subprocess.Popen(
                    [applet_bin, app, "--socket", path],
                    cwd=root,
                    env=env,
                    stdout=out,
                    stderr=err,
                )
            self.procs.append(proc)
            deadline = time.monotonic() + STARTUP_SECONDS
            while "DATALIB_APPLET_READY" not in read(out_file):
                if proc.poll() is not None or time.monotonic() > deadline:
                    log = read(log_file)[-4000:]
                    self.close()
                    raise SystemExit(f"{app} never said it was ready:\n{log}")
                time.sleep(0.1)

    def close(self):
        for proc in self.procs:
            if proc.poll() is None:
                proc.send_signal(signal.SIGTERM)
        for proc in self.procs:
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        shutil.rmtree(self.sockets, ignore_errors=True)


def read(path):
    with open(path) as f:
        return f.read()


class Applets:
    def __init__(self, state_dir):
        self.state = state_dir
        with open(f"{state_dir}/applet-secret") as f:
            self.secret = f.read().strip()

    def _socket(self, app):
        with open(f"{self.state}/socket.{app}") as f:
            return f.read().strip()

    def call(self, app, method, path, body=None, raw=None, ctype="application/json"):
        data = (
            raw
            if raw is not None
            else (json.dumps(body).encode() if body is not None else None)
        )
        headers = {"X-Datalib-Applet-Secret": self.secret}
        if data is not None:
            headers["Content-Type"] = ctype
        conn = UnixHTTPConnection(self._socket(app))
        try:
            conn.request(method, path, body=data, headers=headers)
            r = conn.getresponse()
            text = r.read().decode()
        finally:
            conn.close()
        if r.status >= 400:
            raise SystemExit(f"{method} {path}: {r.status} {text}")
        return json.loads(text) if text else {}

    def contacts(self, method, path, body=None, **kw):
        return self.call("datalib_contacts", method, path, body, **kw)

    def annotations(self, method, path, body=None):
        return self.call("datalib_annotations", method, path, body)

    def make(self, name, handles, kind=None):
        body = {"name": name, "handles": handles}
        if kind:
            body["kind"] = kind
        out = self.contacts("POST", "/contacts", body)
        print(f"made {name}: {out['contact_id']}")
        return out["contact_id"]

    def edit_fields(self, contact_id, fields, note=None):
        """Edit a contact's card as the card does: open its draft, autosave
        the whole edit, save naming the commit it was cut from."""
        draft = self.contacts("POST", f"/contact/{contact_id}/draft")
        mine = draft["mine"]
        mine["fields"] = fields
        if note is not None:
            mine["note"] = note
        self.contacts("PUT", f"/contact/{contact_id}/draft", mine)
        saved = self.contacts(
            "POST",
            f"/contact/{contact_id}/draft/save",
            {"seen": draft["published_commit"]},
        )
        assert saved["outcome"] == "saved", saved

    def mute(self, problem_uuids, agent=None):
        body = {"problem_uuids": problem_uuids, "muted": True}
        if agent:
            body["agent"] = agent
        return self.call(
            "unified_grid_and_search_index", "POST", "/problems/mute", body
        )

    def library(self, method, path, body=None):
        return self.call(
            "unified_grid_and_search_index", method, f"/library{path}", body
        )

    def place(self, *labels):
        """The `datalib:` name of the Library tree's node at `labels`, read
        down from the top as a person opens it: ("Sources", "slack",
        "bridge")."""
        node = ""
        for label in labels:
            q = f"?node={urllib.parse.quote(node, safe='')}" if node else ""
            level = self.library("GET", f"/children{q}")["children"]
            node = next(c["name"] for c in level if c["label"] == label)
        return node

    def rename(self, uuid, name):
        return self.library("POST", "/rename", {"uuid": uuid, "name": name})

    def folder(self, name, parent=None):
        return self.library("POST", "/folder", {"parent": parent, "name": name})["uuid"]

    def link(self, target, name, parent=None):
        body = {"parent": parent, "target": target, "name": name}
        return self.library("POST", "/link", body)["uuid"]


class UnixHTTPConnection(http.client.HTTPConnection):
    """HTTP to an applet, which listens on a unix socket."""

    def __init__(self, path):
        super().__init__("applet")
        self.socket_path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(self.socket_path)


def png(w=8, h=8, rgb=(40, 90, 160)):
    """A small solid square, so a curated store's photo is nobody's picture."""
    raw = b"".join(b"\x00" + bytes(rgb) * w for _ in range(h))

    def chunk(t, d):
        return (
            struct.pack(">I", len(d))
            + t
            + d
            + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
        )

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


if __name__ == "__main__" and sys.argv[1:2] == ["serve"]:
    root, state, applet = sys.argv[2:5]
    served = Served(os.path.abspath(root), os.path.abspath(state), applet)
    print(f"serving {', '.join(WRITERS)}; sockets and secret in {state}")
    try:
        signal.pause()
    except KeyboardInterrupt:
        pass
    finally:
        served.close()
