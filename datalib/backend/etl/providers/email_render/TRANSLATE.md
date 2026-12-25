# Email render

One document per thread of the raw store
([`../email/INGEST.md`](../email/INGEST.md)), drawn as
[chat-common](../../chat-common/README.md) draws a chat. A message's body
and its attachments are read out of its `.eml`.

## Where a thread sits

A thread sits in its account, a place, and is filed under every mailbox
any of its emails is in. A JMAP mailbox nests by `parentId`; a Gmail
label, and an mbox's or Apple Mail's mailbox, by the `/` in its name,
with a level no mailbox is named for keyed by its path (`src/labels.rs`).
Every account and every mailbox the store holds is a node, an empty one
too. An mbox has no mailbox list of its own, so its mailboxes are the
labels its messages carry. The label filter below chooses which threads
are shown, not which mailboxes are listed.

## The label filter

When the step sets `only_render_labels`, a thread is shown if any of its
emails is filed under one of those mailboxes, and then all of it is. A
label is the names from the top mailbox down, joined with `/`; one that
no mailbox has is a warning.

## Incrementality

The source is a list of functions ([`etl/organize`](../../organize/README.md)),
in `src/organize.rs`. Each email is built alone:

| when this changes | this is built again |
|---|---|
| an email, its `.eml`, its flags, its read mark, or the mailboxes it is in | that email, and its thread's own node |
| the name of a mailbox | the emails in it, and the account's labels |
| the parent of a mailbox | the account's labels |
| an email another answers | the answer, when the first comes, goes or moves to another thread |
| the name of an account | its node, and its threads' own nodes |
| under a label filter, whether a mailbox is one it names | whether each thread in that mailbox is shown, and the emails of those that come |

| table | says |
|---|---|
| `organize_messages` | the thread and `Message-ID` each email is answered by, and its node |
| `organize_chats` | the threads that are shown, and the account each is in |
| `organize_kept_mailboxes` | the mailboxes `only_render_labels` names |

An `.eml` can be tens of megabytes, so a batch reads its emails' files a
few at a time (`Reader::bytes`).
