# Data architecture: parse and render

What happens to a source's raw rows between the raw store and its render
store. The stage before it is
[`data_architecture_ingestion.md`](data_architecture_ingestion.md) and
its [practices companion](data_architecture_ingestion_practices.md). The
tables this one fills are [`datalib_nodes.md`](datalib_nodes.md) and
[`edges.md`](edges.md), and how every row's uuid is minted is
[`entity_ids.md`](entity_ids.md).

## 1. Words

- **parse**: deserialize a stored payload into the provider's typed
  in-memory representation. Pure, no I/O; usually `render/parse.rs` in
  the provider's `_render` crate.
- **render**: turn that representation into what the render store keeps:
  nodes (rows of `datalib_nodes`), and for each node that is a document
  its markdown, section by section. No `.md` file is written.
- **the projection**: the two together. They are one step, the
  `render_markdown` step of a source's group; there is no parse step. A
  record that "fails to parse" is one render could not deserialize, and
  its fix is a re-render, never a re-fetch.
- **render unit**: what a provider loads and renders together, and what a
  run decides to render again: a conversation, a thread, a PR, a page.
  Almost every one makes one document. Garmin, AirVisual, YoLink and
  Perseus render their whole source as one unit, which may hold several
  documents.

Two other steps read a raw store and share none of this: a source of
numbers over time writes time series with `render_time_series`
([`time_series.md`](time_series.md)), and a calendar lists its
occurrences with `render_occurrences`
([`occurrences/README.md`](../../datalib/backend/etl/providers/calendar_render/src/occurrences/README.md)).

## 2. The stage contract

Render's input is the raw store, `<data_root>/<name>/ingest/`, and
**nothing else**: not the API, and not the file or folder a file-backed
source's method names in its `path`, which is the download's input
([why](data_architecture_ingestion.md#layering-of-concerns-download-is-downstream-agnostic)).
So every parse or render defect is fixed by rendering again, offline.

### The render store

One doltlite database per source,
`<data_root>/<name>/render_markdown/indexed_markdown.doltlite_db`. Each
table's schema is a struct in `datalib_schema`, whose doc comments say
what each column holds. The first paragraph of each is also a row of the
store's `data_dictionary`, for someone who has the file and not the code:

| table | holds |
|---|---|
| `datalib_nodes` | every node the render emitted ([`datalib_nodes.md`](datalib_nodes.md)) |
| `node_renders` | per node, what only the render knows of it: its `renderer_version` and `render_unit_key`, and for a document the hash of its text, its front matter (`front`) and, for a chat, the `<h1>` over it (`heading`) |
| `edges`, `edge_kinds`, `node_filings` | a document's outgoing links, the word for each `edges.kind`, and what it is filed under besides its parent |
| `sections` | what each piece of a document says, in order, kept apart from how it is drawn (below) |
| `folds` | where a page draws a `<details>` around a run of its pieces, marked at the piece that opens it and the one that closes it |
| `contact_records` | the person or group a card is, as its source describes them ([`contacts.md`](contacts.md)) |
| `source_photos`, `row_images` | a photo as its source describes it; the images a node carries |
| `problem_nodes` | what render could not do getting there (§4) and what the download could not do: beside each one's node, its severity, its code and the step that found it |
| `data_dictionary` | what each table (`column_name` = `*`) and each column of this store holds, in words |
| `render_inputs`, `render_cursor`, `kept_documents` | how the next run decides what to do (§5) |
| `organize_*` | the same for a source that is a list of functions, which Calendar and Discord are ([`etl/organize/README.md`](../../datalib/backend/etl/organize/README.md)) |

What the store promises whoever reads it:

- **Each commit is complete.** A document's rows are written in one SQL
  transaction, and the step writes what it is handed a page at a time
  (`emitted_page::EmittedPage`), each page before the next checkpoint, so
  no commit holds part of a document.
- **Nothing is stamped per run.** A document that renders the same writes
  identical rows, which doltlite records as no change. So a `dolt_diff`
  between two commits names exactly the rows that changed, and those that
  left, and the step's output version (the hash of the store's tree,
  `dolt_hashof_db`) stays put when nothing did.
- **A document's text is in `sections`**, versioned with its rows
  (`IndexedMarkdownStore::document` reads it laid out,
  `document_text` with its front matter in front). Nobody reads it back
  for structure: a structured fact is a column
  ([AGENTS.md](/AGENTS.md) §"Rendered markdown is never parsed back").
- **A document whose every row was dropped is not stored**: its
  problems are the whole record of it.

**Front matter says what the document is, never where it sits.** It is
handed over as facts in order (`front_matter::Front`): its `name`, its
provider, its ids, its `created_at` and `modified_at`. The source, an
account, a channel or a folder are the tree's. It is stored apart from
the text and drawn as a YAML block only into an exported file
(`datalib-step markdown`).

**A message is kept as facts, not as drawn.** A renderer hands an item
over as an `Item` (`etl/render/src/item.rs`), and `sections` keeps its
body and what its header shows that its node does not hold (whom it was
addressed to, its labels, its link, its reactions' uuids in order). Who
wrote it and when are its node's. `Item::draw` draws the header, the
reactions and the replies line from both. A chat's layout (its heading,
the folds around its tool steps, a message drawn under the header of the
one before it) is worked out each time it is read
(`etl/render/src/layout.rs`), so a new message changes no other
message's piece.

**A calendar event is kept as facts too**: `sections.text` is its
`EventPage` (`etl/render/src/event.rs`) as JSON, and its page and its
search text are drawn from that. How an event looks can change without
building any event again. A change to its *words* also needs
`INDEX_TEXT_VERSION` raised, since nothing in the store changes; a test
holds it to that. Any other piece is kept as its renderer wrote it.

**A piece is kept at a key, not a number.** `sections` and `folds` are
keyed by `(document_uuid, order_key)` and read in key order. A renderer
that knows an order of its own names each piece's key (`Section::at`,
`etl/render/src/order_key.rs`), so a piece put before others changes no
other piece's row; one that names none is kept at each piece's
position. Every chat-common source keys a message by when it was sent
(`by_time` in `chat-common/src/render.rs`). No node holds its position
either, so a message that arrives late rewrites its own piece and row
and no other. A page of a document is asked for by a key a page gave
(`before=`, `after=`).

**A file is linked by its address, never copied beside the page**
([the addresses](../user/rendered_documents.md#attachments-and-images)).
One with a key is linked by the key whether or not the source's blob
store holds it yet, so the document does not change when it arrives.

### Upstream text is escaped where it becomes markup

A document's markdown is drawn with HTML on, because the wrappers around
its messages are HTML. So a name or a text message written in as it is
would be read as markup: `Bob <bob@x>` loses its address, and a sender
can restyle or fake parts of the page.

**A renderer hands over values, and only `blocks::draw` writes
markdown.** What a piece says is a list of blocks
(`datalib_etl_render::blocks`): text a person typed (`blocks::typed`),
markdown someone else wrote (`blocks::markdown`), or headings, tables,
links and chips built from a record's fields. The store keeps that value
(`sections.text_form` says in which `TextForm`), and three things
are made of it each time it is read, so nothing gets words by parsing
markdown Datalib drew:

- `draw`: its markdown, for the viewer and an export.
- `words`: its plain words, for the Contents cell and a hit's quote.
- `structured_words`: those words with the marks that say what a line or
  a run is (a heading's `#`, a code's language, a nested item's indent),
  for search. The embedding model reads them, and the keyword index's
  tokenizer reads past them.

**`draw` escapes a string that is plain text upstream where it becomes
markup**, by the helper for where it lands;
`datalib_etl_render::html` lists them. **Markup a source authored goes in
as written**, HTML included: a prompt or an assistant's reply, a GitHub
description, an email's `text/html` part after htmd. Escaping it would
lose its formatting and turn its code into entities. A renderer whose
text goes in as written must declare its sections (next), since a tag in
it may be left open; `close_open_blocks` closes a fence or an HTML block
a message leaves open.

The traps:

- **Text between tags on a markdown line** (the header's `## <span
  class="msg-author">…</span>`) is still parsed as markdown, so it needs
  `escape_md_inline`. `escape_text` is for text inside an HTML block, and
  writes a line break as `&#10;`, since a blank line would end the block.
- **Text is HTML only when its declared type says so.** An email's HTML
  body list (RFC 8621) holds a `text/plain` part that has no HTML
  alternative; sent through htmd it loses every `<…>` and runs its lines
  together.
- **A name loses its Unicode bidi controls** (U+202A–U+202E,
  U+2066–U+2069; `without_bidi_controls`): a title, an author, a
  filename, a label. A right-to-left override shows `evil.exe` as
  `exe.live`. The marks U+200E, U+200F and U+061C stay, since they
  reorder no letters and right-to-left names carry them, and so does a
  message's body. The shared writers (`Title`, `chip_link`,
  `entity_link`, `MessageHeader`, `yaml_name`) do it on the page; a
  renderer that writes a name itself calls `escape_name_inline` or
  `escape_name_text`. In the store, `names::cleaned` does it for every
  document, and a test refuses a `DatalibNode` string column that is
  neither cleaned nor listed as kept.
- **A front matter value from upstream goes through `yaml_scalar`**, so a
  line break, a quote or a `---` in it cannot end the line or the block.
- **A change to what these shared writers write bumps
  `SHARED_RULES_VERSION`**, part of every source's render params, so
  every source renders again. A provider bumps its own version only for
  its own change.

Every way this has gone wrong is a case in
[`etl/text_edges/`](../../datalib/backend/etl/text_edges/README.md).
`datalib/ui/tests/hostile_text.test.ts` puts HTML and markdown into every
plain-text field the shared renderers take and checks each reads as
typed. It does not reach a provider's private text paths (Facebook posts,
Claude's tool results), so those need a test of their own: feed the field
`<script>x</script> & co` and check it renders escaped.

### One section cannot reach the next

Drawn as one string, a tag one message leaves open would run on through
every message after it, and a message holding a copy of another's
wrapper, `<div id="m-…" data-section-uuid="…">`, could pose as it. So
**a renderer hands its document over as `Section`s**
(`etl/render/src/section.rs`), and each is drawn and sanitized alone.
Where one message ends and the next begins comes from the sections, never
from the text.

- **Every piece is the body of one node of its document**: it names
  that node's uuid, and no two pieces name the same node. Only the
  document's first piece may name the document itself.
- **A message is one boxed piece** (`Section::in_box`, or `Section::item`
  for an `Item`), named for its own node. The store keeps what is inside
  the box and the box's class; the box, `<div id="m-{uuid}"
  data-section-uuid="{uuid}" class="…">`, is drawn when the document is
  read. A box that is part of a page rather than a message on it (a
  PDF's page) also carries `section::PAGE_PART`.
- **What a document shows above its first heading or message** (a
  title, a state line, the text before the first heading) **is the
  document's own body**: its first piece, naming the document. A
  document drawn as one piece is that piece alone.
- **Other text that is no upstream record is the body of a node
  Datalib composes** (`etl/render/src/parts.rs`): a group's heading, or
  text that goes on after a thread, is a part (`parts::named`, kind
  `Part`) that holds what follows it.
- **A link to any node below the document opens the document at it.**
  A piece in no box whose node is not the document, and that draws no
  element naming its node itself, is drawn in a plain box,
  `<div id="m-{uuid}" data-section-uuid="{uuid}">` with no class, so it
  looks as it did and a link to its node still finds it
  (`renderDocument.ts`, `ui/tests/node_anchors.test.ts`).
- **A fold around a run of pieces** is `Section::fold_open` and
  `fold_close`, never `<details>` written into a piece. A fold's mark
  that says nothing names no node.
- **Whatever draws a document** renders and sanitizes each piece as a
  fragment of its own, draws the boxes and folds itself, takes only the
  outermost element naming an id as that message (`sectionEl` in
  `chatSections.js`), and gives each box `contain: paint`, so no message
  can cover another. `ui/tests/section_isolation.test.ts` and
  `ui/tests/e2e/section-isolation.spec.ts` hold this.

The render store refuses a document that breaks the first rule
(`section::not_node_bodies`), naming each piece that does.

## 3. The projection

A record has three shapes in turn:

1. **The stored payload**: JSONB as upstream sent it, owned by the
   download and described in `schema_raw.rs`.
2. **The provider's own types**, in `render/parse.rs`, in that provider's
   vocabulary. Keeping them apart from any shared type keeps a provider's
   oddities in one file.
3. **The rows**: nodes, edges and sections, handed back through
   `ctx.emit_doc` as a `RenderedDocument`, or through
   `ctx.emit_containers` for a node in no document.

### Identity and backpointers are first-class in the projection

Every node carries its `uuid`, what it was minted from (`upstream_id`,
`upstream_entity_kind`, `upstream_account`), its `source_url` wherever
one can be built, and the document it is read in. What each is:
[`datalib_nodes.md`](datalib_nodes.md). The uuid recipe,
[`entity_ids.md`](entity_ids.md), is not optional: a link handed out and
an annotation a person made both hold it, so it must come out the same
on every render.

### Unified where possible, per-provider where not

The raw store is never unified: each source keeps its own tables in its
own database. Nodes are: every provider's land in one table, told apart
by `provider` and `kind`. A new provider that fits one of these families
renders through the family's crate, and takes its `kind`s rather than
inventing its own:

| family | crate |
|---|---|
| chat between people, and with an assistant (tool calls and thinking told apart by `kind`) | [`chat-common`](../../datalib/backend/etl/chat-common/README.md); Claude Code and Codex by way of `agent_sessions_render` |
| pull and merge requests | `forge-render-common` |
| documents (Google Docs, Sheets, Slides, Notion pages) | [`doc-common`](../../datalib/backend/etl/doc-common/README.md) |
| people | [`contact-common`](../../datalib/backend/etl/contact-common/README.md) |
| calendars | [`calendar-common`](../../datalib/backend/etl/calendar-common/README.md) |
| photos | [`photo-common`](../../datalib/backend/etl/photo-common/README.md) |
| sensors | `timeseries_render` |

Don't force a shape that does not fit. The sign is a `kind` that would
mean something different from every other member's, or a column no
sibling would set. Two families are cheaper than one with an exception
in it.

The rules for a new provider:

1. **One bad record is that record's problem.** Parse returns the records
   it read and the ones it could not (`Unparsed`), and never `continue`s
   past one silently (§4).
2. **A field of a type you did not expect is nulled and reported**, never
   passed through or guessed at.
3. **A value that means the same across sources is read by one shared
   crate**: a time by [`datalib-time`](../../datalib/backend/time/src/lib.rs),
   an id by [`datalib-id`](../../datalib/backend/id/src/lib.rs), a person's
   identifier by `datalib_handle`. A provider's own timestamp parser gives
   values that look fine and do not compare with anyone else's.
4. **Derive a comparable value beside the faithful one, never over it**:
   `created_at` keeps the source's offset and `created_at_utc` sorts;
   `upstream_entity_kind` keeps upstream's word and `kind` is the label.
   Where more than one derivation is possible, store which was used
   beside it, as `media`'s `payload_scheme` does for `payload_blake3`.
5. **Emit what the source says.** Folding the spellings of a name,
   clamping an outlier or grouping nulls loses a distinction no reader can
   get back, so it belongs to whatever shows the data.

## 4. Data-quality rules

What render could not do to a record is a node under it, one per problem
per record, with a row of `problem_nodes`. How each part of it files one, and
what clears it:

| part | how a problem gets in | swept by |
| --- | --- | --- |
| node | `DatalibNodeBuilder::build_or_record` | the document, when re-rendered |
| parse, in a document | `NormalizedChatItem::problems` (`own_stamp_ms` for a stamp) | the document |
| parse, no document yet | `RenderCtx::report_unparsed` with a `ReadScope` | the tables the parse read whole |
| render, whole document | `RenderCtx::report_document_failed` | the document, when it next renders |
| drawing what is stored | a trial draw as each document is written (`etl/render/src/trial.rs`); the piece that will not draw says "This could not be shown." | the document |

The download's are in its raw store, by its own rules
([ingestion § "Error handling"](data_architecture_ingestion.md#error-handling)),
and where each is filed is
[`etl/README.md` §"Problems stay in the step that found them"](/datalib/backend/etl/README.md#problems-stay-in-the-step-that-found-them).

### R1 — Drop, count, log; never abort, never hide

| what happened | what we do |
| --- | --- |
| unreadable or undeserializable document | drop the record |
| no usable identity | drop the record |
| a field fails its declared coercion | null **that field**, keep the record |
| a value whose type the contract does not cover | null that field; never pass it through untyped |

Each is a problem that names the record, the field, the reason and a
sample of the value, which are the node's name and its code.
The test of one: reading it tells you what to change in the projection.

### R2 — Three failure categories, not two

- **Absent**: nothing to render. Emit nothing, exit 0.
- **Malformed but isolated**: this record is bad, the rest are fine. Drop
  it, report it (R1), go on, exit 0.
- **Malformed throughout**: the input is not what we think it is, or the
  store will not open. Exit non-zero with a `data` failure
  ([`step_protocol.md`](step_protocol.md#failure-classification)), which
  the runner does not retry. It stops nothing downstream: the index reads
  the render store's last published commit, and every other source as
  usual ([`dag/README.md`](../../datalib/backend/dag/README.md#what-the-loop-runs-and-what-makes-a-step-stale)).
  No threshold is built that turns many dropped records into this.

### Verify against the source, not against yesterday's output

A golden asserts that output matches last time's, so a field dropped the
day a provider landed passes forever, and a bug that files a message
under the wrong author leaves every count right. Give a provider at least
one test that compares a rendered row with the raw payload it came from
and shares no code with the projection.

## 5. Incrementality and deletion

A run answers one question: *given the raw rows that changed since the
last render, which documents need rendering again?* Deletion is the other
half of it, since a document whose rows are gone renders to nothing. The
rule both rest on:

> **`dolt_diff` between two commits of our own raw store reports every
> row that left. Render never infers a deletion from anything else.**

A document's absence from a run has three meanings (gone, not looked at,
could not look), and reading it as "gone" deletes live data.

There are two ways a source does this. **A source that is a list of
functions** says what one unit is and what it reads, and
[`etl/organize`](../../datalib/backend/etl/organize/README.md) works out
the rest: it hands over nodes, each built on its own, never a whole
document. Calendar and Discord are two. **Every other source**
does what the rest of this section says.

### What is recorded

The driver (`datalib_step/lib/src/render.rs`) writes two tables:

- **`render_cursor`**, one row: the raw commit the last run consumed and
  the render params it ran with. The params are each processor's own
  (`RenderProcessor::render_params`: a label filter, a size cap) and three
  of every source's: the render store's DDL hash, the handle rules'
  version and `SHARED_RULES_VERSION`. So a new `datalib_nodes` column
  renders every source again with no `RENDER_VERSION` bumped. The cursor
  is written in the same transaction as the run's last work. A run that
  rendered nothing, over a range where only bookkeeping moved, leaves it
  where it was, so the store's version stays put.
- **`render_inputs`**, `(render_unit_key, input_table, input_id)`: one row
  per raw row a render unit's render **asked for, found or not**. A thread
  rendered before its author's `users` row was fetched records
  `(users, U123)` anyway, so the row's arrival names the thread. A render
  unit may hold inputs and no document: one that found nothing to emit
  this time keeps them so that a later row names it.

A provider declares each render unit once, with
`RenderCtx::declare_render_unit(key, inputs)`, and every document it emits
carries that key:

- **The key is the raw key the provider loads the unit by** (a Slack
  thread's `team|channel|ts`, a WhatsApp chat's JID), never a minted uuid.
  The driver hands a stale unit back by its key, and a uuid could be
  found only by hashing every key the store holds.
- **Inputs are collected where the rows are read**:
  `datalib_etl_render::inputs::Inputs` as a unit is built, and `Lookup`
  around a lookup table (users, channels), so a key cannot be read
  without being declared, a miss included. A processor that reads a whole
  table declares `Input::whole_table`, which any row of it matches. A
  composite key is its columns in `pragma_table_info` order, joined by
  `|`.

**A row read and not declared will not re-render the unit when it
changes, and nothing else will notice.** `render_contract_test.py`
(below) is the check.

### How a run decides what to render

A renderer version no processor declares any more, or changed params,
means **everything**. Otherwise the run diffs from the stored commit; with
no cursor at all the provider reads its whole store.

1. **The reverse lookup** (`reverse_lookup`) pins the raw store's HEAD,
   asks `dolt_diff` for every changed key in every table `render_inputs`
   names, between the cursor and the pin, and reads back the units that
   declared any of them. (A table emptied since the cursor, as by a
   `--reset`, is answered by looking the units' keys up at the cursor
   instead of reading every row that left.) The provider is handed the pin
   and that stale set (`RawRange`), and reads at the pin, never at HEAD.
2. **The provider's forward scan** adds the rows that *arrived*, which
   were nobody's input yet: `scan_render_units` over the added and
   modified rows of its primary tables, or `changed_rows` where the key is
   inside the payload. `RawRange::narrow` joins the two sets.
   `fanout_query` names a change that re-renders the whole source; only
   email under a label filter sets it, over the mailbox columns the filter
   reads.
3. The processor declares every key in the set with nothing first, and the
   ones it renders replace that, so a key whose rows are gone is declared
   gone.

**Every emitted document is written**; no fingerprint decides whether to,
since an identical row is no change to doltlite
([diffs](doltlite.md#diffs)). What keeps that true is that **nothing
per-run is written into a row whose content did not change**.

### The sweep

Deletion happens at the end of a run that got through every processor, in
the same transaction as the cursor (`seal_run`).

**Per render unit, every run.** A processor ends each render unit it
looked at one of three ways, which decides what becomes of the documents
the store holds under its key (`fate`):

| the processor said | the render unit's documents |
|---|---|
| `declare_render_unit` with the rows it read | replaced by what it emitted; any other document under the key is removed |
| `declare_render_unit` with no rows, and emitted nothing | removed **only when its rows left it** (next). Otherwise they stay, each with a `no_document` warning, and the unit keeps its old `render_inputs` |
| `exclude_render_unit`: left out on purpose (email's label filter), or known gone (a calendar key no event mints any more, though its row is still there) | removed, on the renderer's word |
| `fail_render_unit(why)`: its build failed | kept, each with a `render_failed` error carrying `why`, even on a full walk |

A unit's rows left it when, of the rows it was last built from, either:

- one was removed, by the raw diff, or
- every one is now read by a unit new this run. Its key is minted from
  something that changed (a renamed address book re-keys its cards), and
  its rows build that unit instead. A unit that already read those rows is
  no evidence: a Claude project page's rows are all read by its
  conversations.

A whole-table input is never evidence, and a run with no diff to read (no
cursor, or a range the store cannot resolve) removes nothing this way. A
unit the run never looked at says nothing about its documents.

**Whole store, on a full walk only.** A *full walk* is a run that rendered
everything **and** in which every processor reported the raw commit it
read (`RenderCtx::consumed`). Then a document the walk did not produce, a
uuid minted by the old recipe, is gone, except those the table above
keeps, and the `render_inputs` of every unit it did not declare go too. A
first run is not a full walk, and neither is one in which a processor
found no store to read.

A kept document carries the render version that last built it, and is
listed in `kept_documents` so that the version check passes over it:
otherwise one unit that will not build would make every later run a full
walk.

**A version bump or a params change keeps the store**, its history and its
cursor. "Render everything again" and "forget where I was" are different
requests, and only the first is wanted: a re-keyed document is then a
deletion and an addition in the store's diff.

### Edge cases

1. **A reset of the raw store.** `datalib-pipeline reset` empties the raw
   tables in a commit of their own and the next sync refills them. The
   render cursor stays, so the next diff runs from the old commit to the
   refilled one, and an unchanged row diffs as unchanged. A reset of the
   render store empties the cursor too, so the next render is a first run.
2. **A raw store with tables but no commit** (a test that bypasses the
   runner). `pin::head` refuses to pin it, the provider reads nothing, and
   the cursor stays. Have the test commit after its download.
3. **A cursor the store cannot resolve** (the file was replaced) is a full
   walk.
4. **A scan that names a table or column the store does not have is an
   error**, not a cold start: starting cold past it would re-render
   everything on every run and never say why.

### Incremental equals cold: the property the tests hold

> **For any history of raw-store commits, cut into runs any way, the
> render store after the last run holds what one cold render of the raw
> store at its last commit would.**

"Holds the same" leaves out per-run stamps and commit hashes. Every commit
on the way is truthful too: the cold render of some of the render units at
the pin, never a document half written or a store emptied ahead of a
refill.

The framework keeps the property for a provider that keeps five promises:

1. **Pure.** What it emits is a function of the raw store at the pin and
   of its `render_params`: not of the clock (`RenderCtx::now` is stamped,
   never read to decide anything), not of files outside the raw store, not
   of iteration order.
2. **The changed set is complete.** Every render unit whose documents
   would differ between two commits is named, by its forward scan or by
   the rows it declared. A miss is silent: the run succeeds and the
   document is simply old.
3. **Removals are declared.** It declares every render unit it looked at,
   with nothing when the unit's rows are gone (§"The sweep").
4. **Byte-stable.** The same render unit rendered twice from one commit
   gives identical rows, so a steady-state run moves nothing.
5. **`consumed` exactly when it read.** It reports the commit it pinned
   when it read the store, and nothing when it could not.

Two tests hold it:

- **`datalib_step/lib/src/render_model_test.rs`** drives the real driver
  and the index with one fake provider over random histories, random cuts
  into runs and runs that fail partway, against a reference renderer. A
  failure prints its seed and the whole history.
- **`tests/fixtures/render_contract_test.py`** checks promises 2 and 3 for
  every real provider against its TNG store: it edits each raw table,
  renders incrementally and cold, and compares. Known breaches are in
  `KNOWN_GAPS`, an exact list. A table the fixture leaves empty is passed
  over without a word, so a gap there goes unseen. Promise 1 has no
  general test; a render that reads the clock shows up here as a
  difference, and the rest is review.

### Memory: a page at a time

A render's memory should follow how much it reads at once, not how big the
source is. Loading every row first needs several GB for a large mailbox;
one query per render unit costs too many queries in a source of 200k
threads. Between them is a **page**: a few hundred render units read and
rendered together, then dropped before the next.

`datalib_etl_render::pages` holds the two pieces:

- **`RenderUnitPages`** hands out render unit keys a page at a time: on a
  full walk by reading the primary table's key column in order from the
  last key it handed out, on a narrowed run from the sorted stale set. A
  provider that lists its own ids (Notion, Google Drive) hands them over
  with `RenderUnitPages::listed`, and one whose units differ much in size
  sizes a page by its rows with `pages::pages_of_rows`.
- **`batches`** cuts a page's blob loads by bytes, so one unit with large
  attachments cannot pull a whole page's worth into memory.

The provider loads what hangs off a page's keys with one bound JSON array
each (`etl/README.md` §"Binding a set of values"), renders it, and
declares the page's units before reading the next. Only the small lookup
tables (users, channels, mailboxes) are read whole. A provider over
chat-common gets this from `render_paged`. Two traps:

- A page loads rows by the render unit's key, so that key needs an index. A
  source mirrored from SQLite has only the indexes its keys make, and
  names any other for the mirror to make
  (`sqlite_mirror::MirrorOptions::indexes`).
- Some renders still read every row first
  ([#1959](https://github.com/imbue-ai/datalib/issues/1959) lists them).
  Those can at least load their blobs a batch at a time
  (`datalib_etl_chat_common::blobs`: `render_batched`, or
  `render_batched_at` where the parse has closed the store). One chat's
  blobs are never split.

`DATALIB_STEP_RENDER_PAGES = "<render_units>,<blob_mb>"` in a config's
`[env]` table sets the size, either side left empty for its default of 500
and 64. It changes no document, so it is not a render param.

What a page bounds is the reading side, which on a large Slack store was
most of a cold render's peak: paging cut it to about a third. The rest is
the writer's pending edits. **Don't commit the SQL transaction more often
to trim it**: each commit pins pages that later checkpoints keep on disk,
and committing every 32 MB grew the store by half for an eighth less
memory. To measure a change, render a large store cold and read the
step's `peak_rss_bytes` from the run store
([`logging.md`](logging.md#one-store)).

### Rendering the delta itself

A **diff group** shows the difference between two commits of a raw store
([config](config_model.md)). The source's own render processors run at
both commits into a collecting sink, and the two sides are subtracted per
document (`datalib_etl_render::diff`): rows by `uuid`, each `added`,
`removed`, `modified` or `unchanged`, and sections by their uuid, wrapped
in `diff-added`, `diff-removed` or `diff-modified` bands. The result is an
ordinary render store, every uuid minted again under the diff group. It
asks nothing more of a renderer than §5's promises; one that declares no
sections has each document diff as one block.

How the step gets there (`datalib_step/lib/src/render_diff.rs`):

- **One pass per side, each scanning from the other.** A deleted row has
  no render unit at `to`, so only the pass at `from` names it, and an
  added row only the pass at `to`. Each pass is handed an empty stale set,
  so the provider's forward scan alone decides.
- **A source organized node by node gives only the nodes that changed.**
  For Discord a chat in a diff holds its own node and the messages added,
  removed or changed, without the messages around them, and its count and
  dates are of those. Each side is built in a store of its own, which is
  thrown away.
  **A diff of a calendar is incomplete for the same reason**: an event
  whose series, changed occurrences or Calendly guests are in other rows
  is built without those rows, or left out where only they changed.
- **Every run is a full walk of its pair.** A document that renders the
  same on both sides is not a document of the diff. A removed row is the
  `from` side's row as it was.
- **The containers above a change come with it.** Each side emits every
  container its source has (`RenderCtx::emitting_every_container`), and the
  ones between a changed document and the top of the source are kept, with
  a `diff_status` of `added` or `removed` when every document under them
  was, `modified` otherwise. A document's filings are not carried.
- **A commit made before an upgrade is read through a copy.** An upgrade
  reshapes a raw store's latest commit and leaves the ones before it as
  they were. When either commit records another shape, the step copies the
  raw tree, migrates the copy at each commit in turn
  (`prepare::pinned_raw`) and renders from that. Nothing is kept, so each
  run pays for the copy and the migrations again.

What a diff cannot show:

- **A change only in a lookup table** (a user renamed, no message
  touched), which names no render unit in a forward scan.
- **A source rendered as one unit by staleness alone** (AirVisual, Garmin,
  YoLink): with an empty stale set its page is never stale.
- **What the ingest never saw**: a change made and undone between two syncs
  is in neither commit.

## 6. Timestamps

What `created_at`, `modified_at` and `touched_at` each mean, for a
document's node and for one inside it, is in
[`datalib_nodes.md`](datalib_nodes.md#created_at-modified_at-and-touched_at).
How each is written, and what `Z` means against `+00:00`, is the header
of [`datalib-time`](../../datalib/backend/time/src/lib.rs), which reads
and writes every one. A render adds one rule: **a part with no stamp of
its own takes its parent's**, bumped a microsecond each (`bump_micros`),
so siblings keep their order on every run and never collide with a real
stamp.

### A stamp on a page

**Every time a document shows is a `<time>` element**, handed over as
`Inline::Time` and written by `datalib_etl_render::message`
(`stamp_text_html`): an instant, a `YYYY-MM-DD` day, or else the text as
written. Its form, and what a viewer may rely on, is
[the document contract](../user/rendered_documents.md#a-time).

The header takes the source's offset beside the instant
(`MessageHeader::offset_secs`), and the message's node keeps the same
offset in `created_at`. A source that names no clock (epoch milliseconds,
a service's own `Z`, a Slack `ts`: a profile's `tz` is where its author is
now) is written in `Z` in both (`IsoOffsetTimestamp::to_rfc9557_secs`).

Not `<time>`s: a contact's details ("Friends since"), and a Garmin
device's last sync, which Garmin writes without an offset.

### No fabricated timestamps

When upstream gives no timestamp and no parent has one to bump,
`created_at` is **null**: not the epoch, not "now", not midnight of the
row's date, and `before:` and `after:` leave the row out. A stamp that
will not parse is null too, and its failure a `problems` row, so an
empty time is never mistaken for a record that had none.

Perseus breaks this rule: it stamps each section 2026-01-01 plus an offset
derived from its locator (`render_synth_ts` in `perseus_render`), to give
the text an order.

### Entities without a time-shape

A person in an address book or a passage of a classical text has no moment
it happened, and its `created_at` is null (Perseus aside). A new provider
decides which of its rows are events, and says where each one's
`created_at` comes from.
