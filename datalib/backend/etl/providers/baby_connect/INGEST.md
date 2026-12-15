# Baby Connect: how the download works

The `baby_connect` source copies one Baby Connect account: every entry
logged for each child, the note typed with it, and who logged it. Each
kind of object gets its own table of `(id, payload)` rows, keyed by Baby
Connect's id; the payload is the object as the web app was sent it.
How to sign in, what is left out, and each table's columns are on the
source's page,
[`docs/user/sources/baby_connect.md`](../../../../../docs/user/sources/baby_connect.md)
(`datalib-step help baby_connect`); this file is how the download
works. How a child's entries read is in
[`TRANSLATE.md`](../baby_connect_render/TRANSLATE.md).

Baby Connect publishes no API. The download makes the two requests the
web page at `app.babyconnect.com` makes, as its own scripts make them
(`common.js`, `scstatus-4.js`, read November 2026).

## Signing in

The session is two cookies. `seacloud1` is set when a person signs in.
`srf` is set on every page, signed in or not, and is half of a
double-submit check: a list request carries a token from the home page
(`__srf_token__`), and the server answers `{"Code":401}` unless the
`srf` cookie sent with it is the one that token was made for. Neither
`JSESSIONID` nor anything else matters. So latchkey keeps both cookies,
through a registered service with a cookie-capture login (`latchkey
services register babyconnect`, the page has the command). The wizard
registers it the same way from the catalog entry's
`credentialRegister`. Capture waits until both cookies are set; `srf`
is set when the login page loads and `seacloud1` only once the sign-in
succeeds, so it never keeps a signed-out session. The login page does
not send a signed-in browser elsewhere, so signing in again once the
session has ended needs a person.

**Remember Me.** The form posts it as `remember=on`, and the server
then sets `seacloud1` to expire a year later (measured November 2026).
A session captured without it ended within a day: the next morning's
`/home2` was a 302 to the login page. latchkey keeps only the cookies'
values, not their expiry, so nothing says which kind of session was
captured.

## What one run does

`src/ingest/mod.rs`:

1. **`GET /home2`**, the signed-in home page. Its inline script holds
   the token (`__srf_token__ = '…'`) and the account's children
   (`"myKids": [...]`), which are written to `kids`
   (`src/ingest/home.rs`). A page with neither is the login page a
   signed-out session is shown, and the run fails as a refused
   credential.
2. **`POST /CmdListW?cmd=StatusList`**, once per day, form-encoded:
   `Kid` (the one child's id, or `0` for every child when there are
   more, as the web page asks), `pdt` (the day as `YYMMDD`), `past=1`,
   `fmt=long`, `tzo=0;0` and the token. The answer's `list` holds the
   day's entries, plus a few from the days beside it; only entries
   whose `Pdt` is the day asked for are kept, so each entry is stored
   from its own day's answer. Its `users` are the people who logged
   them. An answer with no `list` (`{"Code":200}`, say) says nothing
   about the day, and an entry whose `Pdt` is not a number cannot be
   placed on one: either is a `listing:entries` problem, and the day is
   not recorded as read, so the next run asks for it again.

The days asked for run from `api.since`, else the eldest child's
birthday (`BDay`), to `api.until` or today, oldest first, less the days
`coverage` holds (scope `days`, spans of `YYYY-MM-DD`). A day's entries,
its people and its span land in one transaction. A day more than one
day old is recorded as read; the last two are not, since a parent may
log the night's feeds the next morning, so every run reads them again.
When `coverage` already holds the day before, the new span starts at
that day, so a run of days stays one span (`days::span_for`).

Nothing else is kept as a position. A run stopped part-way leaves the
days it read recorded and asks for the rest next time;
`tests/baby_connect_tests/interrupt.rs` stops a run at every request
and requires the next run to end where an uninterrupted one does.

**What a run costs.** One request per day the store does not hold: a
first run over four years is about 1,500. After that a daily sync is
three requests: the home page and the last two days.

## The store's shape

Every row is stamped the first time it is seen
(`bulk_upsert_first_seen_in_tx`), so a day read again with nothing
changed commits nothing.

Ids are JSON numbers past 2^53; serde_json keeps their digits, and the
table keys them as text. The volatile fields are listed in
`src/ingest/schema_raw.rs`, and the page names them.

Not fetched: an entry's pictures (`/GetCmd?cmd=PhotoGet&id=…`) and a
day's `deleted` list. An entry's `comments` are stored as sent; none
turned up in the account this was built against.

## Tests

`tests/baby_connect_tests/` replays made-up TNG tapes (`tape.rs`) in the
shapes above. Beverly Crusher's account, with Wesley its one child,
covers a first run, a second run that asks only for the days not yet
recorded as read, an entry edited after its day, a `since`/`until`
window and a signed-out session. The Enterprise nursery's account,
with Wesley and Alexander, covers asking for every child at once.
