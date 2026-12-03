# Granola: how the download works

The `granola` source copies the meetings one Granola account can read
through the MCP server Granola runs for AI clients
(`https://mcp.granola.ai/mcp`). Granola also has a REST API
(`public-api.granola.ai`), better documented, but it signs in with a key
made in the desktop app and latchkey has no service for it; latchkey's
built-in `granola-mcp` reaches the MCP server, so that is the way in.
The render half, `granola_render`, turns each meeting into one document
(`../granola_render/TRANSLATE.md`).

**Granola documents none of what its tools answer.** Everything below
about their shapes was seen on one real account on 2026-12-01: a
Business workspace, one meeting of the account's own with a transcript
of about 39,000 characters. The playback tapes copy those shapes with
made-up TNG values. What that account could not show is listed under
"Not seen live".

## Signing in

```sh
latchkey auth browser granola-mcp
```

An OAuth login: the browser opens Granola's consent page, and latchkey
keeps the token and refreshes it. `latchkey services info granola-mcp`
says the service is built in, takes a browser login or a pasted header,
and detects the account. The token reaches every tool, including the
ones that write (rename a meeting, edit a summary); the download calls
only these four, each marked read-only by the server:

| tool | what the download asks it |
|---|---|
| `get_account_info` | who is signed in, which workspace is active |
| `search_meetings` | with no query, every meeting from `since` (or 1970) on, newest first |
| `get_meetings` | one meeting, whole but for its transcript |
| `get_meeting_transcript` | that meeting's transcript, a page at a time |

## The wire

The server is stateless: a tool call is one `POST` of a JSON-RPC
`tools/call`, with no `initialize` before it, answered as one
server-sent event whose `data:` line is the JSON-RPC result. Its
`result.content[0].text` is the tool's answer, which is text:
`search_meetings` and `get_meetings` answer XML-like text with a notice
between the elements, the other two answer JSON. `mcp.rs` builds every
request (the JSON-RPC id is always 1, so a request's body, and so its
playback tape, is the same every time) and reads every answer;
`wire.rs` reads the tools' text.

- **A listing page** is a `<pagination>` element (`has_more`,
  `total_count`, `completion_status`, and the cursor for the next page),
  a notice, and `<meetings_data>`, whose `flag_defaults` says what an
  unmarked meeting is (`captured_by_me=true listed_as_participant=true
  is_workspace_visible=false`) and whose `<meeting>` children carry
  `id`, `title`, `meeting_at`, `created_at`, `updated_at`, `organizer`
  and only the flags that differ.
- **A meeting** is the `<meeting>` element inside `get_meetings`'
  `<meetings_data>`: its attributes, then `<known_participants>`,
  `<folders>`, `<private_notes status=…>`, `<transcript
  available=…>`, `<summary>` (markdown), `<context_for_agents>` and
  `<attachments>`. It is well-formed XML. Asked for a meeting it cannot
  find, `get_meetings` answers JSON instead: `{"meetings": [],
  "not_found": [<id>]}`.
- **A transcript page** is JSON: `transcript` (turns separated by a
  blank line, each `[HH:MM:SS] Speaker: words`), `offset`,
  `total_chars`, `truncated`, and `next_offset` while there is more;
  with no transcript to give, `transcript` is null and
  `transcript_unavailable` says why. For an id it does not know, the
  tool answers the plain text `Meeting not found`.

## What one run does

1. **The account.** `get_account_info`, stored as `account` row `me`
   only when it changed: its `current_time` goes to the sidecar, and its
   `sign_out_url` is never stored.
2. **The listing.** `search_meetings` with `from_date` (`since`, or
   1970-01-01), and no `to_date`, so a run whose clock is pinned
   earlier (the live golden's is) still lists every meeting; `limit`
   100, and after the first page the cursor the last named, until a page
   names none. A
   meeting only the workspace's visibility reached (not captured by the
   account, the account not on it, visible to the whole workspace) is
   left out unless `workspace_notes` is set; the summary counts it as
   `out_of_scope`. A page that fails, or a listing Granola calls
   `incomplete`, ends the listing with a `listing:` problem; what was
   listed so far is still fetched.
3. **The meetings.** A listed meeting is owed when the store does not
   hold it at the `updated_at` the listing named
   (`meetings_bookkeeping.held_version`; `datalib_etl_web::owed`). Each
   owed meeting is one `get_meetings`, and when its element says
   `<transcript available="true">` every page of
   `get_meeting_transcript` with timestamps. Two meetings are read at
   once (Granola allows five calls at a time to these tools across an
   account, two to the search). The meeting and its transcript are
   written together, ten meetings to a transaction, and the meeting is
   then held at its listed version.

A second run with nothing new costs the account, one listing page per
hundred meetings, and nothing else: on the live account it was two
requests.

**What makes a meeting look changed** is only its `updated_at`, which
Granola describes as when "the summary or content changed". Whether
editing the notes you typed, or a transcript changing, moves it has not
been seen.

**A meeting that does not come** (an error, a page Granola cannot
continue, a transcript still being made: `transcript_pending`) is a
failure on its row and stays owed; the next run asks again. A meeting
the listing named but `get_meetings` cannot find is a failure too, not
a deletion: only a later listing that leaves it out says it is gone.
After 25 requests in a row that come to nothing the run stops asking.
A refused credential ends the run, as a sign-in problem when nothing
came before it.

## The store

One `(id, payload)` table per kind, each keyed by Granola's own id; no
promoted columns. Each has a `_bookkeeping` sidecar.

**A meeting's id changed shape on 2026-12-01.** Before, the MCP server
named a meeting by a UUID; that afternoon it began naming the same
meeting `not_` and fourteen lowercase letters and digits, which the
note's link (`notes.granola.ai/d/<id>`) uses too. A store that synced
before then holds such a meeting twice, under each id, and renders it
twice: nothing is deleted, and nothing ties the two ids together. The
source was not released before the change, so no store outside
development has the old ids.

| table | keyed by | payload |
|---|---|---|
| `account` | always `me` | `get_account_info`'s JSON, less `sign_out_url`; `current_time` in the sidecar |
| `meetings` | the meeting's id | `{"meeting": "<meeting …>…</meeting>"}`, verbatim |
| `transcripts` | the meeting's id | `{"pages": [...]}`, every page as answered |

**Nothing is deleted.** A meeting that stops being listed keeps its
rows, and a transcript Granola has deleted since (its auto-deletion
setting answers `transcript_deleted`) keeps the copy: the `transcripts`
row is written only when pages came.

## Not done, and not seen live

- **Not done:** attachments (photos, screenshots) are not downloaded;
  `<attachments>` is kept as written. The other captures of one
  calendar event, which `search_meetings` groups behind one meeting
  (`duplicate_recordings`), are not read.
- **Not seen live:** a second page of the listing (the account had one
  meeting, so the cursor's place is read from the `<pagination>`
  element or a `<next_cursor>` element, whichever comes); a transcript
  over one page; a meeting shared with the account or visible to the
  workspace, and the flags it carries; `<folders>` and `<attachments>`
  with anything in them; a rate-limit answer.

## Inspecting a store

`datalib-doltlite` opens it (stock `sqlite3` cannot); the store is
`<data root>/<source id>/ingest/entities.doltlite_db`.

```sh
datalib-doltlite -readonly <store> \
  "SELECT m.id, b.held_version FROM meetings m JOIN meetings_bookkeeping b USING (id);"
datalib-doltlite -readonly <store> \
  "SELECT id, json_array_length(payload -> '\$.pages') AS pages FROM transcripts;"
```

The hermetic tests replay TNG tapes (`tests/granola_tests/tape.rs`);
`bazel run //datalib/backend/etl/providers/granola:granola_live` runs a
first sync and a second against the account latchkey holds
(`GRANOLA_TEST_ACCOUNT` names one; `GRANOLA_TEST_SINCE` limits it), and
needs `DATALIB_RUNTIME_DIR` naming a staged runtime.
