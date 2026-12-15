# Baby Connect (`baby_connect`)

## Baby Connect

`type = "baby_connect"` — the [Baby Connect](https://www.baby-connect.com)
web app through latchkey (`api`). Copies every entry logged for each of
your children: feeds, sleeps, diapers, medicine, growth, milestones,
diary entries, and the notes typed with any of them. Each child becomes
one document, its days in order.

Baby Connect has no API, so the download makes the two requests its own
web page makes, signed in with the page's session cookies. Register the
service once, then sign in in the browser that opens; latchkey keeps the
two cookies the session is made of:

```sh
latchkey services register babyconnect \
  --base-api-url="https://app.babyconnect.com/" \
  --login-url="https://app.babyconnect.com/login" \
  --login-flow=cookie-capture \
  --login-flow-params='{"cookieKeys": ["seacloud1", "srf"]}'
latchkey auth browser babyconnect
```

Tick **Remember Me** on the sign-in page: Baby Connect then keeps the
session for a year, where without it the session can end within a day.
Once the session ends, signing in again needs you at the browser.

Baby Connect answers one day at a time, so the first sync asks once for
every day from your eldest child's birthday to today: about 365 requests
a year of use. Set `since` and `until` on the `api` table (a day, an RFC
3339 instant, or an offset such as `"-90d"`) to read less. Later syncs
read only the days not yet read, and the last two again, since a night's
feeds are often logged the next morning: a daily sync is three requests.

Baby Connect keeps each entry's time as a clock reading with no zone.
Name the zone you logged in on the render step, and daylight saving is
applied for each date:

```toml fragment
[steps.params]
time_zone = "America/Los_Angeles"
```

Without it the times are read as UTC, and the source's Manage row says
so. Changing it re-renders; it never downloads again.

Not copied: the photos attached to an entry (the store lists them, the
pictures are not downloaded). An entry deleted in the app after its day
was read stays in the copy.

### Limitations

- **The copy holds every child on the account and every kind of entry, from the eldest child's birthday to today.** There is no way to copy one child only. The days read run from `api.since` (unset: the eldest child's `BDay` on the home page) to `api.until` (unset: today). This is Datalib's own implementation. `since` and `until` narrow it.
- **An entry edited more than a day after the day it was logged for is never seen.** A sync reads again only today and yesterday; every older day is recorded as read for good the first time it is read, and is never asked for again. Cause: Datalib's implementation (Baby Connect answers one day at a time and offers no list of changes, so Datalib chose to settle a day after two days). Nothing in the config changes it; only a reset of the ingest step (`datalib-pipeline reset <data_root> <step>`) reads every day again.
- **An entry deleted in the app stays in the copy, whenever it was deleted.** The download only adds and updates entries; it never removes one, not even from today or yesterday when it reads them again, and it does not read the day's `deleted` list. Cause: Datalib's implementation. `when_deleted_upstream` is not offered. Nothing changes it.
- **When a second child is added to an account that had one, that child's entries on days already read are never read.** With one child on the account, each day is asked for that child alone; with two or more, it is asked for every child at once. The record of which days are read does not say for which children, so a day read while the account had one child is not asked for again. Cause: Datalib's implementation. Only a reset changes it.
- **If no child on the account has a birthday and `since` is not set, nothing is copied.** The run records a problem saying to set `api.since`. Cause: Datalib's implementation needs a first day.
- **Photos are not downloaded.** An entry's list of photos is kept as Baby Connect sent it, but the pictures are not fetched. Cause: Datalib's implementation. Nothing changes it.
- **Comments on an entry are stored but not shown.** They are in the raw store's payload and in no rendered document. Cause: Datalib's implementation.
- **Times have no time zone.** Baby Connect keeps a clock reading (a day and an `HHMM` time) with no zone. The render step's `time_zone` (an IANA name such as `America/Los_Angeles`, unset unless you set it) turns it into a moment. Unset, every time is read as UTC and written with `Z`, each child's document says so, and each carries a warning. A clock reading in the hour the clocks skip is moved an hour later; one in the hour they repeat is taken as the first of the two. Cause: the service's data. Set `time_zone`; changing it re-renders without downloading.
- **The first sync makes one request per day, one at a time.** Four years of use is about 1,500 requests. A later daily sync is three requests: the home page, today and yesterday. A day whose request fails is skipped, recorded as a problem, and asked for again by the next sync. Cause: Baby Connect answers one day per request.
- **The session can end, and signing in again needs a person at a browser.** Without **Remember Me** ticked at sign-in, Baby Connect's session has been seen to end within a day; with it, it lasts a year (measured). A sync with an ended session fails and copies nothing. Cause: the service.
- **A kind of entry this build does not know is shown as `Entry (<code>)`.** The names come from the codes Baby Connect's own web page uses; a code it adds later has no name here. Cause: Datalib's implementation.

### Reading the copy

- One rendered document per child, titled with the child's name, holding every entry for that child: a heading per day, then each entry in clock order with its time, its kind, who logged it, Baby Connect's sentence for it (`Txt`) and the note typed with it (`n`). A child with no entry has no document.
- Nodes: the child's document has kind `Child`; each entry has the kind's name (`Nursing`, `Diaper`, `Sleep`, `Diary`, `Bottle`, …, or `Entry (<code>)`). Each entry sits under its child's document, so the grid's In column ends at the child's name; `author` is who logged it, with an `email:` handle when Baby Connect gave that person's address.
- No time series and no occurrences are rendered: a weight or a temperature is an entry with text, not a number over time.
- The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`. `entries` holds the entries, `kids` the children, `users` the people who logged them.
- An entry's child is `payload.Kid`, and who logged it is `payload.By`; both are Baby Connect ids that join `kids.id` and `users.id` once cast to text. The ids are numbers larger than 2^53, so compare them as text, never as floating-point numbers.
- An entry's day is `payload.Pdt`, a number `YYMMDD` with the year counted from 2000, and its time `payload.Utm`, a number `HHMM`. Neither has a zone.
- Nothing in the store says which `users` row is the person who signed in.

## The raw store

Baby Connect publishes no API. The download makes the two requests
Baby Connect's own web page at `app.babyconnect.com` makes: `GET /home2`,
whose inline script lists the account's children, and
`POST /CmdListW?cmd=StatusList` once per day, whose answer lists that
day's entries (`list`) and the people who logged them (`users`). Each
`payload` is one object from those answers, as sent, less the fields
set aside below. Every row is keyed by Baby Connect's own id.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a child's id | `kids.id`, and `payload.Kid` on an entry |
| the id of whoever logged an entry | `users.id`, and `payload.By` on an entry |
| an entry's id | `entries.id` |
| a day that has been read | inside a `coverage` row with `scope = 'days'` |

Baby Connect's ids are JSON numbers larger than 2^53. The `id` columns
keep their digits as text. Inside a payload they are integers, which
SQLite reads exactly, so compare them as text: `CAST(json_extract(payload,
'$.Kid') AS TEXT) = kids.id`.

**Times.** An entry's `Pdt` is its day as a number `YYMMDD`, the year
counted from 2000 (`310317` is 2031-03-17), and `Utm` its clock time as a
number `HHMM` (`905` is 09:05). Neither names a time zone, and nothing
else Baby Connect sends does; the render step's `time_zone` is what
makes them a moment. As written down from the web page's own scripts,
an entry's `e` is when it was typed, often hours later, and `ms` is not
the entry's moment either.

**"Me".** Nothing in the store marks which `users` row is the account
that signed in.

Every entry of one child, in order, with who logged it:

```sql
SELECT e.id,
       printf('20%02d-%02d-%02d',
              json_extract(e.payload, '$.Pdt') / 10000,
              json_extract(e.payload, '$.Pdt') / 100 % 100,
              json_extract(e.payload, '$.Pdt') % 100) AS day,
       json_extract(e.payload, '$.Utm') AS hhmm,
       json_extract(e.payload, '$.Cat') AS category,
       json_extract(e.payload, '$.Txt') AS sentence,
       json_extract(e.payload, '$.n') AS note,
       json_extract(u.payload, '$.Name') AS logged_by
  FROM entries e
  JOIN kids k ON k.id = CAST(json_extract(e.payload, '$.Kid') AS TEXT)
  LEFT JOIN users u ON u.id = CAST(json_extract(e.payload, '$.By') AS TEXT)
 WHERE json_extract(k.payload, '$.Name') = 'Wesley'
 ORDER BY json_extract(e.payload, '$.Pdt'), json_extract(e.payload, '$.Utm');
```

`Cat` is the web page's category code: a kind of entry is a multiple of
50 and its variants sit just above it (400 diaper, 401 to 403 wet, BM
and mixed; 350 nursing; 500 sleep; 2600 diary). How many of each:

```sql
SELECT json_extract(payload, '$.Cat') / 50 * 50 AS kind, count(*)
  FROM entries GROUP BY kind ORDER BY 2 DESC;
```

**Set aside from the payload** (in `volatile_payload`): `url_t`, a
signed picture address that changes on every load, on `kids` and
`users`; `readby`, the list of who has opened an entry, on `entries`.

The sidecars' `fetched_at_utc` is when a row was **first** seen: a day
read again with nothing changed writes nothing, and an edited entry's
payload is replaced without moving the stamp. `held_version` is not used.

### Is the copy complete?

1. **Problems.** A day whose request failed, or whose answer had no
   `list` of entries or held an entry with no numeric `Pdt`, leaves a
   `listing:entries` row (an error), and that day is not recorded as
   read. Several failed days share that one row, and its
   `sample` names only one of them; use the `coverage` query below to
   list them all. `phase:entries` means no child has a birthday and
   `since` is not set, so nothing was read. A refused session fails the
   run instead (see `sync_runs`).

   ```sql
   SELECT scope_key, severity, sample FROM problems
    WHERE scope_key IN ('listing:entries', 'phase:entries');
   ```

2. **Days not yet read.** The store keeps which days it has read, so
   what is owed is every day of the window that no `coverage` span
   holds, except today and yesterday, which are read on every sync and
   never recorded. Gaps between spans are days a sync skipped:

   ```sql
   SELECT date(hi, '+1 day') AS first_missing, date(next_lo, '-1 day') AS last_missing
     FROM (SELECT lo, hi, lead(lo) OVER (ORDER BY lo) AS next_lo
             FROM coverage WHERE scope = 'days')
    WHERE next_lo IS NOT NULL AND date(hi, '+1 day') < next_lo;
   ```

   And the two ends: the copy reaches back far enough when `min(lo)` is
   no later than `since` (or the eldest child's birthday), and is up to
   date when `max(hi)` is the day before yesterday (or `until`):

   ```sql
   SELECT min(lo) AS first_day_read, max(hi) AS last_day_settled
     FROM coverage WHERE scope = 'days';
   ```

3. **The last run.** The newest `sync_runs` row's `status` is `ok` when
   it went through every day it set out to (a day that failed shows
   only in `problems`); `partial` when it stopped early.

   ```sql
   SELECT started_at_utc, status, summary FROM sync_runs ORDER BY run_id DESC LIMIT 1;
   ```

   None of this can show an entry edited or deleted on a day already
   settled: the store never asks for that day again.

### `kids`

One row per child the account's home page lists.

| column | what it holds |
|---|---|
| `id` | the child's Baby Connect id |
| `payload` | the child as the home page's `myKids` lists them: `Id`, `Name`, `BDay` (`M/D/YYYY`) and more |

### `users`

One row per person a day's answer named as having logged an entry: a
parent, a caregiver.

| column | what it holds |
|---|---|
| `id` | the person's Baby Connect id |
| `payload` | the person as the day's `users` named them: `Name`, `Email` and more |

### `entries`

One row per logged entry: a feed, a sleep, a diaper, a dose, a
measurement, a diary entry. A day's answer also carries a few entries
from the days beside it; only the day's own are stored from it, so each
entry is stored from its own day's answer.

| column | what it holds |
|---|---|
| `id` | the entry's Baby Connect id |
| `payload` | the entry as sent: `Kid` (the child), `Pdt` (the day), `Utm` (the time), `Cat` (the kind), `By` (who logged it), `Txt` (the app's sentence for it), `n` (the typed note), `d` (a duration in minutes), `photos`, `comments` |

### `coverage`

The days the download has read for good, as spans. A day is recorded
here once it is more than a day old; today and yesterday never are, so
every sync reads them again. A day whose request failed is not here.

| column | what it holds |
|---|---|
| `scope` | always `days` |
| `lo` | the first day of the span, `YYYY-MM-DD` |
| `hi` | the last day of the span, `YYYY-MM-DD`, inclusive |
