# calendar-common — one layout for every calendar

A calendar provider turns what its upstream sent into
`NormalizedEvent`s; this crate turns each one into a markdown page, a
`datalib_nodes` row and the `edges` that link it to its relatives. The one
provider is `calendar`, which has five ways in — Google's API,
Fastmail over CalDAV, any other CalDAV server, Calendly's API and
`.ics` files — and three raw shapes (iCalendar text, Google's JSON and
Calendly's JSON). All three normalize here, so an event reads the same
whichever way it arrived.

An event booked through a form (Calendly) also carries what each guest
answered on it, `GuestAnswers`: a "Booking answers" section on the
page, one heading per guest, and the answers in the grid's search
text. Every other event has none and renders without the section.

## One document per what, exactly

| What upstream has | Documents | Grid `kind` |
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

**The rule arithmetic is ours, not a library's.** Stalwart's `calcard`
was tried and dropped: the last permissively licensed release (0.3.14,
its repository since archived) cannot be built without `chrono-tz`,
whose stale zone data `deny.toml` bans, and its successor lives in
Stalwart's server under the AGPL. Whether it will be published
permissively again is asked
[on Stalwart's support portal](https://support.stalw.art/t/calcard-will-it-be-published-to-crates-io-under-a-permissive-license-again/2054);
swapping the engine is a change to `recur.rs` alone.

**A changed occurrence is a document** because it carries information
the rule does not: a new time, a new room, a different agenda, different
attendees. It links to its series (`Series: <title>`) and the series to
it (`Changed: <date>`) through `edges`, so the preview pane walks either
way. An occurrence of a series the store does not hold — an invitation
to one date of someone else's meeting — stands alone and says so.

**Where a row sits** (`docs/dev/datalib_nodes.md` §"`parent_uuid`…"). The
calendar is a place, keyed by upstream's id for it (a CalDAV collection,
a Google calendar id), which a rename keeps; each event is read together
inside it. The calendar is emitted once (`calendar_node`, which owns
itself), every one the account lists, empty or not; an event carries
its own node alone. A changed occurrence sits in the calendar beside its series:
the links between the two are `Link` edges, not parents.

## Dates in the grid

`created_at` is **when the event happens**: the start's instant, so
the grid sorts a calendar the way a calendar reads. For a series that is its first
occurrence; for a changed occurrence, its new start.

`modified_at` is **null**. Every other provider's document is created
and then edited, and the index holds them to that order
(`ingested_tng_test` checks `created_at_utc <= modified_at_utc` on every
document row); an event is nearly always last edited *before* it
happens, so its edit stamp in that column would break the order for
almost every future meeting. When the event was added (`CREATED`) and
last changed are on the page and in its frontmatter instead.

`touched_at`, what newest-first sorts by and `before:`/`after:` filter
on, is the start as well: an event is active when it happens. The edit
stamp would be a poor stand-in, since Google re-stamps every changed
occurrence of a series when the series is edited, and most were edited
long after they happened. A meeting to come sits ahead of now; the grid
opens at now, so it is above the first screen rather than on it.

The id is deliberately **not** stamped with that start (`datalib_id`'s
leading bits): rescheduling a meeting must not re-key it and orphan its
feedback and links. A one-off event that later gains an `RRULE` keeps its
id too — both are the upstream kind `event`.

## Time zones

`EventTime` keeps a time the way its source wrote it and resolves the
instant only when asked (`when.rs`):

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
  nulled on the grid row and a `problems` row says why; the page still
  shows the wall-clock time and the name.
- A floating time (no zone) is read in the calendar's own zone, else as
  UTC with a `problems` row recording the guess.
- An all-day date is its midnight UTC. `after:2026-09-13` then finds an
  event on the 13th whatever zone the reader is in.
- A time in a spring-forward gap moves past the gap (RFC 5545 §3.3.5).

## Repeat rules in words

`rrule::describe` writes the sentence the page and the grid's search
text carry: `FREQ=WEEKLY;BYDAY=MO,TH;UNTIL=…` is "Weekly on Monday and
Thursday, until Thu 31 Dec 2026", with `UNTIL` shown as the date it
falls on in the series' own zone. The shapes it reads are the ones a
real Fastmail account held (see the test); anything it cannot phrase is
appended verbatim, and the raw rule is always on the page beside it.
