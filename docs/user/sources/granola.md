# Granola (`granola`)

## Granola

`type = "granola"` — Granola's MCP server, the one it runs for AI
clients, through latchkey's built-in `granola-mcp` (`mcp`). Copies your
meetings and the ones shared with you: Granola's summary, the notes you
typed, and the transcript. Each meeting becomes one document: who was
there and when, the summary, your notes, then the transcript a turn at a
time.

Sign in once in the browser; Granola asks you to let latchkey read your
notes:

```sh
latchkey auth browser granola-mcp
```

An empty `mcp` table copies every meeting Granola keeps. Set `since` (a
day, an RFC 3339 instant, or an offset from the sync such as `"-90d"`)
to copy only meetings from then on, by their calendar start. Set
`workspace_notes = true` (default `false`) to copy the notes your
workspace made visible to everyone as well.

### Limitations

- **A meeting with no AI summary yet may not be copied until it has
  one.** Granola's REST API lists only meetings with a summary; its MCP
  server has not been seen to list one without, though that was not
  tested. Cause: the service. Nothing in the config changes it; the
  next sync after the summary is made copies it.
- **Only the workspace selected in the Granola app is copied.** Granola's
  MCP server answers for the active workspace alone. Cause: the
  service's MCP server. Changes it: switch workspaces in the Granola
  app, or add a second source signed in to the other one.
- **On Granola's free plan only the last 30 days come, without
  transcripts.** Cause: the service's plans. Nothing in the config
  changes it.
- **Notes your workspace made visible to everyone are left out unless
  you asked for them.** A meeting comes when you made it, were invited
  to it, or it was shared with you. Cause: Datalib's own implementation
  (it reads the marks Granola gives each listed meeting). Changes it:
  `workspace_notes`.
- **Photos and screenshots attached to a meeting are not downloaded.**
  The meeting's `<attachments>` list is kept as Granola wrote it. Cause:
  Datalib's own implementation. Nothing in the config changes it.
- **Folders are kept but not shown.** A meeting's `<folders>` are in the
  copy; the document does not list them. Cause: Datalib's own
  implementation. Nothing in the config changes it.
- **A second recording of one calendar event may be missed.** Granola
  groups the captures of one event and lists one of them. Cause: the
  service's MCP server. Nothing in the config changes it.
- **No audio.** Granola deletes a meeting's audio once it is
  transcribed. Cause: the service.
- **A meeting is copied again only when Granola says its summary or
  content changed.** Each sync lists every meeting again, newest first,
  a hundred to a request, and fetches only those whose `updated_at`
  moved; a sync with nothing new is a request per hundred meetings and
  one more. Whether editing the notes you typed, or a transcript
  changing, moves `updated_at` has not been seen. The listing has no end
  date, so a meeting scheduled for later can be copied before it has
  notes or a transcript; the sync after they change copies them. Cause:
  Datalib's own implementation (it goes by the listing's `updated_at`).
- **Nothing is deleted from the copy.** A meeting you delete in
  Granola, or one no longer shared with you, keeps its document, and a
  transcript Granola has since deleted (its auto-deletion setting) keeps
  the copy Datalib made of it. Cause: Datalib's own implementation.

### Reading the copy

A meeting's document is in the app; its link to Granola is the note's
own, `https://notes.granola.ai/d/<meeting id>`.

## The raw store

Granola's meetings are kept as its MCP server answered them. Its tools
answer in text, not a documented JSON API, so a payload is that text
wrapped in JSON: a meeting is the `<meeting>` element `get_meetings`
answered with, verbatim, XML-like with its references (`&amp;`) as
Granola wrote them; a transcript is every page `get_meeting_transcript`
answered with, in order. Every table is just `id` and `payload`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a meeting's id (the `not_…` in `notes.granola.ai/d/<id>`) | `meetings.id`; `transcripts.id` for its transcript |
| the account's address | `account.payload ->> '$.email'` |

A meeting's id is `not_` and fourteen lowercase letters and digits.
Granola has changed that shape once, and nothing tied the old ids to
the new. A meeting is held at the `updated_at` the listing named
(`meetings_bookkeeping.held_version`).

**Meetings and when they were:**

```sql
SELECT id,
       substr(payload ->> '$.meeting', 1, 200) AS head
  FROM meetings;
```

The element's attributes (`title`, `meeting_at`, `updated_at`,
`organizer`, `url`) are in its first line. Datalib's own rendered
documents read them for you; the store keeps them only as Granola wrote
them.

**A meeting's transcript, as text:**

```sql
SELECT group_concat(p.value ->> '$.transcript', char(10) || char(10))
  FROM transcripts t, json_each(t.payload -> '$.pages') p
 WHERE t.id = :meeting_id;
```

Each turn is `[HH:MM:SS] Speaker: words`, the clock in the meeting's
date and offset; `Microphone` is the recorder's side of the call and
`System audio` everyone else's.

### `account`

`get_account_info` names no id, so `id` is the account's `email`.
`payload` is that answer: `email`, `mcp_plan`, `active_workspace`,
`workspaces`, `mcp_note_access`, `timezone`; without `sign_out_url`,
and with `current_time` in the sidecar.

### `meetings`

One row per meeting, written each time the listing names it at a newer
`updated_at`.

| column | what it holds |
|---|---|
| `id` | the meeting's id |
| `payload` | `{"meeting": "<meeting …>…</meeting>"}`: its attributes, `<known_participants>`, `<folders>`, `<private_notes>` (with a `status`), `<transcript available="…">`, `<summary>` (markdown), `<context_for_agents>` and `<attachments>` |

### `transcripts`

One row per meeting with a transcript, written with its meeting.

| column | what it holds |
|---|---|
| `id` | the meeting's id |
| `payload` | `{"pages": [...]}`: each page as `get_meeting_transcript` answered it (`transcript`, `offset`, `next_offset`, `truncated`, `total_chars`, `recording_context`, …), with timestamps |
