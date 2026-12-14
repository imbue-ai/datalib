# The applets

An **applet** is a long-lived server the app runs: a part of the app
with its own HTTP routes, and for some of them a card in the app. Each
is one `[[applets]]` entry in the config. `datalib-http` starts every
entry when it starts and keeps it running, so an applet's routes answer
only while the app is up. A sync needs no applet; it is the steps that
write the data, and the applets read it.

This page says what the applets Datalib ships serve, for an agent
calling them or a person deciding which to keep. To write your own, see
[writing an applet](../dev/applets.md).

## Calling one

Every applet is served at `/applet/<id>/` on `datalib-http`, behind the
API token. `<id>` is the entry's `id` in the config, and the routes
below are relative to it:

```sh
TOKEN=$(cat <data_root>/system/api-token)
curl -H "Authorization: Bearer $TOKEN" "<origin>/applet/unified_grid_and_search_index/search?q=warp"
```

A running server writes its address on start (`--url-file` writes it to
a file). The token is minted fresh each start, so read the file again
rather than keeping the value. An answer of 502 with `no applet "<id>"`
means the config has no such entry; add its `[[applets]]` table below
and the app starts it within a moment, with no restart. A script written
against the index applet's older names still reaches it:
`/applet/unified_index/` and `/applet/unified_document_index/` answer
as `/applet/unified_grid_and_search_index/` does.

## What ships

| applet (`datalib-applet <name>`) | serves | a card in the app |
|---|---|---|
| `unified_grid_and_search_index` | search, the grid, the documents, what each source says about a handle | the grid and document view, built into the app |
| `datalib_contacts` | your own contacts: which handles are one person | the person card and the contacts card, built into the app |
| `datalib_annotations` | what you say about anything: labels you make and nest, stars, thumbs up or down, comments | the Annotations card and every chip's *Annotate…*, built into the app |
| `unified_time_series_index` | the time series, and their points over a range | the chart, built into the app |
| `photos` | photos and videos | a contact sheet |
| `slack` | one Slack mirror's channels and threads | a channel browser |

The app's first-run screen writes the first three, and so does
`datalib-step examples <type> --append` into a config that has no grid
and search index yet; it adds the time-series index when a source that
has time series is the first.

In the app, **Add data source** lists the contacts app, the Annotations
app and the photos applet under "Apps that read every source", each with a button that
turns it on or off; the Lightroom form offers the photos applet too,
and editing a Lightroom source you already have is enough to turn it
on. Turning one off takes its entry out of the config; anything it
stored stays on disk. From the command line, add the entry yourself:

```toml fragment
[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_contacts"
command = "datalib-applet datalib_contacts"
network = "any"

[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_annotations"
command = "datalib-applet datalib_annotations"
network = "any"

[[applets]]
id = "photos"
command = "datalib-applet photos"
network = "any"

[[applets]]
group = "slack"
id = "slack_view"
command = "datalib-applet slack"
network = "any"
[applets.params]
tree = "slack/render_markdown"
workspace = "Slack"
```

`group`, which is optional, is the source or index its row on the
Manage screen is filed under.

## `unified_grid_and_search_index`

The one applet the app cannot run without. What it answers is mostly in
other pages: [the query language](searching.md) is what `q=` takes, and
the agent guide's [Reading the mirrored data](../agent_user.md#reading-the-mirrored-data)
has the parameters.

| route | does |
|---|---|
| `GET /search?q=` | a page of matching rows, as `datalib-applet search` prints from the command line |
| `GET /search/groups?q=&by=` | how many rows each group of a column holds |
| `GET /search/keys`, `GET /search/values?key=&typed=&q=` | every key the search takes, and the values one takes |
| `GET /docs` | the documents |
| `GET /doc/{document_uuid}` | one document (`/chat/{document_uuid}`, its first name, answers the same): its markdown as `body`, or with `?pieces=true` as `pieces`, each message its own, and what the index knows of it; with `&limit=N` too, a page of it, as [rendered documents](rendered_documents.md) says |
| `GET /node/{uuid}` | one node of a source's tree, what a `/name/node/<uuid>` address opens: `{uuid, source_id, kind, name, preview, document_uuid, places_below}`; 404 for one the index does not hold |
| `GET /library/children?node=` | what lies directly under one node of the Library tree, whatever kind it is ([below](#the-library-tree)) |
| `GET /library/node?node=` | one node of the Library tree itself, as its parent's level lists it; 404 for one the library does not have |
| `GET /library/path?node=` | where a node lives, its canonical path: `{"path": […], "open"?}`, the nodes to open from the top down to it ([below](#the-library-tree)) |
| `POST /library/problems` | `{"nodes": […]}`: for each node of the Library tree, by its name, how many problems are under it, `{nodes: {<name>: {query, errors, warnings}}}`, and the search that lists them ([below](#the-library-tree)) |
| `POST /library/folder`, `/link`, `/rename`, `/move`, `/remove` | change *Home*, your folders and the links in them ([below](#home)) |
| `POST /people` | `{"handles": […]}`: every source's record of each handle, best first |
| `POST /said_by_sources` | `{"targets": […]}`: `{said: {<target>: [{kind, value, source_id}]}}`, what the sources said of each document, message or photo that a person's annotations say too: its labels, keywords, stars and pick, read off the index's terms |
| `GET /people/contacts` | `{counts: {<contact_id>: {items, last_at}}}`: how much each contact's handles wrote, what `from:contact:` finds |
| `GET /people/unfiled` | everyone who wrote and is on no contact, most first, as a typed table; `?not_real=true` adds the senders marked not real |
| `GET /problems?q=` | what a step could not fully do to a record; each row says whether a person muted it (`muted`), and `muted:no` leaves the muted ones out |
| `GET /problems/groups`, `/problems/keys`, `/problems/values` | the same search over problems as the rows' above |
| `POST /problems/mute` | `{"problem_uuids": […], "muted": true}` mutes those rows, `false` unmutes them; add `"agent": "<name>"` when an agent mutes for a person. A muted row stays listed and counts toward nothing until it changes |
| `GET /embedding_map` | the documents' embeddings laid out on a plane; `/embedding_map/matches` the ones a search finds |
| `POST /sql` | one `SELECT` over any store under the data root, a page of rows at a time (below) |
| `GET /sql/stores` | the stores `/sql` reads |

How a document names people, times and attachments, for an app that
shows one: [showing a rendered document](rendered_documents.md).

### How often it reads the index ahead of a search

Before anyone searches, the applet loads the search model and every
stored vector, so the first search by meaning does not wait for them.
While a sync writes the index, it reads what changed again, at most once
every `warm_every_minutes` (5 if left out), counted from the start of the
last read that finished. A search in between reads what it needs itself.
`0` reads it again at every change, checked every ten seconds. Any other
key in its `params` stops the applet, naming the key.

```toml fragment
[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
network = "any"
[applets.params]
warm_every_minutes = 5
```

### What `/search` answers

A page of `rows`: `limit=` rows from `offset=`, with `total` and the
`next_offset` to send for the next page (null at the end). `sort=` and
`within=` sort and narrow it as [the query
language](searching.md#sorting-and-grouping) says. Each row carries:

- **`link`**, where opening it goes, `datalib:node/<uuid>`: the row's
  own node, which opens its document, at the row when it is one message
  of it. A row in no document has none.
- **`snippet`**, the row's preview, or for free text the words it
  matched.
- **`score`**, when the query has free text. Free text made only of ids
  and handles (an email address, `tel:+…`, a uuid) is looked up, not
  ranked, and `score` says how the row answers to it: 5 its own id, 4 its
  author or an addressee, 3 copied, mentioned, or what it is in, 2 its
  title or a label, 1 a name it shows. Any other free text is ranked over
  words, fields and meaning, one row a document, and `score` only orders
  the rows.

`query_echo` says how the query was read; `refused`, `query_echo.partial`
and `errors` say what it could not do ([when the search says
no](searching.md#when-the-search-says-no)).

`rankings=N`, for measuring the search, also answers each ranking a
free-text search merged, before merging: `rankings.words`, `.text` and
`.pictures`, each its first N documents as `document_uuid`, `rank` (1 is
first) and the `score` that ranking gave it, and for words, `words`:
whether the words were found as typed (`phrase`), all in one message
(`message`), or spread over a page (`page`). Meaning's lists stop at the
search's cutoff, so ask with `semantic:0` to see all of them.

### The Library tree

Three routes read the Library tree, and each takes a node by its
`datalib:` name (`node=`) and answers nodes by theirs:

- `GET /library/children?node=`: what lies directly under the node, the
  whole level, as `{"children": [ … ]}`;
- `GET /library/node?node=`: the node itself, as its parent's level
  lists it, as `{"node": … }`; 404 for one the library does not have;
- `GET /library/path?node=`: where it lives (below).

`POST /library/problems` takes several nodes by name, `{"nodes": […]}`,
and answers for each the problems under it, errors and warnings apart,
with `query`, the search whose rows they are: `kind:Problem node:<uuid>`
for a node of a source's tree or a step, `kind:Problem source:<id>` for a
group, its records' problems and its runs' alike, and for a source's data
the group's less what is filed under the group and its steps. A node
nothing can be filed under (an area, an applet, a contact) is left out.

A node is named one of these ways:

- `datalib:node/<uuid>`: an area of the tree Datalib makes (*Data*,
  *Applets*, *Home*, *Manage*, and *Manage*'s *Sources* table,
  *Comparisons*, *Indexes*, *Applets*, *Packages* and *config.toml*),
  whose uuids are minted from their names
  (`datalib_uri::library::Area`); a source's data, whose uuid is minted
  from the source's id (`datalib_uri::library::source_data_uuid`); a
  place of a source; a folder or a link of *Home*; a label you made in
  the Annotations app; a group of the config (a source's, which is its
  config and its state; a comparison; or an index) or one of its steps,
  whose uuids are minted from their ids
  (`datalib_uri::library::group_uuid`, `step_uuid`) and whose names
  carry the id as words, `datalib:node/slack-ingest-<uuid>`;
- `datalib:applet/<id>`: an applet;

No `node` asks for the top. What each level holds:

- the top: *Data*, *Applets*, *Home* (yours) and *Manage*, always in
  that order;
- *Data*: each source's data, in the config's order;
- a source's data: the places at the source's top ([below](#places)),
  in the source's order and then by name; a place: the places in it,
  the same way;
- a group: its steps, in the config's order; a comparison or an index,
  then the places at its top;
- *Applets*: the applets you open that the config runs, *Contacts*,
  *Annotations* and *Time series*; *Annotations* holds the labels you
  made, by name, which the Annotations applet places there, and a label
  the labels inside it;
- *Manage*: *Sources* (each source's group, in the config's order; the
  app shows the Sources table when it is picked), *Comparisons* (each comparison of two of
  a source's commits, a `diff` group), *Indexes* (each group with no type
  that runs a step, such as the grid and search index), *Applets* (every
  applet the config runs), *Packages* and *config.toml*;
- *Home*: the folders and links directly under it, folders first, then
  links, each by name; a folder, what is in it, the same way;
- a link: what lies under what it names, as if it were there: a
  source's places, a group's steps, a place's places. A link to a link
  holds nothing.

Every other node holds nothing: a step, a label with no labels inside
it, an applet with no nodes, and *Manage*'s *Packages* and *config.toml*.
What is filed under a label is the Annotations app's to list.

Each child has its `name`, its `label` and `has_children`; a place also
its `kind` and, when it is a document, its `doc`; a label you made its
`kind` (`Label`), `"annotation_label": true` and its `description`, how
many things are filed directly under it; a group its `mark`; a source's data its `mark` and its `source`, the
source's id, which a link to it carries too; a folder or a link of
*Home* `"home": true`, and
a link its `target`, and `"gone": true` once the library no longer has
what it names. A node with no name of its own (an untitled Notion
discussion) is labelled by the first line of its text, alike in a level
and alone. A step's `label` is the function its id ends in
(`render_markdown`); the app draws it as its chip, named as the Sources
table names it.

Everything lives in one place in the tree, its **canonical location**,
however many links point at it. `GET /library/path?node=` answers it
as `path`, the names to open from the top down to the node: a source's
data under *Data*, its group under *Manage* › *Sources* (a comparison
or an index under *Manage*), a step under its group, a place under each
place above it and the source's data, an applet under
*Applets* (or *Manage* › *Applets* for one you do not open), a label
under *Annotations* and the labels it is inside, a folder of *Home* under *Home* and the folders
above it. A link of *Home* answers where what it names lives, as
`realpath` follows a symlink, and a link to a link lives nowhere. What
the tree does not list answers the path of where it lives and its own
name as `open`, for the app to show there: a thread or a page that is
no place, the nearest place above it and `datalib:node/<uuid>`; one of
your contacts (`datalib:contact/<uuid>`), *Contacts* and the contact,
the one it was merged into for one merged away. A handle (`mailto:…`)
can be on several contacts, so it lives nowhere: `node` refuses it.

A `node` that is no such name is refused with a 400 that says how to
name one, the spellings an earlier build took (`sources:`,
`source:<id>`, `contacts:label:<label>`) among them.

### Home

*Home* is the part of the tree that is yours: folders you make, and
links in them to anything with a `datalib:` name, or to a handle.
Nothing else is in it,
and nothing in it appears or goes on its own. A link to a source that
was removed from the config stays, marked `gone`, with the name it had,
until you remove it. Each route takes a JSON body and makes one change;
a change that cannot be made is a 400 saying why.

| Route | Body | |
| --- | --- | --- |
| `POST /library/folder` | `{"parent": <folder uuid or null>, "name": "Away missions"}` | makes a folder; null is *Home* itself. Answers `{"uuid"}` |
| `POST /library/link` | `{"parent": …, "target": "datalib:node/<uuid>", "name": "bridge"}` | puts a link in a folder. `target` is `datalib:applet/<id>`, a `doc`, `node`, `photo`, `contact`, `annotation` or `file` name, or a handle's link (`mailto:<address>`); `name` is what it shows once its target is gone. Answers `{"uuid"}` |
| `POST /library/rename` | `{"uuid", "name"}` | renames a folder or a link |
| `POST /library/move` | `{"uuid", "parent": …}` | moves a folder or a link into another folder, or to *Home*; never a folder into itself |
| `POST /library/remove` | `{"uuid"}` | removes a link, or a folder and everything in it, never what a link names. Answers `{"removed": n}` |

A folder or a link is named `datalib:node/<uuid>`, as a place is, by the
uuid the route answered. *Home* is kept in
`datalib_curated/datalib_home/home.doltlite_db`, each change one commit,
and no reset or re-download touches it.

### Places

A **place** is what you browse or filter by: an account, a label, a
channel, a folder, a page with pages in it, never a thread or a message.
Places sit in places: a channel in its workspace, a label in its account.
`GET /library/children?node=datalib:node/<uuid>` lists the places
directly in one, and the `node` of a source's data those at the source's
top, which are in no other: a library's tree, a level at a time
([above](#the-library-tree)). What else is directly in a place, its
threads and its documents, is a search: `at:<uuid>` in [the query
language](searching.md#keys), with `is:document` for a row a document.
A level is read whole, in the source's order and then by name; a place
that is a document, such as a Notion page, carries its `doc`.

An earlier build listed places at `GET /places/{parent}`, a page at a
time, and the sources that hold any at `GET /sources_with_places`. Both
are gone, and answer 404; the Library route answers the same.

### Reading any store with SQL

`POST /sql` runs one `SELECT` you write against any store under the data
root and answers a page of rows as JSON. It is the shell's
`datalib-doltlite -readonly` over HTTP, behind the API token like every
route here: nothing to install, and the same answer from a container or
another machine that can reach the app. What each store's tables hold is
in [reading the raw stores](raw_stores.md), [the grid index's
columns](../dev/datalib_nodes.md) and [the log store](../dev/logging.md).

Every example below sends the token and posts JSON, so set them up once:

```sh
TOKEN=$(cat <data_root>/system/api-token)
SQL="<origin>/applet/unified_grid_and_search_index/sql"
ask() { curl -s -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" -d "$1" "$SQL"; }
```

**1. Find the store.** `GET /sql/stores` lists every store it reads, by
the name you send back as `store`:

```sh
curl -s -H "Authorization: Bearer $TOKEN" "$SQL/stores"
```

```json
{"stores": [{"store": "slack/ingest/entities.doltlite_db", "kind": "doltlite", "bytes": 52183040},
            {"store": "system/runs/runs.sqlite", "kind": "sqlite", "bytes": 8650752}, …]}
```

**2. See its tables and columns.** Both are ordinary `SELECT`s:

```sh
ask '{"store": "system/runs/runs.sqlite",
      "sql": "SELECT name FROM sqlite_schema WHERE type = :type ORDER BY name",
      "params": {"type": "table"}}'
ask '{"store": "system/runs/runs.sqlite",
      "sql": "SELECT name, type FROM pragma_table_info(:table)",
      "params": {"table": "log"}}'
```

**3. Ask it something.** Put each value in `params` rather than in the
SQL, by name or by position:

```sh
ask '{"store": "system/runs/runs.sqlite",
      "sql": "SELECT seq, step, msg FROM log WHERE level = :level AND step LIKE :step ORDER BY seq DESC",
      "params": {"level": "error", "step": "slack/%"},
      "limit": 50}'
```

```json
{"store": "system/runs/runs.sqlite", "kind": "sqlite", "commit": null,
 "columns": ["seq", "step", "msg"],
 "rows": [[90211, "slack/ingest", "…"], …],
 "next_offset": 50}
```

The request:

- **`store`** is the file's path under the data root: a `.doltlite_db`
  or `.sqlite` file in a step's tree (`<group>/<step>/…`) or an app's
  (`datalib_curated/datalib_contacts/contacts.doltlite_db`), or one of
  `system/runs/runs.sqlite` (the log and every run's metrics),
  `system/supervisor.sqlite` (sync requests and each step's state),
  `system/remote_media.doltlite_db` and `system/disk_stats.sqlite`.
  Nothing else under `system/` is a store here. `GET /sql/stores` lists
  them,
  with each one's `kind` and `bytes`, the search index's vectors
  (`unified_grid_and_search_index/search_index/inference_cache.sqlite`) among them.
  Any other store deeper than `<group>/<step>/<file>` reads by name but
  is not listed.
- **`sql`** is one statement that returns rows: a `SELECT`, a `WITH …
  SELECT` or a `VALUES`. A trailing `;` is fine; a second statement is
  refused. `PRAGMA table_info(t)` is written `SELECT * FROM
  pragma_table_info('t')`.
- **`params`** gives the statement's parameters their values, in one of
  two shapes:
  - **An object, for named parameters.** `:name`, `@name` and `$name`
    are all named; key each by its name, with or without the sigil
    (`{"level": "error"}` or `{":level": "error"}`). A name used twice
    in the statement takes one value.
  - **A list, for numbered ones.** `?` takes the next value in order,
    and `?2` the second wherever it appears.

  Don't mix the two in one statement. Every parameter needs a value and
  every value a parameter, so a misspelt name is an error rather than a
  `NULL`. A value is a string, a number, `true`/`false` (bound as 1/0),
  `null`, or `{"base64": "…"}` for a blob. To match a set, send one JSON
  array as a string and read it with `json_each`: `"sql": "… WHERE id IN
  (SELECT value FROM json_each(:ids))", "params": {"ids": "[3, 4]"}`.
- **`limit`** is the page's rows, 500 by default and at most 10,000;
  **`offset`** is where the page starts.
- **`commit`**, for a doltlite store, is the commit to read. Leave it out
  and the page reads the store's newest commit and says which.

The answer's `rows` are lists in `columns`' order. An integer is a JSON
number, exact to 64 bits (JavaScript's `JSON.parse` rounds past 2^53;
select it as text if you read it there), a real is a number, text is a
string, and a blob is `{"base64": "…"}`.

**Paging.** Send the same request again with `offset` set to
`next_offset`, and stop when it is `null`:

```sh
ask '{"store": "system/runs/runs.sqlite", "sql": "SELECT seq, msg FROM log ORDER BY seq",
      "limit": 1000, "offset": 1000}'
```

Give the statement an `ORDER BY`, or two pages may disagree on the
order. On a doltlite store, send the first page's `commit` with every
later page, and they all read that commit however far the sync has
moved on. A plain SQLite store (the grid index, the run store) has no
commits, so a page reads it as it is then; to walk one that is being
written, page by key instead: `WHERE seq > :after ORDER BY seq` with
`{"after": <the last seq you read>}`. A page can stop short of `limit`
when its values pass 8 MB; `next_offset` still says where to go on.

**What it will not do.** It reads, and nothing else. The store is opened
read-only and pinned to one commit, and every statement is checked before
it runs: reading tables is allowed, and so are doltlite's history tables
(`dolt_log()`, `dolt_diff_<table>`, `dolt_history_<table>`) and the
`pragma_…` tables that describe a schema. A function is allowed by name:

- SQLite's scalar, aggregate and window functions (`count`, `sum`,
  `group_concat`, `lower`, `substr`, `printf`, `row_number`, `lag`, …);
- its date and time functions (`date`, `datetime`, `strftime`,
  `unixepoch`, `julianday`, `timediff`);
- its JSON functions and the `->` and `->>` operators (`json_extract`,
  `json_object`, `json_group_array`, the `jsonb_…` ones; `json_each` and
  `json_tree` are tables, and read as any table does);
- full-text search's `MATCH`, `bm25`, `highlight`, `snippet`,
  `matchinfo` and `offsets`;
- doltlite's that only answer: `active_branch`, `dolt_hashof` and its
  `_table`, `_index`, `_db` and `_catalog` forms, `dolt_merge_base` and
  `dolt_version`.

`SELECT name FROM pragma_function_list` lists every function the engine
has, refused ones among them. Anything else is refused with a 403 naming
it: a write, `ATTACH`, doltlite's functions that change or reach past the
store (`dolt_commit`, `dolt_push`, `dolt_clone`, `dolt_creds_new`,
`dolt_dump`), and SQLite's that load code or write (`load_extension`,
FTS4's `optimize`). A query still running after
20 seconds is stopped with a 504; narrow it or page with a smaller
`limit`. Four run at once, and the rest wait their turn.

Other errors are a JSON `{"error": "…"}`: 400 for a statement SQLite
cannot run (its message, such as `no such table`) or a request that does
not fit the above, and 404 for a store or commit that is not there.

## `datalib_contacts`

Links handles to contacts, and the proposals and review around that.
[The contacts app](contacts_app.md) is its own page. It lists its routes
itself, at `GET /applet/datalib_contacts/` and in `datalib-applet
datalib_contacts --help`.

## `datalib_annotations`

What you say about anything with a name: labels you make and nest, a
thing filed under any number of them, stars, a thumbs up or down, and
comments. [The Annotations app](annotations_app.md) is its own page. It
lists its routes itself, at `GET /applet/datalib_annotations/` and in
`datalib-applet datalib_annotations --help`.

## `unified_time_series_index`

| route | does |
|---|---|
| `GET /time_series` | the time series (`?source_id=`, `?q=`) |
| `GET /time_series/{id}` | one |
| `POST /points` | `{"ids": […], "from": …, "to": …, "budget": n}`: each one's points in the range or, past `budget` points, that many buckets of min, max and mean |

## `photos`

| route | does |
|---|---|
| `GET /photos` | a page of photos and videos, newest taken first |
| `GET /photo/{uuid}` | one, by the uuid of its row in the grid |
| `GET /photo/{uuid}/image?size=thumb` or `size=full` | its picture, from the source's own previews, else its original drawn turned and cropped as the source shows it (on a mac; elsewhere the original file as it is, when a browser draws its type) |
| `GET /photo/{uuid}/original` | the file, in byte ranges |

## `slack`

One entry serves one Slack source: its `params` name the render store
(`tree`) and what to call it (`workspace`).

| route | does |
|---|---|
| `GET /channels` | every channel, with thread and message counts |
| `GET /channel?name=` | one channel's threads, each by its first message |

## Every applet

`GET /health` answers `{"ok": true}` on each of them.
