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
// `docs/dev/grid_rows.md` § "Column conventions"; what one provider puts
// there is in the render crate that builds its rows.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One row in the grid_rows table. Provider render steps emit one or more
/// per source entity; the grid backend and UI read them as a single union.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(
    table = "grid_rows",
    primary_key = "uuid",
    // Newest first (a document ahead of its rows at the same moment), and
    // the same within each key the search bar filters on. Without its own
    // index a filter reads every row: walking the sort index took 38 s
    // for one provider's single row over 74k rows, 0.08 s with this shape
    // (docs/dev/grid_rows.md). A key added to the search bar
    // wants an index here, and an index no key uses costs every write
    // for nothing: `every_filter_key_is_served_by_an_index` names both.
    // A key whose value many rows share ends in `source_id`, so the same
    // key in one source reads no row of any other; a conversation does,
    // because `at:<label>` reads every one filed there.
    index = "grid_rows_by_touched:touched_at_utc,is_document,uuid",
    index = "grid_rows_by_source_id:source_id,touched_at_utc,is_document,uuid",
    index = "grid_rows_by_kind:kind,touched_at_utc,is_document,uuid,source_id",
    index = "grid_rows_by_conversation:conversation_uuid,touched_at_utc,is_document,uuid,source_id",
    index = "grid_rows_by_account:account,touched_at_utc,is_document,uuid,source_id",
    index = "grid_rows_by_project:project,touched_at_utc,is_document,uuid,source_id",
    index = "grid_rows_by_notion_page:notion_page_uuid,touched_at_utc,is_document,uuid",
    index = "grid_rows_by_diff_status:diff_status,touched_at_utc,is_document,uuid,source_id",
    index = "grid_rows_by_upstream_id:upstream_id,touched_at_utc,is_document,uuid",
    // Its last two columns are what a search narrowed to documents reads,
    // so it reads no row (`DOCUMENTS_INDEX` in unified_grid_and_search_index).
    index = "grid_rows_by_is_document:is_document,touched_at_utc,uuid,source_id,document_uuid",
    // `place:<cell>` and `near:<cell>` are ranges of this column
    // (datalib/backend/h3/README.md).
    index = "grid_rows_by_h3:h3",
    // The search bar's keys are on the columns they filter.
    search(
        order = "touched_at_utc desc, is_document desc, uuid desc",
        range = "touched_at_utc",
        ranked
    )
)]
pub struct GridRow {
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
    #[col(sql = "VARCHAR(32)", search)]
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
    /// On a contact's own row (an address-book card, a LinkedIn
    /// connection, a group of contacts): the name of the person or group
    /// the row is about. What the grid's Contact chip is labelled with;
    /// null on every other row. No key reads it: `with:` finds a card by
    /// its name, its addresses and its numbers (its `About` terms).
    #[col(sql = "VARCHAR(255)")]
    pub contact: Option<String>,
    /// A contact's first email address, as the source wrote it. Null on
    /// every row that is not a contact.
    #[col(sql = "VARCHAR(255)")]
    pub email: Option<String>,
    /// A contact's first phone number, as the source wrote it, with or
    /// without its country code. Null on every row that is not a contact.
    #[col(sql = "VARCHAR(64)")]
    pub phone: Option<String>,
    /// Whose mirror this row came from — the login's email where the
    /// source stores one, else its name, else the provider's own id.
    /// Null for a source with no login (a PDF folder, an address book).
    /// Drives the `account:` filter.
    #[col(sql = "VARCHAR(96)", search, uuid)]
    pub account: Option<String>,
    /// Claude project name, or the repo full name for github/gitlab. Null
    /// for providers with no notion of a project.
    #[col(sql = "VARCHAR(96)", search, uuid)]
    pub project: Option<String>,
    /// The organization a login lives inside: Claude's Anthropic org,
    /// which disambiguates conversations that share a login but live in
    /// different orgs (a personal Max plan vs a Team workspace), or
    /// Slack's workspace (`T…`). Opaque and stable; pair with `org_name`
    /// for display. Null for every other provider.
    #[col(sql = "VARCHAR(96)")]
    pub org_uuid: Option<String>,
    /// Display name for `org_uuid`, shown in the Org column and searched
    /// as `org:`.
    #[col(sql = "VARCHAR(255)", search = "org", alias = "org_name")]
    pub org_name: Option<String>,
    /// Where the row is filed, when that is not its subject: a contact's
    /// address book, an event's calendar, a sensor's device. Null for a
    /// chat, whose conversation is its subject. `channel:` finds the
    /// nodes of a channel's kind by name instead
    /// (`unified_grid_and_search_index::under_node`).
    #[col(sql = "VARCHAR(255)")]
    pub channel: Option<String>,
    /// The row's subject: the conversation, thread, page, event or card it
    /// belongs to, carried onto every child row so a grid row stands alone
    /// without a join. For a document's own row this is its own title.
    /// `subject:` finds the document node of that name instead, and
    /// `datalib_node_id:` a node by its id
    /// (`unified_grid_and_search_index::under_node`).
    #[col(sql = "TEXT")]
    pub conversation_name: Option<String>,
    /// The parent thread, so the preview pane knows what to open. Equals
    /// `uuid` for thread-level rows.
    #[col(sql = "VARCHAR(96)")]
    pub conversation_uuid: String,
    /// The container this row lives in, a `data_nodes.uuid`: the chat, thread,
    /// page or session that holds it. Null where no container holds it.
    /// Its siblings are the rows and data_nodes with the same parent.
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
    /// Zero-based position within the conversation, in the order the rendered markdown
    /// renders messages. Null for thread-level rows.
    #[col(sql = "INT")]
    pub message_index: Option<i64>,
    /// The start of the row's body as plain text on one line: what the grid's
    /// Contents column shows when there is no search term. Cut from the
    /// body the producer hands the builder (`GridRowBuilder::body`); the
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
    /// The commit this row is anchored to — head SHA at ingest for a PR/MR,
    /// the reviewed commit for a diff comment.
    #[col(sql = "VARCHAR(64)")]
    pub git_sha: Option<String>,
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
    /// Not `account`: that is the login the mirror was fetched under —
    /// configuration, prettified for display, driving the `account:`
    /// filter. This is data, and must not be prettified. The two agree
    /// only where the login *is* what the record names (email).
    #[col(sql = "VARCHAR(96)")]
    pub upstream_account: Option<String>,
    /// Notion only. The datalib id of the page this row lives in, so the
    /// grid can filter every row in a document. Equals `uuid` for page rows.
    #[col(sql = "VARCHAR(96)", search = "notion_page", uuid)]
    pub notion_page_uuid: Option<String>,
    /// Notion only. The block this row is anchored to — the heading block,
    /// or the block a discussion hangs off. Null for page-level rows.
    #[col(sql = "VARCHAR(96)")]
    pub notion_block_uuid: Option<String>,
    /// FK into `documents`: every rendered document gets a row there, and
    /// every grid row inside that document points at it. Many-to-one,
    /// because a provider may shard one conversation across documents
    /// (beeper renders one per period). What a document is served by
    /// (`/applet/unified_grid_and_search_index/doc/{document_uuid}`), and
    /// what the index replaces and removes a document's rows by.
    ///
    /// NULL only on a row the grid index writes for a data node that no
    /// document has a row for (`etl/render/src/grid_index/nodes.rs`). A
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
    /// `docs/dev/grid_rows.md` says which. Never mix them under one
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
    /// coming from a diff tree. See `docs/dev/grid_rows.md`.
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
    /// Where the thing the row describes was, in degrees (WGS 84): a
    /// photo's GPS fix. Null when the source does not say.
    #[col(sql = "REAL")]
    pub latitude: Option<f64>,
    #[col(sql = "REAL")]
    pub longitude: Option<f64>,
    /// The finest H3 cell holding (`latitude`, `longitude`), as an
    /// integer: a cell at any resolution is a range of this column
    /// (`datalib_h3`). Set by the builder from those two, never by hand.
    #[col(sql = "INTEGER")]
    pub h3: Option<i64>,
}
