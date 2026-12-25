# Google Chat render

One document per space: a named space, a group chat, a direct message.
Its messages are in time order, one transcript, as Google Chat shows a
space; a reply in a thread says so and points at the thread's first
message.

## Incrementality

[`organize.rs`](src/organize.rs) is six functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `person` | `user` in `members`, row of `users`, row of `account` | a row of `organize_people`: whose card is theirs |
| `starter` | row of `messages` | a row of `organize_messages`, for the first message of a thread |
| `message` | row of `messages` | the message and its reactions |
| `space` | `space` in `messages` | the document's own node |
| `people` | one | the place every card is in |
| `card` | `handle` in `organize_people` | a person's card |

A message says who sent it by handle, so a new name is one card and the
names of the spaces that have none. The exception is a message that
mentions the person: Google writes a mention inside markdown, where a
name cannot be filled in later, so that message is built again.

## Where it sits

| | in | named |
|---|---|---|
| a named space | nothing above it | its own name |
| a group chat, a direct message | nothing above it | who is in it |

A space with no name is named after its members, or where it lists none
(a direct message with a deleted account refuses to), after whoever
wrote or is mentioned in it, leaving out the account itself: a direct message is named
after the other person. The account is known by the address it signed
in with; with none stored, or with nobody else to name, everyone is
named. A named space is a document of the kind `Google Chat Space`; a
group chat or a direct message is one of the kind `Google Chat`. Every
space links to where
it opens on the web (`chat.google.com/room/…` or `/dm/…`). Takeout's
copy of Google Chat renders to the same kinds: a space whose
`group_info.json` names it is a `Google Chat Space`.

## A message's text

A message's text comes from its `formattedText`, Google's text with its
formatting. Google writes it in one of two syntaxes, and the message's
`markupSyntax` says which. `*x*` is italic in one and bold in the other,
so `formatted.rs` reads each in its own:

**`MARKUP_SYNTAX_MARKDOWN`** is what every message seen live is in.
Google wraps it at 80 columns and escapes what it shows as typed (`\!`,
`\*`, `\<`), so it goes into the page as Google wrote it, but for the
tags outside code:

| Google writes | becomes |
|---|---|
| `<chat-user data-user="users/{id}">` | a chip link naming the person, by their address, else their account's id; `@all` for `users/all` |
| `<chat-emoji data-emoji-name=":x:">` | `:x:`: a custom emoji's picture is not held |
| `<chat-citation data-id="…">x</chat-citation>` | `x` |
| `<u>` | underlined |
| any other tag | text |

**Anything else** is Chat's own markup (`MARKUP_SYNTAX_CHAT`), which a
project whose Chat app is set to it answers in. That is Slack's markup,
and chat-common's reader (`chat-common/src/mrkdwn.rs`) reads both into
blocks. It has no escapes: a backslash is one someone typed.
`formatted.rs` first writes a `* ` that opens a line as the bullet
Google draws, and a `<…>` that names no one and is no link as text:

| Google writes | becomes |
|---|---|
| `*x*`, `_x_`, `~x~` | bold, italic, struck |
| `` `x` ``, ```` ```x``` ```` | code |
| `<users/{id}>` | a chip link naming the person, as above |
| `<url\|label>`, `<url>` | a link; only a web or mail address becomes one |
| markdown's own syntax: `#`, `[x](y)`, `\|` | as typed, escaped |
| `:name:` | as typed |

A message with no `formattedText` shows its `text` as typed.

## What else a message shows

- **A reply in a thread** opens with `↪ In the thread … started` and is a
  reply edge to the thread's first message, where the space holds it.
- **A file a person uploaded** is kept, by its resource name, and shown
  as the file; **a Drive file** is a link to it, never downloaded.
- **Reactions**: Google counts who reacted to each emoji and names
  nobody, so each emoji is one reaction, `2 people`.

## Authors, times

A person is the name and address their memberships give, the first in
key order that gives one; else the name Google gave the sender, which for
a deleted account is `Deleted User`, with no address. The handle is
`email:<address>`; a person with no address (a guest, an app, a deleted
account) is known by their account's id, the number in `users/<number>`,
as `google:id/<number>`.

Every person has a card, a `Contact` under the source's one `People`,
kept by the handle on their messages:

- each member, with the names and the address their memberships give
  and their account's id, so the two handles are one person;
- each sender no membership names, with the name Google gave them on
  their messages: a deleted account, which no membership lists, and an
  app, whose membership gives no name.

The card of the address in the `account` row, the name latchkey gives the
account the download signs in as, is marked as the account, and is there
though no membership gives that address (the account's only space refuses
its members). With no `account` row, or one latchkey names by something
other than an address (a pasted credential stored under a name of its
own), no card is marked. Someone only mentioned, whom neither table
names, has none and is shown as `users/<number>`.

A message's time is its `createTime`, which Google writes in UTC
naming no clock (`Z`).
