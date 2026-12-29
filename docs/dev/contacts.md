# Contacts: who a handle is

How Datalib knows that the `riker@enterprise.org` in a mail, the
`+1 202 555 0101` in a WhatsApp chat and the `U_RIKER` in a Slack
thread are the same person. Three layers, each of which works without
the one after it:

1. **Handles.** A source names a person by a normalized identifier, a
   *handle*: an email address, a phone number, a Slack id. The index
   knows handles and never contacts.
2. **Source contacts.** A source that describes a person (an
   address-book card, a Slack profile, a LinkedIn connection) says so as
   a `NormalizedContact`, the one shape for a person, and the index keeps
   it. With the names seen beside each handle, it answers "who holds this
   handle?" from the sources alone.
3. **Contacts.** In the contacts app a person links handles to a contact
   of their own, which is served as a `NormalizedContact` too and ranks
   above every source's. A link sits over the view: it changes how a chip
   is drawn and what `contact:<id>` and `me` search for, and no stored
   document, and nothing in the index unless the config asks for contacts'
   names there, as a new library's does (`params.resolve_names`,
   [`config_model.md`](config_model.md#the-fan-ins-read-exactly-their-inputs)).

How a person is drawn and clicked is [`chips.md`](chips.md); the keys
that search for one are [`searching.md`](../user/searching.md) §"People".

## Words

| word | means |
|---|---|
| **handle** | one identifier in one namespace, normalized: `email:riker@enterprise.org`, `tel:+12025550101`, `slack:T01/U02`, `signal_aci:<uuid>`, `facebook:name/Will Riker`. `datalib_handle` makes them; the UI's `chipLinks.js` mirrors its rules by hand. |
| **source contact** | what one source says of one person, as a `NormalizedContact` keyed by `source_id` and the source's own `key`. A source with no card for the person has one made by `/people` from the names seen beside the handle. The UI holds them as `Who.sourceContacts`. |
| **contact** | a person's own record in the contacts app, of a person or an organization they added (always `kind: person`), with `source_id = "datalib_contacts"`. |
| **link** | a row in the contacts app saying a handle belongs to a contact. Made by a person, or proposed by an agent for a person to confirm; no source or step makes one. |
| **label** | a word a person files a handle or a contact under. The Annotations app's, not the contacts app's: [`annotations_app.md`](../user/annotations_app.md). |
| **the contacts app** | the `datalib_contacts` applet and its store under `datalib_curated/`. Optional: without it, chips still say what the individual sources know, and offer nothing to link. |

## Handles

The `datalib_handle` crate (`datalib/backend/handle`) is the one
definition, shared by the renders, the index, the applets and the contacts
store. A handle is `<kind>:<value>`. The rule that matters most: **where a
native id is an email address or a phone number, the handle is `email:` or
`tel:`, not a per-app kind**, so one link covers every app that reaches a
person that way. Only an id that is opaque by nature gets a kind of its
own.

So WhatsApp, Signal, Messages, SMS backups, Google Voice and an
address-book card all write the same `tel:+12025550101` for one
number. What that costs:

- **The handle does not say which app.** The node it is on does
  (`source_id`, `provider`).
- **A number's state is one state across apps. This is the cost to
  watch.** A number marked stopped, or reassigned, is so in every app
  that writes it; §"The contacts app" says what that costs and where a
  fix goes.
- **It depends on every source spelling numbers alike.** Only numbers
  written in international form get a `tel:` handle at all (below).
  WhatsApp writes a linked id (`…@lid`) as a number only where the
  backup maps it to one, and Signal writes the account id where it has
  no number, so the same person can arrive under a second handle.

| kind | value | made by | URI (`Handle::to_uri`) |
|---|---|---|---|
| `email` | the address, lowercased | `Handle::email` (takes a `mailto:` too; the domain needs a dot) | `mailto:<address>` |
| `tel` | E.164, `+` and digits | `Handle::tel` (a number written with its `+` and country code, any separators; `Handle::whatsapp_jid` for a `<number>@s.whatsapp.net`) | `tel:<number>` |
| `tel_local` | a number a source wrote without its country code, by its digits less any leading zero and the 1 before ten | `Handle::tel_local`; `Handle::phone` makes this or a `tel`, whichever the number is | `datalib:handle/tel_local/<digits>` |
| `slack` | `<team_id>/<user_id>` | `Handle::slack` | `slack://user?team=<team>&id=<user>` |
| `discord` | an account's id, the digits of a snowflake: one across every server | `Handle::discord` | `datalib:handle/discord/<id>` |
| `signal_aci` | a Signal account id, a lowercase dashed UUID | `Handle::signal_aci` | `datalib:handle/signal_aci/<uuid>` |
| `facebook` | `name/<the name shown>`, its whitespace collapsed; or `deleted/<conversation id>` | `Handle::facebook_name`, `Handle::facebook_deleted` | `datalib:handle/facebook/<value>`, percent-encoded but for its `/`s |
| `google` | `id/<digits>`, a Google account's id, one across Google (Google Chat's `users/<id>`); or `name/<the name shown>`, its whitespace collapsed | `Handle::google_id`, `Handle::google_name` | `datalib:handle/google/<value>`, percent-encoded but for its `/`s |
| `linkedin` | the slug of a profile URL (`linkedin.com/in/<slug>`), percent-decoded and lowercased | `Handle::linkedin`, `Handle::linkedin_profile_url` (any `linkedin.com` host; a trailing `/`, query or fragment is dropped) | `https://www.linkedin.com/in/<slug>`, the profile itself |
| `github` | a login, lowercased (an app's ends in `[bot]`) | `Handle::github` | `datalib:handle/github/<login>` |
| `gitlab` | `<host>/<username>`, both lowercased: a self-hosted GitLab is a namespace of its own | `Handle::gitlab` | `datalib:handle/gitlab/<host>/<username>` |
| `notion` | a Notion user id, a lowercase dashed UUID, for a user Notion gives no address for | `Handle::notion_user` | `datalib:handle/notion/<id>` |
| `whatsapp` | the digits of a linked id (`…@lid`) the backup maps to no number | `Handle::whatsapp_lid` | `datalib:handle/whatsapp/<digits>` |
| `apple_photos` | the uuid Photos mints for a person it groups faces of (`ZPERSONUUID`), lowercase and dashed | `Handle::apple_photos_person` | `datalib:handle/apple_photos/<uuid>` |
| `lightroom` | the uuid Lightroom mints for a person keyword (`AgLibraryKeyword.id_global`), lowercase and dashed | `Handle::lightroom_person` | `datalib:handle/lightroom/<uuid>` |
| `me` | `self`: the person whose library this is, wherever a source shows them under a stand-in | `Handle::me` | `datalib:handle/me/self` |
| `ai_model` | a model's id, lowercased (`claude-opus-4-7`) | `Handle::ai_model` | `datalib:handle/ai_model/<id>` |

A Facebook export names people and never numbers them, so a
`facebook:name/` handle is a name: two people of one name are one
handle, and nothing in the export can tell them apart. An account
deleted since is written `Facebook user`, or with no name at all, and
gets a handle only in a Messenger conversation that lists it as its one
deleted account: `facebook:deleted/<that conversation's id>`. The same
deleted person in two conversations is two handles; several in one
group are none. A `google:name/` handle is a name for the same reason: a
comment on a Drive file names its author and nothing else. Where a
source has the account's id, as Google Chat does, the handle is
`google:id/<digits>` instead, and two people of one name stay two.

A face tag is a handle of the app it was made in: the one person tagged
in Photos and in Lightroom is two handles, and a contact holding both is
what joins them. Each outlives a rename, and a Lightroom one a copy or
an upgrade of its catalog. A person keyword deleted and made again is a
new one.

No handle holds a character that changes how it shows without showing
itself: Unicode's format characters (`Cf`), such as a bidi control
(U+202E), which reorders the text around it, or a zero-width space
(U+200B), which makes two handles that look alike different handles. A
`facebook` or `google` name may still hold a joiner (U+200C, U+200D),
which some scripts and emoji need between two letters.

`Handle::parse` reads back exactly what `as_str` wrote and refuses any
other spelling, which is what every store and every wire format goes
through (serde uses it). `Handle::rebuild` is looser: it runs a stored
value through its kind's constructor again, which is how a store brings
its handles along when the rules change. `Handle::from_uri` reads a
chip link's href; `Handle::describe` is the link's title and the text a
chip copies as, `Will Riker <riker@enterprise.org>`,
`Data (slack:T01/U02)`.

### A number without its country code

`Handle::tel` takes only a number written in international form. A
number written the way it is dialled at home, `(202) 555-0101`, is never
given a country by guess: the same digits are a different person in
another country. It is a handle of its own kind instead,
`tel_local:2025550101`, which says the digits and no more. A chat's or a
call's other side takes it (`Handle::phone`, which gives a `tel` handle
where the number has its country code), so whoever it is has a chip, is
found by `with:` and can be linked to a contact.

Two people in two countries who are dialled by the same digits are one
`tel_local` handle, as two people of one name are one `facebook:name/…`.
An address-book card's number does not take it: the value is kept as the
source wrote it (`ContactHandle::value` with `handle: None`) and matched
as below.

That is not a rare case. WhatsApp and Signal always store the
international form, but an address-book card is often typed by hand
without one, and a phone's SMS backup keeps whatever the phone was
given. Google sends its own full reading of some numbers
(`canonicalForm`), and one typed without its country code takes its
handle from that where there is one.

**Which full number such a number is, is matched, never decided.** Nothing
sets a country, for a library or a source. The number's digits, less
what is dialled before a number and is no part of it (`home_digits`: any
leading zero, the 1 before ten digits), are compared with every full
number a source knows, and match one that is those digits with its
country code in front (`Handle::dialled_at_home`, which knows how long
each country code is and nothing else about it). Where that finds one
number, adding the person to contacts takes it; where it finds two, in
two countries, both are offered and neither is ticked. It stays a match:
it names no chip and is in no stored record. Three places use it:

- **`POST /people`** answers the cards that write a number asked about
  this way (`same_digits`), and the full numbers each such number may be
  (`full_numbers`). For a `tel_local` handle, `same_digits` has the cards
  holding a full number it may be as well. The index keeps a record's numbers for it in
  `contact_record_numbers`, read by their last seven digits.
- **Search**: `with:+12025550101` finds a card that says
  `(202) 555-0101`, whose digits are among its search terms, and the
  texts and calls of `tel_local:2025550101`.
- **The person's page** and adding many people at once (§"In the UI").

### Changing the rules

`RULES_VERSION` in the handle crate is bumped whenever a constructor
returns something different for some input: a spelling newly accepted
or refused, a value normalized another way. Two things hang off it:

- **Every source renders again.** The render step puts the version in
  every source's render params as `_handle_rules`
  (`datalib_step/lib/src/organize.rs`), so a bump renders everything again the
  way any param change does, and no provider bumps its own
  `RENDER_VERSION` for it.
- **The contacts store respells the links a person made.** Each rules
  change adds a rung to `datalib_contacts::LADDER` that runs
  `rebuild_handles`, and a test fails until it is added. A link the
  new rules cannot read, or whose new spelling another contact holds,
  is kept as written and logged, never dropped.

Every rule has a second copy to keep in step: `handleFromUri` in
`ui/src/cards/chipLinks.js`, tested over the same cases in
`tests/chip_links.test.ts`.

**A new kind is not a rules change**: no stored handle reads
differently, so the version stays. It touches these places. The
compiler finds the Rust `match`es and `KIND_ICON` (once the TypeScript
union has the kind); nothing finds the rest:

| where | what |
|---|---|
| `handle/src/lib.rs` | the `HandleKind` variant and its constructor; an arm each in `rebuild`, `to_uri` and `describe`; a branch in `from_uri` unless the URI is `datalib:handle/…`; a row in `every_kind_round_trips_through_its_uri` |
| `contact_schema/src/lib.rs` | `Medium::of_kind` |
| `applets/src/unified_grid_and_search_index/columns.rs` | `handle_mark`, the mark the grid's Author chip shows |
| `ui/src/cards/chipLinks.js` | `KINDS`, `handleFromUri`, `uriFromHandle`, and a row in `tests/chip_links.test.ts` |
| `ui/src/cards/contacts.ts` | the `HandleKind` union, `handleKind`, `KIND_ICON`, and `copyText` if `describe` is not `label (handle)` |
| `ui/src/cards/sanitize.ts` | `ALLOWED_URI_REGEXP`, if the URI's scheme is a new one |
| `tests/fixtures/ingested_tng_test.py` | a fixture person reached by the new kind, so the index is seen to know them |

### Who writes a handle

A source's render decides, from the raw record, which identifier it has
for a person (`NormalizedChatItem::author_handle`, `Recipient::handle`,
`NormalizedChatItem::mentions`, `NormalizedReaction::reactor_handle`):

| source | author | others |
|---|---|---|
| email | the From address | To, Cc and Bcc (the sender's copy); an `@` or `+` mention, a `mailto:` link in the fresh part of an HTML body |
| Slack | `slack:<team>/<user>` | a `<@U…>` mention; each reaction's user; the profile's email, on the user's card |
| Discord | `discord:<user id>`; a webhook's author has none | a `<@…>` mention; who a system message says was added or removed; the account's own reactions, since Discord names nobody else's |
| Google Chat | the address of the sender's membership, in that space or another; else the account's id (`google:id/<number>`), for a guest, an app or a deleted account | a `<users/…>` mention, by the same |
| WhatsApp | the sender's number, a linked id (`…@lid`) through `jid_map`, else the linked id itself | each reaction's sender; an `@<digits>` mention, where the digits are a jid the backup lists |
| Signal | the number, else the account id (ACI); a recipient known by PNI alone has none | a mention (a `mentionAci` body range), by number else ACI. An ACI that will not read is a problem on the recipient (`aci`, `CoercionFailed`) |
| Messages | the number (with its country code or without) or Apple ID address; the account's own messages by `me:self`, tied to the Apple ID or number the chat's `account_login` names | each tapback's; who a group event says was added or removed |
| Google Takeout's Chat and Voice | the address or number | |
| SMS backup | the number, with its country code or without; an MMS by the sender its `addrs` name (`type` 137); a call by the other side's number | who the conversation is with, each member of a group no contact names; the numbers a text the account sent went to; every number the account sent an MMS from, as the account, tied to `me:self` |
| LinkedIn | a message's sender, by `SENDER PROFILE URL`; the account's owner, by their primary address, on every post and comment | a connection's profile and email address, on their card |
| Google Drive | a comment's author, by name; the account's own comments by its address, where the file names the account | a person chip in a Doc, by address |
| Facebook | by name; a deleted account by its conversation, where it is that conversation's only one; a store with no profile knows the owner only as "Me", and gives them none | each Messenger reaction's |
| Beeper | a Slack user by `slack:<team>/<user>`, read out of the bridge's Matrix id; anyone else by a number or address the app lists for them (`participant_identifiers`); a Matrix id alone has no kind | each reaction's |
| calendar | an event's organizer, by address | each guest with an address |
| Apple Photos | | each person someone named whose face is in the photo, by `apple_photos:<uuid>` |
| Lightroom | by name, the photo's creator | each person tagged on a face or by a person keyword, by `lightroom:<uuid>` |
| GitHub, GitLab | by login (GitLab's on the host the merge request's address is on) | |
| Notion | a comment's author, and a page's last editor, by the address the users table gives, else by user id | a user mentioned in a page |
| Todoist | a task's adder and a comment's author, by the address the account or its collaborators list gives | a task's assignee |
| Baby Connect | whoever logged an entry, by the address the account's users list gives | |

**A system line names people by their chips**: "Missed call — Worf",
"Riker added Data to the group". A provider builds the line as one
paragraph of `text` ([`blocks::person`](../../datalib/backend/etl/render/src/blocks.rs)),
since a `system_note` is plain text and loses the handle.

An AI chat's answers are by their model, `ai_model:<id>`, where the
record names one.

**The owner, where a source shows them under a stand-in** (a phone's
backup, an AI chat; `AuthorKind::Account`), is "Me", by `me:self`, unless
the source has a handle of its own for them. `me:self` is no participant
of a conversation, since the owner is in every conversation they wrote
in. A phone's backup records no recipient for a message it received, so
each one someone else sent names `me:self` as its To recipient
(`Recipient::the_account`, not drawn), and `to:me` finds it. Where a
source has no stand-in (email, Slack, Google Chat), the owner's own
messages carry their address or user id like anyone else's, and the
source marks its record of the owner as the account
(`NormalizedContact::account`).

## Source contacts: `NormalizedContact`

`datalib_contact_schema` (`datalib/backend/contact_schema`) is only the
shape: who describes the person (`source_id`, `key`), their names,
handles (each the value as written, with its `Handle` if one could be
made), photo, details and groups, and `account`, whether the person is
the one whose account the source is. A source's cards go through
[`contact-common`](../../datalib/backend/etl/contact-common/README.md),
the counterpart of chat-common for sources about people: each card is a
document of its own. An address book's cards sit in its books; a source
that lists the people it knows files their cards under one `People`
place (`contact_common::people_node`), which has no record upstream.

A chat describes nobody. Each of its nodes names who wrote it and, in
`people`, who it went to, mentions and who reacted
([`datalib_nodes.md`](datalib_nodes.md) §"`people`").

**The index holds each card's record once, under its document**
(`etl/render/src/grid_index/contact_records.rs`): the record in
`contact_records`, its handles in `contact_record_handles`, and its
numbers with no country code in `contact_record_numbers`.

**`POST /people` on the `unified_grid_and_search_index` applet** takes
`{"handles": […], "pages": […]}` and answers `{"people": {<handle>:
[NormalizedContact, …]}, "pages": {<page>: NormalizedContact},
"same_digits": …, "full_numbers": …}` (the last two are §"A number
without its country code"). `pages` are contacts' own pages, by id, each
answered with the contact it is about. `people` is, for each handle, one
source contact per source that knows it, each with `seen` (`{items,
last_at}`) where its handles wrote anything in that source, ranked by
`unified_grid_and_search_index/src/people.rs`:

1. **Every card holding the handle**, first.
2. **For each other source that mentions the handle**, one made from the
   nodes that do (their author and `people`), the one where the person
   wrote the most first. Where the handle is one of the source's account
   handles (`account_handles`), it holds every one of them, marked
   `account`, so a source's `me:self` and the address its account names
   are one person there.

A handle no source mentions is absent. This works with no contacts app.

**A source's name for a person is not any one message's.** Where a
source has no card for a handle, the names the handle wrote under come
first, the one it wrote the most nodes under leading; then the names
others showed beside it (as a recipient, a mention, a reactor, a
subject), the most nodes first; a tie goes to the name that sorts first.
So one forged message in a spam folder cannot rename the sender on the
rest of their mail, and writing to someone under a name cannot rename
them at all. Names are weighed only where no document is shown (the
contacts list, `from:Name`, a chip's hover); a message's own header shows
the name that message gave, or, where it gave only a handle (Discord), the
one on that person's card in its source.

**A name that spells out someone else's address is no name.** One that
is an address, a number, a handle's URI or its stored form
(`datalib_handle::Handle::spelled_by`) that the contact does not hold
(`"picard@enterprise.org" <q@continuum.test>`) is dropped
(`NormalizedContact::is_anothers_handle`) from a card as it is stored
(`datalib_etl_render::names`), from `/people`, from the search's `names`
table (`search_terms::names_seen_under`) and on a chip
(`contacts.ts::namesSomeoneElse`), which shows the identifier instead.

### How much someone wrote

**One count: the nodes a person wrote, which is what `from:` finds.** A
node's author is its `author_handle`, and the index `nodes_by_author`
answers how many a handle wrote in a source or a document, and the
newest. Every place that says how much someone wrote reads it: `seen` in
`/people`, each source's line on the person's page and a chip's "· 4 items", the
order of a conversation's people, and the contacts list's *Items* and
*Last*. A reaction, a comment and an edit's version are nodes, so they
count. No source keeps a tally of its own.

### Photos

`photo` is what the source gave: an image its blob store holds, by its
key (`Photo::Keyed`) or, for a vCard's photo, by its hash
(`Photo::Stored`); or a URL nothing fetched (`Photo::Url`, a Slack
avatar). A keyed or stored one is written only where the store holds it,
so nothing names a photo it cannot load; a photo the store lacks leaves
the contact with none and a `blob_missing` problem.

`photo_url` is where the app loads it: the photo's address in the blob
store (`datalib/backend/blob_store/README.md`), made by
`datalib_etl_render::photo`. It is a path on the app's own origin, never
another host's, since the app fetches nothing remote unasked, and only for
an image a browser draws (`contact_schema::DRAWABLE_PHOTO_TYPES`, the one
list, which the contacts app's photo rule shares).

For a photo a person put on their own contact, the contacts app answers
`/applet/datalib_contacts/photo/<contact_id>?v=<when it was set>`: a
page draws an image it has already loaded under one URL from memory, so
a changed photo needs a new URL to show without a reload.

## The contacts app

`<data_root>/datalib_curated/datalib_contacts/contacts.doltlite_db`,
written only by the `datalib_contacts` applet (the store is
`datalib/backend/contacts`, the routes
`datalib/backend/applets/src/datalib_contacts.rs`). It is a person's
work, which nothing can rebuild: like every curated store, each write
is a commit and no reset touches it
([`app_stores.md`](app_stores.md#the-curated-stores)). **It is
optional.** Take its `[[applets]]` entry out of the config and every
source, the index and search keep working; chips offer nothing to link
(the gateway's 502 "no applet" is what `contacts.ts::isAbsent` reads).

| table | key | holds |
|---|---|---|
| `contacts` | `contact_id`, a random v4 (the one id here that is a person's act, not a function of a record) | `name`, `note`, `merged_into`, `agent` (the agent that made it, if one did), stamps |
| `handles` | `(handle, contact_id)`, the handle as `datalib_handle` spells it | `stopped_working_by`; `label` ("work") and `copied_from_source` and `_key`, the card it was added from; then the link's decision (below) |
| `not_linked` | `(handle, contact_id)` | a handle a person took off a contact: `contact_name`, the `agent` and `reason` that proposed it where an agent did, `decided_at_utc`, `contact_rejected` (the agent's whole contact was rejected) |
| `photos` | `contact_id` | `content_type`, `bytes`, `set_at_utc` |
| `fields` | `field_id`, minted by whoever writes the draft | `contact_id`, `kind` (`FieldKind`), `label`, `value`, `handle`, `position`, `copied_from_source` and `_key`: everything a contact says that is not a handle |
| `me` | `contact_id` | `marked_at_utc`: the person said this contact is them |

Each table is a row struct in `contacts/src/schema.rs`, and its DDL
and upsert are derived from it (`#[derive(PortableTable)]`).

Two rules the tables encode: **a handle is linked to a contact by a
person's say-so**, so one another contact has is refused until the
person says whether both have it (an address two people share is
linked to each) or it moves, which takes it off the others as not
theirs; and **keys are handles, never `datalib_nodes.uuid`**, which moves
when a recipe changes.

`stopped_working_by` is a date *by* which the handle had stopped
working: an old number still names its owner in every message from
when it worked, so the link stays and the chip marks it as old. "By",
not "on": marking a handle fills in today, which is always true when
nothing better is known, and the person narrows it if they remember. It
is a partial date (`2019`, `2019-06`, `2019-06-14`) a person remembers,
not an instant anything measured, so it is not an `_at_utc` stamp. A
stop is one person's: an address one of two people stopped using may
still be the other's. A link has no dates, so a number *reassigned* to
someone else stays its first owner's for all time. Both hold in every
app that writes the handle (§"Handles"): a number someone keeps on
WhatsApp after their carrier gave it away cannot be "stopped for texts,
still works on WhatsApp". If either matters, the fix goes on the link
(a stop scoped to some sources, or a validity range), not into a `tel:`
per app, which would undo the one link that covers them all.

The routes, each behind the gateway's secret. `GET /` answers this list
as JSON, with each one's body, answer and `kind`, and `datalib-applet
datalib_contacts --help` prints it; a test checks this table against the
router. The kinds, and the steps for an agent, are
[`contacts_app.md`](../user/contacts_app.md). A refusal the store
explains (a handle someone else holds, a contact with no name, a bad
date, not a photo) is a 409 with the store's words; a handle that does
not parse is a 400, and a contact or photo that is not there a 404.

| route | what its own line does not say |
|---|---|
| `GET /`, `GET /health`, `GET /search?q=`, `POST /resolve` | |
| `GET /contacts` | a contact is drawn as its own chip (`datalib:contact/<id>`), never by a handle, which another contact may share; its labels are read from the Annotations store, less `real` |
| `POST /contacts`, `POST /rename`, `POST /handle_label`, `POST /stopped_working` | |
| `POST /contacts/add` | `add_people.rs`. A person whose handle is on a contact of another name is skipped, since it may be an address two people share and only the person can say. Handles named in `held` never make them one of those contacts. A person with no handle is already there when a contact has their name |
| `GET /contact/{id}`, `DELETE /contact/{id}` | a delete takes the links, fields, photo and draft, and those of every contact merged into it; the commit before holds it all |
| `POST /merge` | `into` takes `from`'s links and fields, its photo where it has none, and its note (two are kept one after the other). `from` stays as a row whose `merged_into` names `into`, so a `contact:<id>` saved anywhere still reaches the person |
| `POST /link`, `POST /unlink` | a handle linked already keeps its own label and card. Unlinking is written down in `not_linked` |
| `POST /me` | a merged-away id marks its survivor |
| `GET`, `PUT`, `DELETE /photo/{id}` | the route reads up to the gateway's 8 MB, so the store's 4 MB rule is the one that answers |
| `GET /contact/{id}/edit` | |
| `POST`, `GET`, `PUT`, `DELETE /contact/{id}/draft` | `GET` answers `{base, mine, published, published_commit}`; `PUT` answers `{handles: {<field_id>: <handle>}}` for each field whose value is an address or number |
| `POST /contact/{id}/draft/save` | |
| `POST /proposals`, `GET /review/items`, `GET /suggestions`, `GET /not_linked` | |
| `POST /review/confirm`, `POST /review/reject` | |

### Fields, and editing a contact through a draft

A contact is a list of lines. A **handle** on it (a row of `handles`)
is one line, with the person's label ("work", "cell") and the card it
was copied from, where it was. Every other line is a **field** (a title,
a street address, a birthday, a number written without its country
code), which links nothing. An email or a number put in a draft is
a field only until the save, which makes it a handle (below); a field's
`handle` is its value as a handle meanwhile, so the editor can say who
else has it. A field with a `handle` that an older build saved stays a
field until the contact's next save.

The routes edit a contact's name, note and fields through a **draft**
(`contacts/src/drafts.rs`, over `datalib_etl::draft`): a branch
`draft/<contact_id>` where each autosave is an uncommitted write, which
no reader sees. A save publishes it as one commit, the draft winning
only the cells it changed, so a link or a rename made meanwhile
survives; if the contact's name, note or fields have moved since the
published commit the editor last showed, nothing is saved and the
answer is the new state. In the same commit each email and number
among the fields becomes a handle of the contact, keeping the field's
label and card (`draft::Finish`); one another contact has needs the person to say
whether both have it or it moves here, and without that answer nothing
is saved and the answer names who has it. Links, a handle's label and
photos change at once, never through a draft, and Discard does not undo
them.

No card opens a draft today (§"Not built"). The person's page renames a
contact with `POST /rename` and shows everything else it holds, and a
draft an earlier build left waits in the store.

### Agents propose, a person decides

The contacts app and the Annotations app take an agent's word the same
way, each in its own code (`contacts/src/review.rs`,
`annotations/src/rules.rs`). What they share is in `datalib_decision`:

1. **The columns.** A link and an annotation each embed a `Decision`:
   `decided_how`, `agent`, `reason`, `confidence`, `run`,
   `decided_at_utc` and `reviewed_at_utc`, named, typed and ordered
   the same in both stores (`decision_columns!`).
2. **Whether a row counts**: it does once it has a `reviewed_at_utc`
   (`Decision::settled`, and `settled_sql!` in a statement).
3. **Reading the columns back**: `Decision::read`.

The rules they keep:

- **A person's word is final** (`decided_how` `manual`), and is
  reviewed as it is made: its `reviewed_at_utc` is its
  `decided_at_utc` (`Decision::manual`). The table's `CHECK` refuses
  a `manual` row with no review. An agent's waits for a person
  (no `reviewed_at_utc`) and counts for nothing until they say Yes.
- **An agent writes over nothing, or over its own word no person has
  looked at.** A person's word stands, a No included, and the store
  keeps the No, so a later agent can learn from it.

Here an agent groups handles into contacts; labelling people and
senders is the Annotations app's. What that means for links:

- **Who said so is on every row.** A link and a contact each
  name the `agent` that made them, its `reason`, how sure it was
  (`confidence`, 0 to 1) and which of its runs it was (`run`); a
  person's own say is `manual` and names none. `reviewed_at_utc` is when
  a person looked.
- **Until a person says Yes, an agent's link is a suggestion and
  nobody's.** A link counts when it has a `reviewed_at_utc`; one that
  does not is left out of everything that reads the store as the
  person's contacts: `POST /resolve` (so chips
  stay grey), a contact's handles and the list, the search's
  `contact:<id>` and `me`, the contacts list's counts, and who
  *Not in contacts* counts as filed. A contact an agent made with no link that
  counts and one that waits is a suggestion too, and is not listed or
  found by name. `Store::suggestions` (`GET /suggestions`) is what
  waits, one per subject.
- **A suggestion holds nothing.** A person linking a handle that an
  agent only suggested for someone else is not asked about sharing it:
  the suggestion loses it, written down in `not_linked` as if the person
  had said No, and an agent's contact left with no handle goes. Linking
  it to the very contact it was suggested for is a Yes to that link
  (`settle_suggestions` in `contacts/src/lib.rs`). An agent still never
  proposes a handle any contact has, a suggestion included.
- **Confirm keeps the agent's row; reject turns it around.** Confirming
  stamps `reviewed_at_utc`. Rejecting unlinks each link the agent made,
  into `not_linked`. A contact an agent made that is left holding no
  handle goes with its links. Taking a handle off a contact anywhere else
  (*Remove*, on the person's page) is written down the same way,
  whoever put it there, so no agent puts it back; the person linking it
  again deletes that `not_linked` row.
- **A batch skips what a person settled**, and names it in its
  answer: a handle someone else holds, a pair in `not_linked`, and a
  new contact repeating every handle of an agent's contact the person
  rejected whole (`contact_rejected`); fewer of them is a different
  claim and may be made.
- **Merges and deletes carry them.** A merge moves the merged-away
  contact's turn-downs to the survivor; a delete keeps its turn-downs,
  which name it as it was called. What was said of a merged-away
  contact in the Annotations app is read as the survivor's.

The person answers on the contacts card's banner or on the person's
page, with *Yes* (`/review/confirm`) and *No* (`/review/reject`). An
agent's labels, from the Annotations app, are shown and answered beside
them (`suggestions.ts::withLabels`).

## In the UI

In `datalib/ui/src/cards/`:

- `contacts.ts` holds the pure rules of a person's chip and its menu,
  and `people`, the resolver ([`chips.md`](chips.md) §"Resolving") over
  `/people` and the contacts app's `/resolve`. An edit asks only
  `/resolve` again, since the index knows no contacts. One made in another
  window or by an agent reaches it as the live stream's `curated` frame:
  after every write it forwards to an applet, the gateway sends
  `datalib-http`'s watch a message on its channel (`watch::Nudge`), and
  the watch sends the frame when a `datalib_curated/` store's head moved
  (`http/src/watch.rs`). A draft's autosave is no commit, so it sends
  none.
- `PersonCard.ce.vue` (`personView`; its rules are `person.ts`) is about
  a handle, one of your contacts by its id, or whoever a card with no
  handle describes (`Subject`). **A contact there is a name and the
  handles you put on it**, and these actions change it:

  | action | what it does |
  |---|---|
  | *Add to a contact…*, on the page of anyone in none | a search box (`PickBox.ce.vue`) lists your contacts, those of the same name first, and *New contact* last (`POST /link`, `POST /contacts`) |
  | *Add to Riker…*, on a contact's page | finds a handle on no contact, or another contact, whose handles all come here (`POST /link`, `POST /merge`) |
  | *Remove*, beside each handle | takes it off this contact, with *Undo* (`POST /unlink`) |
  | *No longer works*, on the handle you point at | keeps it on the contact and dates it today; the date can be typed over, and *Works again* takes it off (`POST /stopped_working`) |
  | *Rename* | saves the name at once (`POST /rename`) |

  *This is me* and *Delete contact…* are in its ⋯ menu. Opening the page
  adds nobody.
- **Nothing is put on a contact unasked.** What else a source says is
  theirs is offered with its reason, and the person picks. Someone in no
  contact is offered whole (`person.ts::offers`): the handle opened and
  every other on any record that holds it, one hop and no further, since a
  record is one source's word that its handles are one person and two
  records are not. A handle another contact has is offered unticked, to
  keep on both or to move. On a contact's page the same handles are under
  "Your sources say these are theirs too" (`person.ts::alsoTheirs`).
- **Each source has one line** on the page: how much they wrote there, a
  link to those items, and, where it says more, what it says of them,
  opened with the arrow. Sources are never merged. A handle is shown as
  the address, number or login itself, and an id a service minted as the
  name that service gives them (`identifierText`). Opened by an address
  several contacts share, the page is the address's own.
- In a search grid, *Add to contacts* on the selected rows adds whoever
  each card is about, every handle of theirs (`contactPages.ts`,
  `POST /contacts/add`).
- `ContactsCard.ce.vue` (`contactsView()`) reads the app's
  `GET /contacts` directly, never the index, so it needs no sync. Your
  contacts are in no search: nothing indexes this store.

### The contacts list

The contacts card's list and its *Not in contacts* tab say how much each
person wrote, read from the index by two routes of the
`unified_grid_and_search_index` applet
(`applets/src/unified_grid_and_search_index/people_list.rs`). Both count
nodes (§"How much someone wrote"), and read who is filed from the
contacts store (`ContactsReader::filing`, a detached read):

- **`GET /people/contacts`** answers `{counts: {<contact_id>: {items,
  last_at}}}`: the nodes written by every handle the contact reaches, as
  `from:contact:<id>` finds them (a merged-away contact's too). A
  contact whose handles wrote nothing is absent. The card fetches the
  list and the counts together, because the grid keeps the layout it
  drew and puts a later column last. Agents' suggestions are read beside
  them, not after, so an answered one goes at once.
- **`GET /people/unfiled`** answers everyone on no contact, whoever wrote
  the most first: every handle that wrote a node, and every one a source
  only gives a name (an address book's card, someone named in a
  document), with 0 items. Left out are the library's own accounts
  (`account_handles`), `me`, a model, and a sender marked not real
  (filed out of the Annotations app's label with the role `real`, which
  is what *Hide this sender* does) unless `?not_real=true`. One row per
  handle, named by the name it wrote the most under. Adding the rows
  selected takes every handle a source's record of them says is theirs
  (`contactsTable.ts::peopleToAdd`). Rows whose handles meet, or that
  have one name, case aside, are one person. A handle a source ties to
  nobody else, such as a Facebook name, stays in the list until it is
  added, even when a contact has the same name: the name alone does not
  say it is theirs.
- **Suggestions.** While an agent's suggestions wait, a banner above the
  list says whose and how many, and opens them
  (`SuggestionsList.ce.vue`), least sure first.

## Searching for a person

The keys and what a value matches are
[`searching.md`](../user/searching.md) §"People"; the terms they read are
[`datalib_nodes.md`](datalib_nodes.md) §"`people`" and
§"`supplied_terms`". What is particular to contacts:

**`contact:<id>` is everything from Riker, whatever handle he used.**
The search terms know handles and never contacts. A `contact:<id>`
value is read from the contacts store when the search runs (a detached
read, so the applet stays the one writer) and matches each handle the
contact reaches: its own, stopped ones included but not those an
agent suggested and nobody said Yes to; and those of a contact merged
with it. So a new link changes nothing in the index and search follows it
at once. A root without the contacts app refuses `contact:` by name.

**`me` is the person whose library this is.** An unquoted `me` on a
person key matches `me:self`; each source's account handles, which the
grid index keeps in `account_handles`; and every handle of each of your
contacts marked as you (the store's `me` table). These are read when the
search runs and are part of the search's cache key, so marking a contact,
or linking a handle to a marked one, changes the next search with no
re-index. A source names its owner's handles on each document's own node,
as people with the role `account` (`NormalizedChat::account_handles`), or
marks the owner's own card `account` where it lists its people under
`People`. Which sources do, and what `me` cannot find, is
[`searching.md`](../user/searching.md) §"`me`"; change it with them.

In a checkout,
`datalib/backend/applets/src/unified_grid_and_search_index/search_by_example_tests.rs`
shows each of these rules on a small cast.

## What a change costs

| change | what moves |
|---|---|
| the handle rules (`RULES_VERSION`) | every source renders again; the contacts store takes a ladder rung |
| a new handle kind | nothing stored; the places in §"Changing the rules" |
| a provider's handles or source contacts | that provider's `RENDER_VERSION` |
| the message header, the recipients line, or what `people.rs` counts | chat-common's `LAYOUT_VERSION`, which renders every chat source again |
| what contact-common writes | the `RENDER_VERSION` of each source whose `BUILD.bazel` takes it |
| a link, an unlink, a handle marked stopped, a label | nothing stored; open chips are drawn again |
| the contacts store's shape | a rung on `LADDER`; never a reset |

`tests/fixtures/ingested_tng_test.py` is the end-to-end guard (one person
known by one handle from several sources), and
[`curated_overlay`](../../datalib/backend/curated_overlay/README.md)
opens the contacts stores releases left over the TNG library.

## Not built

- editing what a contact holds besides its name and handles, anywhere in
  the app: its note, fields, photo and a handle's label. The store and the
  routes do it, and the person's page shows what they hold;
- putting a handle no source has on a contact, in the app;
- history and undo, and an export;
- a person's labels on their chip;
- a handle that stopped working in some apps but not others;
- mentions in Messages (marked up in a shape not yet checked on real
  data) and in Facebook (a tag is `@[<id>:2048:<Name>]` in a post);
- a handle for a Beeper (Matrix) user.

The plans for them are `docs/dev/plans/contact_linking.md` and
`contact_editing.md` in the repo.
