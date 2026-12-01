# Granola: what becomes what

One document per row of `meetings`, keyed by the meeting's id. It reads
that row, the meeting's `transcripts` row when there is one, and the
`account` row, and is rendered again when any of the three changes (a
changed account renders every meeting, since every row names it).

## The document

1. **The head**: front matter (`title`, `meeting_id`, `meeting_at`,
   `updated_at`, `source_url`), the title linking to the note in
   Granola, when it was (`meeting_at` to `ends_at`) and how long was
   recorded, and who was there, from `<known_participants>`.
2. **`## Summary`**: Granola's AI summary, the markdown as Granola wrote
   it, any block it leaves open closed.
3. **`## My notes`**: what was typed in the note, when Granola shows it
   to this account (`<private_notes>` with a status other than `empty`
   or `not_included`).
4. **`## Transcript`**: each turn in its own box, a message header
   naming the speaker as Granola labels them (`Microphone`, `System
   audio (spk1)`, `Speaker A`) and when it was said, then the words.
   A turn a page break cut in two is joined.

A turn's clock (`[09:00:04]`) is on the meeting's date and in its
offset, read off `meeting_at`; a turn on another date carries a full
stamp, read as written.

## Grid rows

| row | kind | from |
|---|---|---|
| the meeting (the document) | `Granola meeting` | its title, `meeting_at` as created, `updated_at` as modified, the organizer as author |
| each turn | `Granola transcript line` | the speaker as author, when it was said, its place in the transcript as `message_index` |

Each row's `account` is the address `get_account_info` named. The
meeting is one data node, read together.

## Ids

`ids.rs`: a meeting is the meeting's id with no stamp (a fetch problem
names it by its id alone); a turn is `<meeting id>#<index>`, stamped
with when it was said.

## Not shown

Folders, attachments and `context_for_agents` are in the raw store and
not in the document.
