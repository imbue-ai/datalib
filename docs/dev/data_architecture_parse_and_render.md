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
  in-memory representation. Pure, no I/O; usually `src/raw.rs` in the
  provider's `_render` crate.
- **render**: turn that representation into what the render store keeps:
  nodes (rows of `datalib_nodes`), and for each node that is a document
  its markdown, section by section. No `.md` file is written.
- **the projection**: the two together. They are one step, the
  `render_markdown` step of a source's group; there is no parse step. A
  record that "fails to parse" is one render could not deserialize, and
  its fix is a re-render, never a re-fetch.
- **unit**: what one of a source's functions is run once for, and what a run
  decides to build again: a message, an event, a page. It makes a node, or
  a few; never a chat with its messages in it. Perseus alone has none: it
  reads files, not a raw store, and makes everything on every run
  (`etl/render/src/all_at_once.rs`).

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
what each column holds; [`render_store_tables.md`](render_store_tables.md)
is generated from those:

| table | holds |
|---|---|
| `datalib_nodes` | every node the render emitted ([`datalib_nodes.md`](datalib_nodes.md)) |
| `node_renders` | per document, and per node in none, what only the render knows of it: its `renderer_version`, and for a document the hash of its text, its front matter (`front`), how far the account has read (`read_through`) and, for a chat, the `<h1>` over it (`heading`) |
| `edges`, `edge_kinds`, `node_filings` | a document's outgoing links, the word for each `edges.kind`, and what it is filed under besides its parent |
| `sections` | what each piece of a document says, in order, kept apart from how it is drawn (below) |
| `folds` | where a page draws a `<details>` around a run of its pieces: a row for each piece in it, the first with the fold's class and summary |
| `contact_records` | the person or group a card is, as its source describes them ([`contacts.md`](contacts.md)) |
| `source_photos`, `row_images` | a photo as its source describes it; the images a node carries |
| `problem_nodes` | what render could not do getting there (§4) and what the download could not do: beside each one's node, its severity, its code and the step that found it |
| `render_cursor` | the raw commit the store was last made from, and the params it was made with |
| `organize_*` | what each node was made from and what is still to be built ([`etl/organize/README.md`](../../datalib/backend/etl/organize/README.md)) |

What the store promises whoever reads it:

- **Each node is whole in every commit**: its row, what it says, its edges
  and its problems are written in one SQL transaction. A checkpoint may
  land between two batches, so until a run ends a commit may hold some of
  a document's nodes and not others.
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
- **A unit that would not build keeps what it made before**, with a problem
  on it. One that had made nothing is only its problem, on the source.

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
position. A chat source keys a message by when it was sent
(or by the order its source gives, where it gives one). No node holds its position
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
  `escape_name_text`. In the store, `names::clean_row` does it for every
  node, and a test refuses a `DatalibNode` string column that is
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
- **A fold around a run of pieces** is `section::fold`, never `<details>` written into a piece.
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
2. **The provider's own types**, in `src/raw.rs`, in that
   provider's vocabulary. Keeping them apart from any shared type
   keeps a provider's oddities in one file.
3. **The rows**: each node by itself, with its edges and what it says, as
   [`NodeParts`](../../datalib/backend/etl/render/src/node_parts.rs).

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

1. **One bad record is that record's problem.** A row that will
   not read is reported (`Reader::report_row`), never passed over
   silently (§4).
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

| part | how a problem gets in | what clears it |
| --- | --- | --- |
| node | `DatalibNodeBuilder::build_or_record` | the unit that made the node, when it is next built |
| parse, in a document | `NormalizedChatItem::problems` (`own_stamp_ms` for a stamp) | the same |
| build, a raw row it could not read | `Reader::report_row`, `Reader::report_unread` | the same |
| build, all of it | an error from `Source::build` | the same |
| drawing what is stored | a trial draw of each node as it is stored (`etl/render/src/trial.rs`); a node that will not draw says "This could not be shown." | the same |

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
last render, which nodes have to be built again?* Deletion is the other
half of it, since what was made from rows that are gone goes too. The
rule both rest on:

> **`dolt_diff` between two commits of our own raw store reports every
> row that left. Render never infers a deletion from anything else.**

A node's absence from a run has three meanings (gone, not looked at,
could not look), and reading it as "gone" deletes live data.

How that is done is one crate's to say,
[`etl/organize`](../../datalib/backend/etl/organize/README.md): a source
lists functions, each run once per **unit** (a row, or a value of a
column), and the engine records what every unit read and builds again the
ones a changed row reaches. No source writes a diff, a work list or a
deletion. What this section adds is what the step around the engine does.

### When everything is built again

- **The source's version or its params changed** (`Source::version`, bumped
  as `RENDER_VERSION`, and `Source::params`: a label filter, a size cap).
- **What every source shares changed** (`declared_params` in
  `datalib_step/lib/src/organize.rs`): the shape of the store's tables, the
  handle rules' version, `SHARED_RULES_VERSION`. So a new `datalib_nodes`
  column builds every source again with nothing bumped by hand.
- **The source's functions changed**, or the columns or key of a raw table
  it reads.
- **The raw store is another file**, or has neither the commit the cursor
  names nor one with the same tree.

It is the same path with a longer list, and **it keeps the store and its
history**: a node that comes out the same is no change, one whose uuid is
minted another way is a deletion and an addition. `--prepare` asks for the
run, so that it does not wait for the source's next record.

**Nothing per-run may be written into a row whose content did not
change**, or every run would move the store's version and the index would
read the whole source again ([diffs](doltlite.md#diffs)). A run that built
nothing leaves the cursor where it was.

### Edge cases

1. **A reset of the raw store.** `datalib-pipeline reset` empties the raw
   tables in a commit of their own and the next sync refills them. The
   cursor stays, so the next diff runs from the old commit to the
   refilled one, and an unchanged row diffs as unchanged. A reset of the
   render store empties the cursor too, so the next render is a first run.
2. **A raw store with tables but no commit** (a test that bypasses the
   runner). `pin::head` refuses to pin it, nothing is read, and the cursor
   stays. Have the test commit after its download.

### Incremental equals cold: the property the tests hold

> **For any history of raw-store commits, cut into runs any way, the
> render store after the last run holds what one cold render of the raw
> store at its last commit would.**

"Holds the same" leaves out per-run stamps and commit hashes, and a node
whose build failed, which keeps what it said before. The engine's README
says why it is so and what is left to a source's author: `build` reads
only through its reader, and a changed `build` has a new version.

- **The engine's own tests** take a small made-up source through every pair
  of changes and through random histories with runs cut off.
- **`tests/fixtures/render_contract_test.py`** edits each raw table of every
  real source's TNG store, renders incrementally and cold, and compares.
  Known breaches are in `KNOWN_GAPS`, an exact list. A table the fixture
  leaves empty is passed over without a word, so a gap there goes unseen.
- **[`delta_replay`](delta_replay.md) and `organize_replay`** do the same
  over a real library's own history, on a copy.

### Memory: a batch at a time

A render's memory follows how much it reads at once, not how big the
source is. The engine reads and writes its units in batches of at most
5,000, and of 64 MB of what they read from the blob store.
`DATALIB_STEP_RENDER_PAGES = "<units>,<blob_mb>"` in a config's `[env]`
table sets the size, either side left empty for its default. It changes no
document, so it is not a render param.

**Don't commit the SQL transaction more often to trim memory**: each
commit pins pages that later checkpoints keep on disk, and committing
every 32 MB grew one store by half for an eighth less memory. To measure a
change, render a large store cold and read the step's `peak_rss_bytes`
from the run store ([`logging.md`](logging.md#one-store)).

### Rendering the delta itself

A **diff group** shows the difference between two commits of a raw store
([config](config_model.md)). The source's own functions build, at each of
the two commits and in a scratch store, only the units a changed row
reaches. The two sides are then compared node by node
(`datalib_etl_render::diff`): each is `added`, `removed`, `modified` or
`unchanged`, and what it says is wrapped in a `diff-added`, `diff-removed`
or `diff-modified` band. The result is an ordinary render store, every
uuid minted again under the diff group.

How the step gets there (`datalib_step/lib/src/render_diff.rs`):

- **Every run starts from nothing.** A document that is the same on both
  sides is not in the diff. A removed node is the `from` side's as it was.
- **The places above a change come with it**, with a `diff_status` of
  `added` or `removed` when every document under them was, `modified`
  otherwise. So **a function that makes a place has to be named by the
  changed row itself** (a calendar by each event's `calendar_id`), or the
  step fails, saying which place neither side made. A document's filings
  are not carried.
- **A commit made before an upgrade is read through a copy.** An upgrade
  reshapes a raw store's latest commit and leaves the ones before it as
  they were. When either commit records another shape, the step copies the
  raw tree, migrates the copy at each commit in turn
  (`prepare::pinned_raw`) and renders from that. Nothing is kept, so each
  run pays for the copy and the migrations again.

What a diff cannot show:

- **What is around a change.** A chat holds its own node and the messages
  added, removed or changed, and its count and dates are of those. An
  event whose series, changed occurrences or Calendly guests are in other
  rows is built without them.
- **A name behind a handle.** Someone whose card did not change is named
  by their handle's id.
- **A change only in a table that is looked things up in** (a user
  renamed, no message touched).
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
will not parse is null too, and its failure a problem on the node, so an
empty time is never mistaken for a record that had none.

Perseus breaks this rule: it stamps each section 2026-01-01 plus an offset
derived from its locator (`render_synth_ts` in `perseus_render`), to give
the text an order.

### Entities without a time-shape

A person in an address book or a passage of a classical text has no moment
it happened, and its `created_at` is null (Perseus aside). A new provider
decides which of its rows are events, and says where each one's
`created_at` comes from.
