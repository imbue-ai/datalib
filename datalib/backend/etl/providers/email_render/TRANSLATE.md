# Email render

One document per thread of the raw store
([`../email/INGEST.md`](../email/INGEST.md)), through
[chat-common](../../chat-common/README.md). A message's body and its
attachments are read out of its `.eml`.

## Where a thread sits

A thread sits in its account, a place, and is filed under every mailbox
any of its emails is in. A JMAP mailbox nests by `parentId`; a Gmail
label, and an mbox's or Apple Mail's mailbox, by the `/` in its name,
with a level no mailbox is named for keyed by its path. Every account and
every mailbox the store holds is a node, an empty one too (`containers`
in `src/render/render.rs`). An mbox has no mailbox list of its
own, so its mailboxes are the labels its messages carry. The label
filter below chooses which threads render, not which mailboxes are
listed.

## The label filter

When the step sets `only_render_labels`, a thread renders if any of its
emails is filed under one of those mailboxes, and the whole thread
renders. The filter is decided in SQL (`KEPT_THREADS` in
`src/render/parse.rs`): a run loads the rows of the threads it keeps and
nothing of the others. On a full walk the threads it keeps out are
listed by key alone, so that any documents they still have go.

A run renders every thread the filter keeps, not just the changed ones,
only when the mailbox tree changes in a way that can move a thread
into or out of the filter: a mailbox added or removed, or its name or
parent changed (`MAILBOX_TREE_MOVED`). Any other change to a mailbox
row renders only the threads that looked that mailbox up, because a
server changes keys of its own there that no document shows.
