# calendar-common — one layout for every calendar

A calendar provider reads what its upstream sent into an `Event`; this
crate turns an event, with its calendars and its series or occurrences
beside it, into one node (`EventDocument::node`): its row, its facts and the
`edges` that link it to its relatives. `Event`, and the page drawn from
those facts when someone reads it, are in `datalib_etl_render::event`. The one provider is `calendar`, which has five ways in — Google's API,
Fastmail over CalDAV, any other CalDAV server, Calendly's API and
`.ics` files — and three raw shapes (iCalendar text, Google's JSON and
Calendly's JSON). All three are read into the one `Event`, so it reads the same
whichever way it arrived.

An event booked through a form (Calendly) also carries what each guest
answered on it, `GuestAnswers`: a "Booking answers" section in the
document, one heading per guest, and the answers in the event's own text.

## One document per what, exactly

| What upstream has | Documents | `kind` |
|---|---|---|
| A one-off event | one | `Event` |
| A recurring series (`RRULE`, Google's `recurrence`) | one, saying how it repeats | `Recurring Event` |
| An occurrence of a series that was moved or edited (`RECURRENCE-ID`, Google's `recurringEventId`) | one, linked both ways with its series | `Changed Occurrence` |
| An occurrence that was cancelled (`EXDATE`, a cancelled override) | none — a line on the series page | — |
| An occurrence the rule produces and nobody touched | none | — |

**Unchanged occurrences are never documents.** A weekly meeting with
no end date has infinitely many, and even a bounded window ("the next
year") would make the render depend on *today*: the same raw store would
render differently tomorrow, re-render every series every day, and fail
the fixture's check that the same store renders to the same bytes. The
rule on the series page is the whole truth about them. Listing them is
the `render_occurrences` step's job, in a store of its own that does depend on today
(`calendar_render/src/occurrences/README.md`); `occurrences.rs` here
runs a series forward and `recur.rs` follows its `RRULE`, refusing by
name a part it does not follow (`BYWEEKNO`, a sub-daily `FREQ`).

**The rule arithmetic is ours, not a library's.** Stalwart's `calcard` does
it, but its last permissively licensed release (0.3.14) cannot be built
without `chrono-tz`, whose stale zone data `deny.toml` bans, and its
successor is under the AGPL. Swapping the engine is a change to `recur.rs`
alone.

**A changed occurrence is a document** because it carries information
the rule does not: a new time, a new room, a different agenda, different
attendees. It links to its series (`Series: <title>`) and the series to
it (`Changed: <date>`) through `edges`. An occurrence of a series the store does not hold — an invitation
to one date of someone else's meeting — stands alone and says so.

**Where a row sits** (`docs/dev/datalib_nodes.md` §"`parent_uuid`…"). The
calendar is a place, keyed by upstream's id for it (a CalDAV collection, a
Google calendar id), which a rename keeps, and each event is a document
under it. Every calendar the account lists is emitted once
(`calendar_node`), empty or not. A changed occurrence sits in the calendar
beside its series: the links between the two are `Link` edges, not parents.

**Who is invited** is on the event's row, by address, or by name where
the invite gives no address, whatever they answered. So `with:` finds a
meeting by its guests, not only by its organizer. A room is no guest.

**One event on several calendars is one document**, in the first of them
by id and filed under the rest, saying what another calendar's copy has
different. **An occurrence with no title of its own goes by its series'.**

## An event's dates

`created_at` is **when the event happens**: the start's instant, for a
series its first occurrence's, for a changed occurrence its new start.
`touched_at` is the same, so a search sorts and filters events by when they
happen. The edit stamp would be a poor stand-in, since Google re-stamps
every changed occurrence of a series when the series is edited.

`modified_at` is **null**. The index holds every document to
`created_at_utc <= modified_at_utc` (`ingested_tng_test` checks it), and an
event is nearly always last edited *before* it happens. When it was added
(`CREATED`) and last changed (`LAST-MODIFIED`) are in the document
instead. Google's `updated` is not: Google moves it hundreds of events at
a time with nothing else changed, so it is kept where no diff sees it, and
a document that showed it would go stale.

The id is deliberately **not** stamped with that start (`datalib_id`'s
leading bits): rescheduling a meeting must not re-key it and orphan the
links to it. A one-off event that later gains an `RRULE` keeps its
id too — both are the upstream kind `event`.

## Time zones

`EventTime` keeps a time the way its source wrote it and resolves the
instant only when asked (`etl/render/src/event/when.rs`):

- A `TZID` is looked up through `datalib_time::NamedZone::get`, which
  reads the IANA time zone database bundled into the binary
  (`jiff-tzdb`) and never the host's. A mac, a Linux container with no
  `/usr/share/zoneinfo` and Windows then agree, and the rules are as
  current as the `jiff-tzdb` in `Cargo.lock`. When IANA moves a zone's
  clocks (British Columbia kept -07:00 from November 2026), run
  `cargo update -p jiff-tzdb` in `datalib/backend` and build, which
  repins `MODULE.bazel.lock`. The same lookup takes a Windows zone name,
  which Outlook and Exchange write (`Pacific Standard Time`), and a bare
  offset (`GMT-0700`, whose `VTIMEZONE` is that offset all year). Any
  other name — Outlook's `Customized Time Zone`, a typo — is not
  guessed, and the `VTIMEZONE` beside it is not read: the start is
  nulled on the node and a problem under it says why; the page still
  shows the wall-clock time and the name.
- A floating time (no zone) is read in the calendar's own zone, else as
  UTC with a problem under the event recording the guess.
- An all-day date is its midnight UTC. `after:2026-09-13` then finds an
  event on the 13th whatever zone the reader is in.
- A time in a spring-forward gap moves past the gap (RFC 5545 §3.3.5).

## Repeat rules in words

`rrule::describe` (`etl/render/src/event/rrule.rs`) writes the sentence the
page and the event's own text carry: `FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=…` is "Weekly on Monday and
Thursday, until Thu 31 Dec 2026", with `UNTIL` shown as the date it
falls on in the series' own zone. The shapes it reads are the ones a
real Fastmail account held (see the test); anything it cannot phrase is
appended verbatim, and the raw rule is always on the page beside it.
