# CardDAV, Fastmail, Google and `.vcf` contacts (`contacts`)

## Contacts (CardDAV)

`type = "contacts"` — any CardDAV server, such as iCloud or Nextcloud,
through latchkey (`carddav`), **or** local `.vcf` files (`vcf`).
Mirrors your address book. Fastmail and Google have sections of their own:
[Fastmail Contacts](#fastmail-contacts),
[Google Contacts](#google-contacts). This source is a copy of what
the address book says; saying that several handles are one person is
[the contacts app](../contacts_app.md), which needs no source.

- **A `.vcf` export.** Most address books export vCards; point
  `vcf.path` at a directory of them. No credentials. Each file is an
  address book, so deleting a `.vcf` deletes its contacts on the next
  sync.
- **A CardDAV server.** Put it in `carddav.server_url` — the host alone
  is usually enough, since discovery tries `/.well-known/carddav`. The
  login is latchkey's: register a service for the server's host
  (`latchkey services register`), then give it an app password with
  `latchkey auth set`.

An `addressbooks` list of names narrows a server to those address books,
matched exactly; leave it out for all of them. The wizard's **Test
connection** lists them to pick from.

### Limitations

Both ways in (`carddav`, a server; `vcf`, a folder of files):

- **The copy holds every address book unless `addressbooks` names some.**
  With no `addressbooks` list, every address book the server lists
  under your account is mirrored; with one, only the books whose name
  matches exactly, case included. Cause: Datalib's own choice of
  default. A name that matches no book is a `config:addressbooks:<name>`
  problem row, and if no name matches at all the run fails rather than
  mirroring every book.
- **Narrowing `addressbooks` later does not remove what was already
  copied.** A book you take off the list keeps its last-copied contacts
  in the store, and they keep rendering and showing in search; they are
  simply never updated again. Cause: Datalib's implementation (an
  accidental limitation): only a book the server stops listing is
  deleted, and a book left off the list is still listed. Nothing in the
  config changes it; a reset of the source (`datalib-pipeline reset
  <data_root> <source>/ingest`) clears it.
- **Changing `carddav.server_url` to another host leaves the old host's
  contacts in the copy.** Each server's contacts are stored under its
  host name, and only books of the host now configured are ever
  deleted. Cause: Datalib's implementation (accidental). A reset
  clears it.
- **Renaming an address book gives every contact in it a new document.**
  A rendered contact's id is made from its address book's name and the
  card's `UID`, so after a rename the old documents go and new ones
  appear; a link or saved reference to the old document stops working.
  Cause: Datalib's implementation. Nothing changes it.
- **Only some fields reach the rendered page and the grid.** The page
  shows the name, organization, job title, every email, phone number and
  postal address, the note, the photo, the groups and categories the
  card is in, and for Fastmail the creation time. Birthdays,
  anniversaries, nicknames, web sites, instant-message and social
  profiles, related people, and custom fields are not rendered or
  searchable. Only the first `NOTE` and `TITLE`, and the first `ORG`, are
  used. Cause: Datalib's implementation. The whole card is kept in the
  raw store (`contacts.payload`), so these fields can be read there.
- **A photo the card only links to is not copied.** A photo inside the
  card is copied into the source's blob store; a `PHOTO` that is only a
  web address is neither fetched nor drawn: the page lists the address
  as a link labelled Photo. A photo in a format a
  browser cannot draw (not PNG, JPEG, GIF or WebP) is kept but not shown.
  Cause: Datalib's implementation. Nothing changes it.
- **There is no history depth and no `since`.** The address book is
  mirrored whole each time. Earlier versions of a card are only in the
  store's commit history, not in the current tables.
- **Deletions are noticed; there is no `when_deleted_upstream`.** A card
  or address book deleted upstream is deleted from the copy on the next
  sync that sees it gone. The source does not offer keeping a local copy
  of what was deleted.
- **vCard 2.1 quoted-printable text is shown still encoded.** A value
  written with `ENCODING=QUOTED-PRINTABLE` (common in old phone exports)
  appears as `=C3=A9…` on the page. Cause: Datalib's implementation; it
  does not decode quoted-printable. Nothing changes it.

From a CardDAV server (`carddav`):

- **A server that does not support `sync-collection` cannot be
  mirrored.** Each address book is listed with WebDAV `sync-collection`
  (RFC 6578) and nothing else; a server that refuses it fails that
  address book, as a `listing:addressbook <name>` problem row. Cause:
  Datalib's implementation; there is no second way to list a book.
  Nothing changes it.
- **A card with no `UID` is not copied.** RFC 6350 requires a `UID`, and
  without one the card has no stable key. It is a `no_identity` warning
  on a `listed_dav_resources:` problem row, and is tried again once the server
  lists it at a new version. Cause: the vCard format plus Datalib's
  choice not to invent a key for a server's card. Nothing changes it.
- **Edits and deletions arrive at the next sync, not before.** Each sync
  asks the server only what changed since the token the last one kept.
  If the server no longer honours that token, the book is listed whole
  again, and whatever that listing does not name is deleted. Cause: the
  `sync-collection` protocol.
- **A very large address book can take several syncs to finish the
  first time.** One run follows at most 50 pages of a `sync-collection`
  reply, and a server that cuts a reply short (HTTP 507) leaves the rest
  for the next run. Until a whole listing finishes, nothing is deleted
  for being missing from it. Cause: Datalib's limit of 50 pages a run,
  and the server's own page size. Cards the listing named without their
  data are fetched 100 at a time; three failed fetches in a row stop
  that for the run (`phase:multiget <name>` problem row) and the rest
  stay owed.
- **Shared and delegated address books may be missed.** Only the address
  books under your account's address-book home (the server's
  `addressbook-home-set`) are listed. A book another account shares with
  you is copied only if the server puts it there. Cause: CardDAV
  discovery as Datalib does it. Nothing changes it.

From `.vcf` files (`vcf`):

- **A card without a `UID` is keyed by its name, so renaming the person
  makes a new contact.** Google's export writes no `UID`. Such a card's
  key is made from its first and last name (or its formatted name), and
  a second card with the same name in the same file gets the next
  number. Renaming the person, or reordering two people of the same name
  in the file, changes which contact is which. A card with no `UID` and
  no name is keyed by its position in the file. Cause: the export
  format. Nothing changes it.
- **Each file is a whole address book.** A card a re-read file no longer
  holds is deleted; deleting the file deletes its contacts; moving a
  file to another subfolder makes it a new address book (and so, by the
  rename rule above, new documents). A file that holds no card at all,
  or whose last card has no `END:VCARD`, is refused and deletes nothing.
  Cause: the file format, which has no envelope saying how many cards it
  holds.
- **A file that is not UTF-8 is not read at all.** It is a `listing:vcf
  <path>` problem row and is tried again on the next sync. Cause:
  Datalib's implementation; it does not convert other character sets.
  Re-export the file as UTF-8.
- **Edits are seen only when the file changes.** A changed file is read
  again whole; an unchanged one costs one file-system check. The copy is
  as current as your last export.

### Reading the copy

- **One document per card.** A person's card renders with grid `kind`
  `Contact`; a group card (vCard 4 `KIND:group`, or Apple's and
  Fastmail's `X-ADDRESSBOOKSERVER-KIND:GROUP`) renders as `Contact
  group`. Each card is its own document, under its address book where
  the raw store names one: a node of kind `Address Book`, whose name the
  grid's In column shows. Nothing else is rendered: no time series, no
  occurrences.
- **The raw store** is `<data_root>/<source id>/ingest/entities.doltlite_db`.
  The cards are in `contacts`, one row per vCard, the whole card as text
  in `json_extract(payload, '$.vcard')`. Group membership is already
  split out in `contact_group_members`, and labels (`CATEGORIES`, which
  is how Google's export says which labels a contact has) in
  `contact_categories`. Inline photos are in the blob store beside it.
- **There is no "me" here.** An address book does not mark your own card.
  To find which person a handle belongs to across sources, use the
  contacts app ([contacts_app.md](../contacts_app.md)), not this store.
- **A group's members are named by `UID`.** `contact_group_members.member`
  is as the card wrote it (`urn:uuid:<UID>`, sometimes `mailto:`);
  `member_id` is the `contacts.id` it points at, which may not exist if
  the member card was deleted. A contact's keys are scoped to its
  address book: the same `UID` in two books is two rows.

## Fastmail Contacts

`type = "contacts"` — Fastmail's address books over CardDAV, through
latchkey (`fastmail`). Rendered the way [Contacts (CardDAV)](#contacts-carddav) says.

The same `fastmail-dav` login as [Fastmail Calendar](calendar.md#fastmail-calendar):
an app password (Settings → Privacy & Security → Integrations → App
passwords), not the OAuth login the mail source uses. Set its Access to
**Contacts (CardDAV)** and tick **Read-only access**: Fastmail then
refuses every change made with it, so the mirror can read your contacts
but never alter them. An API token will not work here, even a read-only
one — Fastmail's CardDAV turns them away with a 401.

The wizard's **Paste a key** form stores it under the name in the
**Fastmail account** box, `you@fastmail.com contacts` unless you type or
pick another. latchkey
keeps one credential per name per service, and Fastmail Contacts and
Fastmail Calendar share the `fastmail-dav` service, so their two app
passwords need two different names. From a terminal:

```sh
latchkey --account "you@fastmail.com contacts" auth set fastmail-dav -u "you@fastmail.com:$(pbpaste)"
```

and name the same account in the source. The `fastmail` table needs
nothing else; `addressbooks` narrows it to the address books you name.

### Limitations

Everything under [Contacts (CardDAV)](#contacts-carddav) for a CardDAV
server applies; the server is always `https://carddav.fastmail.com/dav/`.

- **The copy holds every Fastmail address book unless `addressbooks`
  names some.** Names are matched exactly against each book's name as
  Fastmail shows it. Narrowing the list later leaves the dropped books'
  contacts in the copy, unchanged, as described above.
- **The creation time is known only for Fastmail.** Fastmail writes a
  `CREATED` line on every card, which becomes the contact's created
  time; other servers and files leave it empty. Cause: the services.

## Google Contacts

`type = "contacts"` — your Google contacts through Google's People API
and latchkey (`google`). Mirrors every contact with its labels and
photo. Rendered the way [Contacts (CardDAV)](#contacts-carddav) says: a
label is a page listing who is in it, and a contact names its labels.

Built into latchkey; one command opens a browser, you sign in and
allow it to read your contacts:

```sh
latchkey auth browser google-people --scopes https://www.googleapis.com/auth/contacts.readonly
```

The first time, latchkey needs an OAuth client to sign in with:
[your own Google OAuth client](email.md#your-own-google-oauth-client).

An empty `google` table copies every contact. `labels = ["Bridge crew"]`
copies only the contacts with one of those labels, named as Google
Contacts shows them. A contact that loses the label leaves the copy, and
so does one whose label you take out of the list; a name no label has is
reported on the source and deletes nothing. After the first sync, each run
asks Google only for what changed since the last, and fetches only the
photos that are new. Two lists Google keeps apart are not mirrored:
**Other contacts** (the addresses Google saved because you wrote to
them) and your organization's directory, since the login latchkey makes
has no permission to read either. A contact of a colleague that you
never saved is in the second.

### Limitations

- **Only the account's own "Contacts" list is mirrored.** Other
  contacts (the addresses Google saved because you wrote to them) and
  the organization's directory are not. Cause: the sign-in latchkey
  makes has no permission to read either. Nothing changes it.
- **`labels` narrows what is kept, not what is asked for.** Every
  contact is listed on every full listing, and those with none of the
  labels are dropped. Changing `labels` makes the next run list everyone
  again. A name that matches no label is a `config:labels:` problem and
  deletes nothing; a run where none matches fails. Cause: the People
  API cannot be asked for one label's contacts.
- **An edit or a deletion arrives on the next sync, sometimes one sync
  late.** Each run asks Google what changed since its last sync token,
  and Google's answer can lag a write by some seconds, so a run right
  after an edit may not see it; the next one does. A merge of two
  contacts arrives as one changed and one deleted. Deletions are
  copied; `when_deleted_upstream` is not offered. Cause: the service's
  API.
- **After seven days without a sync, the next one lists every contact
  again.** Google refuses a sync token older than that. It costs one
  full listing, not missing data. Cause: the service's API.
- **Signing in as another Google account drops the first account's
  contacts** on the next run, since each account has its own address
  book. Cause: Datalib's implementation.
- **Only one photo per contact is kept, at 512 pixels**, and a letter
  Google drew in place of a photo is not kept at all. Cause: Datalib's
  implementation.

## The raw store

The CardDAV, Fastmail and `.vcf` methods keep vCards, in `contacts`
and the tables derived from it, as below. **Google keeps its own
tables**: `google_people`, `google_contact_groups` and `google_photos`,
holding the People API's JSON (§ "Google Contacts" at the end of this
section). Both kinds share `accounts` and `addressbooks`.

Each card is kept as the vCard text the server or the file gave,
unchanged: `payload` is `{"vcard": "<BEGIN:VCARD … END:VCARD>"}`, read
with `json_extract(payload, '$.vcard')`. A `.vcf` file is split into
one row per card. A card's inline photo stays in that text, and is also
decoded into the source's blob store, `blobs.sqlite` beside the store,
under the blake3 hash of its bytes, which `contact_photos` names.

The tables `contact_group_members`, `contact_categories` and `contact_photos` are derived from the cards:
they are rewritten every time their card is written, and removed with
it.

**Which id is which**

| upstream | where it is |
|---|---|
| the server's host, or `local` for files | `accounts.id`, `addressbooks.account_id` |
| an address book's URL path on the server; a file's path under the folder | `addressbooks.href` |
| an address book | `addressbooks.id` = `<account id>!<href>`; `contacts.addressbook_id` |
| a card's `UID` (or, for a `.vcf` card with none, an id made from its name) | `contacts.uid` |
| a card | `contacts.id` = `<addressbook id>#<uid>` |
| a card's URL path on the server; for a file, the file's path, with `#<n>` for its n-th card after the first | `contacts.href`, `listed_dav_resources.href` |
| a card's version on the server (its etag) | `contacts.etag`, `listed_dav_resources.version` |

**There is no "me".** An address book does not say which card is yours.

Every card with its address book's name:

```sql
SELECT c.id, c.display_name, COALESCE(a.display_name, a.href) AS address_book
  FROM contacts c
  LEFT JOIN addressbooks a ON a.id = c.addressbook_id
 ORDER BY address_book, c.display_name;
```

A group's members, with their names where the member's card is held:

```sql
SELECT g.display_name AS grp, m.member, c.display_name AS member_name
  FROM contact_group_members m
  JOIN contacts g ON g.id = m.group_id
  LEFT JOIN contacts c ON c.id = m.member_id
 ORDER BY grp, member_name;
```

Every contact filed under one label (Google's `starred`, here):

```sql
SELECT c.display_name
  FROM contact_categories k
  JOIN contacts c ON c.id = k.contact_id
 WHERE k.category = 'starred';
```

`display_name` is the card's `FN` line as written, with vCard escapes
(`\,`) left in; read the card itself for anything else.

### Is the copy complete?

How to tell whether a `contacts` copy is complete:

1. **Problems.** Any row here means something is missing or failed:

   ```sql
   SELECT scope_key, severity, reason, sample FROM problems ORDER BY scope_key;
   ```

   What the `scope_key` prefixes mean:

   - `listed_dav_resources:<addressbook id>#<href>`: one card is not in the
     copy. `reason` `no_identity` (a warning) is a card with no `UID`,
     which will not be copied until it is edited upstream; `fetch_failed`
     is a card the server listed and did not return, which the next sync
     asks for again.
   - `listing:addressbook <name>`: that address book's sync failed, or
     was stopped short by the server or the 50-page limit; its
     deletions have not been applied.
   - `phase:multiget <name>`: fetching that book's cards stopped after
     repeated failures; the rest are owed.
   - `config:addressbooks:<name>`: a configured name no address book
     has.
   - `listing:vcf <path>`, `files:<path>`, `listing:files`: a
     `.vcf` file that could not be read or parsed, or a folder that could
     not be walked (nothing is deleted on a run with a walk error).

2. **What is still owed** (CardDAV only). A card is owed when the last
   listing named it at a version the store does not hold:

   ```sql
   SELECT r.collection AS addressbook_id, r.href, r.version
     FROM listed_dav_resources r
     LEFT JOIN listed_dav_resources_bookkeeping b ON b.id = r.id
    WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT r.version;
   ```

   And a listing still under way, whose deletions are not applied yet:

   ```sql
   SELECT collection, count(*) AS not_yet_confirmed
     FROM dav_unconfirmed GROUP BY collection;
   ```

   Both empty, with no problems, means the copy matches what the server
   last listed. A card with no `UID` is not owed (it is held, at its
   version, as unusable): only the problems query shows it.

3. **Whether the last run ended well.** The newest `sync_runs` row's
   `status`. A run that failed outright (the server could not be
   reached, discovery failed, every configured name was wrong) commits
   no row, and may leave no problem row either. Read the loop's record
   for it:

   ```sh
   sqlite3 <data_root>/system/supervisor.sqlite \
     "SELECT step, state, last_status, last_failure_kind, last_success_at_utc
        FROM steps WHERE step = '<source id>/ingest'"
   ```

   For `.vcf` files there is no owed record; the problems query and the
   loop's record are the whole answer.

### `accounts`

The server this source mirrors, or `local` for a folder of files. One
row per host; a source whose server changed host keeps the old row.

| column | what it holds |
|---|---|
| `id` | the server's host (`carddav.fastmail.com`), `local` for files, or `google` |
| `server_url` | the configured server URL without a trailing `/`; for `.vcf` files the folder's link: `datalib:file/<path>` for a folder named from the library's root, `file:///…` for an absolute one |
| `principal_href` | the full URL of the account's CardDAV principal that discovery found; for Google, the account's own resource name, `people/<id>`; NULL for files |
| `addressbook_home_set` | the full URL under which the server lists the address books; NULL for files and for Google |
| `login` | for Google, the signed-in account's address; NULL for CardDAV and files |

### `addressbooks`

One row per address book the server lists, including those the
`addressbooks` setting leaves out, or one per `.vcf` file.

| column | what it holds |
|---|---|
| `id` | `<account id>!<href>` |
| `account_id` | the `accounts.id` |
| `href` | the address book's URL path as the server wrote it; for a file, its path under the folder |
| `display_name` | its name as the server shows it; for a file, the file name without `.vcf` |
| `description` | the server's description of it, if any |
| `ctag` | the server's `getctag` version of the whole book, if it sends one |
| `sync_token` | the `sync-collection` token the next sync starts from; NULL means the next sync lists the book whole |

### `contacts`

One row per card.

| column | what it holds |
|---|---|
| `id` | `<addressbook id>#<uid>` |
| `payload` | `{"vcard": "<the card's text>"}` (JSONB) |
| `addressbook_id` | the `addressbooks.id` |
| `uid` | the card's `UID`; for a `.vcf` card without one, an id made from its name, or `<file stem>:<file stem>:<position>` when it has no name either |
| `href` | the card's URL path on the server; for a file, the file's path, with `#<n>` after it for the n-th card after the first |
| `etag` | the server's version of the card; NULL for a file |
| `display_name` | the `FN` line, as written |
| `revision` | the `REV` line, as written |

### `contact_group_members`

One row per member a group card names.

| column | what it holds |
|---|---|
| `id` | `<group id>#<member>` |
| `group_id` | the `contacts.id` of the group's card |
| `addressbook_id` | the `addressbooks.id` |
| `member` | the member as the card writes it: `urn:uuid:<UID>`, a bare UID, or another URI such as `mailto:` |
| `member_id` | the `contacts.id` a member named by UID would have, whether or not that row exists; NULL for a member named any other way |

### `contact_categories`

One row per name in a card's `CATEGORIES`.

| column | what it holds |
|---|---|
| `id` | `<contact id>#<category>` |
| `contact_id` | the `contacts.id` |
| `addressbook_id` | the `addressbooks.id` |
| `category` | the name as the card writes it (`myContacts`, `starred`, or one the person made) |

### `contact_photos`

One row per card with an inline photo: where its bytes are in the
source's blob store.

| column | what it holds |
|---|---|
| `id` | `<contact id>#<card>` |
| `owner_id` | the `contacts.id` |
| `name` | which card in that row's text, counting from 0: a server's object may hold several |
| `blake3` | the hash of the decoded photo, its key in `blobs.sqlite` |

### `listed_dav_resources`

What a CardDAV listing named: one row per card on the server, with the
version it was listed at. A card listed here and not held at that
version is still owed. Empty for files.

| column | what it holds |
|---|---|
| `id` | `<addressbook id>#<href>` |
| `collection` | the `addressbooks.id` |
| `href` | the card's URL path |
| `version` | the etag the listing named |

### `dav_unconfirmed`

Cards a whole listing that stopped part way had not reached yet. Nothing
is deleted for being missing from a listing until a run carries the
listing to its end.

| column | what it holds |
|---|---|
| `collection` | the `addressbooks.id` |
| `href` | the card's URL path |

### Google Contacts

A Google source's one address book is `google!people/<id>/connections`,
named "Contacts". A contact is kept as the People API's `Person`
resource, verbatim but for its `memberships`, which are sorted; its
`etag`s, each source's `updateTime` and each photo's `url` are in the
sidecar's `volatile_payload`. A contact's labels are its
`memberships`: read them with
`json_extract(value, '$.contactGroupMembership.contactGroupResourceName')`
over `json_each(payload, '$.memberships')`. The account itself is not a
contact: "me" is `accounts.login` and `accounts.principal_href`, never a
`google_people` row.

Every contact with the names of its labels:

```sql
SELECT p.display_name, g.name AS label
  FROM google_people p,
       json_each(p.payload, '$.memberships') m
  JOIN google_contact_groups g
    ON g.addressbook_id = p.addressbook_id
   AND g.resource_name = json_extract(m.value, '$.contactGroupMembership.contactGroupResourceName')
 ORDER BY label, p.display_name;
```

**Is a Google copy complete?** It keeps no owed-record bookkeeping for
contacts: each run lists what changed since its sync token, or everyone
when it has none. A `listing:contacts` problem means the last listing
was cut off and the token did not move; a `config:labels:` problem is a
label name that matches no label. A photo still owed is a row with no
bytes:

```sql
SELECT p.display_name, ph.name
  FROM google_photos ph JOIN google_people p ON p.id = ph.owner_id
 WHERE ph.blake3 IS NULL;
```

### `google_people`

One row per contact in the account's "Contacts" list.

| column | what it holds |
|---|---|
| `id` | `<address book id>#people/<id>` |
| `payload` | the People API's `Person`, with its `memberships` sorted |
| `addressbook_id` | the `addressbooks.id` |
| `resource_name` | Google's resource name, `people/<id>` |
| `display_name` | the `displayName` of the contact's primary name, where it has one |

### `google_contact_groups`

One row per label, and per one of Google's own groups (`myContacts`,
`starred`), which are always kept. Who is in one is each contact's
`memberships`.

| column | what it holds |
|---|---|
| `id` | `<address book id>#contactGroups/<id>` |
| `payload` | the People API's `ContactGroup` |
| `addressbook_id` | the `addressbooks.id` |
| `resource_name` | Google's resource name, `contactGroups/<id>` |
| `name` | the label's name as Google Contacts shows it |

### `google_photos`

One row per contact that has a photo of its own: the one photo Google
lists first for it. The letters Google draws for a contact with no
photo are not kept. The bytes are in `blobs.sqlite`, under
`blake3`; the link they came from is the sidecar's `held_version`.

| column | what it holds |
|---|---|
| `id` | `<contact's id>#<source>`, the source being `PROFILE/<id>` or `CONTACT/<id>` |
| `owner_id` | the `google_people.id` |
| `name` | where Google has the photo from: `PROFILE/<id>` or `CONTACT/<id>` |
| `blake3` | the hash of its bytes in `blobs.sqlite`; NULL until fetched |
