# Beeper render

The raw store is Beeper Texts' own cache, mirrored table for table
([`../beeper/INGEST.md`](../beeper/INGEST.md)), so everything that reads
meaning into it is here:

- **A room** is a `threads` row. Its network comes from the account id
  (`local-signal_…` is Signal, `slackgo.…` is Slack, `googlechat` is
  Google Chat); a thread on no known network, such as a Beeper `$space`,
  is no room. The render step's `networks` param keeps only the rooms of
  the networks it names, and every network when unset.
- **An account** is a room's `accountID`, and a place in the Library
  tree under the source (`Beeper Account`, found by `account:`); each of
  its chats sits in it. It is named for its network, and where the
  source holds two accounts on one network, for the login after the
  bridge's name too (`Slack T1701D-U0PICARD`).
- **A message** is an `mx_room_messages` row. Its type is Beeper's own
  (`TEXT`, `IMAGE`, `FILE`, `HIDDEN`, …); its text is `text_content`, or
  the `text` in its `message` JSON.
- **A reaction** is either an `mx_room_messages` row of type `REACTION`
  or an `mx_reactions` row.
- **A person** is their `participants` row in that room: named by
  `full_name`, then `nickname`, else their Matrix id. A message holds
  their handle, and their name only where they have none. It is
  `slack:<team>/<user>` for a Slack user, whose Matrix id the bridge
  spells `@slackgo_<team>-<user>` in lower case (the account's owner in
  a Slack room, who appears under their Beeper id, by the Slack user the
  room was bridged for), else the first number or address
  `participant_identifiers` lists for them; a Matrix id alone gets none.
  Every person with a handle has a card under the source's `People`, with those
  numbers and addresses and their avatar (`img_url`) where the app
  cached it. A chat with no `title` is called by its people
  other than the owner.
- **An attachment** is an entry of the message JSON's `attachments`. Its
  `mxc://<server>/<id>` names the cached file `media/<server>/<id>`, and
  an on-device bridge's `localmxc://<bridge>/<id>` names
  `media/localhost<bridge>/<id>`; the file's bytes are in the blob CAS
  when the download copied it, and the attachment draws as a placeholder
  when it did not. An attachment with no id, or an id of another scheme,
  is a problem on its document.
- **A link back to the network**: a Slack room links to its channel
  through Slack's `app_redirect`, from the bridge's `<team>-<channel>`
  id. Other networks' rooms, and every message, have none: the cache
  holds no id that makes one.

The kinds and the `source_label` are per network: `<Network> Chat`,
`<Network> Message` and `<Network> Reaction`, under `Beeper:<Network>`.
The networks and the accounts on each are `src/network.rs`, and the layout
is [`chat-common`](../../chat-common/README.md)'s.

## Chats no document shows

A room renders only on an account `Network::of_account` knows. A chat holding
messages on any other account is counted in a row per kind of account,
`unlisted_bridges:<kind>`, with no login in it: a warning, for a bridge the
list does not know and for Beeper's own (`hungryserv`, and `$space` and the
like, which are not bridges). A thread with no messages is not reported.

## A document is a room

A document is one room's events, under the room's own uuid. A reaction
is drawn under the message it targets; one whose target is not in the
store at all is an orphan reaction. The orphan reactions to one target
are drawn at the end of the room, and sit under a `Part` named "A
message not in this mirror" that stands for the target. A reply (`inReplyToID`) is drawn as
a quoted "in reply to" line naming the upstream id it points at, and is
a reply edge to that message when the store holds it. A `HIDDEN` event
gets a one-line system note, so a room made only of those is a document
too.

## Incrementality

`src/organize.rs` is a list of functions for the
[organize engine](../../organize/README.md), which runs each again when a
row it read changes.

| function | one for each | makes |
| --- | --- | --- |
| `placed` | room an event is in | its `organize_chats` row: its account and network |
| `person` | person of `participants` | an `organize_people` row for each room they are in: their handle there, or their name where they have none |
| `reacted` | `mx_room_messages` row | for a `REACTION`, its `organize_reactions` row, by which the message it is on finds it |
| `message` | `mx_room_messages` row | the message, with its attachments and the reactions on it |
| `absent` | message a reaction is on | for one the store lacks, the node that stands for it |
| `room` | row of `organize_chats` | the room, with what its messages add up to |
| `accounts` | network in `organize_chats` | the accounts on it, and the warning for a bridge that is not known |
| `people` | source | `People`, the place the cards are in |
| `card` | handle in `organize_people` | that person's card |

## Ids

Rooms and events are keyed by their Matrix ids. Every rendered id is
`src/ids.rs` over that Matrix id under the configured source; an
event's carries its timestamp in its leading bits
(`docs/dev/entity_ids.md`). The node standing for a target the store
does not hold is `ids::absent_event` over the target's id, with no
stamp, since nothing says when it was sent.
