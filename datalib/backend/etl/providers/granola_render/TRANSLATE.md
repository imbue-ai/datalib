# Granola: what becomes what

One document per row of `meetings`, keyed by the meeting's id, drawn by
chat-common as a chat (`Layout::Chat`; `../../chat-common/README.md`).
Granola's MCP server names neither the account nor who else spoke, so
both are worked out ("Who is who").

## Incrementality

[`organize.rs`](src/organize.rs) is three functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `parts` | row of `meetings` | the invitation, the summary and the notes |
| `turns` | row of `transcripts` | each turn |
| `meeting` | row of `meetings` | the document's own node |

A new transcript makes its turns, and the document's own node for what
they add up to. A changed account builds every meeting's parts and node
again, since each says who the account is.

## The document

The chat is titled with the meeting's title and links to the note in
Granola. Its items, in order (a turn is after the notes whatever its clock says):

1. **The invitation**, when the meeting has an organizer, attendees, an
   end or a recorded length: written by the organizer, addressed to
   everyone in `<known_participants>`, at `meeting_at`, saying until
   when it ran and how many minutes were recorded. An organizer Granola
   names only by address takes the name the attendee list gives that
   address. With no organizer the header says "Meeting".
2. **Summary**: Granola's AI summary, the markdown as Granola wrote it.
3. **Notes**: what was typed in the note, when Granola shows it to this
   account (`<private_notes>` with a status other than `empty` or
   `not_included`).
4. **The transcript**, one item a turn. A turn a page break cut in two
   is joined.

The summary and the notes are headed by their name
(`AuthorKind::NoAuthor`), not a person: no one wrote them as a turn,
and their nodes have no `author`. So is an invitation with no organizer,
headed "Meeting".

A turn's clock (`[09:00:04]`) is on the meeting's date and in its
offset, read off `meeting_at`; a turn on another date carries a full
stamp, read as written. A clock that will not place is a problem on the
turn.

## Who is who

| in Granola | in the document |
|---|---|
| the organizer | the invitation's author; `email:` handle when it has an address |
| each attendee | a recipient of the invitation, and so a participant of the document; `email:` handle when it has an address |
| `Microphone` | "Me", the account (`AuthorKind::Account`) |
| `System audio (spk1)`, `Speaker A`, … | the label as Granola wrote it, a stand-in: Granola names no one |
| the account's address (`get_account_info`) | the account's contact with `me:self`, and each document's handles for the account |
| the account as organizer or attendee | "Me", by `me:self`; left off the attendees of an invitation it sent |

Granola gives the account an address and no name, and an attendee list
names it however that meeting's invitation did, so wherever the account
appears it is "Me": its contact then has the same names in every
document. `Microphone` is the account's own microphone, so its turns are the
account's; in a meeting held in one room it also picks up everyone else
there. The other labels say which audio a voice came in on, not who
spoke, so they are not participants, and two of them in a row
each get a header.

## Nodes

| node | kind |
|---|---|
| the meeting (the document) | `Granola Meeting` |
| the invitation | `Granola Invitation` |
| the summary | `Granola Summary` |
| the notes | `Granola Notes` |
| each turn | `Granola Transcript Line` |

## Ids

`ids.rs`. A meeting is the meeting's id with no stamp (a fetch problem
names it by its id alone). The invitation, the summary and the notes
are each the meeting's id under their own entity kind. A turn is
`<meeting id>#<index>`, stamped with when it was said.

## Not shown

Folders, attachments and `context_for_agents` are in the raw store and
not in the document.
