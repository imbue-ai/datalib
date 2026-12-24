# `edges` — directed links between source and destination anchors

`edges` stores directed links between documents, or between spans
inside documents. A renderer returns a document's outgoing edges on
`RenderedDocument::edges`, and they are kept beside its nodes, in the
source's render store and in the grid index
([`datalib_nodes.md`](datalib_nodes.md)). The row is the `EdgeRow` struct
in `datalib/backend/schema/src/edges.rs`.

## Data model

One row =
`(src_document_uuid, src_anchor_uuid?, dst_document_uuid, dst_anchor_uuid?, label?, kind)`.
The src and dst sides are symmetric: each can be a whole document
(anchor is NULL) or a span inside one (anchor is the value the renderer
baked into the body as `data-section-uuid`). The primary key,
`edge_uuid`, is `datalib_id::edge_id` over that tuple less `kind`, so
re-rendering is idempotent. Its leading bits are its source end's
stamp (the anchor's, else the document's), so an edge is stored beside
the row it leaves from. A document owns the edges whose
`src_document_uuid` is its own: each time the document is stored, its
old set is replaced.

`kind` says what the edge means, an `EdgeKind` stored as its number:
`Link` (0), a link the page draws, or `ReplyTo` (1), an
item that answers another. A number is never reused. Each render store
and the grid index also hold `edge_kinds` (`kind`, `name`), the word for
each number, written from the enum every time the store's owner opens it.

## Producers

**chat-common** writes a `ReplyTo` edge from each message that answers
another in the same document (`NormalizedChatItem::reply_to`): a
quote-reply, an email's `In-Reply-To`. Both anchors are messages.

**forge-render-common** (GitHub, GitLab) writes a `ReplyTo` edge from
each comment that answers another on the same pull request or merge
request (`tree::reply_edges`). Both anchors are comments.

**calendar-common** links a recurring series to each changed
occurrence, and the occurrence back to its series (`Link`, labelled
with the occurrence's or series' title).

**Perseus** (`datalib/backend/etl/providers/perseus_render/`,
`chapter_edges`) writes `Link` edges for an edition named in an
`alignment_pairs` entry. Per chapter document it emits:

- one doc-level edge to the same chapter in each counterpart edition.
  Its `label` is the counterpart edition's short id.
- one `bilingual-alignment` edge per aligned sentence pair, from the
  sentence span on this side to the sentence span on the other.

### Label conventions

A document's whole-document links are listed by their `label`, else the
destination's title. So set `label` to what a person should read there: a
short handle, not a taxonomy tag. An edge with a `src_anchor_uuid` is a
clickable span in the body instead, so its `label` can be metadata
(`bilingual-alignment`).

`ReplyTo` edges are not drawn. They are the one place the index records
which message answers which, for a query a person or an agent writes:
`SELECT … FROM edges WHERE kind = 1` over the grid index
([applets](../user/applets.md) has the route).

## Limitations

1. **Overlapping source spans are not handled.** Each is decorated on its
   own, and the nested styling may look odd, so a producer should avoid
   them.
2. **One edge per source span is followed.** When a span has several, which
   one wins is unspecified.
3. **Nothing lists a document's incoming edges.** The data is there
   (`WHERE dst_document_uuid = ?`).
