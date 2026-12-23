# Discord render

One document per conversation: a channel, a thread, a forum post, a
direct message. Discord's messages are not rooted in threads the way
Slack's are, so a channel reads as one transcript, like a WhatsApp
group's.

## Where it sits

| | in | named |
|---|---|---|
| a channel | its server, itself as a place | `#bridge` |
| a thread or forum post | its server, its channel | its own name |
| a direct message | nothing above it | who is in it, or a group's own name |

A channel is two things: the place its conversation and its threads are
in, and that conversation. They have an id each (`ids.rs`).

Only the servers (`Discord Server`) and channels (`Discord Channel`) a
stored message's conversation is in are nodes: the listing names every
channel of every server the account can see, and the download walks the
ones its config asks for. Ids take no account: a snowflake is unique
across the service.

## A message's text

Discord's markdown is nearly CommonMark. `markdown.rs` reads it into
blocks by Discord's own rules:

| typed | becomes |
|---|---|
| a line break | one: Discord breaks the line |
| `__x__`, `~~x~~` | `<u>x</u>`, struck; CommonMark reads the first as bold |
| `# x`, `## x`, `### x` | `**x**`: a `##` in a body would be styled as a message's header |
| `-# x` | `<small>x</small>` |
| `> x`, `>>> x` | a quote, the second to the end of the message; a list or a code block in it stays in it |
| `<@id>` | a chip link naming the person |
| `<#id>`, `<@&id>`, `</cmd:id>`, `<:name:id>` | `#name`, `@name`, `/cmd`, `:name:` |
| `<t:…>` | a `<time>`, as every stamp is |
| a bare link | a link, without the punctuation typed after it |
| `\|\|x\|\|` (a spoiler) | as typed, bars and all |
| `![x](link)` | `!` and the link: Discord draws no picture there |
| raw HTML, a table, `####` | as typed |

Only a web address becomes a link.

## What else a message shows

- **A reply** quotes the first line of what it answers, where the
  conversation holds it, and is a reply edge to it.
- **A forward** is quoted whole, its files listed with the message's own.
- **Embeds** (a link preview, a bot's card) are quoted: who, title,
  description, fields, footer. A preview's description over 300
  characters is left out, and so is an embed that says no more than the
  link in the text or no more than its site's name. No remote picture is
  drawn. A message AutoMod stopped says the rule and what matched it.
- **A bot's laid-out text** is its words; its buttons are not shown.
- **A poll** is its question and answers with their counts, its result
  the answer that won, a sticker its name.
- **What happened** (someone joined, a thread was started, a pin) is a
  system line. A message type this build does not know shows its text
  and is an `uncovered_type` warning.

## Authors, reactions, times

An author is their profile's display name, else their username, with the
handle `discord:<id>`. A webhook's author is the name on the message and
has no handle. The account's own messages are under its own name.

Every user the store holds has a card, a `Contact` under the source's
one `People` (kind `People`, which Discord has no record of): their
display name and username, their handle and their avatar's address; the
account's card also has its email, which Discord tells an account and
nobody else, and is marked as the account.

Discord counts reactions and names nobody. A reaction is the account's
own, under its name, and one more for everyone else, whose `count` is
how many (`3 others`).

A message's time is the one in its id, an instant with no clock (`Z`).

## Incrementality

[`organize.rs`](src/organize.rs) is five functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `conversation` | channel a stored message is in | the document, and which channel and server it sits in |
| `channel` | channel something sits in | its place |
| `server` | server something sits in | its place |
| `people` | source | `People`, when there is anyone |
| `user` | stored user | their card |

A message that changes builds its conversation again, and so does any
user, channel, role, server or file the conversation looked up. Nothing
else does.
