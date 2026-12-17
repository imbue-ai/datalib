# A library served read-only, for a demo on the web

**Status: proposed 2026-12-17. Step 1 is being built.**

The goal is to let a person try Datalib in a browser, on the *Pride and
Prejudice* sample library
([`examples/pride_and_prejudice`](../../../examples/pride_and_prejudice/README.md)),
with nothing to download. One server holds one library for every visitor,
so no visitor may change what the next one sees, and none may start a
program on the host.

## 1. The problem

Today the API token is the server's only credential, and it allows
everything ([`auth.rs`](../../../datalib/backend/http/src/auth.rs)):

- **Running a program.** `PUT /api/config` can add a step whose `command`
  is any shell string, and `POST /api/requests` runs it.
- **Changing the shared library.** Stars, labels, comments, contact
  edits, Library folders, a reset or a purge all go to the stores that
  every visitor reads.
- **Changing the shared layout.** The UI keeps what is open in the
  library (`PUT /api/ui/state/{name}`), so visitors would see each
  other's tabs.

So publishing the launch URL of a running server would hand every
visitor the host.

## 2. What it takes to run

The release binaries (v0.63.0) on the sample library, on 4 cores:

| | |
|---|---|
| disk | the library 63 MB, the binaries 366 MB, the search model 825 MB |
| memory, idle | about 100 MB across the server, the runner and five applets |
| memory, after a search by meaning | the search applet grows to about 400 MB |
| a search by words | about 15 ms |
| a search by meaning | 0.1 to 0.6 s of CPU |

A machine with 2 vCPU and 2 GB of memory is enough for a demo's traffic.

## 3. What the UI asks for

A browser session that opens every view (search, the places map,
contacts, annotations, time series, the Library tree, Manage, a source,
its history, the log, a document of each source, a node, a person), and
clicks into what each lists, makes these requests and no others. A path
is shown as the route it matched.

**Reads by `GET`:** `/api/health`, `/api/config`, `/api/frontend`,
`/api/packages`, `/api/dag`, `/api/manage/rows`,
`/api/manage/groups/{id}/dashboard`, `/api/pipeline/storage`,
`/api/pipeline/disk`, `/api/pipeline/history`, `/api/requests`,
`/api/runs`, `/api/runs/{run}/invocations`, `/api/processes`, `/api/log`,
`/api/log/keys`, `/api/sync/stream`, `/api/ui/state/{name}`,
`/api/map_tiles`, `/api/map_tiles/{z}/{x}/{y}`, `/modules/{hash}`,
`/data/{group}/{function}/{kind}/{*rest}`, the UI's own files, and the
applets' `GET` routes.

**Reads by `POST`**, because the question is long:

- `/api/entities`
- `/api/data/held`
- the search applet's `/library/nodes` and `/people`
- the contacts applet's `/resolve`

**Reads that record a sample first:** `POST /api/manage/rows/refresh`
and `POST /api/pipeline/storage/refresh` walk the data root and append
its size to `system/disk_stats.sqlite` before answering as their `GET`
does. That changes no store a visitor reads, so they stay allowed.

**Writes the UI makes by itself**, with no click that asks for one:

1. `PUT /api/ui/state/{name}`: 86 times in the session, as cards open
   and move.
2. `POST /api/ui/events`: on every page, the page's own log lines, into
   the run store.

Every other write in the session came from a click on a control that
changes something.

## 4. The design

### Step 1: the server and the applets refuse writes

`DATALIB_READ_ONLY=1` in `datalib-http`'s environment opens the library
read-only:

1. **The server's own routes** are answered only from a list of reads
   (the `GET` and `POST` reads of §3, and the guides under `/agent/`).
   Every other route is refused with `403` and a body that names the
   method and the route. The list names what is allowed, so a route
   added later is refused until someone adds it.
2. **Each applet** is started with `DATALIB_READ_ONLY=1` too. Its gate
   then answers only the routes it declares as reads, and its ready line
   says it did: `DATALIB_APPLET_READY read_only`. The contacts and
   Annotations applets already mark each route `read`, `propose` or
   `person`; the search, photos and time-series applets list their
   reads.
3. **The gateway proxies nothing to an applet whose ready line does not
   say `read_only`.** An applet from a package that has never heard of
   this mode is refused whole rather than trusted.
4. `GET /api/health` answers `read_only: true`, for the UI.

The API token is required as before. A server on the web sits behind a
proxy that adds the token to each request; whoever holds the token can
still only read.

What does not change: the runner still runs, so Manage shows each
source's last run. No visitor can ask it for a sync, since
`POST /api/requests` is refused, and the sample library opens as synced.

### Step 2: the UI in read-only mode

1. Keep the layout in the browser (`sessionStorage`), not in
   `/api/ui/state`, and send no `/api/ui/events`.
2. Hide the controls that write (Sync, the config editor, Add source,
   stars, labels, comments, contact edits, Library folders), and say once,
   under the toolbar, that the library is read-only.

### Step 3: hosting

1. A container image with the release binaries, the search model and the
   unzipped library, started fresh from the image on every deploy, so
   nothing a sync left behind carries over.
2. A proxy in front that adds the token, rate-limits searches, and sets
   `DATALIB_ALLOWED_HOSTS` to the public name.
3. The places map: OpenStreetMap's tile policy does not allow a public
   service to send its visitors' tile requests to tile.openstreetmap.org
   at volume. Either turn the basemap off in the library
   (`system/map_tiles.json`) or use a tile provider that allows it.

## 5. Not covered

- **`POST /applet/unified_grid_and_search_index/sql`** reads, but runs
  any read-only statement a caller writes, so one visitor could keep a
  core busy. The UI does not call it, so step 1 refuses it.
- **A visitor who wants to try the writes.** That is a throwaway copy of
  the library per visitor, in a sandbox with no network, which is a
  different project.
