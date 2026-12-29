# Entity ids: what `datalib_nodes.uuid` is, and what it is not

Every node has an id, and that one string does several jobs:

- the **primary key** of `datalib_nodes`;
- on a document's row, its **`document_uuid`**;
- the **`data-section-uuid` anchor** the renderer writes into a document's
  markdown;
- the **`datalib:node/…` name** that has been handed out;
- the **key the render store sorts by**, which decides how many leaves a
  sync rewrites.

An id that turns out to mean two things breaks the first four at once, and
a name handed out cannot be fixed afterwards. This is the rule for minting
one; the implementation is
[`datalib/backend/id/src/lib.rs`](../../datalib/backend/id/src/lib.rs).

## The rule

```rust
use datalib_id::{composite_key, Identity, IdNamespace};

let id = Identity::mint(
    IdNamespace::Slack,                  // provider
    source_id,                           // the configured source's group id
    Some(team_id),                       // the upstream account, when the record names one
    "message",                           // entity kind, in the upstream's vocabulary
    composite_key(&[channel_id, ts]),    // the upstream's own key
    Some(date_ms),                       // the row's `created_at`, or None
);
// id.uuid          → datalib_nodes.uuid / document_uuid / the anchor
// id.natural_key   → datalib_nodes.upstream_id
// id.entity_kind   → datalib_nodes.upstream_entity_kind
// the account      → datalib_nodes.upstream_account
```

One root namespace, one function, five recipe components joined with
`\x1f`, and one stamp. Nothing else mints an id. `Identity` carries
what the id was minted from so the row's backpointer columns cannot
drift from it — build the key once, use it twice.

**The configured source is a component of every id.** Two sources
therefore cannot share an id whatever they hold, so two sources over
overlapping data (two label filters on one mailbox, an mbox import beside
the live account it came from) are two sets of rows, with nothing to refuse
and nothing to merge. The price is that an id depends on the configuration
as well as on the data: a fresh data root that names its sources
differently mints different ids, and renaming a source's group id, already
a migration, re-keys everything it rendered. Finding one upstream thing
across two sources is a query over the backpointer columns.

### The layout: the stamp first, then the hash

An id is RFC 9562's version 8: the leading 48 bits are the record's
`created_at` in unix milliseconds, then the version nibble, then the
bits of a v5 hash over the five-part recipe. Every store here is a
doltlite prolly tree sorted by primary key, and a write rewrites every
leaf its keys fall in, so keys that scatter (a plain hash) cost one leaf
per row and keys that sort by time cost one leaf per batch
([`doltlite.md` § What a write costs](doltlite.md#what-a-write-costs)
has the measurement). A sync's new
messages are the newest things in the store, so they land together at
its right edge. An id with no stamp starts `00000000-0000-8…` and sorts
to the left edge beside every other unstamped row.

**The stamp is the row's `created_at` or nothing.** That is the whole
rule, and the fixture's round-trip check reads the stamp back out of
every uuid and compares it to the row's `created_at_utc`, so a stamp
that is anything else fails there. Two consequences:

- It goes in at the precision the row stores. A provider that stores
  seconds mints from `RecordStampPrecision::stored_ms(date_ms)`; one
  that stores an ISO string mints from `datalib_time::record_stamp_ms`
  of that string. Both are what `created_at_utc` reads back as.
- Present-or-never applies to the stamp as it does to the account. A stamp
  that is null on one fetch and set on the next re-keys the row, and a
  source that edits a record's stamp re-keys it — a real identity
  change, reported the way any re-key is.

**A document row carries no stamp.** chat-common sets a document's
`created_at` to its earliest item, so the value is derived and moves
when an older message arrives; a re-keyed document orphans its
`datalib:node/…` name. A document's own row is also
rewritten every sync its chat is touched, wherever its first message
fell, so a time prefix buys them no adjacency — clustering at the left
edge does. The same goes for a page Datalib composes (a source's
timeseries) and for a device row whose stamp is its
latest reading. What carries a stamp is the record with a stamp of its
own: a message, a comment, a PR, a page Notion dated, a PDF whose Info
dictionary dated it. A GPX file is the one document stamped with something
in it, the time of its first point: that time is in its key, so it cannot
move without the key moving too.

An edge takes the stamp of its source end (the anchor's, else the
document's), so it lands in the leaf its row does; a diff row keeps the
stamp of the row it is about.

### The account, wherever the record names one

The third component is the upstream account the record belongs to: a
Slack `team_id`, an email `account_id`; no other provider has one. It goes
out to `datalib_nodes.upstream_account` in the clear, so it is never a
secret. Two rules decide whether a provider has one:

- **It is on every row the provider writes.** "The source could look
  it up" does not count: a GitHub login is not on the PR, so github
  passes `None`. A repository is not an account either, nor part of
  the key: a PR is keyed by GitHub's own `id` for it, which a renamed
  repository keeps.
- **It is present-or-never.** If the value is merely *usually* set, the
  first ingest that finds it populated silently re-keys every row minted
  while it was empty. Claude's `org_uuid` looks like the textbook account,
  and it is empty whenever orgs aren't mirrored (`sync.projects = false`)
  and populated afterwards, so claude passes `None`. So do whatsapp
  (`chat.account_jid_row_id` is nullable), beeper (`threads.accountID` is
  nullable) and signal (a backup names the peers and not the account).
  Take one only after verifying the column on a real backup, and expect a
  re-key when you do.

`None` means the upstream names no account on the record. Uniqueness does
not depend on it: the source component keeps two sources apart, and within
a source a provider's keys are unique. The test for a candidate is "will
this value be identical on every future ingest, including the ones
configured differently?"

### A raw store's keys are the upstream's own

The source id belongs in the *rendered* id and nowhere else. A raw store
keys every row by what the download gave
([the rule](data_architecture_ingestion.md#object-identity-ship-of-theseus-on-uuids)),
and the render mints the entity id from that raw key. Where an export
carries no id (facebook, linkedin, google_takeout, sms_backup_restore hash
the record; contacts makes up a `UID`), that key is the raw store's
business, read by render as the natural key.

**An export is read again whole, and a row the newer one lacks is
deleted**, so a made-up key holds only what two exports of one unchanged
record agree on. A field that says how the account or the export was
that day (a folder, a person's name, a list that grows, the export's
time zone or its own path) re-keys the record, and what was linked to it
is lost. Test it with a second fixture, the same account's next export
(`linkedin_tng_v2`, `facebook_tng_v2`).

### What to key on

An upstream's own id, the one that survives a rename or a move. The cases
that were not obvious:

- **github, gitlab**: the forge's numeric `id` for the PR, comment or note,
  not `{repo}#{number}`, so a renamed or moved repository keeps every id in
  it.
- **calendar, contacts**: the event's or card's own `UID` alone, not its
  calendar's or address book's, so a rename keeps them, and one that two
  calendars hold is one node filed under both. A changed iCalendar
  occurrence adds its `RECURRENCE-ID` as a UTC instant.
- **chatgpt**: a message's `{conversation}#{message}`, since a conversation
  branched into a new chat repeats the original's message ids.
- **signal**: who a chat is with and who wrote a message, never the
  backup's own numbering, which a new phone changes.
- **facebook**: an album's id from its media folder's name and a photo's
  from its file's, since their JSON gives neither one. A post, a comment
  or a friend by the second it was made in: an older export gives some
  records an `fbid`, and a newer one gives none.
- **linkedin**: a message's conversation, time and text, and its place
  among those alike in all three.
- **gpx**: a recording's first point, a time to the second in UTC and a place
  to three decimals, so its file can be renamed, moved or recorded on; and,
  after it, a waypoint's own point, or a track's, a route's or a segment's
  first. Several points with no times are named by all of them. Each
  id is stamped with the time in the point that names it
  ([`gpx/INGEST.md`](../../datalib/backend/etl/providers/gpx/INGEST.md)).
- **pdf**: the file's BLAKE3, so two copies within a source are one node.
- **yolink**: a device's config name. The ids YoLink issues a device are
  read secrets, and a natural key is stored in the clear.

And two where the record has a stamp that the id must not carry, because it
can change: an event's start, which moves when it is rescheduled, and a
photo's time, which a person can edit. A markdown note's file time is the
third.

### Rows Datalib itself mints

A **diff group's** rows are the source's own render, run under the diff
group's name, so the source component keeps them apart from the source's.
Their `upstream_id` is the source's: it points at the real thing.

The Library's own nodes are minted from what names them, with no
record behind them (`datalib_uri::library`): namespace and source
`datalib`, no account, and

| node | kind | key |
|---|---|---|
| an area of the tree (*Data*, *Manage*, …) | `library_area` | the area's key (`manage/sources`) |
| a source's data, under *Data* | `library_source_data` | the source's group id |
| a `[[groups]]` entry, under *Manage › Sources* | `library_group` | its id (`slack`) |
| a `[[steps]]` entry, under its group's | `library_step` | its id (`slack/ingest`) |

Each is the same on every machine and in every build, and moves only
when its key does: a group's id is the directory its data lives in,
so changing it is a migration already.

A **problem**, something a step could not fully do, is a node under the
node it is about (`datalib_etl_render::problem`). Its id
(`datalib_id::problem_node_id`) is minted the same way, kind `problem`,
from the problem's own id (`datalib_id::problem_id`), so what makes two problems two is decided in
one recipe. The message is not in it, so a failure that comes back with
other words is the same problem, and nor is the node it is under, which
may appear later. It carries no stamp: its `created_at` is when it was
first seen, which the recipe cannot know.

### The one id a person mints

A contact in the contacts app is keyed by `contact_id`, a random v4.
It is the one exception to the rule: a contact is made by a person's
act, not by a record, so there is no upstream data to derive it from,
and nothing rebuilds it — the store is the only copy
([`contacts.md`](contacts.md) §"The contacts app"). What a contact
holds is keyed by handles, which are the upstream's own identifiers,
never by a `datalib_nodes.uuid`, which moves when a recipe changes.

### Why not opaque random ids

A v4 per row makes collisions impossible. It also means a render has to
look up the id it minted last time, and a fresh data root over the same
data under the same configuration gets different ids, so neither
`//tests/fixtures:ingested_tng_test` nor any golden could check one. Ids
stay a pure function of upstream data, and uniqueness comes from the source
component.

## The backpointer

`uuid` is a one-way hash, so the row also carries what it was minted
from:

| Column | Holds |
|---|---|
| `upstream_id` | The key the uuid was minted from: the upstream's own id where it has one, Datalib's key for a row it composes |
| `upstream_entity_kind` | The `entity_kind` component — the upstream's vocabulary |
| `upstream_account` | The account the record itself names; NULL when it names none |

Together with `provider` and `source_id` (its own columns: the
source) and `created_at_utc` (the stamp) that is the entire recipe, so
`entity_id(provider, source_id, upstream_account, upstream_entity_kind,
upstream_id, stamp_of(uuid)) == uuid` holds for every node in a
document, with `stamp_of(uuid)` either zero or the row's
`created_at_utc` — and the fixture recomputes it for each of them from
those columns alone, with no per-provider table.

It does not hold for every node in no document. A calendar's row names an
account its id was minted without, an Apple Photos album's names the table
it is in upstream where its id has `album`, and a `People` place has no
`upstream_id`. The fixture does not check these.

`upstream_entity_kind` is **not** `datalib_nodes.kind`. `kind` is a label
("LLM Thinking", "GitHub PR") and may be reworded; this one may not,
because the id depends on it. It also makes the backpointer usable: GitHub
numbers issue comments, reviews and review comments in three sequences that
overlap, and each is fetched from a different API path, so a bare `12345`
is ambiguous without it.

## Guardrails

**`//tests/fixtures:ingested_tng_test`** recomputes the uuid of every row in
a document from its backpointer, its source and its stamp and compares
(`_roundtrip_failures`), and asserts that `datalib_nodes.uuid` is unique and
that every primary key is a uuid. Beside it, where two units of a
source mint one id the engine keeps the first one's node and reports the
other as a problem, naming both
([`etl/organize`](../../datalib/backend/etl/organize/README.md) §"Problems").

## Known instabilities

Two recipes are keyed on something weaker than an id the provider issued:

- **slack reactions** include the reacting user, and whether Slack
  returns `reactions[].users` varies by response rather than by
  reaction. The same reaction is either N per-user rows or one
  aggregate row keyed with an empty user, and a re-fetch in the other
  shape re-keys it.
- **claude `thinking` blocks** (and the fallback for a tool block missing
  its id) are keyed on the block's position in the message's `content`
  array. That order is meaningful, so this is stable in practice, but a
  re-fetch yielding a different block set moves every id after the change
  point.

The reproducibility check cannot catch either, since it replays one fixed
payload. That check is `ingested_tng_test`'s run 4, which wipes the data
root, ingests the same fixture again and asserts every id is byte-identical
to run 1. (Runs 2 and 3 find their raw stores unmoved, so recompute no id.)
It catches a recipe that reads the clock, an RNG or an unfixed iteration
order.

## Adding a provider, or changing a recipe

1. Add an `ids` module whose functions return `datalib_id::Identity`
   through `Identity::mint`. Returning the pair is what keeps
   `upstream_id` and `uuid` from drifting — build the key once and use
   it twice. Use `datalib_id::composite_key` for tuple keys, and pass
   the item's stamp (`None` for a document).
2. Populate the backpointer columns. For chat-common providers that
   means `NormalizedChat::upstream_account` (the account, when there is one),
   `RenderProfile::chat_entity_kind`, `source_ref` on every item
   **and every reaction** (reactions get their own datalib_nodes and are
   easy to miss). For contact-common providers,
   `ContactRenderProfile::contact_entity_kind` and
   `ContactDoc::upstream_account` (the external id is the contact's `key`).
3. Thread `source_id` — the render's `ctx.name` — to wherever the ids
   are minted. What a render builds is named by the raw key, not the
   minted id, so a re-key of the id leaves that alone.
4. Bump the provider's `RENDER_VERSION`. The next render then builds
   every unit again, and each unit's old nodes go as its new ones are
   stored
   ([`data_architecture_parse_and_render.md`](data_architecture_parse_and_render.md#when-everything-is-built-again)).
   Without the bump nothing happens on an existing data root: the raw store
   has not moved, so nothing renders again and the old ids stay.

## What a re-key costs an existing data root

Anything holding an old id breaks: a link handed out naming one does not
survive, and that is not recoverable. The stores need no help. Building
every unit again takes the old nodes out of the render store, and the index
reads each re-keyed one from the store's diff, as a deletion and an
addition. No re-download: a raw store's keys are the upstream's own and
never move with a recipe.
