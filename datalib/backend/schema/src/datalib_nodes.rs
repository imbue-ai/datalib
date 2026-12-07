// The provider-agnostic union table behind the grid. Every searchable
// entity in the system — conversations, messages, blocks, Slack messages,
// … — emits one row here, and the grid backend renders it with a single
// query and no per-provider branches.
//
// This struct is the source of truth for column names and types;
// `#[derive(PortableTable)]` derives the DDL from it. Per-provider tables
// stay authoritative for raw payloads; this is the denormalized projection.
//
// The rules every provider follows in filling a column are in
// `docs/dev/datalib_nodes.md` § "Column conventions"; what one provider puts
// there is in the render crate that builds its rows.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One row in the datalib_nodes table. Provider render steps emit one or more
/// per source entity; the grid backend and UI read them as a single union.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(
    table = "datalib_nodes",
    primary_key = "uuid",
    // Newest first (a document ahead of its rows at the same moment), and
    // the same within each key the search bar filters on. Without its own
    // index a filter reads every row: walking the sort index took 38 s
    // for one provider's single row over 74k rows, 0.08 s with this shape
    // (docs/dev/datalib_nodes.md). A key added to the search bar
    // wants an index here, and an index no key uses costs every write
    // for nothing: `every_filter_key_is_served_by_an_index` names both.
    // A key whose value many rows share ends in `source_id`, so the same
    // key in one source reads no row of any other.
    index = "nodes_by_touched:touched_at_utc,is_document,uuid",
    index = "nodes_by_source_id:source_id,touched_at_utc,is_document,uuid",
    index = "nodes_by_kind:kind,touched_at_utc,is_document,uuid,source_id",
    // Only a diff group's rows fill `diff_status`, so its index covers
    // only those rows; `change:` still reads it, since SQLite takes an
    // equality on the column as saying it is filled.
    filled_index = "nodes_by_diff_status:diff_status,touched_at_utc,is_document,uuid,source_id",
    index = "nodes_by_upstream_id:upstream_id,touched_at_utc,is_document,uuid",
    // Its last two columns are what a search narrowed to documents reads,
    // so it reads no row (`DOCUMENTS_INDEX` in unified_grid_and_search_index).
    index = "nodes_by_is_document:is_document,touched_at_utc,uuid,source_id,document_uuid",
    // `place:<cell>` and `near:<cell>` are ranges of this column
    // (datalib/backend/h3/README.md).
    index = "nodes_by_h3:h3",
    // The search bar's keys are on the columns they filter.
    search(
        order = "touched_at_utc desc, is_document desc, uuid desc",
        range = "touched_at_utc",
        ranked
    )
)]
pub struct DatalibNode {
    /// Stable and globally unique. Must be deterministic from the source
    /// entity, so re-ingest is idempotent.
    #[col(sql = "VARCHAR(96)")]
    pub uuid: String,
    /// Which provider this row came from, and so which per-provider table
    /// holds its raw payload.
    #[col(sql = "VARCHAR(32)")]
    pub provider: String,
    /// Display label for the Kind column; drives the row-type filter and the
    /// icon. Not the same thing as `upstream_entity_kind`.
    #[col(sql = "VARCHAR(64)", search)]
    pub kind: String,
    /// Human-friendly provider name for the Source column.
    #[col(sql = "VARCHAR(32)")]
    pub source_label: String,
    /// When the thing this row describes came into being, as the source
    /// wrote it: ISO-8601 with explicit offset. A message's own stamp; for
    /// a document row (`is_document`) the earliest moment in it — the
    /// first message of a thread, a PR's `created_at`, a page's
    /// `created_time`. Synthesized for blocks and messages with no stamp
    /// of their own by bumping microseconds off the parent, so
    /// within-conversation order stays stable.
    ///
    /// Null means the source has no timestamp — some entities aren't
    /// event-shaped, and we never fabricate one.
    ///
    /// `created_at_utc` is derived from this at index time and lives in the
    /// DB but not on this struct. The Created column sorts on it, where one
    /// zone and a fixed width make lexical order match chronological order.
    /// This column itself stays as the source wrote it, offset and all — it
    /// is the record's stamp, and the wall clock it was written on is read
    /// from it (a `Z` names none) — which is why it is not
    /// `created_at_utc` + `tz_offset` like the stamps we mint (AGENTS.md,
    /// "Timestamp convention").
    #[col(sql = "VARCHAR(40)", search, sort_by = "created_at_utc")]
    #[derived(name = "created_at_utc", sql = "VARCHAR(40)")]
    pub created_at: Option<String>,
    /// When the thing this row describes last changed, as the source wrote
    /// it. For a document row the latest moment in it — the last message
    /// of a thread, a PR's `updated_at`, a page's `last_edited_time`. For
    /// an inner row, the edit stamp where the source keeps one, else null:
    /// null means "not known to have changed since `created_at`", never a
    /// copy of it. Same form and the same derived twin as `created_at`.
    #[col(sql = "VARCHAR(40)", search, sort_by = "modified_at_utc")]
    #[derived(name = "modified_at_utc", sql = "VARCHAR(40)")]
    pub modified_at: Option<String>,
    /// When the record was last active, as the source wrote it: what the
    /// grid's newest-first order sorts on and what `before:`/`after:`
    /// filter on. `modified_at`, else `created_at`, unless the provider
    /// knows better — a calendar event is active when it happens, so its
    /// `touched_at` is its start, ahead of now for a meeting to come. Same
    /// form and derived twin as `created_at`; a null row is excluded by
    /// `before:`/`after:`.
    #[col(sql = "VARCHAR(40)", search, sort_by = "touched_at_utc")]
    #[derived(name = "touched_at_utc", sql = "VARCHAR(40)")]
    pub touched_at: Option<String>,
    /// True on the one row per rendered markdown document that *is* that
    /// document — the thread, the conversation, the PR, the page, the PDF
    /// — and false on every row inside it. Every row carries a
    /// `document_uuid`, so this is not "has a document": it is "opening
    /// this row opens a whole document rather than a place in one". A
    /// Browse of a source starts on these rows (`is:document` in the
    /// search bar), and the render store refuses a document with any
    /// number of them other than one.
    #[col(sql = "INTEGER", is = "document")]
    pub is_document: bool,
    /// Display name of the author: the model slug for LLM responses, the
    /// account for user input, the real name for Slack. Null where no one
    /// wrote the row: a heading such as "Description" or a file's name, a
    /// count of reactors, a device. Searched through the search terms
    /// (`from:`, an `author` term), not by its own key.
    #[col(sql = "VARCHAR(255)")]
    pub author: Option<String>,
    /// The author as an identifier (`datalib_handle`: `email:…`, `tel:…`,
    /// `slack:T/U`) where the source has one; `author` stays the name it
    /// showed. What the grid's Author chip resolves to a contact; `from:`
    /// finds it through the search terms (a `from` term).
    #[col(sql = "VARCHAR(255)")]
    pub author_handle: Option<String>,
    /// A contact's first email address, as the source wrote it. Null on
    /// every row that is not a contact.
    #[col(sql = "VARCHAR(255)")]
    pub email: Option<String>,
    /// A contact's first phone number, as the source wrote it, with or
    /// without its country code. Null on every row that is not a contact.
    #[col(sql = "VARCHAR(64)")]
    pub phone: Option<String>,
    /// The row's own name, where it is a named thing: a document's title,
    /// a channel's or a folder's name on its node's row. Null on a row
    /// inside a document, whose names are its containers', read up
    /// `parent_uuid`. `subject:` finds the
    /// node of a name instead, and `datalib_node_id:` a node by its id
    /// (`unified_grid_and_search_index::under_node`).
    #[col(sql = "TEXT")]
    pub name: Option<String>,
    /// The container this row lives in, the uuid of a node's row: the chat,
    /// thread, page or session that holds it. Null where no container
    /// holds it. Its siblings are the rows with the same parent.
    #[col(sql = "VARCHAR(96)")]
    pub parent_uuid: Option<String>,
    /// How the row sorts among its parent's children: its
    /// `created_at_utc` where it has a time, upstream's own order where
    /// the source orders children without one. Never a position we count,
    /// so a row that arrives late lands without moving its siblings.
    /// `""` when it has neither, which sorts first. Never null: a page of
    /// children is read past a `(sort_key, uuid)` row value, and a
    /// comparison with a null in it is never true, so the row would be
    /// on no page.
    #[col(sql = "VARCHAR(40)")]
    pub sort_key: String,
    /// The nearest container above it that is read together (a thread, a
    /// chat, a page): what a search groups it under and the viewer opens.
    #[col(sql = "VARCHAR(96)")]
    pub read_uuid: Option<String>,
    /// The nearest container above it that is a place (a channel, a
    /// mailbox, a workspace): what a person browses or filters by.
    #[col(sql = "VARCHAR(96)")]
    pub place_uuid: Option<String>,
    /// Zero-based position among its document's items, in the order the
    /// rendered page shows them; unique within a document. Null on the
    /// document's own row and on an item the page shows inside another
    /// (a reaction, under its message).
    #[col(sql = "INT")]
    pub message_index: Option<i64>,
    /// The start of the row's body as plain text on one line: what the grid's
    /// Contents column shows when there is no search term. Cut from the
    /// body the producer hands the builder (`DatalibNodeBuilder::body`); the
    /// body itself is not stored here — the rendered markdown holds it,
    /// and free-text search goes through the search index of that markdown.
    #[col(sql = "TEXT")]
    pub preview: String,
    /// blake3 of the whole body, hex. A change past the preview still
    /// changes the row, so a diff and doltlite's own dedup both see it.
    #[col(sql = "VARCHAR(64)")]
    pub body_hash_blake3: String,
    /// The id of the configured source the row is filed under: its
    /// group's directory under the data root, never the name a person gave
    /// it. Set when the row is written
    /// (`grid_index::apply_one`), not by a renderer; the `source:` filter
    /// compares it.
    #[col(sql = "VARCHAR(96)", search = "source", alias = "source_id")]
    pub source_id: Option<String>,
    /// Canonical link back to the provider's own web UI. Null for providers
    /// with no stable public link.
    #[col(sql = "VARCHAR(1024)")]
    pub source_url: Option<String>,
    /// The key `uuid` was minted from: the upstream's own id for the
    /// record, verbatim, where it has one (a Slack `ts`, a Message-ID, a
    /// CTS URN); the key datalib chose where it composes the row (a period
    /// render unit's period). `uuid` is a one-way
    /// hash, so this is what lets a row be taken back to the provider.
    ///
    /// With `upstream_entity_kind`, `upstream_account`, `created_at_utc`
    /// and the document's `documents.source_id` this is the whole
    /// `entity_id` recipe minus the provider, so
    /// `entity_id(provider, source_id, upstream_account, upstream_entity_kind, upstream_id, stamp) == uuid`
    /// holds by construction, with `stamp` the row's `created_at_utc` or
    /// nothing — which makes the backpointer verifiable rather than
    /// decorative.
    ///
    /// Searched as `id:`: whole and as written, or a uuid however it is
    /// written, through its `UpstreamId` search term.
    #[col(sql = "VARCHAR(128)", search = "id")]
    pub upstream_id: Option<String>,
    /// What sort of upstream thing this row is, in the provider's own
    /// vocabulary (`conversation`, `message`, `thinking_block`, `pr`,
    /// `page`). The `entity_kind` component of the `uuid` recipe.
    ///
    /// Distinct from `kind`, which is a display label: two providers can
    /// share a display label while meaning different upstream things, and a
    /// label can be reworded freely. This cannot — the id depends on it, and
    /// without it a bare `12345` is ambiguous between a GitHub review and a
    /// review comment.
    #[col(sql = "VARCHAR(32)")]
    pub upstream_entity_kind: Option<String>,
    /// The account the record itself names, exactly as the upstream wrote
    /// it: a Slack `team_id`, a JMAP `account_id`. A component of the id,
    /// so only a value that is on every row the provider writes — never
    /// one that is sometimes there — and never a secret, since it is
    /// stored in the clear. NULL when the record names no account.
    ///
    /// This is data, and must not be prettified.
    #[col(sql = "VARCHAR(96)")]
    pub upstream_account: Option<String>,
    /// FK into `documents`: every rendered document gets a row there, and
    /// every grid row inside that document points at it. Many-to-one,
    /// because a provider may shard one conversation across documents
    /// (beeper renders one per period). What a document is served by
    /// (`/applet/unified_grid_and_search_index/doc/{document_uuid}`), and
    /// what the index replaces and removes a document's rows by.
    ///
    /// NULL only on the row of a data node that is no row of a document
    /// (`etl/render/src/grid_index/nodes.rs`). A
    /// document's own rows must name it: the index refuses a document
    /// holding a row that does not (`grid_index::misfiled`).
    #[col(sql = "VARCHAR(96)")]
    pub document_uuid: Option<String>,
    /// How many bytes the thing this row describes occupies. A file's
    /// size on disk, a store's size, a chat message's body in UTF-8, a
    /// conversation's messages summed. NULL when the row describes
    /// something with no meaningful size.
    ///
    /// Which of those it is depends on `kind`, and the table in
    /// `docs/dev/datalib_nodes.md` says which. Never mix them under one
    /// kind: a store row measures the file, never a sum of its fields.
    #[col(sql = "BIGINT", search)]
    pub byte_size: Option<i64>,
    /// How many things this row counts: rows in a table, files under a
    /// directory, messages in a conversation. 1 when the row is one of
    /// the things a collection counts (a message), or how many reacted
    /// on a reaction row that counts reactors without naming them; NULL
    /// when it is a single thing that is not counted by anything (one
    /// person's reaction).
    ///
    /// Deliberately unitless — what is being counted is `kind`'s job to
    /// say, not this column's.
    #[col(sql = "BIGINT", search)]
    pub item_count: Option<i64>,
    /// How this row differs between the two commits its diff group
    /// compares — a `DiffStatus` spelling, bound as text. **NULL on
    /// every real source's row**; non-NULL is what marks a row as
    /// coming from a diff tree. See `docs/dev/datalib_nodes.md`.
    #[col(sql = "VARCHAR(16)", search = "change")]
    pub diff_status: Option<String>,
    /// For a `modified` row: the names of the columns whose value
    /// differs between the two sides, sorted, joined with
    /// `diff_status::CHANGED_COLUMNS_SEPARATOR`. NULL otherwise.
    #[col(sql = "TEXT", search)]
    pub diff_changed_columns: Option<String>,
    /// What the row answers to in search beyond what its columns say: who
    /// a message was addressed to, who it mentions, where it is filed.
    /// [`crate::search_terms::encode_supplied`]'s JSON, NULL for none.
    /// Kept on the row so a row that moves to another document takes its
    /// terms with it. Nothing searches this column; the index's search
    /// terms are its indexed form, one row per term.
    #[col(sql = "TEXT")]
    pub supplied_terms: Option<String>,
    /// Who the row names besides its author, with the name shown beside
    /// each: who it was addressed to, who it mentions, and on a
    /// document's own row who the conversation is with.
    /// [`crate::row_people::encode_people`]'s JSON, NULL for nobody. The
    /// row's person search terms are derived from it, and the index keeps
    /// it as `row_people`, one line per person.
    #[col(sql = "TEXT")]
    pub people: Option<String>,
    /// The picture this row shows, as a name (`datalib:photo/<uuid>`):
    /// what the grid draws a thumbnail from. Which server hands out the
    /// bytes is decided when it is drawn, so moving them moves no row.
    /// Null on a row with no picture of its own.
    #[col(sql = "VARCHAR(160)")]
    pub image: Option<String>,
    /// The finest H3 cell holding where the thing the row describes was (a
    /// photo's GPS fix), as an integer: a cell at any resolution is a range
    /// of this column (`datalib_h3`). Set by the builder from the latitude
    /// and longitude it is given (`DatalibNodeBuilder::geo`), never by hand;
    /// the row keeps no other copy of them.
    #[col(sql = "INTEGER")]
    pub h3: Option<i64>,
    /// Set where the row is a data node, a container other rows sit under
    /// (`data_nodes::DataNodeRow`): the data node that owns it, which is
    /// the document that holds it, or the node itself when a render emits
    /// it on its own (a folder, a label). Null on a row that is no node,
    /// which is what tells the two apart. A node has one owner, so a store
    /// refuses a second.
    #[col(sql = "VARCHAR(96)")]
    pub owner_uuid: Option<String>,
    /// The key that finds the node by its name, from its kind
    /// (`crate::kinds::NodeKey`): `channel`. Null for most.
    #[col(sql = "VARCHAR(32)")]
    pub search_key: Option<String>,
    /// The node's children are read together: what a search groups by and
    /// the viewer opens.
    #[col(sql = "INTEGER DEFAULT 0")]
    pub read_together: bool,
    /// A person browses or filters by the node.
    #[col(sql = "INTEGER DEFAULT 0")]
    pub is_place: bool,
}

/// Why a column is on the row rather than in a search term, a typed table
/// beside it or the row's document (`docs/dev/datalib_nodes.md` §"Why each
/// column is on the row"). A column that has none of these reasons does
/// not belong on the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnReason {
    /// Names the row, or is part of the recipe its `uuid` is minted from,
    /// so the row can be taken back to its source.
    Identity,
    /// A statement sorts the rows by it.
    Order,
    /// A search key reads a range of it off an index.
    Range,
    /// Where the row sits: what a statement walks the tree by.
    Tree,
    /// What the row is as a node of the tree: a statement finds the node
    /// by it, or reads how the node's children are read.
    Node,
    /// The grid draws it, or filters on it, for any kind of row that has
    /// one.
    Drawn,
    /// Tells whether the row changed: a diff group's, or the hash the
    /// index and doltlite compare.
    Diff,
    /// The search terms the row supplies, kept on it so the index can tell
    /// whether they changed and read them back.
    Terms,
}

/// Every column of `datalib_nodes` with its reason; `every_column_gives_its_reason`
/// fails when this and the table differ. The test cannot show that a
/// statement sorts or walks by a column: a reviewer checks that.
pub const COLUMN_REASONS: &[(&str, ColumnReason)] = {
    use ColumnReason::*;
    &[
        ("uuid", Identity),
        ("provider", Identity),
        ("kind", Drawn),
        ("source_label", Drawn),
        ("created_at", Order),
        ("created_at_utc", Order),
        ("modified_at", Order),
        ("modified_at_utc", Order),
        ("touched_at", Range),
        ("touched_at_utc", Range),
        ("is_document", Tree),
        ("author", Drawn),
        ("author_handle", Drawn),
        ("email", Drawn),
        ("phone", Drawn),
        ("name", Node),
        ("parent_uuid", Tree),
        ("sort_key", Order),
        ("read_uuid", Tree),
        ("place_uuid", Tree),
        ("message_index", Order),
        ("preview", Drawn),
        ("body_hash_blake3", Diff),
        ("source_id", Identity),
        ("source_url", Drawn),
        ("upstream_id", Identity),
        ("upstream_entity_kind", Identity),
        ("upstream_account", Identity),
        ("document_uuid", Tree),
        ("byte_size", Drawn),
        ("item_count", Drawn),
        ("diff_status", Diff),
        ("diff_changed_columns", Diff),
        ("supplied_terms", Terms),
        ("people", Terms),
        ("image", Drawn),
        ("h3", Range),
        ("owner_uuid", Node),
        ("search_key", Node),
        ("read_together", Node),
        ("is_place", Node),
    ]
};

#[cfg(test)]
mod column_reason_tests {
    use super::*;

    /// A column added to `DatalibNode` fails here until it gives its reason,
    /// and a column dropped fails until its reason goes with it.
    #[test]
    fn every_column_gives_its_reason() {
        let mut listed: Vec<&str> = COLUMN_REASONS.iter().map(|(c, _)| *c).collect();
        let (_, columns) = COLUMNS[0];
        let mut columns = columns.to_vec();
        listed.sort_unstable();
        columns.sort_unstable();
        assert_eq!(listed, columns);
    }

    /// Only a diff group fills `diff_status`, so its index must not grow
    /// with every other row of the library.
    #[test]
    fn the_diff_status_index_covers_only_the_rows_that_fill_it() {
        let (_, ddl) = INDEXES
            .iter()
            .find(|(_, ddl)| ddl.contains(" nodes_by_diff_status "))
            .expect("nodes_by_diff_status is declared");
        assert!(ddl.ends_with(" WHERE diff_status IS NOT NULL"), "{ddl}");
    }
}
