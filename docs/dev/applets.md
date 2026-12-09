# Writing an applet

What the applets Datalib ships serve, and how to call them, is
[`docs/user/applets.md`](../user/applets.md). This page is how to write one.

An **applet** is a config-declared program that contributes a piece of
the app: card components for the frontend, and the HTTP endpoints
those components read. It is an `[[applets]]` entry in `config.toml`,
beside `[[groups]]` and `[[steps]]`.

| | step | applet |
| --- | --- | --- |
| Lifetime | runs to completion during a sync | long-lived server, started with `datalib-http` |
| Produces | artifacts on disk | HTTP responses and card components |
| Scheduled by | `datalib-pipeline`, from artifact dependencies | the http gateway, one for each entry in the config |
| Declares | `id`, `command`, `inputs`, `params`, `reads`, `locks`, `network` | `id`, `command`, `params`, `network`, and optionally the `group` its Manage row is filed under |

An applet declares no `inputs` because it is never scheduled and owns
no artifacts: it reads what steps already wrote.

## The config entry

```toml
[[applets]]
id = "slack_work"
command = "datalib-applet slack"
network = "any"
[applets.params]
tree = "slack/render_markdown"
```

An unknown key is rejected by name, not ignored. There is no `title`
key: the label the gallery shows is what the applet writes into its own
namespace (§"The frontend store"). An applet that wants a configurable
label takes it through `params`, the way the slack applet takes
`workspace`.

`command`, `params`, `env` and the working directory work as for a
step ([`step_protocol.md`](step_protocol.md#what-your-command-receives)):
the command is split shell-style and looked up in `binary_dir`, then the
library's own `system/bin/`, then the inherited `PATH`, and a relative
path with a `/` in it is relative to the data root (how an applet runs a
package's program); `params` arrives as JSON in `DATALIB_DAG_PARAMS`,
as a step's does, and never on the command line; the working
directory is the data root; and `env` is merged into the child. An
applet is handed the same short list of the server's own environment as
a step, but none of latchkey's `LATCHKEY_*` variables.

`network` is what the applet may reach over the network, as for a step
([`config_model.md`](config_model.md#what-a-step-may-reach-network)):
left out it is `"any"`, and every applet Datalib writes says `"any"`.
With `"none"` the gateway starts the applet so that it can open no
socket but a unix one, which is all the gateway needs.
`datalib-applet unified_grid_and_search_index` needs `"any"` because it
fetches the search model the first time it searches by meaning; every
other applet `datalib-applet` serves works under `"none"`. Each attempt the sandbox refuses is an error line in the
server's log naming the applet, the program and what it tried, as far
as the platform reports it ([`config_model.md`](config_model.md#what-a-step-may-reach-network)).

The child also gets four variables:

| variable | value |
| --- | --- |
| `DATALIB_DAG_DATA_ROOT` | absolute path of the data root (also the cwd) — the step protocol's spelling, reused deliberately |
| `DATALIB_APPLET_ID` | this instance's config id |
| `DATALIB_APPLET_BASE` | `/applet/<id>/`, the prefix the gateway proxies here. An applet that emits absolute URLs must build them from this rather than assuming the mount layout |
| `DATALIB_APPLET_SECRET_FILE` | the path of an owner-only file holding a secret the gateway minted for this process (`<root>/system/applet-secret`). **Read the file when you start. Every request the gateway forwards carries the secret in an `X-Datalib-Applet-Secret` header, and an applet must refuse a request without it.** If you cannot read the file, exit rather than answer. The socket's directory is owner-only, but that is not private: any process of the same user can connect. The gateway keeps its routes behind the API token; this is what keeps the applet's socket from being a second door to the same data. To run an applet by hand, put any value in a file, name the file in the variable and send the value. |

**Don't pass the secret on in an environment variable or an argument**, to a
program your applet starts or anywhere else: `ps eww` shows both to every
process of the same user, and the file is what keeps a protected library's
secret behind its folder. A built-in applet reads the file through
`datalib_applet`'s `Gate::from_env`, over `datalib_env::secret_file`. In any
other language it is one line:

```python
secret = open(os.environ["DATALIB_APPLET_SECRET_FILE"]).read().strip()
```

An answer may carry an `X-Datalib-Rows-Read: <n>` header, how many rows
the applet read to give it. The gateway takes it off and writes it as
`rows_read` on the request's log line ([`logging.md`](logging.md)); the
built-in applets all send it.

`id` must be a valid JavaScript identifier. It is both the mount
prefix (`/applet/<id>/`) and a namespace in card source
(`comp.<id>.<name>`), whose grammar only reads identifiers, so a dotted
or digit-leading id would fail to parse at render time rather than at
config load.

The config loader checks this, id uniqueness and the reserved `user`
id (`accept_applets` in `datalib/backend/config/src/lib.rs`). A bad
entry is dropped and costs only its own applet: the gateway starts the
rest, logs the diagnostic, and a request for the dropped one answers
with it. Search is itself an applet, so one bad entry must not cost the
grid.

## What a command has to do

One invocation, one process:

```
<command> --socket /tmp/datalib-<random>/s --frontend-dir <root>/system/frontend/<id>
```

**Write the directory, listen on the unix socket `--socket` names, then
print `DATALIB_APPLET_READY` to stdout** — in that order. The gateway
waits for that line and then scans the store, so the line is its signal
that the write finished. An applet that printed it first would race the
scan and intermittently come up with no components.

The gateway makes the socket's directory for this one applet, owner-only,
and removes it when the applet stops. It is under `/tmp` because a
socket's path is limited to about 100 bytes, and a data root's path can
be longer. A unix socket, rather than a port on 127.0.0.1, is what lets
an applet with `network = "none"` serve at all: on Linux the hold
refuses every internet socket, a loopback one included.

On Windows, where tokio has no unix sockets, the gateway names a file
under the system's temporary directory instead: listen on `127.0.0.1`
at any port, write `127.0.0.1:<port>` into the file `--socket` names,
then print the line. The gateway refuses any address that is not
loopback, and the secret below is then the only thing keeping another
local program out ([`windows.md`](windows.md)).

An applet that prints `DATALIB_APPLET_PORT=<port>`, the line the gateway
once waited for, is refused as soon as it prints it, with a message
saying to listen on `--socket` instead.

To try an applet by hand, start it as the gateway would and ask it with
curl:

```sh
echo test-secret > /tmp/secret
DATALIB_APPLET_SECRET_FILE=/tmp/secret DATALIB_DAG_DATA_ROOT=<root> \
  datalib-applet unified_grid_and_search_index --socket /tmp/search.sock &
curl --unix-socket /tmp/search.sock -H 'X-Datalib-Applet-Secret: test-secret' \
  'http://applet/search?q=warp'
```

The directory's last segment is the namespace, and it is the only
channel by which a command learns which instance it is. Two instances
of one binary differ only in configuration, so the argument a gallery
entry passes — usually the instance's own id — has to come from
outside.

Everything on stdout other than that one line is logged and otherwise
ignored. stderr is the log: the gateway forwards it line by line and
keeps the tail, which becomes the error message if the applet never
prints `DATALIB_APPLET_READY`. A line of tracing JSON — what `datalib_obs::init` writes
when stderr is a pipe, as `datalib-applet` does — is stored at its own
level, the way the runner stores a step's; any other line at `info`.
The lines belong to the server's `http` process, with `applet` naming
which applet, and `applet_target` and `applet_fields` holding the
applet's own target and fields ([`logging.md`](logging.md)). An applet
the gateway finds has exited is logged at `error` with its exit status.

**stdin is a liveness pipe, not an input channel.** Nothing is ever
sent through it. The gateway holds the write end for exactly as long as
it runs, so when it stops — cleanly, on a signal, or on a SIGKILL that
runs no code at all — the kernel closes that end and the applet's read
hits EOF. An applet that sees EOF on stdin should exit.

The gateway sets `DATALIB_PARENT_PIPE=0` (the descriptor number, 0
for stdin) to say that stdin means this.
Without it, treat stdin as ordinary: an applet run by hand has a
terminal there, or `/dev/null`, and reading it would swallow input or
take an instant EOF as bad news.

Honouring this is what stops an applet outliving the gateway: an
orphan keeps its socket and its data root open, nothing reaps it, and
orphans accumulate. The gateway kills its applets on every exit it can
still run code for; a SIGKILL is the one it cannot, so the applet has to
notice by itself.

An applet written in Rust gets all of this from
`datalib_parent_watch::exit_with_parent`. Two things it does that a
hand-written watch tends to miss: it accepts a socket pair as well as a
pipe, because that is what Node's `stdio: "pipe"` makes; and if the
variable is set but stdin is neither, it refuses to start rather than
run unwatched.

One trap if you write the exit path yourself: by the time EOF arrives,
stderr is a pipe to a process that no longer exists, so writing to it
takes `EPIPE`. `eprintln!` *panics* on a failed write, and a panic in
the watching thread leaves the process running — the leak you were
fixing, one line from the exit that fixes it. Write best-effort
(`let _ = writeln!(…)`), the way `print_ready` and
`datalib_parent_watch::report` do.

That is the whole contract. There is no protocol version, no handshake,
and no registration call.

## Applets are started eagerly and kept running

Every configured applet starts when the server does, and stays up, so
a data root with twelve applets runs twelve processes. Starting one on
its first request cannot work: an applet writes its components as it
starts, and the gallery needs them before anything has opened a card
that uses them.

Starts run in parallel, so boot waits for the slowest applet rather than
the sum, and each is capped at 20 seconds, since the HTTP listener is
already accepting and a hanging applet would otherwise leave requests
queued with nothing logged. An applet that *exits* without printing
`DATALIB_APPLET_READY` is reported at once.

## The frontend store

Every custom component lives under `<root>/system/frontend/`, one
directory per **namespace**:

```
system/frontend/
  user/                    components a person or an agent wrote
    9f2a1c….js             a component, named by the blake3 of its bytes
    tetris.json            metadata: what `comp.user.tetris` is
  slack_work/              written by the slack_work applet
    7ae808….js
    channels.json
```

Two kinds of file, and that is all:

| File | Meaning |
| --- | --- |
| `<blake3>.js` | An ES module whose default export is the component factory, named by the lowercase hex blake3 of its bytes. The server re-hashes it and skips the file if the name does not match its contents. Builds before blake3 named it by its sha256; `datalib-http` renames such a file at boot and rewrites each `<name>.json` that names it (`frontend::rekey_by_blake3`). |
| `<name>.json` | Either `{title, description, component_hash, component_args, icon?, dev_tool?, serves?}` or `{renamed_to}`. |

Each component document does two things: it defines
`comp.<namespace>.<name>` in the app, resolved by loading the module at
`component_hash`; and it registers a gallery entry whose card source is
that qualified name called with `component_args` spelled as JSON
literals — so `["slack_work"]` yields
`comp.slack_work.channels("slack_work")`. `icon` is what the layouts
and the gallery draw beside the card's name: a glyph name (the list is
`datalib/ui/src/cards/icons.ts` in the repo), a mark the app ships
(`"slack"`), or an image of the component's own as a `data:` URL: PNG,
JPEG, GIF, WebP or SVG (`"data:image/svg+xml;base64,…"`). It is drawn
through `<img>`, so an SVG's scripts never run. Leaving it out draws the
generic component glyph. `"dev_tool": true` says the component is a
tool for working on the library rather than a view of its data, which
puts its gallery entry under "Developer tools".

**There is one mechanism.** Nothing that reads this store knows what an
applet is. An applet's only privilege is being *called* to write a
directory; the files it leaves are scanned, hash-validated and served
exactly like ones a user dropped in by hand. Writing the two files
yourself into `system/frontend/user/` defines a component with no
applet and no config entry involved.

**A component's card writes a date as `<time datetime="…">`** and the
app draws it as the date chip a document draws, with its clicks
([`chips.md`](chips.md#a-date)). A component has none of the app's code,
so this is how its dates follow the status bar's clock. A `datetime`
the chip cannot read stays as written.

### Why the name is a hash and the metadata is separate

Addressing code by content buys two things. The browser keeps one
module instance per resolved URL, so byte-identical components in two
namespaces resolve to the same `/modules/<hash>` and are evaluated
once. And editing a component becomes an ordinary write of a new file
plus a one-line metadata update — the old bytes stay addressable for
anything mid-render, and the URL changes, which is the only way a
module registry that never evicts will re-evaluate anything.

The `.js` therefore has to stay byte-identical to what the browser
evaluates, which is why title, description and arguments live in a
sibling `<name>.json` rather than as frontmatter.

## Starting an applet is destructive to its namespace, and `user` is reserved

An applet about to start has its namespace directory deleted first, and
rewrites it as it comes up. Every namespace belonging to no configured
applet is deleted too. That is what keeps the store honest: an applet
removed from `config.toml` takes its components with it, and a
component removed from a restarting applet's output actually
disappears.

An applet that keeps running across a config reload (see [When the
store is re-read](#when-the-store-is-re-read)) keeps its directory
untouched. It would rewrite the same bytes anyway — the write is
idempotent for unchanged config — so deleting it would only open a
window where the gallery could scan a namespace that is missing.

`user` is never touched, because nothing regenerates it — which is
exactly why an applet may not take that id. The config loader rejects
it (`datalib_config::RESERVED_APPLET_ID`); an applet allowed to
claim `user` would have the user's own work deleted on the next
reload.

## Why components come from a directory, not an endpoint

The gallery lists components, card source resolves against them, and
the browser imports their code — all of which has to work before
anything knows to ask a particular applet for anything. Reading them
off the filesystem is what makes that possible; an endpoint would mean
you could not list a component until something had already opened it.

## Authentication

Every route is behind the per-process API token (`datalib/backend/http/src/auth.rs`),
and the applet routes are no exception: the gate is an outermost layer,
so `/api/frontend`, `/modules/<hash>` and `/applet/<id>/…` all inherit it.

Nothing in a component has to carry the token. The browser holds it as
a same-origin cookie, which it attaches to the component's own
`fetch("/applet/<id>/…")` and to the `import("/modules/<hash>")` that loaded
it. An applet author therefore writes no auth code — but the corollary
is that a component may only reach the gateway from the page's own
origin. Fetching a `/applet/` URL from an iframe on another origin, or from
outside the browser without a token, gets a `401`, and a link to one from
another site gets a `403` (`only_from_this_site` in `auth.rs`), so an applet's
routes are the page's to call and never a page a link can open.

The applet's own server needs no token logic either. It listens on a
unix socket, which no browser can reach, and is reached only through
the gateway, which is already past the
gate; the secret in `DATALIB_APPLET_SECRET_FILE` is a separate, much
weaker guard against a stray local process (see the table above).

## Two instances of one command

The case the design is built around:

- Both write **byte-identical component code**, so the store holds one
  address and the browser evaluates it once.
- Both write **different `component_args`**, each naming its own
  instance, so the gallery shows two rows that call the same component
  with different arguments.
- If the two are on **drifted builds**, they write different bytes,
  get different hashes, and stop sharing. That is correct rather than a
  special case, and nothing has to detect it.

## When the store is re-read

At server start, and again when the config changes. A change reaches
the registry from exactly two places, and a request is not one of them:

- **the two writers** — `PUT /api/config` and `POST /api/config/init`
  reconcile before they answer, so the applets a saved config names are
  up by the time the client hears the save succeeded;
- **the root watcher** — a hand edit (`vim`, an agent,
  `datalib-migrate-config`) reaches `watch.rs` as `config_changed`, and
  `applets::watch_config` reconciles on it.

`GET /api/frontend` and the `/applet/` proxy only read: an applet is in
the registry or it is not. The one thing a read still checks is the
store's own files — a `PUT /api/lib`, a file dropped into
`system/frontend/` — which costs a `stat` and restarts nothing.
Conflating that with a config change would make a `PUT /api/lib`
restart every applet.

Two callers means the writer and the watcher that saw its write can
arrive together. A reload holds one mutex for its whole length, so the
second waits and then finds the file already current, rather than
reconciling from the same baseline and stopping what the first just
started.

The cost of keeping requests out of it is one window: a hand edit that
adds an applet, followed within the watcher's debounce by a request for
that applet, gets "no applet" once. The UI refetches on
`config_changed` (`ui/src/cards/frontendRegistry.ts`), which is how it
treats every hand edit.

**Reconciling** compares the new applet list against the one the
gateway last started, entry by entry:

| The entry | What happens |
| --- | --- |
| unchanged, and its process is alive | left alone — not stopped, not restarted, namespace untouched |
| unchanged, but its process has died | stopped (reaped) and started again |
| changed in any field | stopped and started again, namespace rebuilt |
| new | started, namespace rebuilt |
| gone from the config | stopped, namespace deleted |

A changed entry has to restart because an applet writes its components
as it starts, so its output cannot follow the edit otherwise. The
comparison is over the whole entry rather than a chosen few fields, so
no field can quietly become load-bearing without the restart following
it.

The config's `binary_dir` counts too: it is compared alongside the
entries, and a change to it restarts everything, since the same
`command` can resolve to a different program underneath it.

An applet whose process died is restarted by the same rule, which also
means a config edit retries one that failed to start last time.

## Failure

An applet whose write fails is named in `/api/frontend`'s
`applet_errors`, with the child's stderr: its namespace is absent or
stale, and a configured applet that silently vanished would look like a
config that never saved. Files the store *could* read but not use — a
`.js` whose name does not match its bytes, metadata naming a component
that is not there — are reported per namespace in `problems`, for the
same reason.

A request to an applet that is configured but not running answers
`502` with a JSON `error` naming it — a different message from one
that is not configured at all, since the two want different fixes.
One that is running but sends nothing for 30 seconds answers `504`,
`applet "<id>" did not answer within 30s`. The `unified_grid_and_search_index` applet
builds a search's whole answer before sending any of it, so a big
search on a machine short of memory is the usual cause there. The
embedding model is not: a search by meaning waits at most 20 seconds for
the model to be verified (`EMBED_DEADLINE`), and a model still on its
way answers with a `search_error` naming it. Once loaded, the model
stays loaded in the applet for every later search.

A read the caller gives up on is hung up on: when the browser cancels
a `GET` (a search the person has typed past), the gateway closes its
connection to the applet, and the applet's server drops the handler at
its next `await`. A read handler must therefore leave nothing half
done if it stops at any `await`. Work handed to another thread
(`spawn_blocking`) still runs to its end. A write is never hung up on:
cut off halfway, it could leave a store's uncommitted rows behind, so
it lands whole however long the browser waited.

The gateway forwards an applet's stderr line by line as it arrives and
keeps the tail, rather than reading the pipe to its end when the applet
fails: the pipe is held by anything the applet spawned too, so a wrapper
script's still-living child would block the read. Only for an applet
that exits without printing `DATALIB_APPLET_READY` does the start path wait for the tail,
whose last words are the reason, and then for at most two seconds.

## An applet that contributes no components

`unified_grid_and_search_index` is the other shape the contract allows: a server that
contributes **endpoints only**. The
grid, the document view and the document picker are builtins in the app
bundle, so there is nothing to write into a namespace — the gateway
still passes `--frontend-dir`, and the applet ignores it.

It is also the applet the app cannot run without. A data root whose
config does not declare it has no search, which is why the starter
config (`http/src/starter.rs`) and the config examples all write it and `datalib-migrate-config` carries it
through. The UI calls it directly at
`/applet/unified_grid_and_search_index/…`; there is no `/api/` alias,
and `datalib-http` does not know those routes exist. The gateway also
answers the applet's earlier names, `/applet/unified_index/…` and
`/applet/unified_document_index/…`, for card scripts and agents written
against them.

That separation is checkable. From a checkout,

```sh
bazel query 'somepath(//datalib/backend/http:datalib_http, \
                      //datalib/backend/unified_grid_and_search_index:datalib_unified_grid_and_search_index)'
```

comes back empty. The index crate is linked by `datalib-step`, which
writes the indexes, and by `datalib-applet`, which serves them.

## Reference implementation

`datalib/backend/applets` — `datalib-applet`, one subcommand per
applet (`slack`, `unified_grid_and_search_index`, `unified_time_series_index`,
`datalib_contacts`, `datalib_annotations` and `photos`), the same shape
as `datalib-step`.
Each one's routes are in [`docs/user/applets.md`](../user/applets.md).
It ships beside `datalib-step`, so a config names it bare. One binary
rather than one per applet keeps the shared machinery in one place;
adding an applet is a subcommand plus a module.

- `photos` reads the `NormalizedPhoto` each render stored in the grid
  index, and says where a picture came from in `X-Datalib-Image-From`
  (`original` when no preview served). Its component's metadata says
  `"serves": ["photo"]`, which is how the UI finds the applet to draw a
  `datalib:photo/…` name with: the grid's and the search list's
  thumbnails come from its `/photo/{uuid}/image`, and a photo's
  document card draws its component, called with the photo's uuid, as
  the body under the card's title bar.
- `unified_time_series_index` reads the points from each source's own
  store, at the commit the index recorded for it.
- `datalib_contacts` and `datalib_annotations` write: each is the only
  writer of its store under `datalib_curated/`, and like
  `unified_grid_and_search_index` each contributes endpoints only.
  Their routes are registered with what each says about itself
  (`route_list.rs`), and `GET /` and `--help` list them.
- `search` is not an applet: it answers one `/search` with no server,
  through the same function the route calls, so the command and the
  search box cannot drift apart.

In the server, the store is `datalib/backend/http/src/frontend.rs`,
which knows nothing about applets, and the calling side is
`datalib/backend/http/src/applets.rs`.

The Slack applet reads the cross-provider `datalib_nodes` table in a
source's render store rather than linking the schema or provider
crates, which keeps an applet a small program. A row's channel is the
parent (`parent_uuid`) of its thread's row, where that parent's row has
`search_key` `channel`.

Its three-level shape mirrors the Slack app, and follows from how the
data is rendered: one document per *thread*, with every message in it
carrying that thread's `document_uuid` and a `message_index`.

| Level | Where it lives | What it shows |
| --- | --- | --- |
| channels | `/channels` | every channel, with thread and message counts |
| one channel | `/channel?name=…` | each thread's **opening message** (index 0), replies collapsed behind a "N replies" link |
| one thread | `documentView` | the whole conversation |

The third level is deliberately not an endpoint. The thread document is
real rendered markdown with formatting, media and edges, so the card
opens it with the builtin document view rather than reimplementing all
of that badly. The first two navigate in place, so a workspace never
costs more than one column until you open a thread.

Going straight from a channel to "its" document would pick one
arbitrary thread and make a 45-message channel look like it held a
single message. Check what a `document_uuid` actually identifies before
treating it as "the document for this thing".
