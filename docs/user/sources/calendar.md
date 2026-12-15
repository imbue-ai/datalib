# Calendars (`calendar`)

## Calendar (CalDAV)

`type = "calendar"` — any CalDAV server, such as iCloud or Nextcloud
(`caldav`), **or** a folder of `.ics` files (`ics`). Mirrors your
events. Calendly, Fastmail and Google have sections of their own:
[Calendly](#calendly), [Fastmail Calendar](#fastmail-calendar),
[Google Calendar](#google-calendar).

Every event becomes a page and a node, dated by when it
happens, whichever way the calendar was reached. A recurring event is
one page that says how it repeats, which dates were cancelled, and
which were moved or edited; each moved or edited date gets a page of
its own, linked both ways with the series. The dates a series simply
repeats on are not pages: there can be infinitely many of them, and
the rule on the series page is what they are. To ask what is on the
calendar on given days, the `render_occurrences` step lists every
occurrence of every event, from the first to 400 days after its last
run (its `days_ahead`), one row each, the way Google's own calendar
lists them. Give it a `days_back` to list only that many days of the
past.

- **A CalDAV server.** Put it in `caldav.server_url` — the host alone
  is usually enough, since discovery tries `/.well-known/caldav`. The
  login is latchkey's: register a service for the server's host
  (`latchkey services register`), then give it an app password with
  `latchkey auth set`.
- **`.ics` files.** Point `ics.path` at a folder of them — Google
  Takeout's `Calendar/` is one. Each file is one calendar. No
  credentials.

A `calendars` list of names narrows a server to those calendars; leave
it out for all of them. Adding a calendar to the list later downloads
it whole. `since` and `until` narrow it to a stretch of days: only
events with some part in it, and only the changed dates of a series
that fall in it. Each is a day (`"2026-09-01"`) or an offset from the
day of the sync (`since = "-2d"`, `until = "+21d"`), which moves with
it. A windowed calendar is listed whole every run, and an event the
window no longer reaches leaves the mirror.

**To sync a calendar often, leave the window out.** Neither Google nor
CalDAV can pick a listing up where the last one stopped once it is
bounded by dates, so a window costs the whole listing every run; a
busy calendar takes seconds and several requests each time. Without
`since` and `until`, a run after the first asks only for what changed.
To see just the days around now, select them from the
`render_occurrences` step's table by `start_utc` and `end_utc`, rather
than windowing the download.

### Limitations

Every way in (CalDAV, `.ics`, Fastmail, Google, Calendly):

- **A date a series simply repeats on has no page and no node of its own.** Only one-off events, series and moved or edited dates are documents; a cancelled date is a line on its series' page. This is Datalib's design, so a series with no end does not produce infinitely many pages. To ask what is on given days, read the `render_occurrences` step's `occurrences` table, which covers the entire past, unless its `days_back` says otherwise, and 400 days after its last run, unless its `days_ahead` does.
- **The occurrences table can be days or weeks old.** The `render_occurrences` step only runs when the download stored something new, so on a calendar where nothing changed its last day stays where the last change left it. This is how Datalib's step runner decides what to run. Nothing changes it except a change upstream or a reset of the step; read `occurrences_window` before trusting a missing date.
- **Some repeat rules are not expanded into dates.** A rule that repeats hourly, by the minute or by the second, or uses `BYWEEKNO`, is refused by Datalib's own rule reader; so is an event whose time zone name is not in the IANA database, a Windows name or a bare offset (Outlook's `Customized Time Zone`, for example). Such an event is in the `unlisted` table of the occurrences store and in its `problems`, and nothing is guessed. Its page still shows the rule and the wall-clock time, but its node has no start. This is a limitation of Datalib's implementation; nothing in the config changes it.
- **A deleted event leaves the copy at the next run.** There is no `when_deleted_upstream` for calendars; the old version stays only in the store's history. Nothing changes this.
- **`since` and `until` are whole days in UTC, not in your own zone.** `since = "2026-09-01"` starts at `2026-09-01T00:00:00Z`, and `until` ends at midnight UTC after the day named. This is Datalib's implementation. An event late in the evening in a zone west of UTC can fall on the other side of the line.
- **A window costs a whole listing every run, and drops what slides out of it.** Neither Google nor CalDAV can resume a listing bounded by dates (Google refuses `syncToken` beside `timeMin`/`timeMax`, and `sync-collection` has no time bound), so a windowed calendar is listed whole each run. Whatever that listing does not name is deleted from the copy, including an event that only moved out of a relative window (`since = "-30d"`). Leave `since` and `until` out to keep everything and get incremental runs.
- **Within a window, a series keeps only the moved or edited dates inside the window.** Its other changed dates are not stored. This is how Google's `timeMin`/`timeMax` and CalDAV's `limit-recurrence-set` answer. Leave the window out to keep them all.
- **A calendar you take out of `calendars` stays in the copy, frozen.** It is no longer downloaded, so edits and deletions to it are not seen, but its stored events keep rendering and showing in search. Only a calendar the account no longer lists at all is deleted. This is an accidental limitation of Datalib's implementation. To drop it, reset the source (`datalib-pipeline reset <data_root> <step>`).
- **A calendar named in `calendars` that the account does not have is skipped**, with a `config:calendars:<name>` problem; if none of the names match, the run fails. This is Datalib's implementation; names match case-insensitively, or by id.

CalDAV servers (iCloud, Nextcloud, and any other):

- **By default every event calendar in your calendar home is mirrored**; a list that holds only tasks is skipped, and so are the scheduling Inbox and Outbox. Calendars shared into another home are reached only if the server lists them in yours. This is Datalib's implementation: it lists the collections of the one `calendar-home-set` the principal names and keeps those whose `supported-calendar-component-set` includes `VEVENT` (or names none).
- **Tasks, journals and other non-event objects are not stored.** An object with no `VEVENT` that has a `UID` is held at its version with a `no_identity` warning on its `listed_dav_resources:` row, and not asked for again until it changes. This is Datalib's implementation.
- **A server without `sync-collection` (RFC 6578) cannot be mirrored unless you set a window.** Without a window the calendar fails with a `listing:calendar <name>` problem; there is no second way to list it. This is Datalib's implementation.
- **On a very large calendar a first sync can take more than one run.** A run follows at most 50 truncated `sync-collection` replies and then stops; the next run carries on from there. Objects the listing named without their data are fetched 100 at a time, and three failed `multiget` requests in a row leave the rest for the next run. These limits are Datalib's implementation; nothing in the config changes them.
- **A deletion is applied only once a whole listing finishes.** When a listing stops part way (`listing:calendar <name>`), nothing it did not reach is deleted until a later run carries it to its end, so an event deleted upstream can stay for a run or more. This is deliberate in Datalib's implementation.
- **Edits are seen at the next run** through the calendar's sync token; a refused or expired token makes that run list the calendar whole.

`.ics` files (`ics.path`):

- **Only files whose name ends in `.ics` are read**, in the folder and every folder under it; each file is one calendar. This is Datalib's implementation.
- **There is no window.** `since` and `until` are not accepted for `ics`; every event in the file is kept.
- **An event with no `UID` is not stored**, and the file gets a `file:` problem saying how many were left out; a file in which no event has a `UID` is refused whole. This is Datalib's implementation: without a `UID` an event cannot be matched to itself from one read to the next.
- **A file that is not UTF-8, has no `BEGIN:VCALENDAR`, or is cut off before its `END:VCALENDAR` is refused**, with a `listing:ics <file>` problem. What an earlier read of it stored is kept, and the next run tries again. This is Datalib's implementation.
- **Only events are read.** A `VTODO` or `VJOURNAL` in the file is ignored. This is Datalib's implementation.
- **Deleting a file deletes its calendar from the copy**, and an event missing from a re-read file is deleted too, since each file is taken as the whole of its calendar.
- **The copy changes only when the file does.** An export is a snapshot; the copy is as old as the newest file you put in the folder.

### Reading the copy

One rendered document per event: a one-off event (grid `kind`
`Event`), a recurring series (`Recurring Event`, its page saying how it
repeats and which dates were cancelled), or one moved or edited date of
a series (`Changed Occurrence`, linked both ways with its series).
Unchanged dates of a series are never documents. An event's `created_at`
and `touched_at` are when the event happens (its start), not when it
was added or edited; `modified_at` is always empty.

For "what is on my calendar on these days", read the
`render_occurrences` step's store,
`<data_root>/<group id>/render_occurrences/occurrences.doltlite_db`:
one row per date in `occurrences`, covering the days in
`occurrences_window`. Sort and compare on `start_utc` and `end_utc`,
never on `start_time`, which is in the event's own zone.

The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`.
Events are in `google_events` (Google), `ics_objects` (CalDAV,
Fastmail and `.ics` files) or `calendly_events` with
`calendly_invitees` (Calendly), and every one of them joins to
`calendars` by `calendar_id`. A Google changed date is its own row
naming its series in `recurring_event_id`; an `ics_objects` row holds
a series and all its changed dates in one iCalendar text.

Whose calendar this is: `accounts.login` (the CalDAV user's address,
Google's primary calendar id, the Calendly user's address). In a Google
payload, the attendee or organizer with `"self": true` is the
signed-in person; in Calendly, the host whose `user` equals
`accounts.principal_href`.

## Calendly

`type = "calendar"` — Calendly's API through latchkey (`calendly`).
Mirrors the meetings people book with you: each one with its hosts,
its invitees and guests, and what every invitee answered on the
booking form. Cancelled meetings are kept, marked cancelled, with who
cancelled and why. Rendered the way [Calendar (CalDAV)](#calendar-caldav)
says, one page per meeting.

Built into latchkey, with no browser sign-in. In Calendly, make a
personal access token (**Integrations** → **API & Webhooks** →
**Personal Access Tokens**) with the `users:read` and
`scheduled_events:read` scopes, copy it, and store it:

```sh
latchkey auth set calendly -H "Authorization: Bearer $(pbpaste)"
```

The `calendly` table needs nothing else. `since` and `until` narrow it
to the meetings that start in that stretch of days, each a day or an
offset from the day of the sync as for [Calendar (CalDAV)](#calendar-caldav);
a meeting that leaves it is dropped from the copy. Every sync
lists the meetings whole, and reads a meeting's invitees again only
when the meeting has changed.

This source was built from Calendly's API reference and has not yet been
run against a real account. If something comes out wrong, please file
an issue.

### Limitations

- **This source has never been run against a real Calendly account.** It was written from Calendly's published API reference, and its test data is made up in that shape. Expect surprises; please file an issue.
- **Only meetings booked with you are mirrored**: the scheduled events Calendly's `GET /scheduled_events?user=<you>` lists for the signed-in user, cancelled ones included (marked `canceled`). Meetings of other people in your Calendly organization are not. This is Calendly's API rule for that filter. There is no `calendars` option.
- **`since` and `until` bound by start time only**: a meeting is kept when it starts within the window, in UTC days. A meeting that leaves the window is deleted from the copy. This is Calendly's `min_start_time`/`max_start_time` filter.
- **Every run lists every meeting in range again**, about one request per 100 meetings. Calendly offers no change token and no "updated since" filter.
- **The first sync costs one more request per meeting**, for its invitees, one at a time. Calendly allows 500 requests a minute on a paid plan and 50 on the free one (from Calendly's reference, not measured), so a free account with thousands of meetings takes the better part of an hour or more. A `429` is waited out for the seconds Calendly names in `X-RateLimit-Reset`.
- **A change to an invitee alone (a no-show mark, a reconfirmation) may never be seen.** A meeting's invitees are read again only when the meeting's own listing entry changes. Whether Calendly changes the entry for such an edit is not known. This is Datalib's implementation, chosen to keep runs cheap; nothing in the config changes it.
- **A meeting whose invitees would not come shows no invitees and no booking answers** until a later run fetches them; it stays owed, with a `calendly_invitees:<id>` problem. Ten failures in a row end the invitee fetching for that run (a `phase:invitees` problem).
- **A meeting's video link may disappear from the copy.** Calendly's reference says conference details are removed six months after a meeting, and the copy stores each meeting as the listing sends it. Not checked against a live account.
- **Who organized a meeting is not Calendly's order.** Hosts are sorted by user, so the page names you as organizer when you host, else the first host in that order. This is Datalib's implementation.
- **A token for a different Calendly user replaces the copy**: the first user's meetings are deleted at the next run.

## Fastmail Calendar

`type = "calendar"` — Fastmail's calendars over CalDAV, through latchkey
(`fastmail`). Rendered the way [Calendar (CalDAV)](#calendar-caldav) says.

Fastmail's CalDAV login is built into latchkey as `fastmail-dav`, and
takes an app password (Settings → Privacy & Security → Integrations →
App passwords) — not the OAuth login the mail source uses. Set its
Access to **Calendars (CalDAV)** and tick **Read-only access**, so
Fastmail refuses any change made with it. The combined "DAV
(CardDAV/CalDAV/WebDAV)" access has no read-only option, so a read-only
setup takes one app password for calendars and another for
[contacts](contacts.md#fastmail-contacts), each stored under its own account name.
The wizard asks for it itself (**Paste a key**: your address and
the app password, stored as `you@fastmail.com calendar`); from a
terminal it is:

```sh
latchkey --account "you@fastmail.com calendar" auth set fastmail-dav -u "you@fastmail.com:$(pbpaste)"
```

and name the same account in the source. The `fastmail` table needs
nothing else; `calendars` narrows it to the calendars you name.

### Limitations

Everything under [Calendar (CalDAV)](#calendar-caldav) applies: Fastmail is
reached over CalDAV at `https://caldav.fastmail.com/dav/`.

- **By default every Fastmail event calendar is mirrored**, without its scheduling Inbox and Outbox. `calendars` narrows it; `since` and `until` are accepted here too, at the cost described under Calendar (CalDAV).
- **A cancelled date of a series is an `EXDATE` on the series, not a cancelled event.** Fastmail writes no `STATUS` on its events (measured on about 5,200 objects), so the copy can say a date is off but not that it was cancelled rather than deleted.
- **Events made in Google keep Google's HTML in their description** (measured on a calendar shared from Google). The page turns it into text; the raw store keeps the HTML.

## Google Calendar

`type = "calendar"` — the Google Calendar API through latchkey
(`google`). Mirrors every calendar on the account's list, subscribed
ones included. Rendered the way [Calendar (CalDAV)](#calendar-caldav) says.

Built into latchkey; one command opens a browser, you sign in and
allow it to read your calendars:

```sh
latchkey auth browser google-calendar --scopes https://www.googleapis.com/auth/calendar.readonly
```

The first time, latchkey needs an OAuth client to sign in with:
[your own Google OAuth client](email.md#your-own-google-oauth-client).

The `google` table needs nothing else; `calendars` narrows it to the
calendars you name, and `since` and `until` to a stretch of days, at
the cost [Calendar (CalDAV)](#calendar-caldav) describes. Behind a latchkey gateway, its permissions have to
allow reading the calendar list (`/users/me/calendarList`) as well as
the events: every sync reads the list first.

### Limitations

Everything under [Calendar (CalDAV)](#calendar-caldav) that applies to every way in applies here too.

- **By default every calendar on the account's calendar list is mirrored**, including subscribed ones and ones you hid in Google Calendar. Datalib asks for `/users/me/calendarList?showHidden=true`. `calendars` narrows it.
- **A calendar you remove from your Google calendar list is deleted from the copy** at the next run, with all its events. Datalib reads the calendar list every run, and treats a calendar that is no longer on it as gone.
- **A cancelled one-off event or a deleted series leaves the copy.** A moved or edited date of a deleted series stays if Google still lists it as confirmed, as it then still shows on your calendar. A cancelled single date of a series is kept, marked `cancelled`, since that is how the series says the date is off. This follows Google's `showDeleted=true` listing.
- **A series that never ends lists at most 730 dates in the occurrences table.** Google's own expanded listing stops there, and Datalib does the same, so a daily meeting begun in 2020 has no dates after mid-2022 in `occurrences`. A CalDAV or `.ics` series has no such limit.
- **Attachments are links, not files.** An event's attached Drive files are recorded as Google sends them (title and link); the files themselves are not downloaded. This is Google's event resource.
- **When Google expires the sync token, that run lists the calendar whole** (a `410`), and anything the new listing does not name is deleted.
- **An event Google lists without an id cannot be stored**, and while one is in the listing nothing is deleted from that calendar, its sync token stays where it was, and a `listing:calendar <name>` problem says so; the next run asks again. None was seen in about 7,500 events; this is Datalib's implementation.

## The raw store

Each way in keeps what its service sends. Google Calendar's events are
Google's JSON, one row per event resource, in `google_events`. CalDAV
servers (Fastmail, iCloud) and `.ics` files keep iCalendar text, one
object per event `UID`, in `ics_objects`. Calendly keeps its JSON, one
row per scheduled event in `calendly_events` and that event's invitees
beside it in `calendly_invitees`.

**A repeating event is one row, not one per date.** Google is asked
with `singleEvents=false`, so a series is one resource with its
`recurrence` rules, and an occurrence that was moved or changed is a
row of its own naming the series in `recurring_event_id`. A cancelled
occurrence is kept, with `status` `cancelled`: it is how the series
says that date is off. A cancelled one-off event or series is deleted
from the mirror, and a cancelled series takes its cancelled occurrences
with it. An occurrence Google still calls `confirmed` (or `tentative`)
stays: it still shows on the calendar, and its `recurring_event_id` then
names a series that has no row. An `ics_objects` row holds a series and
its changed occurrences together, as CalDAV stores them.
For one row per date, read the `render_occurrences` step's store
instead (§ "A calendar's occurrences" below).

**Google's `etag` and `updated` are not in `payload`.** Google moves
them on hundreds of events at once with nothing else changed, so they
are in `google_events_bookkeeping.volatile_payload` (a row an older
build wrote may still carry them in `payload`).

When the source sets `since` or `until`, only events with an
occurrence in that window are mirrored; ask the service for the rest.
The window is whole UTC days. Calendly keeps a meeting only when it
starts in the window; `.ics` files take no window.
A windowed calendar is listed whole every run, and an event the window
has moved past is **dropped** from the mirror, so a relative window
(`since = "-30d"`) keeps only what is inside it now.

### Is the copy complete?

Open the raw store with
`datalib-doltlite -readonly <data_root>/<group id>/ingest/entities.doltlite_db "<sql>"`.

1. **Problems.** Every row means something is missing or stale:

   ```sql
   SELECT severity, scope_key, reason, sample FROM problems ORDER BY scope_key
   ```

   What the `scope_key` prefixes mean for a calendar:

   - `listing:calendar <name>`: that calendar's listing failed, or
     stopped part way, so it may lack recent changes and nothing it did
     not reach was deleted.
   - `listing:calendars` (Google): the calendar list held a calendar
     with no id, so no calendar was deleted this run.
   - `listing:meetings` (Calendly): the meeting listing failed part
     way; nothing was dropped.
   - `listing:ics <file>`, `listing:files`, `files:<file>`
     (`.ics`): a file could not be read or walked; its calendar is as
     the last good read left it.
   - `ingested_files:calendar/ics:<file>` (`.ics`): events with no `UID` were
     left out of that file.
   - `phase:multiget <calendar>` (CalDAV), `phase:invitees` (Calendly):
     the fetching gave up for this run; the rest is still owed.
   - `listed_dav_resources:<calendar id>#<href>` (CalDAV): one object that
     would not come (`error`), or came with no event `UID` (`warning`,
     `no_identity`; it will not be asked for again until it changes).
   - `calendly_invitees:<event id>` (Calendly): that meeting's invitees
     would not come.
   - `config:calendars:<name>`: a calendar named in `calendars` that
     the account does not have.

   The occurrences store
   (`<group id>/render_occurrences/occurrences.doltlite_db`) has a
   `problems` table of its own, one row per event in `unlisted`.

2. **What is still owed.**

   CalDAV and Fastmail: objects a listing named and the store does not
   hold at that version.

   ```sql
   SELECT r.collection, r.href, r.version, b.held_version, b.last_error
     FROM listed_dav_resources r
     LEFT JOIN listed_dav_resources_bookkeeping b ON b.id = r.id
    WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT r.version
   ```

   A whole listing that has not reached its end yet, so deletions are
   still pending:

   ```sql
   SELECT collection, count(*) AS not_reached FROM dav_unconfirmed GROUP BY collection
   ```

   Calendly: meetings whose invitees are not held for the meeting as
   last listed.

   ```sql
   SELECT e.id, e.start_time, b.last_error
     FROM calendly_events e
     LEFT JOIN calendly_invitees_bookkeeping b ON b.id = e.id
    WHERE e.listing_hash IS NOT NULL
      AND (b.fetched_at_utc IS NULL OR b.held_version IS NOT e.listing_hash)
   ```

   Google and `.ics` keep no owed records: a Google listing carries
   whole events, and a file is read whole. For Google, a calendar with
   no window whose `sync_token` is NULL after a run has never finished
   a whole listing:

   ```sql
   SELECT id, display_name FROM calendars WHERE account_id = 'google' AND sync_token IS NULL
   ```

   (This also lists calendars left out by `calendars`, and every
   calendar when the source sets `since` or `until`.)

3. **The newest run.** For every method:

   ```sql
   SELECT run_id, started_at_utc, finished_at_utc, status, summary
     FROM sync_runs ORDER BY run_id DESC LIMIT 1
   ```

   `ok` means the run went through everything it set out to, though
   a listing that failed along the way shows only in `problems`;
   `partial`, `error` or `interrupted` means it did not.

### `accounts`

The login this source mirrors. One row.

| column | what it holds |
|---|---|
| `id` | `google` for Google, `calendly` for Calendly, `ics` for files, the server's host for CalDAV |
| `method` | `google`, `calendly`, `caldav` or `ics` |
| `server_url` | the CalDAV server's URL; Calendly's API; for Google `https://www.googleapis.com/calendar/v3`; for `.ics` the folder's link: `datalib:file/<path>` for a folder named from the library's root, `file:///…` for an absolute one |
| `principal_href` | the CalDAV principal it found; the Calendly user's URI |
| `login` | whose calendars these are: for CalDAV the first `mailto:` address the principal lists, else the last part of its URL; Google's primary calendar id (the account's address); the Calendly user's address; NULL for `.ics` |

### `calendars`

One row per calendar the account lists.

| column | what it holds |
|---|---|
| `id` | Google's calendar id; for CalDAV the last segment of the calendar's URL; for Calendly the user's id (one calendar per user); for a file, its path under the folder without `.ics` |
| `account_id` | the `accounts.id` |
| `href` | the calendar's URL on a CalDAV server; the user's URI for Calendly; the file's path under the folder for `.ics`; NULL for Google |
| `display_name` | its name: for Google your own name for it when you gave one, else its `summary`; for a file its `X-WR-CALNAME`, else the file's name; always `Calendly` for Calendly |
| `description` | its description; for Calendly the user's scheduling page URL |
| `color` | its color |
| `time_zone` | the zone a floating time on it is in, where the service says: a file's `X-WR-TIMEZONE`, the Calendly user's `timezone` |
| `sync_token` | the token the next incremental listing starts from; NULL when the calendar is listed whole each run, for every `.ics` and Calendly calendar, and for a Google calendar whose first whole listing has not finished |

### `google_events`

One row per Google event resource.

| column | what it holds |
|---|---|
| `id` | `<calendar id>#<event id>` |
| `payload` | Google's event resource, without `etag` and `updated` |
| `calendar_id` | the `calendars.id` |
| `event_id` | Google's event id |
| `recurring_event_id` | for a changed or cancelled occurrence, the series' event id; the series has no row when it was cancelled, or when you were invited to the one occurrence |
| `status` | `confirmed`, `tentative` or `cancelled` |

### `calendly_events`

One row per Calendly scheduled event, cancelled ones included. Every
sync lists them whole, and one the listing no longer names is dropped.

| column | what it holds |
|---|---|
| `id` | `<calendar id>#<event id>`, the event id being the last segment of its `uri` |
| `payload` | Calendly's event resource, with `event_memberships` and `event_guests` sorted |
| `calendar_id` | the `calendars.id` |
| `start_time` | when it starts, as Calendly wrote it (UTC) |
| `status` | `active` or `canceled` |
| `listing_hash` | the blake3 of `payload`: the version its invitees were fetched for |

### `calendly_invitees`

The invitees of one scheduled event, with their answers to the booking
form. Read again when the event's `listing_hash` moves, or when the
last try failed: the version held is
`calendly_invitees_bookkeeping.held_version`. `payload` is NULL for a
meeting whose invitees have never been fetched.

| column | what it holds |
|---|---|
| `id` | the `calendly_events.id` |
| `payload` | `{"invitees": [...]}`, Calendly's invitee resources in booking order |

### `ics_objects`

One iCalendar object per event `UID`.

| column | what it holds |
|---|---|
| `id` | `<calendar id>#<UID>` |
| `payload` | `{"ics": "<the VCALENDAR text>"}` |
| `calendar_id` | the `calendars.id` |
| `uid` | the event's `UID` |
| `href` | where the object lives on the CalDAV server; NULL for a file's event |
| `etag` | the server's version of the object |

### `listed_dav_resources`

What a CalDAV listing named: one row per object, with the version it
was listed at. An object is owed when `listed_dav_resources_bookkeeping` has
no landed fetch of it, or holds it at a different `held_version` than
this row's `version`. An object with no event `UID` has no `ics_objects`
row and is not owed: it is held at its etag, with a `no_identity`
warning in `problems`.

| column | what it holds |
|---|---|
| `id` | `<calendar id>#<href>` |
| `collection` | the `calendars.id` |
| `href` | the object's URL path |
| `version` | the etag the listing named |

### `dav_unconfirmed`

Objects a listing that stopped part way had not reached yet. Nothing is
deleted for being missing from a listing until a run carries the
listing to its end.

| column | what it holds |
|---|---|
| `collection` | the `calendars.id` |
| `href` | the object's URL path |
